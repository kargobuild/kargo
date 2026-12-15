//! Self-management operations: info, clean, update.

use std::fs;
use std::path::{Path, PathBuf};

use miette::Result;

use kargo_core::config;
use kargo_toolchain::install;
use kargo_toolchain::sdk;
use kargo_toolchain::version::KotlinVersion;
use kargo_util::errors::KargoError;
use kargo_util::fs::dir_size;
use kargo_util::ui;

use crate::install_channel;
use crate::ops_completions;
use crate::ops_self_update::{self, UpdateCheck};

/// `self info` is a report in full, so every line is stdout.
///
/// # Errors
///
/// Never: a toolchain or SDK that cannot be inspected is reported as absent.
pub fn cmd_info(pkg_version: &str) -> Result<()> {
    ui::data(&format!("Kargo {pkg_version}"));
    ui::data("");

    for line in info_lines() {
        ui::data(&line);
    }
    Ok(())
}

fn info_lines() -> Vec<String> {
    let mut lines = vec![
        config_line(&config::Global::default_path()),
        cache_line(&kargo_maven::cache::shared_store()),
    ];
    lines.extend(toolchain_lines(&install::list_installed(), install::get_default()));
    lines.extend(managed_jdk_lines(&sdk::list_installed_jdks()));
    lines.extend(discovered_lines());
    lines
}

fn config_line(path: &Path) -> String {
    let state = if path.is_file() { "(exists)" } else { "(not created)" };
    format!("  Config:         {} {state}", path.display())
}

fn cache_line(dir: &Path) -> String {
    format!("  Cache:          {} ({})", dir.display(), format_bytes(dir_size(dir)))
}

fn toolchain_lines(installed: &[KotlinVersion], default: Option<KotlinVersion>) -> Vec<String> {
    let mut lines = vec![format!("  Toolchains:     {} installed", installed.len())];

    if let Some(ref version) = default {
        lines.push(format!("  Default Kotlin: {version}"));
    }
    lines.extend(installed.iter().map(|version| {
        let marker = if Some(version) == default.as_ref() { " *" } else { "" };
        format!("    - {version}{marker}")
    }));
    lines
}

// Empty when Kargo installed none, since a header over nothing says less than
// its absence does.
fn managed_jdk_lines(jdks: &[sdk::JdkInfo]) -> Vec<String> {
    if jdks.is_empty() {
        return Vec::new();
    }

    let mut lines = vec![format!("  Managed JDKs:   {} installed", jdks.len())];
    lines.extend(
        jdks.iter()
            .map(|jdk| format!("    - JDK {} at {}", jdk.version, jdk.home.display())),
    );
    lines
}

// What the machine already had, as opposed to what Kargo installed.
fn discovered_lines() -> Vec<String> {
    let config = config::Global::load().unwrap_or_else(|e| {
        tracing::warn!("Failed to load global config, using defaults: {e}");
        config::Global::default()
    });

    let mut lines = Vec::new();
    if let Some(jdk) = sdk::discover_jdk(config.toolchain.jdk.as_deref()) {
        lines.push(format!("  System JDK:     {} at {}", jdk.version, jdk.home.display()));
    }
    if let Some(android) = sdk::discover_android_sdk() {
        lines.extend(android_lines(&android));
    }
    if let Some(xcode) = sdk::discover_xcode() {
        lines.push(xcode_line(&xcode));
    }
    lines
}

fn android_lines(android: &sdk::AndroidSdkInfo) -> Vec<String> {
    let mut lines = vec![format!("  Android SDK:    {}", android.home.display())];

    if !android.installed_platforms.is_empty() {
        let platforms: Vec<String> = android
            .installed_platforms
            .iter()
            .map(|platform| format!("android-{platform}"))
            .collect();
        lines.push(format!("    Platforms:    {}", platforms.join(", ")));
    }
    if !android.installed_build_tools.is_empty() {
        lines.push(format!("    Build tools: {}", android.installed_build_tools.join(", ")));
    }
    lines
}

fn xcode_line(xcode: &sdk::XcodeInfo) -> String {
    let version = xcode.version.as_deref().unwrap_or("unknown");
    format!("  Xcode:          {} ({version})", xcode.sdk_path.display())
}

// The artifact store's path is `kargo_maven`'s to decide, not this module's.
// Rebuilding it here from `dirs_path` would agree with `cache::shared_store`
// only for as long as nobody moved it, and the day it moved `self clean` would
// report having freed a directory artifacts no longer live in.
fn global_caches() -> Vec<(PathBuf, &'static str)> {
    vec![
        (kargo_maven::cache::shared_store(), "dependency cache"),
        (kargo_util::dirs_path().join("build-cache"), "build cache"),
    ]
}

/// `kargo self clean`: remove the global caches and report what that freed.
///
/// # Errors
///
/// `KargoError::Fs` if one of the cache directories exists but cannot be
/// removed.
pub fn cmd_clean() -> Result<()> {
    let mut total_freed: u64 = 0;

    for (dir, label) in global_caches() {
        if !dir.is_dir() {
            continue;
        }
        let size = dir_size(&dir);
        fs::remove_dir_all(&dir).map_err(KargoError::Io)?;
        ui::status("Removed", &format!("{label} ({})", format_bytes(size)));
        total_freed += size;
    }

    if total_freed == 0 {
        ui::status_success("Finished", "nothing to clean");
    } else {
        ui::status_success("Finished", &format!("freed {}", format_bytes(total_freed)));
    }

    Ok(())
}

/// `kargo self update`: check for a newer release and, unless `check_only`, install it.
///
/// # Errors
///
/// `KargoError::ManagedInstall` when a package manager owns the binary and
/// `force` is not set, and otherwise whatever the release lookup and, when
/// installing, the download, verification and binary replacement report.
pub async fn cmd_update(pkg_version: &str, check_only: bool, force: bool) -> Result<()> {
    let owner = install_channel::owner();

    // Ahead of the release lookup: whether this binary may be replaced does not
    // depend on what is published.
    if let Some(refusal) = refusal(owner, check_only, force) {
        return Err(refusal.into());
    }

    ui::status_info("Current", &format!("Kargo {pkg_version}"));

    // The lookup builds its own HTTP client, so the switch has to be read here:
    // asking GitHub what is published is the one thing this command cannot do
    // from a cache.
    if kargo_util::net::offline() {
        return Err(kargo_util::net::refuse("the latest release", "github.com/kargobuild/kargo").into());
    }

    ui::status("Checking", "for updates");

    match ops_self_update::check_for_update(pkg_version).await? {
        UpdateCheck::UpToDate(v) => {
            ui::status_success("Finished", &format!("already up to date (v{v})"));
        }
        UpdateCheck::Available(info) => {
            ui::status_info("Available", &format!("{} -> {}", info.current, info.latest));

            if check_only {
                let command = owner.map_or("kargo self update", |owner| owner.update);
                ui::note(&format!("run `{command}` to install"));
                return Ok(());
            }

            ops_self_update::apply_update(&info).await?;
            ui::status_success("Updated", &format!("Kargo {}", info.latest));
            refresh_completions();
            ui::note("restart your shell, or run `kargo --version` to verify");
        }
    }

    Ok(())
}

// `--check` installs nothing and `--force` is the override, so a plain
// `self update` is the only one a package manager's binary refuses.
fn refusal(owner: Option<&install_channel::Owner>, check_only: bool, force: bool) -> Option<KargoError> {
    let owner = owner.filter(|_| !check_only && !force)?;

    Some(KargoError::ManagedInstall {
        manager: owner.name.to_string(),
        update: owner.update.to_string(),
    })
}

// The binary that just replaced this process is the one asked for the scripts: a
// completion script describes a command surface, and this process knows only the
// surface it was compiled with. Never fatal, and silent when no completions were
// installed -- `ops_completions::refresh` decides both.
fn refresh_completions() {
    if let Ok(kargo) = std::env::current_exe() {
        ops_completions::refresh(&kargo);
    }
}

fn format_bytes(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = KB * 1024;
    const GB: u64 = MB * 1024;

    if bytes >= GB {
        format!("{:.1} GB", bytes as f64 / GB as f64)
    } else if bytes >= MB {
        format!("{:.1} MB", bytes as f64 / MB as f64)
    } else if bytes >= KB {
        format!("{:.1} KB", bytes as f64 / KB as f64)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NPM: install_channel::Owner = install_channel::Owner {
        name: "npm",
        update: "npm i -g @kargobuild/kargo@latest",
    };

    #[test]
    fn a_managed_binary_is_refused_and_told_what_to_run() {
        use miette::Diagnostic;

        let refusal = refusal(Some(&NPM), false, false).expect("npm manages the binary it installed");
        let help = refusal.help().map(|help| help.to_string()).unwrap_or_default();

        assert!(
            refusal.to_string().contains("npm"),
            "the message has to name the manager, or the refusal reads as arbitrary: {refusal}"
        );
        assert!(
            help.contains(NPM.update) && help.contains("--force"),
            "the help owes both the command that works and the way past it: {help}"
        );
    }

    #[test]
    fn checking_for_an_update_is_never_refused() {
        assert!(
            refusal(Some(&NPM), true, false).is_none(),
            "`--check` installs nothing, so there is nothing to refuse"
        );
    }

    #[test]
    fn force_is_the_way_past_the_refusal() {
        assert!(
            refusal(Some(&NPM), false, true).is_none(),
            "`--force` is the override for someone who knows what they are replacing"
        );
    }

    #[test]
    fn a_binary_nobody_manages_is_not_refused() {
        assert!(
            refusal(None, false, false).is_none(),
            "self update is the documented way to update a hand-placed binary"
        );
    }

    #[test]
    fn the_config_line_says_whether_the_file_is_there_yet() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let path = tmp.path().join("config.toml");

        assert!(
            config_line(&path).ends_with("(not created)"),
            "a config that has never been written is not an error, and the report says so"
        );

        std::fs::write(&path, "").expect("the temp dir is writable");
        assert!(
            config_line(&path).ends_with("(exists)"),
            "once written, the report points at the file to edit"
        );
    }

    #[test]
    fn the_cache_line_reports_the_size_of_what_is_there() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        std::fs::write(tmp.path().join("blob"), [0u8; 2048]).expect("the temp dir is writable");

        let line = cache_line(tmp.path());

        assert!(
            line.contains("KB") || line.contains("2.0"),
            "the size is why a user reads this line: {line}"
        );
    }

    /// `self clean` is the only command that empties the machine-wide
    /// artifact store, so the directory it reaches for has to be the one
    /// `LocalCache::shared` writes to rather than a second guess at it.
    /// Asserted on the path, not on the label, because the label is what the
    /// user reads and the path is what gets deleted.
    #[test]
    fn self_clean_targets_the_store_artifacts_are_written_to() {
        let caches = global_caches();

        assert!(
            caches.iter().any(|(dir, _)| dir == &kargo_maven::cache::shared_store()),
            "the artifact store is one of the caches self clean removes: {caches:?}"
        );
        assert!(
            caches.iter().any(|(_, label)| *label == "build cache"),
            "and the build cache is still removed alongside it: {caches:?}"
        );
    }

    #[test]
    fn the_default_toolchain_is_named_and_marked() {
        let installed = vec![KotlinVersion::new(2, 2, 0), KotlinVersion::new(2, 3, 0)];
        let default = Some(KotlinVersion::new(2, 3, 0));

        let lines = toolchain_lines(&installed, default);

        assert_eq!(lines[0], "  Toolchains:     2 installed");
        assert_eq!(
            lines[1], "  Default Kotlin: 2.3.0",
            "the default is called out before the list"
        );
        assert_eq!(
            lines.iter().filter(|line| line.ends_with(" *")).count(),
            1,
            "exactly one installed toolchain is the default: {lines:?}"
        );
        assert!(
            lines.iter().any(|line| line.trim() == "- 2.2.0"),
            "a toolchain that is not the default is still installed: {lines:?}"
        );
    }

    #[test]
    fn no_default_toolchain_leaves_the_list_unmarked() {
        let lines = toolchain_lines(&[KotlinVersion::new(2, 3, 0)], None);

        assert_eq!(lines.len(), 2, "a count and one entry, with no default line: {lines:?}");
        assert!(
            !lines.iter().any(|line| line.contains('*')),
            "nothing is the default, so nothing is marked: {lines:?}"
        );
    }

    #[test]
    fn managed_jdks_are_reported_only_when_there_are_some() {
        assert!(
            managed_jdk_lines(&[]).is_empty(),
            "a header over an empty list says less than its absence does"
        );

        let jdks = vec![sdk::JdkInfo {
            home: PathBuf::from("/opt/jdk-21"),
            version: "21".to_string(),
        }];
        let lines = managed_jdk_lines(&jdks);

        assert_eq!(lines.len(), 2, "a count and one entry: {lines:?}");
        assert!(
            lines[1].contains("JDK 21") && lines[1].contains("jdk-21"),
            "the version and where it is are both needed to use it: {lines:?}"
        );
    }

    #[test]
    fn an_android_sdk_with_nothing_installed_is_still_reported() {
        let android = sdk::AndroidSdkInfo {
            home: PathBuf::from("/opt/android"),
            has_cmdline_tools: true,
            installed_platforms: Vec::new(),
            installed_build_tools: Vec::new(),
        };

        let lines = android_lines(&android);

        assert_eq!(
            lines.len(),
            1,
            "an SDK root with no packages is worth reporting: it is where they would go: {lines:?}"
        );
    }

    #[test]
    fn android_platforms_and_build_tools_are_listed_when_present() {
        let android = sdk::AndroidSdkInfo {
            home: PathBuf::from("/opt/android"),
            has_cmdline_tools: true,
            installed_platforms: vec![34, 35],
            installed_build_tools: vec!["34.0.0".to_string()],
        };

        let lines = android_lines(&android);

        assert!(
            lines.iter().any(|line| line.contains("android-34, android-35")),
            "a platform is named the way the manifest names it: {lines:?}"
        );
        assert!(
            lines.iter().any(|line| line.contains("34.0.0")),
            "the build tools version decides what the build can target: {lines:?}"
        );
    }

    #[test]
    fn an_xcode_without_a_readable_version_still_reports_its_path() {
        let xcode = sdk::XcodeInfo {
            sdk_path: PathBuf::from("/Applications/Xcode.app/sdk"),
            version: None,
        };

        let line = xcode_line(&xcode);

        assert!(
            line.contains("(unknown)") && line.contains("Xcode.app"),
            "the path is usable even when `xcodebuild -version` was not readable: {line}"
        );
    }

    #[test]
    fn format_bytes_switches_unit_at_each_power_of_1024() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(1023), "1023 B");
        assert_eq!(format_bytes(1024), "1.0 KB");
        assert_eq!(format_bytes(1024 * 1024 - 1), "1024.0 KB");
        assert_eq!(format_bytes(1024 * 1024), "1.0 MB");
        assert_eq!(format_bytes(1024 * 1024 * 1024), "1.0 GB");
        assert_eq!(
            format_bytes(1024 * 1024 * 1024 * 5 / 2),
            "2.5 GB",
            "one decimal place, so a 2.5 GB cache does not read as 2 GB"
        );
    }
}
