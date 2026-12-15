//! `kargo self` end to end: info, `update --check` and clean.
//!
//! Every command here reads the global data directory and `clean` empties it,
//! so each runs against a temporary `KARGO_HOME`. Without that, the one test
//! of `self clean` deleted the artifact and build caches of whoever ran
//! `cargo test` -- silently, since the suite passes and the loss only shows up
//! in an unrelated build later.
//!
//! `--offline` for the reason `support/sandbox.rs` gives: `update --check`
//! asks GitHub what is published, and this tier does not reach the network.
//! It is passed here rather than through the sandbox because these tests
//! inspect the global directory, so `KARGO_HOME` has to be the directory they
//! populate rather than one below it.

use std::path::Path;

use assert_cmd::Command;
use predicates::prelude::*;
use tempfile::TempDir;

/// A `kargo` whose global directory is `home`.
///
/// `KARGO_HOME` relocates everything Kargo keeps globally, which is what makes
/// a destructive command safe to run here.
#[allow(deprecated)]
fn kargo(home: &Path) -> Command {
    let mut cmd = Command::cargo_bin("kargo").expect("the binary is built by the test harness");
    cmd.arg("--offline").env("KARGO_HOME", home);
    cmd
}

fn home() -> TempDir {
    tempfile::tempdir().expect("a temp dir is available")
}

/// A cache holding one file, as the caches `self clean` reclaims do.
fn populate(home: &Path, name: &str) -> std::path::PathBuf {
    let dir = home.join(name).join("com").join("example");
    std::fs::create_dir_all(&dir).expect("the temp dir is writable");
    let file = dir.join("artifact.jar");
    std::fs::write(&file, b"cached").expect("the temp file is writable");
    file
}

#[test]
fn self_info_shows_version() {
    let home = home();

    kargo(home.path())
        .args(["self", "info"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Kargo"));
}

#[test]
fn self_update_check_prints_current_version() {
    let home = home();

    let assert = kargo(home.path()).args(["self", "update", "--check"]).assert();

    // The version is printed before the release lookup, which is what makes it
    // assertable without asking GitHub what is published. It is status output,
    // not the pipeable report that `self info` produces.
    assert
        .stderr(predicate::str::contains("Kargo"))
        .stderr(predicate::str::contains("kargo::offline"));
}

#[test]
fn self_update_refuses_to_replace_a_binary_npm_installed() {
    let home = home();

    let assert = kargo(home.path())
        .env("KARGO_INSTALLED_BY", "npm")
        .args(["self", "update"])
        .assert();

    assert
        .code(2)
        .stderr(predicate::str::contains("npm"))
        .stderr(predicate::str::contains("npm i -g @kargobuild/kargo@latest"));
}

#[test]
fn self_clean_empties_the_caches_it_reclaims() {
    let home = home();
    let artifact = populate(home.path(), "cache");
    let compiled = populate(home.path(), "build-cache");

    kargo(home.path()).args(["self", "clean"]).assert().success();

    assert!(
        !artifact.exists(),
        "the artifact cache is what `self clean` is for: {}",
        artifact.display()
    );
    assert!(
        !compiled.exists(),
        "the build cache goes with it: {}",
        compiled.display()
    );
}

#[test]
fn self_clean_on_an_empty_home_succeeds() {
    let home = home();

    kargo(home.path()).args(["self", "clean"]).assert().success();
}
