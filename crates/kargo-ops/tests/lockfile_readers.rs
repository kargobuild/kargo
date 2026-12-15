//! The two ways `kargo-ops` loads `Kargo.lock`, and why there are two.
//!
//! A command that replaces the file may carry on without it; a command that
//! reports on it may not, or it reports on a graph nobody asked about.

use std::path::Path;

const NEWER: &str =
    "kargo-version = \"99.0.0\"\n\n[[package]]\nname = \"lib\"\ngroup = \"com.example\"\nversion = \"1.0.0\"\n";

fn project_locked_by_a_newer_kargo() -> tempfile::TempDir {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    std::fs::write(tmp.path().join("Kargo.lock"), NEWER).expect("the temp dir is writable");
    tmp
}

#[test]
fn a_reader_refuses_a_lockfile_a_newer_kargo_wrote() {
    let tmp = project_locked_by_a_newer_kargo();

    let err = kargo_ops::read_lockfile(tmp.path())
        .expect_err("audit and tree report on the file, so they cannot report on something else");

    assert!(
        format!("{err:?}").contains("99.0.0"),
        "the message names the Kargo that wrote it: {err:?}"
    );
}

#[test]
fn a_rewrite_carries_on_without_it() {
    let tmp = project_locked_by_a_newer_kargo();

    assert!(
        kargo_ops::load_lockfile(tmp.path()).is_none(),
        "`kargo lock` exists to replace the file, and the refusal names it as the way out, so \
         this is the one loader for which no pins is the right answer"
    );
}

#[test]
fn both_answer_for_a_project_with_no_lockfile() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");

    assert!(kargo_ops::load_lockfile(tmp.path()).is_none());
    assert!(
        kargo_ops::read_lockfile(tmp.path())
            .expect("nothing to refuse")
            .is_none(),
        "a first resolution has no file to be newer than this Kargo"
    );
}

#[test]
fn a_reader_accepts_what_this_kargo_wrote() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let path = tmp.path().join("Kargo.lock");
    kargo_core::lockfile::Lockfile::generate(vec![], Vec::new())
        .write_to(&path)
        .expect("the temp dir is writable");

    assert!(
        kargo_ops::read_lockfile(tmp.path())
            .expect("its own output is readable")
            .is_some(),
        "the guard must not refuse the file the command before it just wrote: {}",
        Path::new(&path).display()
    );
}
