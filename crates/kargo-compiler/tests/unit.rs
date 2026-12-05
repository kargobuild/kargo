//! Compilation units: whether a unit has sources, and the order they are listed in.

mod support;

#[test]
fn two_units_whose_output_differs_only_in_case_are_refused() {
    let one = support::unit("jvmMain", std::path::PathBuf::from("classes").join("jvmMain"));
    let twin = support::unit("JvmMain", std::path::PathBuf::from("classes").join("JvmMain"));

    let err = kargo_compiler::unit::reject_colliding_outputs(&[one, twin])
        .expect_err("one directory on Windows and macOS, so the two would overwrite each other");

    let rendered = format!("{err:?}");
    assert!(
        rendered.contains("jvmMain") && rendered.contains("JvmMain"),
        "renaming one is the only way out, so both have to be named: {rendered}"
    );
}

#[test]
fn units_with_distinct_output_directories_are_accepted() {
    let common = support::unit("commonMain", std::path::PathBuf::from("classes").join("commonMain"));
    let jvm = support::unit("jvmMain", std::path::PathBuf::from("classes").join("jvmMain"));

    assert!(
        kargo_compiler::unit::reject_colliding_outputs(&[common, jvm]).is_ok(),
        "the ordinary multiplatform chain has to pass"
    );
}

use std::path::PathBuf;

use support::{unit, write};

#[test]
fn a_unit_with_no_sources_at_all_has_none() {
    let u = unit("main", PathBuf::from("/out"));

    assert!(
        !u.has_sources(),
        "nothing to compile, so the compiler must not be invoked"
    );
    assert!(u.all_sources().is_empty());
}

#[test]
fn a_unit_with_kotlin_sources_has_sources() {
    let mut u = unit("main", PathBuf::from("/out"));
    u.sources = vec![PathBuf::from("/src/Main.kt")];

    assert!(u.has_sources());
    assert_eq!(u.all_sources(), vec![PathBuf::from("/src/Main.kt")]);
}

#[test]
fn a_generated_directory_that_exists_counts_as_sources() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let generated = tmp.path().join("generated");
    write(&generated.join("Gen.kt"), "class Gen");

    let mut u = unit("main", PathBuf::from("/out"));
    u.generated_sources = vec![generated];

    assert!(
        u.has_sources(),
        "a KSP-only pass has no user sources but still has to compile"
    );
}

#[test]
fn a_generated_directory_that_does_not_exist_does_not() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let mut u = unit("main", PathBuf::from("/out"));
    u.generated_sources = vec![tmp.path().join("never-generated")];

    assert!(
        !u.has_sources(),
        "a declared but unwritten output directory is not a source"
    );
    assert!(u.all_sources().is_empty(), "and it contributes no files either");
}

#[test]
fn all_sources_walks_generated_directories_recursively() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let generated = tmp.path().join("generated");
    write(&generated.join("Top.kt"), "class Top");
    write(&generated.join("deep").join("nested").join("Deep.kt"), "x");

    let mut u = unit("main", PathBuf::from("/out"));
    u.sources = vec![PathBuf::from("/src/Main.kt")];
    u.generated_sources = vec![generated];

    let all = u.all_sources();

    assert_eq!(
        all.len(),
        3,
        "the hand-written source plus both generated files: {all:?}"
    );
    assert!(
        all.iter().any(|p| p.ends_with("Deep.kt")),
        "a generated file at any depth is compiled: {all:?}"
    );
}

#[test]
fn all_sources_lists_user_sources_before_generated_ones() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let generated = tmp.path().join("generated");
    write(&generated.join("Gen.kt"), "class Gen");

    let mut u = unit("main", PathBuf::from("/out"));
    u.sources = vec![PathBuf::from("/src/Main.kt")];
    u.generated_sources = vec![generated];

    let all = u.all_sources();

    assert_eq!(
        all.first(),
        Some(&PathBuf::from("/src/Main.kt")),
        "the unit's own sources come first: {all:?}"
    );
}

#[test]
fn all_sources_merges_several_generated_roots() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let ksp = tmp.path().join("ksp").join("kotlin");
    let kapt = tmp.path().join("kapt").join("sources");
    write(&ksp.join("KspGen.kt"), "x");
    write(&kapt.join("KaptGen.java"), "x");

    let mut u = unit("main", PathBuf::from("/out"));
    u.generated_sources = vec![ksp, kapt];

    let all = u.all_sources();

    assert_eq!(
        all.len(),
        2,
        "a project using both processors compiles both outputs: {all:?}"
    );
}
