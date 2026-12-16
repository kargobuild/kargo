//! Classpath assembly from the cache and the lockfile, and the string form kotlinc is handed.

use std::path::PathBuf;

use kargo_core::target::KotlinTarget;

use kargo_compiler::classpath::to_classpath_string;

#[test]
fn classpath_string_format() {
    let jars = vec![PathBuf::from("/a/b.jar"), PathBuf::from("/c/d.jar")];
    let s = to_classpath_string(&jars);
    assert!(s.contains("/a/b.jar"));
    assert!(s.contains("/c/d.jar"));
}

/// `assemble` reads JARs out of a project's own cache, so a fixture has to put
/// files where the cache expects them.
fn cached_jar(root: &std::path::Path, group: &str, artifact: &str, version: &str) {
    let dir = root
        .join(".kargo")
        .join("dependencies")
        .join(group.replace('.', "/"))
        .join(artifact)
        .join(version);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(format!("{artifact}-{version}.jar")), b"jar").unwrap();
}

fn locked(group: &str, name: &str, scope: &str) -> kargo_core::lockfile::LockedPackage {
    kargo_core::lockfile::LockedPackage {
        pom_fallback: false,
        name: name.to_string(),
        group: group.to_string(),
        version: "1.0.0".to_string(),
        checksum: None,
        source: None,
        scope: kargo_core::lockfile::Scopes::Every(vec![scope.to_string()]),
        targets: Vec::new(),
        packaging: None,
        dependencies: Vec::new(),
        selection: Vec::new(),
    }
}

fn named(jars: &[std::path::PathBuf]) -> Vec<String> {
    jars.iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().to_string())
        .collect()
}

/// The JVM declares it as a dependency and iOS only tests with it. One scope
/// list for the coordinate used to answer for both, which put a test-only jar
/// on a compile classpath that target never asked for it on.
#[test]
fn a_scope_one_target_has_does_not_reach_another_targets_classpath() {
    let tmp = tempfile::TempDir::new().unwrap();
    let root = tmp.path();
    cached_jar(root, "com.example", "core", "1.0.0");

    let lockfile = kargo_core::lockfile::Lockfile {
        targets: vec!["jvm".to_string(), "ios-arm64".to_string()],
        package: vec![kargo_core::lockfile::LockedPackage {
            targets: vec!["jvm".to_string(), "ios-arm64".to_string()],
            scope: kargo_core::lockfile::Scopes::PerTarget(std::collections::BTreeMap::from([
                ("jvm".to_string(), vec!["compile".to_string()]),
                ("ios-arm64".to_string(), vec!["test".to_string()]),
            ])),
            ..locked("com.example", "core", "compile")
        }],
    };

    let jvm = kargo_compiler::classpath::assemble(root, KotlinTarget::Jvm, &lockfile);
    let ios = kargo_compiler::classpath::assemble(root, KotlinTarget::IosArm64, &lockfile);

    assert_eq!(
        named(&jvm.compile_jars),
        vec!["core-1.0.0.jar"],
        "the JVM declared it as a dependency"
    );
    assert!(
        ios.compile_jars.is_empty(),
        "iOS asked for it to test with, so compiling against it is not what it asked: {:?}",
        named(&ios.compile_jars)
    );
    assert_eq!(
        named(&ios.test_jars),
        vec!["core-1.0.0.jar"],
        "and it is still there for the tests that wanted it"
    );
}

/// Declared under `[ksp]` and depended on by something the project compiles:
/// the jar runs the processor and the code calls into it, so it belongs on both
/// paths. One scope per package put it on whichever was recorded.
#[test]
fn a_jar_that_is_a_processor_and_a_dependency_lands_on_both_paths() {
    let tmp = tempfile::TempDir::new().unwrap();
    let root = tmp.path();
    cached_jar(root, "com.example", "proc", "1.0.0");

    let lockfile = kargo_core::lockfile::Lockfile {
        targets: Vec::new(),
        package: vec![kargo_core::lockfile::LockedPackage {
            scope: kargo_core::lockfile::Scopes::Every(vec!["compile".to_string(), "ksp".to_string()]),
            ..locked("com.example", "proc", "ksp")
        }],
    };

    let cp = kargo_compiler::classpath::assemble(root, KotlinTarget::Jvm, &lockfile);

    assert_eq!(
        named(&cp.compile_jars),
        vec!["proc-1.0.0.jar"],
        "the code compiles against it, so it is on the compile classpath"
    );
    assert_eq!(
        named(&cp.ksp_jars),
        vec!["proc-1.0.0.jar"],
        "and it is the processor, so it is on the processor path too"
    );
}

#[test]
fn assemble_separates_the_two_processor_scopes() {
    let tmp = tempfile::TempDir::new().unwrap();
    let root = tmp.path();

    for name in ["lib", "junit-ish", "ksp-processor", "kapt-processor"] {
        cached_jar(root, "com.example", name, "1.0.0");
    }

    let lockfile = kargo_core::lockfile::Lockfile {
        targets: Vec::new(),
        package: vec![
            locked("com.example", "lib", "compile"),
            locked("com.example", "junit-ish", "test"),
            locked("com.example", "ksp-processor", "ksp"),
            locked("com.example", "kapt-processor", "kapt"),
        ],
    };

    let cp = kargo_compiler::classpath::assemble(root, KotlinTarget::Jvm, &lockfile);

    let names = |jars: &[std::path::PathBuf]| -> Vec<String> {
        jars.iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().to_string())
            .collect()
    };

    assert_eq!(
        names(&cp.compile_jars),
        vec!["lib-1.0.0.jar"],
        "a processor JAR must never reach the compile classpath"
    );
    assert_eq!(
        names(&cp.ksp_jars),
        vec!["ksp-processor-1.0.0.jar"],
        "ksp_jars should hold only the ksp scope"
    );
    assert_eq!(
        names(&cp.kapt_jars),
        vec!["kapt-processor-1.0.0.jar"],
        "kapt_jars should hold only the kapt scope"
    );
    assert_eq!(
        names(&cp.processor_jars),
        vec!["kapt-processor-1.0.0.jar", "ksp-processor-1.0.0.jar"],
        "processor_jars should be the union of both processor scopes"
    );
}

#[test]
fn assemble_keeps_a_tool_jar_off_every_classpath() {
    let tmp = tempfile::TempDir::new().unwrap();
    let root = tmp.path();
    cached_jar(root, "com.example", "lib", "1.0.0");
    cached_jar(root, "org.junit.platform", "junit-platform-console-standalone", "1.0.0");

    let lockfile = kargo_core::lockfile::Lockfile {
        targets: Vec::new(),
        package: vec![
            locked("com.example", "lib", "compile"),
            locked(
                "org.junit.platform",
                "junit-platform-console-standalone",
                kargo_core::lockfile::TOOL_SCOPE,
            ),
        ],
    };

    let cp = kargo_compiler::classpath::assemble(root, KotlinTarget::Jvm, &lockfile);

    for (what, jars) in [
        ("compile", &cp.compile_jars),
        ("test", &cp.test_jars),
        ("processor", &cp.processor_jars),
        ("ksp", &cp.ksp_jars),
        ("kapt", &cp.kapt_jars),
    ] {
        assert!(
            !jars
                .iter()
                .any(|p| p.to_string_lossy().contains("junit-platform-console")),
            "the console launcher reached the {what} classpath; an unrecognised scope used to \
             fall through to `compile`, which would hand every source set the launcher's own \
             bundled copy of JUnit"
        );
    }
    assert_eq!(
        cp.compile_jars.len(),
        1,
        "the dependency beside it still has to be assembled"
    );
}

#[test]
fn a_package_recorded_for_other_targets_is_not_on_this_one_s_classpath() {
    let tmp = tempfile::TempDir::new().unwrap();
    let root = tmp.path();

    for name in ["lib-jvm", "lib-ios", "shared"] {
        cached_jar(root, "com.example", name, "1.0.0");
    }

    let for_target = |name: &str, target: &str| {
        let mut pkg = locked("com.example", name, "compile");
        pkg.targets = vec![target.to_string()];
        pkg
    };
    let lockfile = kargo_core::lockfile::Lockfile {
        targets: Vec::new(),
        package: vec![
            for_target("lib-jvm", "jvm"),
            for_target("lib-ios", "ios-arm64"),
            locked("com.example", "shared", "compile"),
        ],
    };

    let cp = kargo_compiler::classpath::assemble(root, KotlinTarget::Jvm, &lockfile);

    let on_it = |needle: &str| cp.compile_jars.iter().any(|p| p.to_string_lossy().contains(needle));
    assert!(on_it("lib-jvm"), "{:?}", cp.compile_jars);
    assert!(
        on_it("shared"),
        "a package recorded for no target in particular is every target's"
    );
    assert!(
        !on_it("lib-ios"),
        "a multiplatform dependency resolves to one artifact per platform, and the other          platforms' are not this compiler's to read: {:?}",
        cp.compile_jars
    );
}

#[test]
fn a_processor_recorded_for_the_jvm_is_on_an_android_build_s_processor_classpath() {
    let tmp = tempfile::TempDir::new().unwrap();
    let root = tmp.path();

    for name in ["ksp-processor", "processor-dep"] {
        cached_jar(root, "com.example", name, "1.0.0");
    }

    let on_the_jvm = |name: &str| {
        let mut pkg = locked("com.example", name, "ksp");
        pkg.targets = vec!["jvm".to_string()];
        pkg
    };
    let lockfile = kargo_core::lockfile::Lockfile {
        targets: Vec::new(),
        package: vec![on_the_jvm("ksp-processor"), on_the_jvm("processor-dep")],
    };

    let cp = kargo_compiler::classpath::assemble(root, KotlinTarget::Android, &lockfile);

    assert_eq!(
        cp.ksp_jars.len(),
        2,
        "a processor and its transitives run on the JVM whatever the project compiles for, so          matching them against the build's own target empties its processor classpath: {:?}",
        cp.ksp_jars
    );
}
