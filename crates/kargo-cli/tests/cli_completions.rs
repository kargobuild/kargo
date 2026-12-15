//! `kargo completions` end to end: every accepted shell gets a script on
//! stdout, `--install` puts it where the shell reads it, and an unknown shell
//! fails while parsing rather than at run time.

use assert_cmd::Command;
use predicates::prelude::*;
use std::fs;
use tempfile::TempDir;

/// `--offline` for the reason `support/sandbox.rs` gives. The directories are
/// relocated per test instead, by `installing_into`, because what an install
/// writes is what these tests read back.
#[allow(deprecated)]
fn kargo_cmd() -> Command {
    let mut cmd = Command::cargo_bin("kargo").expect("the binary is built by the test harness");
    cmd.arg("--offline");
    cmd
}

/// Assert the script for `shell` reaches stdout and knows the command surface.
///
/// `toolchain` is the probe: every generator spells the subcommand names into
/// its script, so a script missing one was generated from the wrong `Command`.
fn assert_script_for(shell: &str) {
    kargo_cmd()
        .args(["completions", shell])
        .assert()
        .success()
        .stdout(predicate::str::is_empty().not())
        .stdout(predicate::str::contains("kargo"))
        .stdout(predicate::str::contains("toolchain"));
}

#[test]
fn bash_gets_a_script() {
    assert_script_for("bash");
}

#[test]
fn zsh_gets_a_script() {
    assert_script_for("zsh");
}

#[test]
fn fish_gets_a_script() {
    assert_script_for("fish");
}

#[test]
fn powershell_gets_a_script() {
    assert_script_for("powershell");
}

#[test]
fn elvish_gets_a_script() {
    assert_script_for("elvish");
}

#[test]
fn an_unknown_shell_is_rejected_while_parsing() {
    // Exit 2 is the documented "invoked incorrectly" status, and it is clap
    // that produces it: the shell is a value-enum argument, not a string the
    // handler validates afterwards.
    kargo_cmd()
        .args(["completions", "ksh"])
        .assert()
        .failure()
        .code(2)
        .stderr(predicate::str::contains("invalid value 'ksh'"));
}

#[test]
fn a_missing_shell_is_rejected_while_parsing() {
    kargo_cmd()
        .args(["completions"])
        .assert()
        .failure()
        .code(2)
        .stderr(predicate::str::contains("<SHELL>"));
}

#[test]
fn the_script_is_not_suppressed_by_quiet() {
    // `ui::data` writes the one stream `-q` must not touch; a user piping the
    // script into a file has no reason to also want kargo's status lines.
    kargo_cmd()
        .args(["completions", "bash", "--quiet"])
        .assert()
        .success()
        .stdout(predicate::str::contains("toolchain"));
}

/// `kargo completions`, with every directory it could write to redirected
/// into `tmp`.
///
/// `KARGO_HOME` covers the shells Kargo keeps scripts for; `XDG_DATA_HOME` and
/// `HOME` cover the ones that install into a directory the shell owns.
fn installing_into(tmp: &TempDir) -> Command {
    let mut cmd = kargo_cmd();
    cmd.env("KARGO_HOME", tmp.path().join(".kargo"))
        .env("XDG_DATA_HOME", tmp.path().join("data"))
        .env("XDG_CONFIG_HOME", tmp.path().join("config"))
        .env("HOME", tmp.path())
        .env("USERPROFILE", tmp.path());
    cmd
}

#[test]
fn install_writes_the_script_where_bash_reads_it() {
    let tmp = TempDir::new().unwrap();

    installing_into(&tmp)
        .args(["completions", "bash", "--install"])
        .assert()
        .success()
        .stdout(predicate::str::is_empty())
        .stderr(predicate::str::contains("Installed"));

    let script = tmp
        .path()
        .join("data")
        .join("bash-completion")
        .join("completions")
        .join("kargo");
    assert!(
        fs::read_to_string(&script)
            .expect("the installed script")
            .contains("toolchain"),
        "the file bash loads has to be the script, not an empty placeholder: {}",
        script.display()
    );
}

#[test]
fn install_tells_zsh_users_about_fpath() {
    let tmp = TempDir::new().unwrap();

    installing_into(&tmp)
        .args(["completions", "zsh", "--install"])
        .assert()
        .success()
        .stderr(predicate::str::contains("fpath=(~/.zfunc $fpath)"))
        .stderr(predicate::str::contains("compinit"));

    assert!(
        tmp.path().join(".zfunc").join("_kargo").is_file(),
        "zsh finds a completion function by filename, so the name is not ours to vary"
    );
}

#[test]
fn installing_again_replaces_the_script() {
    // This is what `kargo self update` relies on to refresh a stale script.
    let tmp = TempDir::new().unwrap();
    let script = tmp.path().join(".kargo").join("completions").join("kargo.ps1");

    installing_into(&tmp)
        .args(["completions", "powershell", "--install"])
        .assert()
        .success();
    fs::write(&script, "# stale\n").unwrap();
    installing_into(&tmp)
        .args(["completions", "powershell", "--install"])
        .assert()
        .success();

    assert!(
        fs::read_to_string(&script).unwrap().contains("toolchain"),
        "a reinstall that kept the old file would leave completions wrong after an upgrade"
    );
}
