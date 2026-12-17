//! The context a build runs in: what every target shares, and what each one
//! derives from it.
//!
//! Loading splits in two because a multi-target build asks the same questions
//! once and the per-target ones once each. The toolchain, the manifest, the
//! lockfile and the source sets on disk are facts about the project;
//! the output directories, the classpath and the build environment are facts
//! about one target in it.

use std::path::{Path, PathBuf};

use kargo_compiler::classpath::{self, Classpath};
use kargo_compiler::env::BuildEnv;
use kargo_compiler::source_set_discovery::{self, DiscoveredSources};
use kargo_core::config;
use kargo_core::lockfile::Lockfile;
use kargo_core::manifest::Manifest;
use kargo_core::target::KotlinTarget;
use kargo_util::errors::KargoError;

use crate::ops_setup::PreflightResult;

/// Shared build context assembled once and reused by build, test, run, check.
pub struct BuildContext {
    /// The project root, which every path here is derived from.
    pub project_dir: PathBuf,
    /// The parsed `Kargo.toml`.
    pub manifest: Manifest,
    /// The resolved versions. Empty when the project has no lockfile yet.
    pub lockfile: Lockfile,
    /// The toolchains and SDKs the build will use, already verified present.
    pub preflight: PreflightResult,
    /// The global `~/.kargo/config.toml`, or its defaults.
    pub config: config::Global,
    /// The target being built, which decides the compiler and the output layout.
    pub target: KotlinTarget,
    /// The profile's settings, from `[profile.<name>]` or the built-in default.
    pub profile: kargo_core::profile::Profile,
    /// The profile's name, which appears in the output path.
    pub profile_name: String,
    /// `build/<target>/<profile>`, the root of everything this build writes.
    pub build_dir: PathBuf,
    /// Where compiled classes go.
    pub classes_dir: PathBuf,
    /// Where resources are staged for packaging.
    pub resources_dir: PathBuf,
    /// Where annotation processors write their output.
    pub generated_dir: PathBuf,
    /// The JARs to compile against, by scope.
    pub classpath: Classpath,
    /// The `-jvm-target` this target's classes are emitted at, from its own
    /// `java-target` or the project default.
    pub java_target: String,
    /// The `KARGO_*` variables a build script or compiler plugin can read.
    pub env: BuildEnv,
    /// The source sets found on disk.
    pub discovered: DiscoveredSources,
}

/// What every target in one build is working from.
///
/// Loaded once however many targets a build covers: the toolchain, the
/// manifest, the lockfile and the source sets on disk are facts about the
/// project, and asking for them per target would run the same toolchain
/// discovery and the same resolution check once for each.
pub struct Shared {
    /// The project root, which every path is derived from.
    pub project_dir: PathBuf,
    /// The parsed `Kargo.toml`.
    pub manifest: Manifest,
    /// The resolved versions. Empty when the project has no lockfile yet.
    pub lockfile: Lockfile,
    /// The toolchains and SDKs the build will use, already verified present.
    pub preflight: PreflightResult,
    /// The global `~/.kargo/config.toml`, or its defaults.
    pub config: config::Global,
    /// The profile's name, which appears in every target's output path.
    pub profile_name: String,
    /// The source sets found on disk, which no target narrows: a chain is
    /// taken from them per target.
    pub discovered: DiscoveredSources,
}

impl Shared {
    /// Load what a build of this project needs before it knows its targets.
    ///
    /// # Errors
    ///
    /// `KargoError::Manifest` if there is no readable `Kargo.toml`, and
    /// whatever the lockfile and preflight steps report about a missing
    /// toolchain, SDK or dependency.
    pub async fn load(
        project_dir: &Path,
        profile: Option<&str>,
        release: bool,
        building: &[KotlinTarget],
    ) -> miette::Result<Self> {
        // After the targets are chosen, not before: an SDK is required for the
        // targets being built, and a project that declares an iOS target this
        // host cannot build still builds its JVM one.
        let preflight = crate::ops_setup::preflight(project_dir, building).await?;
        crate::ops_setup::ensure_lockfile(project_dir).await?;

        let manifest = Manifest::from_path(&project_dir.join("Kargo.toml"))?;

        Ok(Self {
            lockfile: crate::load_lockfile(project_dir).unwrap_or(Lockfile {
                targets: Vec::new(),
                package: vec![],
            }),
            discovered: source_set_discovery::discover(project_dir, &manifest),
            profile_name: profile_name(profile, release),
            config: crate::ops_setup::load_config(),
            project_dir: project_dir.to_path_buf(),
            manifest,
            preflight,
        })
    }

    /// The target the one asked for names, else the manifest's first.
    ///
    /// # Errors
    ///
    /// `KargoError::Manifest` if the manifest declares no target by that name.
    pub fn requested(&self, target: Option<&str>) -> miette::Result<KotlinTarget> {
        requested_target(&self.manifest, target)
    }
}

impl BuildContext {
    /// Load all project metadata and resolve build configuration.
    ///
    /// # Errors
    ///
    /// `KargoError::Manifest` if there is no readable `Kargo.toml`,
    /// `KargoError::Usage` if it declares no target by the requested name, and
    /// whatever the lockfile and preflight steps report about a missing
    /// toolchain, SDK or dependency.
    pub async fn load(
        project_dir: &Path,
        target: Option<&str>,
        profile: Option<&str>,
        release: bool,
    ) -> miette::Result<Self> {
        let manifest = crate::ops_setup::load_manifest(project_dir)?;
        let target = requested_target(&manifest, target)?;
        let shared = Shared::load(project_dir, profile, release, &[target]).await?;
        Self::for_target(&shared, target)
    }

    /// One target's build, from what the project shares.
    ///
    /// Cloned rather than borrowed: a phase holds the context for as long as
    /// its target compiles, and several targets compile at once.
    ///
    /// # Errors
    ///
    /// `KargoError::Io` if the output directories cannot be created.
    pub fn for_target(shared: &Shared, target: KotlinTarget) -> miette::Result<Self> {
        let dirs = Directories::create(&shared.project_dir, &target, &shared.profile_name)?;

        let env = BuildEnv::new(&kargo_compiler::env::BuildFacts {
            manifest: &shared.manifest,
            project_root: &shared.project_dir,
            build_dir: &dirs.build,
            target_name: target.kebab_name(),
            profile: &shared.profile_name,
            kotlin_version: &shared.preflight.toolchain.version.to_string(),
            toolchain_dir: &shared.preflight.toolchain.home,
            jobs: shared.config.build.jobs,
        });

        Ok(BuildContext {
            java_target: crate::ops_setup::java_target_for(&shared.manifest, target),
            classpath: classpath::assemble(&shared.project_dir, target, &shared.lockfile),
            profile: resolved_profile(&shared.manifest, &shared.profile_name),
            build_dir: dirs.build,
            classes_dir: dirs.classes,
            resources_dir: dirs.resources,
            generated_dir: dirs.generated,
            project_dir: shared.project_dir.clone(),
            manifest: shared.manifest.clone(),
            lockfile: shared.lockfile.clone(),
            preflight: shared.preflight.clone(),
            config: shared.config.clone(),
            discovered: shared.discovered.clone(),
            profile_name: shared.profile_name.clone(),
            target,
            env,
        })
    }
}

/// Every target the project declares, in declaration order.
///
/// A manifest that declares none builds for the JVM, which is what a
/// single-target project is without having to say so.
///
/// # Errors
///
/// `KargoError::Manifest` naming a key that is not a Kotlin target. Dropping it
/// instead would leave `[targets.jmv]` building for the JVM and reporting
/// success, with the typo still in the file.
pub fn declared_targets(manifest: &Manifest) -> miette::Result<Vec<KotlinTarget>> {
    if manifest.targets.is_empty() {
        return Ok(vec![KotlinTarget::Jvm]);
    }
    manifest
        .targets
        .keys()
        .map(|name| KotlinTarget::parse(name).ok_or_else(|| not_a_target(name)))
        .collect()
}

fn not_a_target(name: &str) -> miette::Report {
    KargoError::Manifest {
        message: format!("unknown target `{name}` in [targets]"),
    }
    .into()
}

/// The target `name` refers to, which the project has to declare.
///
/// Compared as targets rather than as keys, since `ios-x64` and `iosX64` are
/// one target spelled two ways and either may be what the manifest wrote.
///
/// # Errors
///
/// `KargoError::Manifest` listing what the project does declare, since the
/// usual cause is a typo or a target that was never added.
pub fn declared_target(manifest: &Manifest, name: &str) -> miette::Result<KotlinTarget> {
    let declared = declared_targets(manifest)?;
    KotlinTarget::parse(name)
        .filter(|target| declared.contains(target))
        .ok_or_else(|| {
            KargoError::Manifest {
                message: format!(
                    "unknown target `{name}`; this project declares: {}",
                    declared
                        .iter()
                        .map(KotlinTarget::kebab_name)
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            }
            .into()
        })
}

// The one asked for, else the manifest's first, else JVM.
fn requested_target(manifest: &Manifest, requested: Option<&str>) -> miette::Result<KotlinTarget> {
    match requested {
        Some(name) => declared_target(manifest, name),
        None => Ok(declared_targets(manifest)?
            .first()
            .copied()
            .unwrap_or(KotlinTarget::Jvm)),
    }
}

fn profile_name(requested: Option<&str>, release: bool) -> String {
    match (requested, release) {
        (Some(name), _) => name.to_string(),
        (None, true) => "release".to_string(),
        (None, false) => "dev".to_string(),
    }
}

fn resolved_profile(manifest: &Manifest, name: &str) -> kargo_core::profile::Profile {
    manifest.profile.get(name).cloned().unwrap_or_else(|| {
        if name == "release" {
            kargo_core::profile::Profile::release()
        } else {
            kargo_core::profile::Profile::dev()
        }
    })
}

struct Directories {
    build: PathBuf,
    classes: PathBuf,
    resources: PathBuf,
    generated: PathBuf,
}

impl Directories {
    // The compiler and the annotation processors are told these paths rather
    // than asked to create them, so they have to exist first.
    fn create(project_dir: &Path, target: &KotlinTarget, profile_name: &str) -> miette::Result<Self> {
        let build = project_dir.join("build").join(target.kebab_name()).join(profile_name);

        let dirs = Self {
            classes: build.join("classes"),
            resources: build.join("resources"),
            generated: build.join("generated"),
            build,
        };

        for dir in [&dirs.build, &dirs.classes, &dirs.resources, &dirs.generated] {
            std::fs::create_dir_all(dir).map_err(KargoError::Io)?;
        }
        Ok(dirs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(body: &str) -> Manifest {
        Manifest::parse_toml(&format!(
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nkotlin = \"2.3.0\"\n{body}"
        ))
        .expect("the fixture manifest is valid TOML")
    }

    #[test]
    fn the_named_target_wins_over_the_manifests_first() {
        let declared = manifest("[targets.jvm]\n[targets.js]\n");

        let target = requested_target(&declared, Some("js")).expect("js is declared");

        assert_eq!(
            target.kebab_name(),
            "js",
            "an explicit --target is what the user asked for"
        );
    }

    #[test]
    fn without_a_named_target_the_manifests_first_is_built() {
        let declared = manifest("[targets.js]\n");

        let target = requested_target(&declared, None).expect("the manifest declares one");

        assert_eq!(
            target.kebab_name(),
            "js",
            "a single-target project should not need the flag"
        );
    }

    #[test]
    fn a_project_declaring_no_targets_builds_for_the_jvm() {
        let target = requested_target(&manifest(""), None).expect("the default target is always valid");

        assert_eq!(
            target.kebab_name(),
            "jvm",
            "the JVM is the default a bare manifest means"
        );
    }

    #[test]
    fn an_undeclared_target_is_an_error_listing_what_is_declared() {
        let declared = manifest("[targets.jvm]\n[targets.js]\n");

        let err = requested_target(&declared, Some("wasm")).expect_err("wasm is not declared here");
        let message = err.to_string();

        assert!(
            message.contains("unknown target `wasm`"),
            "the message has to quote what was asked for: {message}"
        );
        assert!(
            message.contains("jvm") && message.contains("js"),
            "listing what is declared is what turns a typo into a fix: {message}"
        );
    }

    #[test]
    fn the_profile_name_prefers_what_was_asked_for() {
        assert_eq!(profile_name(Some("bench"), false), "bench");
        assert_eq!(
            profile_name(Some("dev"), true),
            "dev",
            "a named profile wins over --release, which is only a shorthand for one"
        );
        assert_eq!(profile_name(None, true), "release");
        assert_eq!(profile_name(None, false), "dev");
    }

    #[test]
    fn a_declared_profile_overrides_the_built_in_one() {
        let declared = manifest("[profile.release]\noptimization = false\n");

        let profile = resolved_profile(&declared, "release");

        assert_eq!(
            profile.optimization,
            Some(false),
            "the manifest's settings are the point of declaring a profile, and the \
             built-in release profile optimizes"
        );
    }

    #[test]
    fn an_undeclared_profile_falls_back_by_name() {
        let bare = manifest("");

        assert_eq!(
            resolved_profile(&bare, "release").optimization,
            Some(true),
            "release means the release defaults even when the manifest is silent"
        );
        assert_eq!(
            resolved_profile(&bare, "anything-else").debug,
            Some(true),
            "a name nobody declared is a dev build, not a failure"
        );
    }

    #[test]
    fn the_build_directories_are_created_under_target_and_profile() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let target = KotlinTarget::parse("jvm").expect("jvm is a target");

        let dirs = Directories::create(tmp.path(), &target, "release").expect("the temp dir is writable");

        assert!(
            dirs.build
                .ends_with(std::path::Path::new("build").join("jvm").join("release")),
            "two builds for different targets or profiles must not share a directory: {}",
            dirs.build.display()
        );
        for dir in [&dirs.build, &dirs.classes, &dirs.resources, &dirs.generated] {
            assert!(
                dir.is_dir(),
                "the compiler is told this path rather than asked to create it: {}",
                dir.display()
            );
        }
    }
}
