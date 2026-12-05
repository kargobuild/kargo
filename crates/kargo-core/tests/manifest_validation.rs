//! `Manifest::validate` covers the semantic rules TOML deserialization cannot:
//! identifier shapes, semver, Maven group syntax, and duplicate dependencies
//! across sections.

use kargo_core::manifest::Manifest;

/// Builds a manifest whose `[package]` section is valid, so each test can vary
/// exactly one field and attribute the failure to it.
fn manifest_with(package_extra: &str) -> Manifest {
    let toml = format!(
        r#"
[package]
name = "valid-app"
version = "1.0.0"
kotlin = "2.3.0"
{package_extra}
"#
    );
    Manifest::parse_toml(&toml).unwrap()
}

fn validation_error(manifest: &Manifest) -> String {
    let report = manifest.validate().expect_err("manifest should have failed validation");
    report.to_string()
}

#[test]
fn a_minimal_package_validates() {
    let manifest = manifest_with("");
    assert!(
        manifest.validate().is_ok(),
        "name, version and kotlin are the only required fields"
    );
}

#[test]
fn empty_name_is_rejected() {
    let manifest = Manifest::parse_toml(
        r#"
[package]
name = ""
version = "1.0.0"
kotlin = "2.3.0"
"#,
    )
    .unwrap();
    let err = validation_error(&manifest);
    assert!(
        err.contains("package.name must not be empty"),
        "error should name the empty field, got: {err}"
    );
}

#[test]
fn name_with_invalid_characters_is_rejected() {
    let manifest = Manifest::parse_toml(
        r#"
[package]
name = "my app!"
version = "1.0.0"
kotlin = "2.3.0"
"#,
    )
    .unwrap();
    let err = validation_error(&manifest);
    assert!(
        err.contains("package.name") && err.contains("invalid characters"),
        "error should explain which characters are allowed, got: {err}"
    );
}

#[test]
fn name_allows_dashes_underscores_and_digits() {
    let manifest = Manifest::parse_toml(
        r#"
[package]
name = "my-app_2"
version = "1.0.0"
kotlin = "2.3.0"
"#,
    )
    .unwrap();
    assert!(manifest.validate().is_ok(), "`my-app_2` is a legal name");
}

#[test]
fn version_must_be_semver() {
    let manifest = Manifest::parse_toml(
        r#"
[package]
name = "valid-app"
version = "1.0"
kotlin = "2.3.0"
"#,
    )
    .unwrap();
    let err = validation_error(&manifest);
    assert!(
        err.contains("package.version") && err.contains("semver"),
        "error should say the version is not semver, got: {err}"
    );
}

#[test]
fn kotlin_version_accepts_major_minor_and_major_minor_patch() {
    for version in ["2.3", "2.3.0"] {
        let manifest = Manifest::parse_toml(&format!(
            r#"
[package]
name = "valid-app"
version = "1.0.0"
kotlin = "{version}"
"#
        ))
        .unwrap();
        assert!(
            manifest.validate().is_ok(),
            "`{version}` should be an accepted kotlin version"
        );
    }
}

#[test]
fn kotlin_version_rejects_other_shapes() {
    for version in ["2", "2.3.0.1", "2.x", "", "2..0"] {
        let manifest = Manifest::parse_toml(&format!(
            r#"
[package]
name = "valid-app"
version = "1.0.0"
kotlin = "{version}"
"#
        ))
        .unwrap();
        let err = validation_error(&manifest);
        assert!(
            err.contains("package.kotlin"),
            "`{version}` should be rejected by name, got: {err}"
        );
    }
}

#[test]
fn group_must_be_dot_separated_identifiers() {
    for group in ["", "com..example", "com.exa mple", "com.example."] {
        let manifest = manifest_with(&format!("group = \"{group}\""));
        let err = validation_error(&manifest);
        assert!(
            err.contains("package.group"),
            "`{group}` is not a valid Maven group, got: {err}"
        );
    }
}

#[test]
fn group_accepts_a_normal_maven_coordinate() {
    let manifest = manifest_with("group = \"com.example.my-app_1\"");
    assert!(
        manifest.validate().is_ok(),
        "dashes, underscores and digits are legal inside a group segment"
    );
}

#[test]
fn repository_must_be_http_or_https() {
    let manifest = manifest_with("repository = \"git@github.com:me/app.git\"");
    let err = validation_error(&manifest);
    assert!(
        err.contains("package.repository") && err.contains("http"),
        "error should name the scheme requirement, got: {err}"
    );
}

#[test]
fn repository_accepts_both_schemes() {
    for url in ["http://example.com/a", "https://example.com/a"] {
        let manifest = manifest_with(&format!("repository = \"{url}\""));
        assert!(
            manifest.validate().is_ok(),
            "`{url}` should be an accepted repository URL"
        );
    }
}

#[test]
fn a_dependency_declared_in_two_sections_is_rejected() {
    let manifest = Manifest::parse_toml(
        r#"
[package]
name = "valid-app"
version = "1.0.0"
kotlin = "2.3.0"

[dependencies]
shared = "com.example:shared:1.0.0"

[dev-dependencies]
shared = "com.example:shared:1.0.0"
"#,
    )
    .unwrap();
    let err = validation_error(&manifest);
    assert!(
        err.contains("duplicate dependency") && err.contains("shared"),
        "error should name the duplicated key, got: {err}"
    );
    assert!(
        err.contains("dev-dependencies"),
        "error should name the section the duplicate was found in, got: {err}"
    );
}

#[test]
fn the_same_key_in_ksp_and_kapt_is_rejected() {
    let manifest = Manifest::parse_toml(
        r#"
[package]
name = "valid-app"
version = "1.0.0"
kotlin = "2.3.0"

[ksp]
processor = "com.example:processor:1.0.0"

[kapt]
processor = "com.example:processor:1.0.0"
"#,
    )
    .unwrap();
    let err = validation_error(&manifest);
    assert!(
        err.contains("duplicate dependency") && err.contains("kapt"),
        "annotation processor sections share the dependency namespace, got: {err}"
    );
}

#[test]
fn distinct_keys_across_every_section_validate() {
    let manifest = Manifest::parse_toml(
        r#"
[package]
name = "valid-app"
version = "1.0.0"
kotlin = "2.3.0"

[dependencies]
runtime = "com.example:runtime:1.0.0"

[dev-dependencies]
harness = "com.example:harness:1.0.0"

[ksp]
generator = "com.example:generator:1.0.0"

[kapt]
legacy = "com.example:legacy:1.0.0"
"#,
    )
    .unwrap();
    assert!(
        manifest.validate().is_ok(),
        "four sections with four distinct keys is the normal case"
    );
}

#[test]
fn a_plain_text_repository_password_warns_but_validates() {
    let manifest = Manifest::parse_toml(
        r#"
[package]
name = "valid-app"
version = "1.0.0"
kotlin = "2.3.0"

[repositories.internal]
url = "https://repo.example.com/maven"
username = "ci"
password = "hunter2"
"#,
    )
    .unwrap();
    assert!(
        manifest.validate().is_ok(),
        "a plain-text password is a warning, not a validation failure"
    );
}

#[test]
fn an_interpolated_repository_password_validates() {
    let manifest = Manifest::parse_toml(
        r#"
[package]
name = "valid-app"
version = "1.0.0"
kotlin = "2.3.0"

[repositories.internal]
url = "https://repo.example.com/maven"
username = "ci"
password = "${env:REPO_TOKEN}"
"#,
    )
    .unwrap();
    assert!(manifest.validate().is_ok());
}

fn source_sets(sections: &str) -> Manifest {
    let toml = format!(
        r#"
[package]
name = "valid-app"
version = "1.0.0"
kotlin = "2.3.0"
{sections}
"#
    );
    Manifest::parse_toml(&toml).unwrap()
}

#[test]
fn a_source_set_declaration_validates() {
    let manifest = source_sets(
        r#"
[source-sets.jvmMain]
kotlin = ["legacy/src/java"]
depends-on = ["commonMain"]

[source-sets.jvmAndAndroidMain]
targets = ["jvm", "android"]
"#,
    );
    assert!(manifest.validate().is_ok());
}

#[test]
fn a_source_set_naming_an_unknown_target_is_rejected() {
    let manifest = source_sets(
        r#"
[source-sets.jvmAndAndroidMain]
targets = ["jvm", "androdi"]
"#,
    );
    let err = validation_error(&manifest);
    assert!(
        err.contains("names target 'androdi'"),
        "the error should quote the name that is not a target, got: {err}"
    );
}

#[test]
fn a_source_set_whose_name_has_no_suffix_is_rejected() {
    let manifest = source_sets(
        r#"
[source-sets.jvm]
kotlin = ["legacy/src/java"]
"#,
    );
    let err = validation_error(&manifest);
    assert!(
        err.contains("[source-sets.jvm] is not a source set name"),
        "a name nothing is compiled from is a mistake, not an empty set, got: {err}"
    );
}

#[test]
fn a_source_set_name_that_is_not_a_single_plain_segment_is_rejected() {
    let manifest = source_sets(
        r#"
[source-sets."../../escapedMain"]
kotlin = ["legacy/src/java"]
"#,
    );
    let err = validation_error(&manifest);
    assert!(
        err.contains("becomes a directory"),
        "the name is a directory under build/ and a marker filename under .kargo/, and a cache \
         hit clears that directory, got: {err}"
    );
}

#[test]
fn two_source_sets_differing_only_in_case_are_rejected() {
    let manifest = source_sets(
        r#"
[source-sets.sharedMain]
kotlin = ["one"]

[source-sets.SharedMain]
kotlin = ["two"]
"#,
    );
    let err = validation_error(&manifest);
    assert!(
        err.contains("differ only in case"),
        "one directory on a case-insensitive filesystem means two units share an output, and a \
         cache hit empties it, got: {err}"
    );
}

#[test]
fn a_source_set_that_depends_on_itself_is_rejected() {
    let manifest = source_sets(
        r#"
[source-sets.jvmMain]
depends-on = ["jvmMain"]
"#,
    );
    let err = validation_error(&manifest);
    assert!(
        err.contains("source set cycle"),
        "a set cannot see its own declarations through itself, got: {err}"
    );
}

#[test]
fn a_cycle_through_several_source_sets_is_rejected() {
    let manifest = source_sets(
        r#"
[source-sets.aMain]
depends-on = ["bMain"]

[source-sets.bMain]
depends-on = ["cMain"]

[source-sets.cMain]
depends-on = ["aMain"]
"#,
    );
    let err = validation_error(&manifest);
    assert!(
        err.contains("aMain -> bMain -> cMain -> aMain"),
        "the error should name the loop in the order it closes, got: {err}"
    );
}

#[test]
fn a_shared_parent_is_not_a_cycle() {
    let manifest = source_sets(
        r#"
[source-sets.jvmMain]
depends-on = ["sharedMain"]

[source-sets.androidMain]
depends-on = ["sharedMain"]

[source-sets.sharedMain]
depends-on = ["commonMain"]
"#,
    );
    assert!(
        manifest.validate().is_ok(),
        "two sets over one parent is a diamond, which the hierarchy allows"
    );
}
