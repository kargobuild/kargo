//! Behaviour of the global output flags: `-q`, `-v`, and `--color`.
//!
//! `kargo new` is the probe because it is the one command that needs neither a
//! manifest nor the network, and it prints exactly one status line.

use predicates::prelude::*;
use tempfile::TempDir;

/// Raw ANSI introducer. Its presence in a stream means colour was emitted.
const ESC: &str = "\u{1b}[";

#[path = "support/sandbox.rs"]
mod sandbox;

use sandbox::kargo;

#[test]
fn help_lists_the_output_flags() {
    let tmp = TempDir::new().unwrap();

    kargo(tmp.path())
        .args(["--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--quiet"))
        .stdout(predicate::str::contains("--color"));
}

#[test]
fn status_output_goes_to_stderr() {
    let tmp = TempDir::new().unwrap();

    kargo(tmp.path())
        .args(["new", "stream-split"])
        .assert()
        .success()
        .stderr(predicate::str::contains("Created"))
        .stdout(predicate::str::contains("Created").not());
}

#[test]
fn quiet_suppresses_status_but_still_does_the_work() {
    let tmp = TempDir::new().unwrap();

    kargo(tmp.path())
        .args(["new", "quiet-app", "--quiet"])
        .assert()
        .success()
        .stderr(predicate::str::contains("Created").not());

    assert!(
        tmp.path().join("quiet-app").join("Kargo.toml").is_file(),
        "-q should silence output without skipping the command"
    );
}

#[test]
fn quiet_conflicts_with_verbose() {
    let tmp = TempDir::new().unwrap();

    kargo(tmp.path())
        .args(["new", "conflicting", "--quiet", "--verbose"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("cannot be used with"));
}

#[test]
fn color_never_emits_no_escape_codes() {
    let tmp = TempDir::new().unwrap();

    kargo(tmp.path())
        .args(["new", "no-color", "--color", "never"])
        .assert()
        .success()
        .stderr(predicate::str::contains(ESC).not());
}

#[test]
fn color_always_emits_escape_codes_even_when_piped() {
    let tmp = TempDir::new().unwrap();

    kargo(tmp.path())
        .args(["new", "forced-color", "--color", "always"])
        .assert()
        .success()
        .stderr(predicate::str::contains(ESC));
}

#[test]
fn color_defaults_to_off_when_not_a_terminal() {
    let tmp = TempDir::new().unwrap();

    kargo(tmp.path())
        .args(["new", "piped"])
        .assert()
        .success()
        .stderr(predicate::str::contains(ESC).not());
}

/// A piped stream cannot be assumed to encode `✓`, so the glyph degrades to
/// ASCII. This is what keeps CI logs and older Windows consoles readable.
#[test]
fn glyphs_fall_back_to_ascii_when_piped() {
    let tmp = TempDir::new().unwrap();

    kargo(tmp.path())
        .args(["new", "ascii-glyph"])
        .assert()
        .success()
        .stderr(predicate::str::contains("+ ").and(predicate::str::contains("✓").not()));
}

/// `-q` governs status chatter, not the report a command exists to produce.
#[test]
fn quiet_keeps_pipeable_output() {
    let tmp = TempDir::new().unwrap();

    kargo(tmp.path())
        .args(["self", "info", "--quiet"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Kargo"))
        .stdout(predicate::str::contains("Toolchains"));
}

#[test]
fn reports_go_to_stdout_not_stderr() {
    let tmp = TempDir::new().unwrap();

    kargo(tmp.path())
        .args(["self", "info"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Toolchains"))
        .stderr(predicate::str::contains("Toolchains").not());
}

#[test]
fn quiet_still_shows_warnings() {
    let tmp = TempDir::new().unwrap();

    kargo(tmp.path())
        .args(["cache", "push", "--quiet"])
        .assert()
        .success()
        .stderr(predicate::str::contains("Warning"))
        .stderr(predicate::str::contains("not yet implemented"));
}

/// `--offline` was once parsed and never read, so a build reached the network
/// exactly as it would without it. It has to exist on `fetch` too, which
/// `docs/src/status.md` has always claimed it does.
#[test]
fn fetch_accepts_offline() {
    let tmp = TempDir::new().unwrap();

    kargo(tmp.path())
        .args(["fetch", "--offline"])
        .assert()
        .stderr(predicate::str::contains("unexpected argument").not());
}
