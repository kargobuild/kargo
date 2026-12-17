//! Compiling the test source sets against the main output.
//!
//! One unit per test source set, as on the main side and for the same reason:
//! the unit name keys the fingerprint and the cache entry, so `commonTest` and
//! `jvmTest` sharing one would recompile both when either changed.
//!
//! A test unit's classpath is the main classes it is allowed to see plus the
//! test-scope jars plus the kotlin-test runtime, which is why it is assembled
//! here rather than reused from the build.

use std::path::PathBuf;

use kargo_compiler::dispatch;
use kargo_compiler::env::BuildEnv;
use kargo_compiler::fingerprint;
use kargo_compiler::incremental::{self, Decision};
use kargo_compiler::source_set_discovery::Files;
use kargo_compiler::unit::{CompilationUnit, DiagnosticSeverity};
use kargo_compiler::unit_graph;
use kargo_util::errors::KargoError;
use kargo_util::ui;

use super::Session;

// These ship beside the stdlib rather than being resolved as dependencies.
const KOTLIN_TEST_JARS: [&str; 3] = ["kotlin-test.jar", "kotlin-test-junit5.jar", "kotlin-test-junit.jar"];

/// Every jar the test code compiles and runs against, in classpath order,
/// behind the compiled output `compiles_against` names.
pub(super) fn test_runtime_jars(session: &Session<'_>, compiles_against: &[PathBuf]) -> Vec<PathBuf> {
    let build = session.build;
    let mut jars = compiles_against.to_vec();

    let generated = build.build_dir.join("generated");
    for subdir in &["ksp/classes", "kapt/classes"] {
        let dir = generated.join(subdir);
        if dir.is_dir() {
            jars.push(dir);
        }
    }

    jars.extend(build.classpath.test_jars.clone());

    for name in kargo_compiler::classpath::STDLIB_RUNTIME_JARS
        .iter()
        .chain(&KOTLIN_TEST_JARS)
    {
        let jar = session.kotlin_lib().join(name);
        if jar.is_file() && !jars.iter().any(|p| p.file_name() == jar.file_name()) {
            jars.push(jar);
        }
    }

    if let Some(ref junit) = session.junit_standalone {
        jars.push(junit.clone());
    }

    jars
}

/// One unit per test source set, ordered after the test sets it compiles
/// against.
///
/// The main units are built before `kargo test` reaches this, so they are not
/// in the plan: the only ordering left is between test sets.
///
/// # Errors
///
/// `KargoError::Manifest` if two test source sets claim one output directory,
/// or if they depend on each other in a cycle.
pub(super) fn plan(session: &Session<'_>, sets: Vec<Files>) -> miette::Result<unit_graph::Plan> {
    let build = session.build;
    unit_graph::UnitGraph::of(assemble_units(session, sets)?, |unit| {
        build
            .discovered
            .test_ancestors_of(&unit.name, build.target)
            .iter()
            .map(|ancestor| unit_graph::key_of(unit.target, &ancestor.name))
            .collect()
    })
    .plan()
}

/// Describe one unit per test source set that holds sources, in compile order.
///
/// Each compiles against the main sets its own `depends_on` reaches, and
/// against the test sets above it — not against every main set there is, which
/// would put one platform's sources in another platform's fingerprint.
fn assemble_units(session: &Session<'_>, sets: Vec<Files>) -> miette::Result<Vec<CompilationUnit>> {
    let build = session.build;
    let profile = build
        .manifest
        .profile
        .get(&build.profile_name)
        .cloned()
        .unwrap_or_else(kargo_core::profile::Profile::dev);

    let mut compiler_args = profile.compiler_args.clone();
    crate::ops_build::detect_compiler_plugins(&build.lockfile, &build.preflight.toolchain.home, &mut compiler_args);

    let mut units: Vec<CompilationUnit> = Vec::new();
    for set in sets.into_iter().filter(|set| !set.kotlin.is_empty()) {
        let mut compiles_against = test_output(session, &set.set, &units);
        compiles_against.extend(main_output(session, &set.set));

        // A test sees `internal` in the main code it covers, and in the test
        // sets above it.
        let mut args = compiler_args.clone();
        args.extend(kargo_compiler::kotlinc::friend_paths(build.target, &compiles_against));

        units.push(CompilationUnit {
            name: set.set.clone(),
            target: build.target,
            sources: set.kotlin,
            resource_dirs: set.resources,
            classpath: test_runtime_jars(session, &compiles_against),
            output_dir: session.test_classes_dir.join(&set.set),
            java_target: build.preflight.java_target.clone(),
            compiler_args: args,
            is_test: true,
            generated_sources: vec![],
            processor_jars: vec![],
        });
    }

    kargo_compiler::unit::reject_colliding_outputs(&units)?;
    Ok(units)
}

// The main units this test set is allowed to see, by the name the build gave
// each one. A main set the build did not compile -- one with no sources -- has
// no output directory to name.
fn main_output(session: &Session<'_>, test_set: &str) -> Vec<PathBuf> {
    let build = session.build;
    let allowed = build.discovered.main_ancestors_of(test_set, build.target);
    outputs_of(&allowed, &build.main_units)
}

// The test units above this one, which is not the same as every unit compiled
// before it: two test sets can sit beside each other in a target's chain.
fn test_output(session: &Session<'_>, test_set: &str, built: &[CompilationUnit]) -> Vec<PathBuf> {
    let build = session.build;
    let allowed = build.discovered.test_ancestors_of(test_set, build.target);
    outputs_of(&allowed, built)
}

fn outputs_of(allowed: &[&kargo_core::source_set::SourceSet], units: &[CompilationUnit]) -> Vec<PathBuf> {
    units
        .iter()
        .filter(|unit| allowed.iter().any(|set| set.name == unit.name))
        .map(|unit| unit.output_dir.clone())
        .collect()
}

/// Bring one test unit's classes up to date, unless the fingerprint says they
/// are.
pub(super) fn compile_if_stale(session: &Session<'_>, unit: &CompilationUnit) -> miette::Result<()> {
    let build = session.build;
    let kotlin_version = build.preflight.toolchain.version.to_string();
    let fp_dir = fingerprint::storage_dir(session.project_dir, build.target.kebab_name(), &build.profile_name);

    let stale = match incremental::check(unit, &fp_dir, &kotlin_version) {
        Decision::UpToDate => {
            ui::detail(&format!("{}: up-to-date (skipped)", unit.name));
            return Ok(());
        }
        Decision::NeedsRebuild(stale) => stale,
    };

    let build_cache = crate::build_cache(&session.config);
    if build_cache.restore(&stale.fingerprint, &unit.output_dir)? {
        ui::detail(&format!("{}: restored from cache", unit.name));
        return incremental::mark_complete(&fp_dir, &unit.name, &stale);
    }

    invoke_compiler(session, unit, &stale.sources)?;
    let _ = build_cache.put(&stale.fingerprint, &unit.output_dir);
    incremental::mark_complete(&fp_dir, &unit.name, &stale)?;
    Ok(())
}

fn invoke_compiler(session: &Session<'_>, unit: &CompilationUnit, sources: &[PathBuf]) -> miette::Result<()> {
    let build = session.build;
    let env = BuildEnv::new(&kargo_compiler::env::BuildFacts {
        manifest: &build.manifest,
        project_root: session.project_dir,
        build_dir: &build.build_dir,
        target_name: build.target.kebab_name(),
        profile: &build.profile_name,
        kotlin_version: &build.preflight.toolchain.version.to_string(),
        toolchain_dir: &build.preflight.toolchain.home,
        jobs: session.config.build.jobs,
    });

    let compiler = dispatch::resolve(dispatch::Request {
        target: build.target,
        toolchain: build.preflight.toolchain.clone(),
        jdk_home: build.preflight.jdk.home.clone(),
        daemon: session.daemon.clone(),
    });

    let output = compiler.compile(unit, sources, &env)?;
    if output.success {
        return Ok(());
    }

    ui::diagnostics(
        &output
            .diagnostics
            .iter()
            .map(|d| format!("{}: {}", severity(d.severity), d.message))
            .collect::<Vec<_>>(),
    );

    Err(KargoError::Compilation {
        message: format!("in {}, see the diagnostics above", unit.name),
    }
    .into())
}

fn severity(of: DiagnosticSeverity) -> &'static str {
    match of {
        DiagnosticSeverity::Error => "error",
        DiagnosticSeverity::Warning => "warning",
        DiagnosticSeverity::Info => "info",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops_test::tests::fixture::{build_result, session};

    /// [`assemble_units`] for a project whose source set names cannot
    /// collide, which is every project in these tests.
    fn assemble_units_ok(session: &Session<'_>, sets: Vec<Files>) -> Vec<CompilationUnit> {
        assemble_units(session, sets).expect("no two source sets collide")
    }

    /// One test source set holding `sources`, as `test_files` would have
    /// collected it.
    fn set(name: &str, sources: Vec<PathBuf>) -> Files {
        Files {
            set: name.to_string(),
            kotlin: sources,
            resources: vec![],
        }
    }

    #[test]
    fn the_unit_carries_the_profiles_compiler_arguments() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let mut build = build_result(tmp.path(), vec![]);
        build.manifest = kargo_core::manifest::Manifest::parse_toml(
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nkotlin = \"2.3.0\"\n\
             [profile.dev]\ncompiler-args = [\"-Xcontext-receivers\"]\n",
        )
        .expect("the fixture parses");
        let session = session(tmp.path(), &build);

        let units = assemble_units_ok(&session, vec![set("test", vec![tmp.path().join("AppTest.kt")])]);

        assert!(
            units[0].compiler_args.contains(&"-Xcontext-receivers".to_string()),
            "a compiler flag the profile asks for applies to the tests too, got: {:?}",
            units[0].compiler_args
        );
    }

    #[test]
    fn the_unit_is_named_for_its_source_set_and_writes_beside_the_others() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let build = build_result(tmp.path(), vec![]);
        let session = session(tmp.path(), &build);
        let source = tmp.path().join("AppTest.kt");

        let units = assemble_units_ok(&session, vec![set("test", vec![source.clone()])]);

        assert_eq!(units.len(), 1);
        assert_eq!(units[0].name, "test");
        assert!(units[0].is_test, "the compiler treats a test unit differently");
        assert_eq!(units[0].output_dir, session.test_classes_dir.join("test"));
        assert_eq!(units[0].sources, vec![source]);
    }

    #[test]
    fn a_test_source_set_with_no_sources_is_not_a_unit() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let build = build_result(tmp.path(), vec![]);
        let session = session(tmp.path(), &build);

        assert!(
            assemble_units_ok(&session, vec![set("commonTest", vec![])]).is_empty(),
            "an empty set would be a compiler invocation with no files and an output \
             directory to explain"
        );
    }

    #[test]
    fn a_test_unit_compiles_against_the_test_sets_above_it() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let mut build = build_result(tmp.path(), vec![]);
        // Which test sets sit above which is what decides this, rather than
        // the order they happen to arrive in.
        let src = tmp.path().join("src");
        build.discovered.test_sources = vec![
            kargo_core::source_set::SourceSet::new("commonTest", src.clone()),
            kargo_core::source_set::SourceSet::new("jvmTest", src).with_depends_on("commonTest"),
        ];
        let session = session(tmp.path(), &build);

        let units = assemble_units_ok(
            &session,
            vec![
                set("commonTest", vec![tmp.path().join("SharedTest.kt")]),
                set("jvmTest", vec![tmp.path().join("JvmTest.kt")]),
            ],
        );

        assert_eq!(
            units[1].classpath.first(),
            Some(&session.test_classes_dir.join("commonTest")),
            "a shared test helper lives in commonTest, and jvmTest cannot see it otherwise: {:?}",
            units[1].classpath
        );
    }

    #[test]
    fn a_test_unit_compiles_against_only_the_main_sets_it_depends_on() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let build = build_result(tmp.path(), vec![]);
        let session = session(tmp.path(), &build);

        let allowed = main_output(&session, "test");
        let unrelated = main_output(&session, "jvmTest");

        assert_eq!(
            allowed,
            build.class_dirs(),
            "`test` depends on `main` in the Maven layout, so main's classes are what it \
             compiles against"
        );
        assert!(
            unrelated.is_empty(),
            "a set this project does not have reaches no main output, rather than every one \
             of them: {unrelated:?}"
        );
    }

    #[test]
    fn a_unit_already_marked_complete_is_not_compiled_again() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let build = build_result(tmp.path(), vec![]);
        let session = session(tmp.path(), &build);
        let units = assemble_units_ok(&session, vec![set("test", vec![tmp.path().join("AppTest.kt")])]);
        let unit = &units[0];

        let fp_dir = kargo_compiler::fingerprint::storage_dir(tmp.path(), "jvm", "dev");
        let kotlin_version = build.preflight.toolchain.version.to_string();
        std::fs::create_dir_all(&unit.output_dir).expect("the temp dir is writable");
        std::fs::write(unit.output_dir.join("Marker.class"), "").expect("the temp dir is writable");
        let decision = kargo_compiler::incremental::check(unit, &fp_dir, &kotlin_version);
        if let kargo_compiler::incremental::Decision::NeedsRebuild(stale) = decision {
            kargo_compiler::incremental::mark_complete(&fp_dir, "test", &stale)
                .expect("the fingerprint directory is writable");
        }

        // No compiler exists under the temp dir, so reaching one would fail.
        compile_if_stale(&session, unit).expect("an up-to-date unit is not recompiled");
    }

    #[test]
    fn recompiling_main_makes_the_test_unit_stale() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let build = build_result(tmp.path(), vec![]);
        let session = session(tmp.path(), &build);
        let units = assemble_units_ok(&session, vec![set("test", vec![tmp.path().join("AppTest.kt")])]);
        let unit = &units[0];
        let fp_dir = kargo_compiler::fingerprint::storage_dir(tmp.path(), "jvm", "dev");
        let kotlin_version = build.preflight.toolchain.version.to_string();

        let main_classes = build.class_dirs().remove(0);
        let main_class = main_classes.join("GreeterKt.class");
        std::fs::create_dir_all(&main_classes).expect("the temp dir is writable");
        std::fs::write(&main_class, "greet(String)").expect("the temp dir is writable");
        std::fs::create_dir_all(&unit.output_dir).expect("the temp dir is writable");
        std::fs::write(unit.output_dir.join("GreeterTest.class"), "").expect("the temp dir is writable");
        let decision = kargo_compiler::incremental::check(unit, &fp_dir, &kotlin_version);
        let kargo_compiler::incremental::Decision::NeedsRebuild(stale) = decision else {
            panic!("a unit with no markers yet has to be built");
        };
        kargo_compiler::incremental::mark_complete(&fp_dir, "test", &stale)
            .expect("the fingerprint directory is writable");

        // Only main's output changes: no test source is touched, which is the
        // shape of the normal edit-main-and-rerun loop.
        std::fs::write(&main_class, "greet(String, Boolean)").expect("the temp dir is writable");

        assert!(
            matches!(
                kargo_compiler::incremental::check(unit, &fp_dir, &kotlin_version),
                kargo_compiler::incremental::Decision::NeedsRebuild(_)
            ),
            "the test classes are compiled against main's output, so a changed main has to \
             recompile them rather than run them against it"
        );
    }

    #[test]
    fn the_test_classpath_starts_at_the_main_classes() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let build = build_result(tmp.path(), vec![]);
        let session = session(tmp.path(), &build);

        let jars = test_runtime_jars(&session, &build.class_dirs());

        assert_eq!(
            jars.first(),
            build.class_dirs().first(),
            "test code is compiled against the main output, so it comes first"
        );
    }

    #[test]
    fn the_test_classpath_carries_the_test_scope_jars() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let junit = tmp.path().join("junit.jar");
        let build = build_result(tmp.path(), vec![junit.clone()]);
        let session = session(tmp.path(), &build);

        assert!(
            test_runtime_jars(&session, &[]).contains(&junit),
            "a test-scope dependency has to reach the test compile"
        );
    }

    #[test]
    fn the_annotation_processors_output_is_on_the_test_classpath() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let build = build_result(tmp.path(), vec![]);
        let session = session(tmp.path(), &build);
        let generated = build.build_dir.join("generated").join("ksp").join("classes");
        std::fs::create_dir_all(&generated).expect("the temp dir is writable");

        assert!(
            test_runtime_jars(&session, &[]).contains(&generated),
            "a test referring to generated code cannot compile without it"
        );
    }

    #[test]
    fn the_fetched_launcher_joins_the_test_classpath() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let build = build_result(tmp.path(), vec![]);
        let mut session = session(tmp.path(), &build);
        let launcher = tmp.path().join("junit-platform-console-standalone.jar");
        session.junit_standalone = Some(launcher.clone());

        assert!(
            test_runtime_jars(&session, &[]).contains(&launcher),
            "the annotations the launcher provides have to be on the compile path too"
        );
    }
}
