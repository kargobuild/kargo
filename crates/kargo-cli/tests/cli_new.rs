//! `kargo new` and `kargo init` end to end: every template produces a parseable
//! manifest.
//!
//! Offline, so what the scaffold writes is all this can claim. What `new` then
//! resolves belongs to `e2e_templates`, which scaffolds against the real
//! repositories and builds the result.

use kargo_core::defaults::{DEFAULT_JAVA_TARGET, DEFAULT_KOTLIN_VERSION};
use predicates::prelude::*;
use std::fs;
use std::path::Path;
use tempfile::TempDir;

#[path = "support/sandbox.rs"]
mod sandbox;

use sandbox::kargo;

#[test]
fn new_jvm_project() {
    let tmp = TempDir::new().unwrap();
    let project_name = "test-jvm-app";

    kargo(tmp.path())
        .args(["new", project_name])
        .assert()
        .success()
        .stderr(predicate::str::contains("Created jvm project `test-jvm-app`"));

    // One scaffold, three claims about it: running the binary is the slow part
    // of the test, so scaffolding once per claim would multiply it.
    let project_dir = tmp.path().join(project_name);
    assert_jvm_layout(&project_dir);
    assert_jvm_manifest(&project_dir, project_name);
    assert_main_is_runnable(&project_dir, project_name);
}

/// The files and directories a JVM project is expected to arrive with.
fn assert_jvm_layout(project_dir: &Path) {
    for path in [
        "Kargo.toml",
        "Kargo.lock",
        ".gitignore",
        ".kargo.env",
        "src/main/kotlin/com/example/Main.kt",
        "src/test/kotlin/com/example/MainTest.kt",
    ] {
        assert!(
            project_dir.join(path).is_file(),
            "a scaffolded project is expected to build and run as it is, so `{path}` has to be there"
        );
    }
    for path in ["src/main/kotlin", "src/test/kotlin"] {
        assert!(project_dir.join(path).is_dir(), "`{path}` is where sources go");
    }
    assert!(
        !project_dir.join("local.properties").exists(),
        "local.properties is an Android SDK pointer, and a JVM project has no SDK to point at"
    );
}

/// The manifest keys a build reads, with the defaults the template applies.
fn assert_jvm_manifest(project_dir: &Path, project_name: &str) {
    let manifest = fs::read_to_string(project_dir.join("Kargo.toml")).unwrap();

    for expected in [
        format!("name = \"{project_name}\""),
        "group = \"com.example\"".to_string(),
        format!("kotlin = \"{DEFAULT_KOTLIN_VERSION}\""),
        "[targets.jvm]".to_string(),
        format!("java-target = \"{DEFAULT_JAVA_TARGET}\""),
        format!("kotlin-test = \"org.jetbrains.kotlin:kotlin-test:{DEFAULT_KOTLIN_VERSION}\""),
    ] {
        assert!(
            manifest.contains(&expected),
            "the template has to write `{expected}`, or the project does not build as scaffolded:\n{manifest}"
        );
    }
}

/// The entry point, which `kargo run` needs to find and name.
fn assert_main_is_runnable(project_dir: &Path, project_name: &str) {
    let main_kt = fs::read_to_string(project_dir.join("src/main/kotlin/com/example/Main.kt")).unwrap();

    assert!(
        main_kt.contains("fun main()"),
        "`kargo run` looks for a `fun main`, so the template has to write one: {main_kt}"
    );
    assert!(
        main_kt.contains(project_name),
        "the generated program names the project, which is what makes `kargo run` worth trying: {main_kt}"
    );
}

#[test]
fn new_kmp_project() {
    let tmp = TempDir::new().unwrap();
    let project_name = "test-kmp-app";

    kargo(tmp.path())
        .args(["new", project_name, "--template", "kmp"])
        .assert()
        .success();

    let project_dir = tmp.path().join(project_name);
    assert!(project_dir.join("src/commonMain/kotlin").is_dir());
    assert!(project_dir.join("src/commonMain/resources").is_dir());
    assert!(project_dir.join("src/commonTest/kotlin").is_dir());
    assert!(project_dir.join("src/jvmMain/kotlin").is_dir());
    assert!(project_dir.join("src/jvmTest/kotlin").is_dir());
    assert!(project_dir.join("src/iosMain/kotlin").is_dir());
    assert!(project_dir.join("src/iosTest/kotlin").is_dir());
    assert!(project_dir.join("src/commonMain/kotlin/Greeting.kt").is_file());

    let manifest = fs::read_to_string(project_dir.join("Kargo.toml")).unwrap();
    assert!(manifest.contains("ios-arm64"));
    assert!(manifest.contains("ios-simulator-arm64"));
    assert!(!manifest.contains("[compose]"), "kmp should not enable compose");
    assert!(!manifest.contains("android"), "kmp should not include android target");
}

#[test]
fn new_cmp_project() {
    let tmp = TempDir::new().unwrap();
    let project_name = "test-cmp-app";

    kargo(tmp.path())
        .args(["new", project_name, "--template", "cmp"])
        .assert()
        .success();

    let project_dir = tmp.path().join(project_name);

    assert!(project_dir.join("src/commonMain/kotlin").is_dir());
    assert!(project_dir.join("src/androidMain/kotlin").is_dir());
    assert!(project_dir.join("src/desktopMain/kotlin").is_dir());
    assert!(project_dir.join("src/iosMain/kotlin").is_dir());
    assert!(project_dir.join("src/jvmMain/kotlin").is_dir());

    let manifest = fs::read_to_string(project_dir.join("Kargo.toml")).unwrap();
    assert!(manifest.contains("[compose]"));
    assert!(manifest.contains("enabled = true"));
    assert!(manifest.contains("android"));
    assert!(manifest.contains("min-sdk"));
    assert!(manifest.contains("ios-arm64"));

    let app_kt = fs::read_to_string(project_dir.join("src/commonMain/kotlin/App.kt")).unwrap();
    assert!(app_kt.contains("@Composable"));
    assert!(app_kt.contains(project_name));
}

#[test]
fn new_android_project() {
    let tmp = TempDir::new().unwrap();
    let project_name = "test-android-app";

    kargo(tmp.path())
        .args(["new", project_name, "--template", "android"])
        .assert()
        .success();

    let project_dir = tmp.path().join(project_name);
    assert!(project_dir.join("src/main/kotlin").is_dir());
    assert!(project_dir.join("src/main/res").is_dir());
    assert!(project_dir.join("src/test/kotlin").is_dir());
    assert!(project_dir.join("src/main/AndroidManifest.xml").is_file());
    assert!(project_dir.join("src/main/kotlin/MainActivity.kt").is_file());

    let manifest = fs::read_to_string(project_dir.join("Kargo.toml")).unwrap();
    assert!(manifest.contains("[targets.android]"));
    assert!(manifest.contains("min-sdk"));
    assert!(manifest.contains("target-sdk"));
    assert!(manifest.contains("compile-sdk"));
    assert!(
        !manifest.contains("[targets.jvm]"),
        "android-only should not have jvm target"
    );

    assert!(
        manifest.contains("androidx.appcompat:appcompat:"),
        "the scaffolded activity's own superclass is undeclared:\n{manifest}"
    );
    assert!(
        manifest.contains("https://maven.google.com"),
        "AndroidX is published only to Google's Maven, not to Central:\n{manifest}"
    );
}

#[test]
fn new_lib_project() {
    let tmp = TempDir::new().unwrap();
    let project_name = "test-lib";

    kargo(tmp.path())
        .args(["new", project_name, "--template", "lib"])
        .assert()
        .success();

    let project_dir = tmp.path().join(project_name);
    assert!(project_dir.join("src/main/kotlin/Lib.kt").is_file());
    assert!(!project_dir.join("src/main/kotlin/Main.kt").exists());

    let lib_kt = fs::read_to_string(project_dir.join("src/main/kotlin/Lib.kt")).unwrap();
    assert!(lib_kt.contains("fun greeting()"));
    assert!(!lib_kt.contains("fun main()"));

    let manifest = fs::read_to_string(project_dir.join("Kargo.toml")).unwrap();
    assert!(manifest.contains("[targets.jvm]"));
}

#[test]
fn new_existing_directory_fails() {
    let tmp = TempDir::new().unwrap();
    let project_name = "already-exists";
    fs::create_dir(tmp.path().join(project_name)).unwrap();

    kargo(tmp.path()).args(["new", project_name]).assert().failure();
}

#[test]
fn new_unknown_template_fails() {
    let tmp = TempDir::new().unwrap();

    kargo(tmp.path())
        .args(["new", "bad-tmpl", "--template", "nonexistent"])
        .assert()
        .failure();
}

#[test]
fn new_gitignore_contains_required_entries() {
    let tmp = TempDir::new().unwrap();
    let project_name = "gitignore-test";

    kargo(tmp.path()).args(["new", project_name]).assert().success();

    let gitignore = fs::read_to_string(tmp.path().join(project_name).join(".gitignore")).unwrap();
    assert!(gitignore.contains("build/"));
    assert!(gitignore.contains(".kargo.env"));
    assert!(!gitignore.contains("local.properties"));
}

#[test]
fn new_manifest_is_parseable() {
    let tmp = TempDir::new().unwrap();
    let project_name = "parseable-test";

    kargo(tmp.path()).args(["new", project_name]).assert().success();

    let manifest_content = fs::read_to_string(tmp.path().join(project_name).join("Kargo.toml")).unwrap();
    let manifest = kargo_core::manifest::Manifest::parse_toml(&manifest_content);
    assert!(manifest.is_ok(), "Generated Kargo.toml should be parseable");
}

#[test]
fn init_creates_only_core_files() {
    let tmp = TempDir::new().unwrap();
    let project_dir = tmp.path().join("existing-project");
    fs::create_dir(&project_dir).unwrap();
    fs::create_dir_all(project_dir.join("src/main/kotlin")).unwrap();
    fs::write(project_dir.join("src/main/kotlin/App.kt"), "fun main() {}").unwrap();

    kargo(tmp.path())
        .current_dir(&project_dir)
        .args(["init", "--template", "kmp"])
        .assert()
        .success()
        .stderr(predicate::str::contains("Initialized project in"));

    assert!(project_dir.join("Kargo.toml").is_file());
    assert!(project_dir.join("Kargo.lock").is_file());
    assert!(project_dir.join(".gitignore").is_file());
    assert!(project_dir.join(".kargo.env").is_file());

    assert!(
        !project_dir.join("src/commonMain").exists(),
        "init must not create source directories"
    );
    assert!(
        project_dir.join("src/main/kotlin/App.kt").is_file(),
        "init must not touch existing source files"
    );

    let manifest = fs::read_to_string(project_dir.join("Kargo.toml")).unwrap();
    assert!(manifest.contains("ios-arm64"), "manifest should use kmp template");
}

#[test]
fn init_does_not_overwrite_existing_files() {
    let tmp = TempDir::new().unwrap();
    let project_dir = tmp.path().join("has-gitignore");
    fs::create_dir(&project_dir).unwrap();
    fs::write(project_dir.join(".gitignore"), "my-custom-ignores\n").unwrap();

    kargo(tmp.path())
        .current_dir(&project_dir)
        .args(["init"])
        .assert()
        .success();

    let gitignore = fs::read_to_string(project_dir.join(".gitignore")).unwrap();
    assert_eq!(
        gitignore, "my-custom-ignores\n",
        "init must not overwrite existing .gitignore"
    );
    assert!(project_dir.join("Kargo.toml").is_file());
}

#[test]
fn all_templates_produce_parseable_manifests() {
    for template in &["jvm", "kmp", "cmp", "android", "lib", "ktor", "spring"] {
        let tmp = TempDir::new().unwrap();
        let project_name = format!("parse-{}", template);

        kargo(tmp.path())
            .args(["new", &project_name, "--template", template])
            .assert()
            .success();

        let manifest_content = fs::read_to_string(tmp.path().join(&project_name).join("Kargo.toml")).unwrap();
        let result = kargo_core::manifest::Manifest::parse_toml(&manifest_content);
        assert!(
            result.is_ok(),
            "Template '{}' generated unparseable Kargo.toml: {:?}",
            template,
            result.err()
        );
    }
}

#[test]
fn new_without_a_name_says_what_it_needs_when_there_is_no_terminal() {
    let tmp = TempDir::new().unwrap();

    kargo(tmp.path())
        .arg("new")
        .assert()
        .failure()
        .stderr(predicate::str::contains("kargo new <name>"));
}
