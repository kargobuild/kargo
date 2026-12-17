//! What a build needs before it starts, and the errors when it is not there.
//!
//! Strict, unlike the scaffolding path: every missing piece is an error that
//! names what to install. Each requirement takes what was discovered rather
//! than discovering it, so the decision can be exercised on a machine that
//! has none of it.

use std::path::Path;

use kargo_core::config;
use kargo_core::defaults::DEFAULT_ANDROID_COMPILE_SDK;
use kargo_core::manifest::Manifest;
use kargo_toolchain::discovery::ToolchainPaths;
use kargo_toolchain::sdk;
use kargo_toolchain::version::KotlinVersion;
use kargo_util::errors::KargoError;
use kargo_util::ui;

use kargo_core::target::KotlinTarget;

use super::load_config;

/// Result of a successful preflight check.
#[derive(Clone)]
pub struct PreflightResult {
    /// The Kotlin compiler the build will run.
    pub toolchain: ToolchainPaths,
    /// The JDK it will run on, which satisfies `java_target`.
    pub jdk: sdk::JdkInfo,
    /// The highest release any target asks for, which is what the JDK has to
    /// satisfy.
    ///
    /// Not what any target's bytecode is emitted at: that is per target, and
    /// a unit compiled at this instead would emit an Android target's release
    /// into a JVM target's classes. [`java_target_for`] answers for one target.
    pub java_target: String,
    /// Present only when a target needs it.
    pub android_sdk: Option<sdk::AndroidSdkInfo>,
    /// The `compile-sdk` platform.
    pub android_platform: Option<sdk::Platform>,
    /// Present only when an Apple target needs it.
    pub xcode: Option<sdk::XcodeInfo>,
}

/// Verify that every toolchain and SDK the project needs is available.
///
/// Unlike `post_scaffold`, a missing piece is an error naming what to install.
/// The Kotlin compiler is downloaded when `auto_download` is set in the global
/// config; a JDK or an SDK is never installed from here.
///
/// # Errors
///
/// `KargoError::Manifest` if the manifest cannot be read, and
/// `KargoError::MissingTool` naming the JDK, Android SDK or Xcode that is
/// absent -- or, for a JDK that is present but too old, the one that is there.
pub async fn preflight(project_dir: &Path, building: &[KotlinTarget]) -> miette::Result<PreflightResult> {
    let manifest = load_manifest(project_dir)?;
    let config = load_config();
    let configured_jdk = config.toolchain.jdk.as_deref();
    let java_target = required_release(&manifest);
    let required: u32 = java_target.parse().unwrap_or(21);

    let toolchain = require_toolchain(&manifest, &config).await?;
    let jdk = require_jdk(
        sdk::discover_jdk_for_target(configured_jdk, required),
        configured_jdk,
        &java_target,
    )?;
    let android = match building.contains(&KotlinTarget::Android) {
        true => {
            let declared = manifest.targets.get("android").and_then(|target| target.compile_sdk);
            Some(require_android(sdk::discover_android_sdk(), declared)?)
        }
        false => None,
    };

    Ok(PreflightResult {
        toolchain,
        jdk,
        android_platform: android.as_ref().map(|(_, platform)| platform.clone()),
        android_sdk: android.map(|(info, _)| info),
        xcode: match needs_xcode(building) {
            true => Some(require_xcode(sdk::discover_xcode())?),
            false => None,
        },
        java_target,
    })
}

/// The release a target compiles at when it declares none.
const PROJECT_DEFAULT: &str = "21";

/// The `java-target` `target` compiles at: its own, else the project default.
///
/// Per target because it is declared per target. One value for the whole
/// project emitted every target's classes at whichever release was found
/// first, so a JVM target beside an Android one at 21 produced bytecode a
/// JVM 17 runtime cannot load.
pub fn java_target_for(manifest: &Manifest, target: KotlinTarget) -> String {
    manifest
        .targets
        .iter()
        .find(|(name, _)| KotlinTarget::parse(name) == Some(target))
        .and_then(|(_, declared)| declared.java_target.clone())
        .unwrap_or_else(|| PROJECT_DEFAULT.to_string())
}

// The highest release any target asks for, since one JDK compiles them all and
// a JDK that can emit 21 can emit 17. Each target's effective release, not only
// the declared ones: a target that declares nothing still compiles at the
// default, and a JDK 17 would emit classes it cannot then run.
fn required_release(manifest: &Manifest) -> String {
    manifest
        .targets
        .keys()
        .filter_map(|name| KotlinTarget::parse(name))
        .map(|target| java_target_for(manifest, target))
        .max_by_key(|release| release.parse::<u32>().unwrap_or(0))
        .unwrap_or_else(|| PROJECT_DEFAULT.to_string())
}

// Asked of the targets being built rather than of every target declared, and by
// what a target is rather than what its key starts with: `tvos` and `watchos`
// names never matched the prefixes this replaced.
fn needs_xcode(building: &[KotlinTarget]) -> bool {
    building.iter().any(KotlinTarget::is_apple)
}

async fn require_toolchain(manifest: &Manifest, config: &config::Global) -> miette::Result<ToolchainPaths> {
    let declared = &manifest.package.kotlin;
    let version: KotlinVersion = declared.parse().map_err(|e| KargoError::Toolchain {
        message: format!("Invalid kotlin version '{declared}': {e}"),
    })?;

    kargo_toolchain::discovery::resolve_toolchain(
        &version,
        config.toolchain.auto_download,
        config.toolchain.kotlin_mirror.as_deref(),
    )
    .await
}

// Looking for any other JDK is left until the error path, so the usual case does
// not pay for a second search.
fn require_jdk(
    satisfying: Option<sdk::JdkInfo>,
    configured: Option<&str>,
    java_target: &str,
) -> miette::Result<sdk::JdkInfo> {
    satisfying.ok_or_else(|| missing_jdk(sdk::discover_jdk(configured).as_ref(), java_target).into())
}

// Names a JDK that is present but too old: having 17 when the project needs 21
// is the common case, and a plain "no JDK found" sends the user looking for
// something they already have.
fn missing_jdk(any: Option<&sdk::JdkInfo>, java_target: &str) -> KargoError {
    let hint = match any {
        Some(found) => format!(
            "\n  Found JDK {} at {}, but java-target requires >= {java_target}.",
            found.version,
            found.home.display()
        ),
        None => String::new(),
    };

    KargoError::Toolchain {
        message: format!(
            "No JDK >= {java_target} found. Kotlin requires a compatible JDK.{hint}\n  \
             Set JAVA_HOME, configure [toolchain].jdk in ~/.kargo/config.toml,\n  \
             or install one with: kargo toolchain install --jdk {java_target}"
        ),
    }
}

fn require_android(
    discovered: Option<sdk::AndroidSdkInfo>,
    declared_compile_sdk: Option<u32>,
) -> miette::Result<(sdk::AndroidSdkInfo, sdk::Platform)> {
    let compile_sdk = declared_compile_sdk.unwrap_or(DEFAULT_ANDROID_COMPILE_SDK);

    let info = discovered.ok_or_else(|| KargoError::Toolchain {
        message: format!(
            "Android SDK not found (required for android target, compile-sdk {compile_sdk}).\n  \
             Set ANDROID_HOME or install with: kargo toolchain install --android"
        ),
    })?;

    if !sdk::has_platform(&info, compile_sdk) {
        sdk::ensure_android_components(&info, compile_sdk)?;
    }
    let platform = sdk::require_platform(&info, compile_sdk)?;
    Ok((info, platform))
}

fn require_xcode(discovered: Option<sdk::XcodeInfo>) -> miette::Result<sdk::XcodeInfo> {
    discovered.ok_or_else(|| {
        KargoError::Toolchain {
            message: "Xcode not found (required for iOS/macOS targets).\n  \
                      Install from the App Store or run: xcode-select --install"
                .to_string(),
        }
        .into()
    })
}

/// Print a summary of the preflight result.
pub fn print_preflight_summary(result: &PreflightResult) {
    for line in preflight_summary_lines(result) {
        ui::note(&line);
    }
}

/// One line per toolchain and SDK the build will use.
///
/// Only what this build actually needs is reported, so a JVM-only project says
/// nothing about Android or Xcode. Where a value is absent but the SDK is
/// present, the line says so rather than omitting it: an Android SDK with no
/// platforms installed is the state a build is about to fail on, and silence
/// there reads as "fine".
pub fn preflight_summary_lines(result: &PreflightResult) -> Vec<String> {
    let mut lines = vec![
        format!(
            "Kotlin {} at {}",
            result.toolchain.version,
            result.toolchain.home.display()
        ),
        format!(
            "JDK {} at {} (java-target: {})",
            result.jdk.version,
            result.jdk.home.display(),
            result.java_target,
        ),
    ];

    if let Some(ref android) = result.android_sdk {
        let platforms: Vec<String> = android.installed_platforms.iter().map(|p| p.to_string()).collect();
        let platforms = match platforms.is_empty() {
            true => "none".to_string(),
            false => platforms.join(", "),
        };
        lines.push(format!(
            "Android SDK at {} (platforms: {platforms})",
            android.home.display()
        ));
    }

    if let Some(ref platform) = result.android_platform {
        lines.push(format!(
            "Android platform android-{} at {}",
            platform.api,
            platform.jar.display()
        ));
    }

    if let Some(ref xcode) = result.xcode {
        let version = xcode.version.as_deref().unwrap_or("unknown");
        lines.push(format!("Xcode {version} at {}", xcode.sdk_path.display()));
    }

    lines
}

/// The project's manifest, found here or in a parent.
///
/// The one reader for every step that needs the manifest before the build
/// context exists, so that a directory holding no project refuses the same way
/// whichever step looks first.
///
/// # Errors
///
/// `KargoError::Toolchain` when no ancestor holds a `Kargo.toml`, and whatever
/// parsing reports.
pub fn load_manifest(project_dir: &Path) -> miette::Result<Manifest> {
    let manifest_path = kargo_util::fs::find_ancestor_with(project_dir, "Kargo.toml")
        .map(|d| d.join("Kargo.toml"))
        .ok_or_else(|| KargoError::Toolchain {
            message: "No Kargo.toml found in this directory or any parent".to_string(),
        })?;

    Manifest::from_path(&manifest_path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    const MANIFEST: &str = "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nkotlin = \"2.3.0\"\n";

    fn write(path: &Path, bytes: &[u8]) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("the temp parent directory is writable");
        }
        std::fs::write(path, bytes).expect("the temp file is writable");
    }

    #[test]
    fn load_manifest_reads_the_manifest_in_the_given_directory() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        write(&tmp.path().join("Kargo.toml"), MANIFEST.as_bytes());

        let manifest = load_manifest(tmp.path()).expect("the manifest is valid");

        assert_eq!(manifest.package.name, "demo");
    }

    #[test]
    fn load_manifest_walks_up_to_the_project_root() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        write(&tmp.path().join("Kargo.toml"), MANIFEST.as_bytes());
        let nested = tmp.path().join("src").join("main").join("kotlin");
        std::fs::create_dir_all(&nested).expect("the temp dir is writable");

        let manifest = load_manifest(&nested).expect("a build run from a subdirectory finds the project");

        assert_eq!(manifest.package.name, "demo");
    }

    #[test]
    fn load_manifest_outside_a_project_says_so() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");

        let err = load_manifest(tmp.path()).expect_err("there is no project here");

        assert!(
            err.to_string().contains("Kargo.toml"),
            "the message has to name the file that is missing: {err}"
        );
    }

    #[test]
    fn load_manifest_propagates_a_parse_error() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        write(&tmp.path().join("Kargo.toml"), b"[package\nname =");

        assert!(
            load_manifest(tmp.path()).is_err(),
            "a malformed manifest is an error, not a default project"
        );
    }

    fn manifest(body: &str) -> Manifest {
        Manifest::parse_toml(&format!(
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nkotlin = \"2.3.0\"\n{body}"
        ))
        .expect("the fixture manifest is valid TOML")
    }

    fn jdk(version: &str) -> sdk::JdkInfo {
        sdk::JdkInfo {
            home: PathBuf::from(format!("/opt/jdk-{version}")),
            version: version.to_string(),
        }
    }

    #[test]
    fn each_target_compiles_at_its_own_declared_release() {
        let split = manifest(
            "[targets.jvm]
java-target = \"17\"

[targets.android]
java-target = \"21\"
",
        );

        assert_eq!(
            java_target_for(&split, KotlinTarget::Jvm),
            "17",
            "one value for the project emitted JVM classes at Android's release, which a JVM 17              runtime cannot load"
        );
        assert_eq!(java_target_for(&split, KotlinTarget::Android), "21");
        assert_eq!(
            java_target_for(
                &manifest(
                    "[targets.jvm]
"
                ),
                KotlinTarget::Jvm
            ),
            "21",
            "a target that says nothing compiles at the default release"
        );
    }

    #[test]
    fn the_jdk_has_to_satisfy_the_highest_release_any_target_asks_for() {
        let split = manifest(
            "[targets.jvm]
java-target = \"17\"

[targets.android]
java-target = \"21\"
",
        );

        assert_eq!(
            required_release(&split),
            "21",
            "one JDK compiles every target, and the one that can emit 21 can emit 17"
        );
    }

    #[test]
    fn a_target_that_declares_no_release_still_counts_at_the_default() {
        let partial = manifest(
            "[targets.android]
java-target = \"17\"

[targets.jvm]
",
        );

        assert_eq!(
            required_release(&partial),
            "21",
            "the JVM target compiles at the default, so a JDK 17 would emit classes it cannot              then run"
        );
    }

    #[test]
    fn xcode_is_required_by_the_apple_targets_being_built() {
        assert!(needs_xcode(&[KotlinTarget::IosArm64]), "iosArm64 needs Xcode");
        assert!(
            needs_xcode(&[KotlinTarget::WatchosArm64]),
            "and so does watchosArm64, which the name prefixes this replaced never matched"
        );
        assert!(
            !needs_xcode(&[KotlinTarget::Jvm, KotlinTarget::Android]),
            "a JVM and Android project must not require Xcode to build"
        );
        assert!(
            !needs_xcode(&[KotlinTarget::Jvm]),
            "nor must a project that declares an Apple target it is not building, which is              every such project on a host that cannot build one"
        );
    }

    #[test]
    fn a_jdk_that_satisfies_the_target_is_the_one_used() {
        let found = require_jdk(Some(jdk("21")), None, "21").expect("a satisfying JDK is what preflight wants");

        assert_eq!(found.version, "21");
    }

    #[test]
    fn a_jdk_that_is_present_but_too_old_is_named_in_the_error() {
        let err = missing_jdk(Some(&jdk("17")), "21");
        let message = err.to_string();

        assert!(
            message.contains("Found JDK 17"),
            "the user has a JDK, and not saying so sends them looking for one they have: {message}"
        );
        assert!(
            message.contains("requires >= 21"),
            "the message has to say what is wrong with the one they have: {message}"
        );
        assert!(
            message.contains("kargo toolchain install --jdk 21"),
            "the next step is a command, so the error gives it: {message}"
        );
    }

    #[test]
    fn no_jdk_at_all_is_reported_without_a_hint() {
        let message = missing_jdk(None, "21").to_string();

        assert!(
            !message.contains("Found JDK"),
            "there is nothing to point at, and a hint about nothing would read as a bug: {message}"
        );
        assert!(
            message.contains("Set JAVA_HOME"),
            "the three ways to fix it are the whole value of this error: {message}"
        );
    }

    #[test]
    fn a_missing_android_sdk_names_the_compile_sdk_it_was_needed_for() {
        let err = require_android(None, Some(33)).expect_err("an android target cannot build without the SDK");
        let message = err.to_string();

        assert!(
            message.contains("compile-sdk 33"),
            "which platform was wanted decides what the user installs: {message}"
        );
        assert!(
            message.contains("ANDROID_HOME"),
            "the usual cause is an unset ANDROID_HOME: {message}"
        );
    }

    /// An SDK tree with one platform's `android.jar` in it, which is the only
    /// part of a platform that preflight insists on.
    fn android_sdk_with(home: &Path, platforms: &[u32]) -> sdk::AndroidSdkInfo {
        for level in platforms {
            write(&sdk::platform_jar(home, *level), b"not really a jar");
        }
        sdk::AndroidSdkInfo {
            home: home.to_path_buf(),
            has_cmdline_tools: true,
            installed_platforms: platforms.to_vec(),
            installed_build_tools: vec!["34.0.0".to_string()],
        }
    }

    #[test]
    fn an_android_sdk_with_the_platform_already_there_is_used_as_is() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let installed = android_sdk_with(tmp.path(), &[34]);

        let (info, platform) = require_android(Some(installed), Some(34)).expect("the platform is installed");

        assert_eq!(info.home, tmp.path());
        assert_eq!(
            (platform.api, platform.jar),
            (34, sdk::platform_jar(tmp.path(), 34)),
            "the build compiles against this jar, so preflight is where it is resolved"
        );
    }

    /// The failure the ticket is about: without `android.jar` every
    /// `android.*` import is unresolved, and a hundred such diagnostics do not
    /// say which platform is missing.
    #[test]
    fn an_sdk_without_the_platform_jar_fails_before_the_compiler_runs() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let mut installed = android_sdk_with(tmp.path(), &[34]);
        // The directory listing claims 36; only 34 has a jar behind it.
        installed.installed_platforms.push(36);

        let message = require_android(Some(installed), Some(36))
            .expect_err("a platform with no android.jar cannot be compiled against")
            .to_string();

        assert!(
            message.contains("android.jar for compile-sdk 36"),
            "the message has to name the platform that is missing: {message}"
        );
        assert!(
            message.contains("kargo toolchain install --android 36"),
            "the next step is a command, so the error gives it: {message}"
        );
    }

    #[test]
    fn a_missing_xcode_says_how_to_get_it() {
        let message = require_xcode(None)
            .expect_err("an Apple target cannot build without Xcode")
            .to_string();

        assert!(
            message.contains("xcode-select --install"),
            "the command is the next step, and it is not obvious: {message}"
        );
    }

    #[test]
    fn an_xcode_that_is_there_is_used_as_is() {
        let discovered = sdk::XcodeInfo {
            sdk_path: PathBuf::from("/Applications/Xcode.app/sdk"),
            version: Some("16.0".to_string()),
        };

        let info = require_xcode(Some(discovered)).expect("Xcode is installed");

        assert_eq!(info.version.as_deref(), Some("16.0"));
    }

    #[tokio::test]
    async fn an_unparseable_kotlin_version_fails_before_any_download() {
        let declared = manifest("");
        let mut broken = declared;
        broken.package.kotlin = "not-a-version".to_string();

        let err = require_toolchain(&broken, &config::Global::default())
            .await
            .expect_err("a version that cannot be parsed cannot be resolved");

        assert!(
            format!("{err:?}").contains("not-a-version"),
            "the message has to quote what would not parse: {err:?}"
        );
    }
}
