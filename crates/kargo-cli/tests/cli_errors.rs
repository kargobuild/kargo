//! Error reporting: the help line, the diagnostic code, and the exit status.
//!
//! The exit codes are a documented interface — a CI script branches on them —
//! so they are asserted by number rather than through `failure()`.

use predicates::prelude::*;
use std::fs;
use tempfile::TempDir;

/// Raw ANSI introducer. Its presence in a stream means colour was emitted.
const ESC: &str = "\u{1b}[";

#[path = "support/sandbox.rs"]
mod sandbox;

use sandbox::kargo;

#[test]
fn unknown_template_lists_the_available_ones() {
    let tmp = TempDir::new().unwrap();

    kargo(tmp.path())
        .args(["new", "bad-template", "--template", "nonexistent"])
        .assert()
        .code(3)
        .stderr(predicate::str::contains("Unknown template `nonexistent`"))
        .stderr(predicate::str::contains("help:"))
        .stderr(predicate::str::contains("jvm"))
        .stderr(predicate::str::contains("kmp"));
}

#[test]
fn existing_directory_suggests_init() {
    let tmp = TempDir::new().unwrap();
    fs::create_dir(tmp.path().join("taken")).unwrap();

    kargo(tmp.path())
        .args(["new", "taken"])
        .assert()
        .code(3)
        .stderr(predicate::str::contains("already exists"))
        .stderr(predicate::str::contains("kargo init"));
}

/// 2 is clap's own usage exit, so a bad invocation reads the same whether clap
/// or Kargo caught it.
#[test]
fn missing_install_argument_is_a_usage_error() {
    let tmp = TempDir::new().unwrap();

    kargo(tmp.path())
        .args(["toolchain", "install"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("Nothing to install"))
        .stderr(predicate::str::contains("kargo toolchain install --jdk 17"));
}

#[test]
fn removing_an_absent_dependency_explains_the_key() {
    let tmp = TempDir::new().unwrap();

    kargo(tmp.path()).args(["new", "remove-missing"]).assert().success();

    kargo(tmp.path())
        .current_dir(tmp.path().join("remove-missing"))
        .args(["remove", "not-a-dependency"])
        .assert()
        .code(4)
        .stderr(predicate::str::contains("not-a-dependency"))
        .stderr(predicate::str::contains("manifest key"));
}

#[test]
fn planned_commands_point_at_the_status_page() {
    let tmp = TempDir::new().unwrap();

    kargo(tmp.path())
        .args(["lint"])
        .assert()
        .code(1)
        .stderr(predicate::str::contains("not implemented yet"))
        .stderr(predicate::str::contains("status.html"));
}

#[test]
fn errors_carry_a_diagnostic_code() {
    let tmp = TempDir::new().unwrap();

    kargo(tmp.path())
        .args(["new", "coded", "--template", "nope"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("kargo::unknown_template"));
}

/// miette decides colour for itself, so `--color` has to be pushed into its
/// reporter explicitly. Without that, this stream comes back coloured.
#[test]
fn color_never_applies_to_error_output() {
    let tmp = TempDir::new().unwrap();

    kargo(tmp.path())
        .args(["new", "plain", "--template", "nope", "--color", "never"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(ESC).not());
}

#[test]
fn color_always_applies_to_error_output() {
    let tmp = TempDir::new().unwrap();

    kargo(tmp.path())
        .args(["new", "bright", "--template", "nope", "--color", "always"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(ESC));
}

/// `-q` is about status chatter. An error is the reason the command ran.
#[test]
fn quiet_still_reports_errors() {
    let tmp = TempDir::new().unwrap();

    kargo(tmp.path())
        .args(["new", "quiet-err", "--template", "nope", "--quiet"])
        .assert()
        .code(3)
        .stderr(predicate::str::contains("Unknown template"));
}
