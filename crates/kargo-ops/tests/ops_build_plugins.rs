//! `detect_compiler_plugins`: which Kotlin compiler plugins a resolved
//! dependency set implies.
//!
//! Out here rather than inline because the function is public API -- `kargo
//! test` calls it to build its own compiler arguments -- so these exercise it
//! the way a consumer does.

use std::path::Path;

use kargo_core::lockfile::Lockfile;
use kargo_ops::ops_build::detect_compiler_plugins;

fn write(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("the temp parent directory is writable");
    }
    std::fs::write(path, content).expect("the temp file is writable");
}

fn locked(group: &str, name: &str) -> kargo_core::lockfile::LockedPackage {
    kargo_core::lockfile::LockedPackage {
        pom_fallback: false,
        name: name.into(),
        group: group.into(),
        version: "1.0.0".into(),
        checksum: None,
        source: None,
        scope: kargo_core::lockfile::Scopes::default(),
        targets: vec![],
        packaging: None,
        dependencies: vec![],
        selection: Vec::new(),
    }
}

#[test]
fn detect_compiler_plugins_adds_serialization_once() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let kotlin_home = tmp.path();
    let plugin_jar = kotlin_home
        .join("lib")
        .join("kotlinx-serialization-compiler-plugin.jar");
    write(&plugin_jar, "jar");

    let lockfile = Lockfile {
        targets: Vec::new(),
        package: vec![locked("org.jetbrains.kotlinx", "kotlinx-serialization-json")],
    };
    let mut args = Vec::new();
    detect_compiler_plugins(&lockfile, kotlin_home, &mut args);
    detect_compiler_plugins(&lockfile, kotlin_home, &mut args);

    assert_eq!(
        args,
        vec![format!("-Xplugin={}", plugin_jar.to_string_lossy())],
        "the plugin is added once; a duplicate -Xplugin is a compiler error"
    );
}

#[test]
fn detect_compiler_plugins_is_quiet_without_a_serialization_dependency() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    write(
        &tmp.path().join("lib").join("kotlinx-serialization-compiler-plugin.jar"),
        "jar",
    );
    let lockfile = Lockfile {
        targets: Vec::new(),
        package: vec![locked("org.jetbrains.kotlinx", "kotlinx-coroutines-core")],
    };

    let mut args = Vec::new();
    detect_compiler_plugins(&lockfile, tmp.path(), &mut args);

    assert!(
        args.is_empty(),
        "the plugin is only enabled for projects that use serialization"
    );
}

#[test]
fn detect_compiler_plugins_is_quiet_when_the_plugin_jar_is_absent() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let lockfile = Lockfile {
        targets: Vec::new(),
        package: vec![locked("org.jetbrains.kotlinx", "kotlinx-serialization-core")],
    };

    let mut args = Vec::new();
    detect_compiler_plugins(&lockfile, tmp.path(), &mut args);

    assert!(
        args.is_empty(),
        "an older Kotlin distribution ships no plugin jar, which is not an error"
    );
}
