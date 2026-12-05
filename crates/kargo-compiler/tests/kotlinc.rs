//! The kotlinc argument list: the required arguments, classpath joining, profile arguments and
//! source ordering.

mod support;

use std::path::{Path, PathBuf};

use kargo_compiler::kotlinc::{build_args, friend_paths};
use kargo_core::target::KotlinTarget;
use support::unit;

/// The value following `flag` in the argument list, if present.
fn value_after(args: &[String], flag: &str) -> Option<String> {
    let at = args.iter().position(|a| a == flag)?;
    args.get(at + 1).cloned()
}

#[test]
fn build_args_always_names_the_output_dir_and_the_jvm_target() {
    let u = unit("main", PathBuf::from("/build/classes"));

    let args = build_args(&u, &[], Path::new("/build/classes"));

    assert_eq!(
        value_after(&args, "-d").as_deref(),
        Some("/build/classes"),
        "kotlinc writes nowhere without -d: {args:?}"
    );
    assert_eq!(
        value_after(&args, "-jvm-target").as_deref(),
        Some("21"),
        "the bytecode level is not kotlinc's default, so it is always passed: {args:?}"
    );
}

#[test]
fn build_args_uses_the_output_dir_argument_not_the_units_own() {
    // `check_only` compiles into a throwaway directory, so the two differ.
    let u = unit("check", PathBuf::from("/build/classes"));

    let args = build_args(&u, &[], Path::new("/tmp/scratch"));

    assert_eq!(
        value_after(&args, "-d").as_deref(),
        Some("/tmp/scratch"),
        "a check-only pass must not write over the real output: {args:?}"
    );
}

#[test]
fn build_args_omits_the_classpath_when_there_is_none() {
    let u = unit("main", PathBuf::from("/out"));

    let args = build_args(&u, &[], Path::new("/out"));

    assert!(
        !args.iter().any(|a| a == "-classpath"),
        "an empty -classpath would be passed as an empty string: {args:?}"
    );
}

#[test]
fn build_args_joins_the_classpath_with_the_platform_separator() {
    let mut u = unit("main", PathBuf::from("/out"));
    u.classpath = vec![PathBuf::from("/deps/a.jar"), PathBuf::from("/deps/b.jar")];

    let args = build_args(&u, &[], Path::new("/out"));
    let cp = value_after(&args, "-classpath").expect("a non-empty classpath is passed");

    let separator = if cfg!(windows) { ';' } else { ':' };
    assert_eq!(
        cp.matches(separator).count(),
        1,
        "two JARs are joined by exactly one platform separator: {cp}"
    );
    assert!(cp.contains("a.jar") && cp.contains("b.jar"), "got: {cp}");
}

#[test]
fn build_args_passes_the_profile_args_through() {
    let mut u = unit("main", PathBuf::from("/out"));
    u.compiler_args = vec!["-Werror".into(), "-Xjsr305=strict".into()];

    let args = build_args(&u, &[], Path::new("/out"));

    assert!(args.contains(&"-Werror".to_string()), "got: {args:?}");
    assert!(args.contains(&"-Xjsr305=strict".to_string()), "got: {args:?}");
}

#[test]
fn build_args_puts_the_sources_last() {
    let mut u = unit("main", PathBuf::from("/out"));
    u.compiler_args = vec!["-Werror".into()];
    let sources = vec![PathBuf::from("/src/A.kt"), PathBuf::from("/src/B.kt")];

    let args = build_args(&u, &sources, Path::new("/out"));

    let first_source = args
        .iter()
        .position(|a| a.ends_with("A.kt"))
        .expect("the source is in the list");
    let flag = args
        .iter()
        .position(|a| a == "-Werror")
        .expect("the profile arg is in the list");
    assert!(
        flag < first_source,
        "kotlinc takes options before file operands: {args:?}"
    );
    assert_eq!(
        args.last().map(String::as_str),
        Some("/src/B.kt"),
        "every source trails the options: {args:?}"
    );
}

#[test]
fn build_args_takes_the_sources_it_is_given_not_the_units() {
    // The caller expands generated sources once and passes the result, so the
    // unit's own `sources` is not what is compiled.
    let mut u = unit("main", PathBuf::from("/out"));
    u.sources = vec![PathBuf::from("/src/Ignored.kt")];

    let args = build_args(&u, &[PathBuf::from("/src/Used.kt")], Path::new("/out"));

    assert!(args.iter().any(|a| a.ends_with("Used.kt")), "got: {args:?}");
    assert!(
        !args.iter().any(|a| a.ends_with("Ignored.kt")),
        "walking the unit's sources again would double-count generated files: {args:?}"
    );
}

#[test]
fn build_args_on_a_unit_with_nothing_set_is_just_the_required_args() {
    let mut u = unit("main", PathBuf::from("/out"));
    u.java_target = "17".into();

    let args = build_args(&u, &[], Path::new("/out"));

    assert_eq!(
        args,
        vec![
            "-d".to_string(),
            "/out".to_string(),
            "-jvm-target".to_string(),
            "17".to_string(),
            "-module-name".to_string(),
            "main".to_string(),
            "-no-reflect".to_string(),
        ],
        "the bytecode level and the module name both come off the unit, which is the copy the \
         fingerprint hashes"
    );
}

#[test]
fn build_args_never_lets_the_compiler_add_kotlin_reflect() {
    let u = unit("main", PathBuf::from("/out"));

    let args = build_args(&u, &[], Path::new("/out"));

    assert!(
        args.contains(&"-no-reflect".to_string()),
        "the launcher would otherwise add kotlin-reflect from its Kotlin home, which nothing \
         puts on the runtime classpath: the code compiles and fails at startup: {args:?}"
    );
}

#[test]
fn build_args_still_lets_the_compiler_find_its_own_stdlib() {
    let u = unit("main", PathBuf::from("/out"));

    let args = build_args(&u, &[], Path::new("/out"));

    assert!(
        !args.contains(&"-no-stdlib".to_string()),
        "the stdlib is on the runtime classpath, so refusing it here would only mean a build \
         that depends on `assemble_unit` having found the jar: {args:?}"
    );
}

#[test]
fn build_args_name_the_module_after_the_unit() {
    let u = unit("commonMain", PathBuf::from("/out"));

    let args = build_args(&u, &[], Path::new("/out"));

    assert_eq!(
        value_after(&args, "-module-name").as_deref(),
        Some("commonMain"),
        "every unit would otherwise write META-INF/main.kotlin_module, and `jar` refuses an \
         archive holding two entries of one name: {args:?}"
    );
}

#[test]
fn friend_paths_name_every_output_whose_internals_are_visible() {
    let common = PathBuf::from("classes").join("commonMain");
    let legacy = PathBuf::from("classes").join("legacyMain");

    let arg = friend_paths(KotlinTarget::Jvm, &[common.clone(), legacy.clone()])
        .expect("a JVM unit compiled against two outputs is a friend of both");

    assert_eq!(
        arg,
        format!("-Xfriend-paths={},{}", common.display(), legacy.display()),
        "`internal` is scoped to a module, so a set the unit inherits from has to be named here \
         or its declarations are invisible"
    );
}

#[test]
fn a_unit_with_nothing_to_be_friends_with_gets_no_flag() {
    assert!(
        friend_paths(KotlinTarget::Jvm, &[]).is_none(),
        "the topmost unit compiles against none of its own project's output"
    );
}

#[test]
fn a_native_unit_is_given_no_friend_paths() {
    let outputs = vec![PathBuf::from("classes").join("commonMain")];

    assert!(
        friend_paths(KotlinTarget::LinuxX64, &outputs).is_none(),
        "kotlinc-native does not take the flag, and a build must not fail on an argument its \
         compiler cannot parse"
    );
}
