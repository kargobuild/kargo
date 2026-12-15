//! `kargo toolchain` end to end: list, path, install and remove, the JDK flags included.

use predicates::prelude::*;
use tempfile::TempDir;

#[path = "support/sandbox.rs"]
mod sandbox;

use sandbox::kargo;

/// Exit code for `KargoError::Toolchain`.
const TOOLCHAIN_ERROR: i32 = 6;

fn home() -> TempDir {
    TempDir::new().expect("a temp dir is available")
}

#[test]
fn toolchain_list_runs() {
    let home = home();

    kargo(home.path()).args(["toolchain", "list"]).assert().success();
}

/// Asserted by number because the exit codes are a documented interface, and
/// deterministic because the sandbox has neither a project nor a default: the
/// answer used to depend on whether whoever ran the suite had a toolchain
/// installed.
#[test]
fn toolchain_path_without_project_or_default() {
    let home = home();

    kargo(home.path())
        .args(["toolchain", "path"])
        .assert()
        .code(TOOLCHAIN_ERROR)
        .stderr(predicate::str::contains("no default toolchain set"))
        .stderr(predicate::str::contains("kargo toolchain list"));
}

#[test]
fn toolchain_install_invalid_version() {
    let home = home();

    kargo(home.path())
        .args(["toolchain", "install", "not-a-version"])
        .assert()
        .failure();
}

#[test]
fn toolchain_remove_not_installed() {
    let home = home();

    kargo(home.path())
        .args(["toolchain", "remove", "99.99.99"])
        .assert()
        .failure();
}

#[test]
fn toolchain_install_no_args_fails() {
    let home = home();

    kargo(home.path()).args(["toolchain", "install"]).assert().failure();
}

/// The bare flag is not a parse error, which is all this asks: offline, the
/// install refuses before it reaches a vendor, and clap's own refusal reads
/// differently from Kargo's.
#[test]
fn toolchain_install_jdk_flag_accepted() {
    let home = home();

    kargo(home.path())
        .args(["toolchain", "install", "--jdk"])
        .assert()
        .stderr(predicate::str::contains("unexpected argument").not());
}

#[test]
fn toolchain_install_jdk_with_version_accepted() {
    let home = home();

    kargo(home.path())
        .args(["toolchain", "install", "--jdk", "17"])
        .assert()
        .stderr(predicate::str::contains("unexpected argument").not());
}

#[test]
fn toolchain_remove_no_args_fails() {
    let home = home();

    kargo(home.path()).args(["toolchain", "remove"]).assert().failure();
}

#[test]
fn toolchain_remove_jdk_not_installed() {
    let home = home();

    kargo(home.path())
        .args(["toolchain", "remove", "--jdk", "99"])
        .assert()
        .failure();
}
