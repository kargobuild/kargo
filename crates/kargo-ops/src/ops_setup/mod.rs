//! Toolchain and SDK setup shared by `new`, `init`, and `build`.
//!
//! Two entry points, and the difference is what they do when something is
//! missing:
//!
//! - [`post_scaffold`] is best-effort and warns, so `new` and `init` always
//!   leave a project behind
//! - [`preflight`] is strict and returns an error naming what to install,
//!   because `build` cannot produce anything without it
//!
//! The strict path lives in `preflight` and the lockfile check in
//! `lockfile`; this module is the scaffolding one.

mod lockfile;
mod preflight;

pub use lockfile::{ensure_lockfile, lockfile_is_current};
pub use preflight::{
    java_target_for, load_manifest, preflight, preflight_summary_lines, print_preflight_summary, PreflightResult,
};

use std::path::Path;

use kargo_core::config;
use kargo_core::defaults::DEFAULT_ANDROID_COMPILE_SDK;
use kargo_core::manifest::Manifest;
use kargo_toolchain::install;
use kargo_toolchain::sdk;
use kargo_toolchain::version::KotlinVersion;
use kargo_util::ui;

/// Run toolchain and SDK setup after project scaffolding.
///
/// Called after `kargo new` and `kargo init`. All errors are non-fatal
/// (printed as warnings) — the project is always created regardless.
pub async fn post_scaffold(project_dir: &Path) {
    ui::blank();
    ui::status("Setting up", "toolchain and dependencies");

    let manifest_path = project_dir.join("Kargo.toml");
    if !manifest_path.is_file() {
        return;
    }

    let config = load_config();
    let mirror = config.toolchain.kotlin_mirror.as_deref();

    setup_kotlin(&manifest_path, &config, mirror).await;

    let manifest_content = match std::fs::read_to_string(&manifest_path) {
        Ok(c) => c,
        Err(_) => return,
    };
    let manifest = match Manifest::parse_toml(&manifest_content) {
        Ok(m) => m,
        Err(_) => return,
    };

    setup_jdk(&config, &manifest).await;
    setup_target_sdks(&manifest).await;

    resolve_lockfile(project_dir).await;

    ui::blank();
    ui::status_success("Ready", "run `kargo build` to compile");
}

/// The global config, or the defaults when it cannot be read.
///
/// A config that will not parse must not stop a build that needs nothing
/// from it.
pub(super) fn load_config() -> config::Global {
    config::Global::load().unwrap_or_else(|e| {
        tracing::warn!("Failed to load global config, using defaults: {e}");
        config::Global::default()
    })
}

async fn setup_kotlin(manifest_path: &Path, config: &config::Global, mirror: Option<&str>) {
    let version = match KotlinVersion::from_manifest(manifest_path) {
        Ok(v) => v,
        Err(e) => {
            ui::status_warn("Warning", &format!("could not read Kotlin version: {e}"));
            return;
        }
    };

    if install::is_installed(&version) {
        ui::note(&format!("Kotlin {version} already installed"));
    } else if config.toolchain.auto_download {
        match install::kotlin(&version, mirror).await {
            Ok(_) => {}
            Err(e) => {
                ui::status_warn("Warning", &format!("failed to install Kotlin {version}: {e}"));
            }
        }
    } else {
        ui::status_warn("Warning", &format!("Kotlin {version} is not installed"));
        ui::note(&format!("run `kargo toolchain install {version}`"));
    }

    if install::get_default().is_none() {
        let _ = install::set_default(&version);
    }
}

async fn setup_jdk(config: &config::Global, manifest: &Manifest) {
    let java_target = manifest
        .targets
        .values()
        .find_map(|tc| tc.java_target.as_deref())
        .unwrap_or("21");
    let required_major: u32 = java_target.parse().unwrap_or(21);

    match sdk::discover_jdk_for_target(config.toolchain.jdk.as_deref(), required_major) {
        Some(jdk) => {
            ui::note(&format!(
                "JDK {} at {} (satisfies >= {java_target})",
                jdk.version,
                jdk.home.display()
            ));
        }
        None => {
            if let Some(found) = sdk::discover_jdk(config.toolchain.jdk.as_deref()) {
                ui::status_warn(
                    "Warning",
                    &format!("JDK {} found, but java-target requires >= {java_target}", found.version),
                );
            }
            match sdk::prompt_and_install_jdk(java_target).await {
                Ok(jdk) => {
                    ui::note(&format!("JDK {} ready", jdk.version));
                }
                Err(e) => {
                    ui::status_warn("Warning", &format!("JDK not available: {e}"));
                    ui::note(&format!(
                        "set JAVA_HOME, or run `kargo toolchain install --jdk {java_target}`"
                    ));
                }
            }
        }
    }
}

async fn setup_target_sdks(manifest: &Manifest) {
    let has_android = manifest.targets.keys().any(|k| k == "android");
    let has_ios = manifest
        .targets
        .keys()
        .any(|k| k.starts_with("ios") || k.starts_with("macos"));

    if has_android {
        let compile_sdk = manifest
            .targets
            .get("android")
            .and_then(|tc| tc.compile_sdk)
            .unwrap_or(DEFAULT_ANDROID_COMPILE_SDK);

        match sdk::discover_android_sdk() {
            Some(android) => {
                ui::note(&format!("Android SDK at {}", android.home.display()));
                if sdk::has_platform(&android, compile_sdk) {
                    ui::note(&format!("android-{compile_sdk} platform installed"));
                } else {
                    ui::status("Installing", &format!("android-{compile_sdk} platform"));
                    if let Err(e) = sdk::ensure_android_components(&android, compile_sdk) {
                        ui::status_warn("Warning", &format!("could not install android-{compile_sdk}: {e}"));
                    }
                }
            }
            None => match sdk::prompt_and_install_android_sdk(compile_sdk).await {
                Ok(android) => {
                    ui::note(&format!("Android SDK ready at {}", android.home.display()));
                }
                Err(_) => {
                    ui::status_warn("Warning", "Android SDK not configured");
                    ui::note("set ANDROID_HOME, or run `kargo toolchain install --android`");
                }
            },
        }
    }

    if has_ios {
        match sdk::discover_xcode() {
            Some(xcode) => {
                let ver = xcode.version.as_deref().unwrap_or("unknown");
                ui::note(&format!("Xcode {} at {}", ver, xcode.sdk_path.display()));
            }
            None => {
                ui::status_warn("Warning", "Xcode not found (required for iOS/macOS targets)");
                sdk::print_xcode_instructions();
            }
        }
    }
}

// Best-effort: errors are printed as warnings but never block project creation.
async fn resolve_lockfile(project_dir: &Path) {
    let manifest_path = project_dir.join("Kargo.toml");
    let manifest = match Manifest::from_path(&manifest_path) {
        Ok(m) => m,
        Err(_) => return,
    };

    if manifest.dependencies.is_empty() && manifest.dev_dependencies.is_empty() {
        return;
    }

    ui::status("Resolving", "dependencies");

    if let Err(e) = crate::ops_fetch::fetch(project_dir, &crate::ops_fetch::FetchOptions::default()).await {
        ui::status_warn("Warning", &format!("failed to resolve dependencies: {e}"));
    }
}
