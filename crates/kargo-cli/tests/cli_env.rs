//! `kargo env` end to end: values are masked by default and shown only under `--reveal`.

use predicates::prelude::*;
use std::fs;
use tempfile::TempDir;

#[path = "support/sandbox.rs"]
mod sandbox;

use sandbox::kargo;

#[test]
fn env_without_manifest_fails() {
    let tmp = TempDir::new().unwrap();

    kargo(tmp.path())
        .args(["env"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("Could not find Kargo.toml"));
}

#[test]
fn env_empty_project_shows_no_entries() {
    let tmp = TempDir::new().unwrap();
    let project_name = "env-test";

    kargo(tmp.path()).args(["new", project_name]).assert().success();

    kargo(tmp.path())
        .current_dir(tmp.path().join(project_name))
        .args(["env"])
        .assert()
        .success()
        .stderr(predicate::str::contains("no environment variables configured"));
}

#[test]
fn env_shows_entries_masked() {
    let tmp = TempDir::new().unwrap();
    let project_name = "env-masked";

    kargo(tmp.path()).args(["new", project_name]).assert().success();

    let project_dir = tmp.path().join(project_name);
    fs::write(
        project_dir.join(".kargo.env"),
        "MAVEN_TOKEN=abc123\nNEXUS_PASSWORD=s3cret\n",
    )
    .unwrap();

    kargo(tmp.path())
        .current_dir(&project_dir)
        .args(["env"])
        .assert()
        .success()
        .stdout(predicate::str::contains(".kargo.env (2 entries)"))
        .stdout(predicate::str::contains("MAVEN_TOKEN = ********"))
        .stdout(predicate::str::contains("NEXUS_PASSWORD = ********"))
        .stdout(predicate::str::contains("abc123").not())
        .stdout(predicate::str::contains("s3cret").not());
}

#[test]
fn env_reveal_shows_values() {
    let tmp = TempDir::new().unwrap();
    let project_name = "env-reveal";

    kargo(tmp.path()).args(["new", project_name]).assert().success();

    let project_dir = tmp.path().join(project_name);
    fs::write(project_dir.join(".kargo.env"), "MAVEN_TOKEN=abc123\n").unwrap();

    kargo(tmp.path())
        .current_dir(&project_dir)
        .args(["env", "--reveal"])
        .assert()
        .success()
        .stdout(predicate::str::contains("MAVEN_TOKEN = abc123"));
}
