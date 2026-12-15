//! The `ops_setup` entry points, through the surface `kargo-ops` publishes.
//!
//! The decisions behind them -- whether a manifest declares anything to
//! resolve, whether a lockfile is stale, which JDK satisfies a target -- are
//! private to `lockfile` and `preflight` and are tested where they live. What
//! is left for this tier is the public entry points: the branches they take
//! when a project is missing or has nothing to set up, and the lines the
//! preflight summary reports.

use std::path::PathBuf;

use kargo_ops::ops_setup::{ensure_lockfile, post_scaffold, preflight_summary_lines, PreflightResult};
use kargo_toolchain::discovery::ToolchainPaths;
use kargo_toolchain::sdk;

const MANIFEST: &str = "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nkotlin = \"2.3.0\"\n";

/// A JVM-only result, which every summary case below varies from.
fn preflight_result() -> PreflightResult {
    PreflightResult {
        toolchain: ToolchainPaths {
            home: PathBuf::from("/kotlin/2.3.0"),
            version: "2.3.0".parse().expect("a literal Kotlin version parses"),
            kotlinc: PathBuf::from("/kotlin/2.3.0/bin/kotlinc"),
            kotlin_native: None,
        },
        jdk: sdk::JdkInfo {
            home: PathBuf::from("/jdk/21"),
            version: "21".to_string(),
        },
        java_target: "21".to_string(),
        android_sdk: None,
        android_platform: None,
        xcode: None,
    }
}

#[tokio::test]
async fn ensure_lockfile_does_nothing_for_a_project_with_no_dependencies() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    std::fs::write(tmp.path().join("Kargo.toml"), MANIFEST).expect("the temp dir is writable");

    ensure_lockfile(tmp.path())
        .await
        .expect("there is nothing to resolve, so no network is touched");

    assert!(
        !tmp.path().join("Kargo.lock").exists(),
        "a project with no dependencies needs no lockfile"
    );
}

#[tokio::test]
async fn ensure_lockfile_refuses_a_newer_lockfile_even_with_no_dependencies() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    std::fs::write(tmp.path().join("Kargo.toml"), MANIFEST).expect("the temp dir is writable");
    std::fs::write(tmp.path().join("Kargo.lock"), "kargo-version = \"99.0.0\"\n").expect("the temp dir is writable");

    let err = ensure_lockfile(tmp.path())
        .await
        .expect_err("the build reads this file whether or not the manifest declares anything");

    assert!(
        format!("{err:?}").contains("99.0.0"),
        "and it says which Kargo wrote it: {err:?}"
    );
}

#[tokio::test]
async fn ensure_lockfile_without_a_manifest_is_an_error() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");

    assert!(
        ensure_lockfile(tmp.path()).await.is_err(),
        "there is no manifest to read dependencies from"
    );
}

#[tokio::test]
async fn post_scaffold_returns_early_without_a_manifest() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");

    // Best-effort by design: scaffolding has already happened by the time
    // this runs, so a missing manifest is a no-op rather than a failure.
    post_scaffold(tmp.path()).await;
}

#[test]
fn a_jvm_only_summary_reports_the_toolchain_and_the_jdk_and_nothing_else() {
    let lines = preflight_summary_lines(&preflight_result());

    assert_eq!(
        lines,
        vec![
            format!("Kotlin 2.3.0 at {}", PathBuf::from("/kotlin/2.3.0").display()),
            format!("JDK 21 at {} (java-target: 21)", PathBuf::from("/jdk/21").display()),
        ],
        "a project needing no SDK must not be told about Android or Xcode"
    );
}

#[test]
fn an_android_and_apple_summary_names_the_installed_platforms_and_the_xcode_version() {
    let lines = preflight_summary_lines(&PreflightResult {
        android_sdk: Some(sdk::AndroidSdkInfo {
            home: PathBuf::from("/android-sdk"),
            has_cmdline_tools: true,
            installed_platforms: vec![34, 35],
            installed_build_tools: vec!["35.0.0".to_string()],
        }),
        xcode: Some(sdk::XcodeInfo {
            sdk_path: PathBuf::from("/Applications/Xcode.app"),
            version: None,
        }),
        ..preflight_result()
    });

    assert!(
        lines.iter().any(|l| l.contains("(platforms: 34, 35)")),
        "every installed platform is listed, in order: {lines:?}"
    );
    assert!(
        lines.iter().any(|l| l.starts_with("Xcode unknown at")),
        "an Xcode whose version would not read is still reported as present: {lines:?}"
    );
}

#[test]
fn an_android_sdk_with_no_platforms_says_none_rather_than_staying_silent() {
    let lines = preflight_summary_lines(&PreflightResult {
        android_sdk: Some(sdk::AndroidSdkInfo {
            home: PathBuf::from("/android-sdk"),
            has_cmdline_tools: false,
            installed_platforms: vec![],
            installed_build_tools: vec![],
        }),
        ..preflight_result()
    });

    assert!(
        lines.iter().any(|l| l.contains("(platforms: none)")),
        "this is the state the build is about to fail on, so an empty list must read as empty: {lines:?}"
    );
}
