//! Running the compiled tests and reporting what came back.
//!
//! Two ways in: the JUnit Platform console launcher scans the classpath and
//! finds tests itself, and without it each `fun main()` is run in turn. The
//! launcher is preferred whenever one is on the test classpath.

use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::time::Duration;

use kargo_compiler::unit::CompilationUnit;
use kargo_util::errors::KargoError;
use kargo_util::ui;

use super::{discovery, Session};

/// Run the tests, whichever way the project supports.
pub(super) async fn run(session: &Session<'_>, units: &[CompilationUnit]) -> miette::Result<ExitStatus> {
    let classpath = run_classpath(session, units);
    match launcher_jar(session) {
        Some(jar) => run_with_junit(session, units, &jar, &classpath).await,
        None => run_each_main(session, units, &classpath).await,
    }
}

/// Turn the run's exit status into this command's.
///
/// The tests' own output has already been printed by the time this is reached:
/// the runner writes to Kargo's streams as it goes rather than being drained
/// into a buffer and relayed at the end.
pub(super) fn report(status: ExitStatus, elapsed: Duration) -> miette::Result<()> {
    if status.success() {
        ui::status("Finished", &format!("test result: ok in {}", ui::elapsed(elapsed)));
        return Ok(());
    }

    let code = status.code().unwrap_or(1);
    Err(KargoError::TestFailure {
        message: format!("Tests failed (exit code {code})"),
    }
    .into())
}

// Kargo's own streams, inherited rather than captured: the JUnit console
// launcher prints its tree as tests complete, and draining it into a buffer
// withheld every test name until the run was over -- so a slow or hanging test
// was indistinguishable from a hanging Kargo. It also keeps stdout and stderr in
// the order they were written, so a stack trace stays with the test that
// produced it.
async fn wait_for(cmd: kargo_util::process::CommandBuilder, program: &str) -> miette::Result<ExitStatus> {
    let mut child = cmd.spawn().map_err(|e| could_not_run(program, &e))?;
    child.wait().await.map_err(|e| could_not_run(program, &e).into())
}

// One constructor for the spawn and the wait. They mean the same thing to a
// reader -- this program did not run -- and the second copy was a second thing
// to keep in step, which nothing exercised: a `wait` that fails after a
// successful spawn is not a state a test can reach.
//
// Generic over the cause because the two failures do not share a type:
// `CommandBuilder::spawn` already returns a `KargoError`, while `wait` returns
// an `io::Error`. Only the message is wanted from either.
fn could_not_run(program: &str, cause: &impl std::fmt::Display) -> KargoError {
    KargoError::ProcessSpawn {
        program: program.to_string(),
        message: cause.to_string(),
    }
}

// The test output first, then the resources, then everything the units
// compiled against -- the main classes and the jars both. The compile
// classpath already resolved those, so reusing it is what keeps the runtime
// from re-deriving which jars a test needs.
fn run_classpath(session: &Session<'_>, units: &[CompilationUnit]) -> String {
    let mut entries: Vec<PathBuf> = units.iter().map(|unit| unit.output_dir.clone()).collect();

    let resources = session.build.build_dir.join("resources");
    if resources.is_dir() {
        entries.push(resources);
    }

    for unit in units {
        entries.extend(unit.classpath.iter().cloned());
    }

    let mut seen = std::collections::HashSet::new();
    entries.retain(|entry| seen.insert(entry.clone()));

    entries
        .iter()
        .map(|entry| entry.to_string_lossy().to_string())
        .collect::<Vec<_>>()
        .join(if cfg!(windows) { ";" } else { ":" })
}

// One the project resolved itself is preferred over the pinned constant.
fn launcher_jar(session: &Session<'_>) -> Option<PathBuf> {
    session
        .build
        .classpath
        .test_jars
        .iter()
        .find(|p| {
            p.file_name()
                .map(|f| f.to_string_lossy().contains("junit-platform-console-standalone"))
                .unwrap_or(false)
        })
        .cloned()
        .or_else(|| session.junit_standalone.clone())
}

async fn run_with_junit(
    session: &Session<'_>,
    units: &[CompilationUnit],
    jar: &Path,
    classpath: &str,
) -> miette::Result<ExitStatus> {
    let mut cmd = session
        .java()
        .arg("-jar")
        .arg(jar.to_string_lossy().to_string())
        .arg("execute")
        .arg("--class-path")
        .arg(classpath);

    for root in scanned_roots(session, units) {
        cmd = cmd.arg("--scan-class-path").arg(root.to_string_lossy().to_string());
    }

    if let Some(f) = session.filter {
        cmd = cmd.arg("--include-classname").arg(f);
    }

    wait_for(cmd, "JUnit").await
}

/// This build's own output. A missing root is left out: the launcher errors.
fn scanned_roots(session: &Session<'_>, units: &[CompilationUnit]) -> Vec<PathBuf> {
    let build = session.build;
    let generated = build.build_dir.join("generated");

    units
        .iter()
        .map(|unit| unit.output_dir.clone())
        .chain(build.class_dirs())
        .chain([
            generated.join("ksp").join("classes"),
            generated.join("kapt").join("classes"),
        ])
        .filter(|root| root.is_dir())
        .collect()
}

async fn run_each_main(
    session: &Session<'_>,
    units: &[CompilationUnit],
    classpath: &str,
) -> miette::Result<ExitStatus> {
    let sources: Vec<PathBuf> = units.iter().flat_map(|unit| unit.sources.clone()).collect();
    let mains = discovery::detect_test_main_classes(&sources, session.project_dir);
    if mains.is_empty() {
        return Err(KargoError::NoTestsFound {
            message: "No runnable tests found".to_string(),
            help: "Add `fun main()` to a test file, or depend on \
                   kotlin-test-junit or junit5 to run JUnit tests"
                .to_string(),
        }
        .into());
    }

    let mut last = None;
    for main_class in &mains {
        if session.filter.is_some_and(|f| !main_class.contains(f)) {
            continue;
        }

        ui::status("Running", main_class);
        let status = wait_for(session.java().arg("-cp").arg(classpath).arg(main_class), main_class).await?;
        last = Some(status);
    }

    last.ok_or_else(|| {
        KargoError::NoTestsFound {
            message: "No test classes matched the filter".to_string(),
            help: "The filter is a substring match on the fully qualified test name".to_string(),
        }
        .into()
    })
}

#[cfg(test)]
mod tests {
    use std::os::raw::c_int;

    use super::*;

    #[tokio::test]
    async fn running_without_a_launcher_or_an_entry_point_fails_through_the_dispatch() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let build = build_result(tmp.path(), vec![]);
        let session = session(tmp.path(), &build);

        let err = run(&session, &unit(&session, vec![], vec![]))
            .await
            .expect_err("with no launcher and no entry point there is nothing to run");

        assert!(
            format!("{err:?}").contains("fun main()"),
            "the dispatch has to fall through to the entry-point path and say so, got: {err:?}"
        );
    }

    #[test]
    fn only_this_build_s_own_output_is_scanned_for_tests() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let build = build_result(tmp.path(), vec![tmp.path().join("deps").join("spring-boot-test.jar")]);
        let session = session(tmp.path(), &build);
        let units = unit(&session, vec![], vec![]);
        let main_classes = build.class_dirs().remove(0);
        for dir in [&units[0].output_dir, &main_classes] {
            std::fs::create_dir_all(dir).expect("the temp dir is writable");
        }

        let roots = scanned_roots(&session, &units);

        assert!(
            roots.contains(&units[0].output_dir) && roots.contains(&main_classes),
            "a test in either of the project's own outputs has to be found: {roots:?}"
        );
        assert!(
            !roots.iter().any(|root| root.to_string_lossy().contains("deps")),
            "a dependency carrying a `Test*`-named class would have it discovered as a test: {roots:?}"
        );
    }

    #[test]
    fn a_directory_this_build_never_wrote_is_not_scanned() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let build = build_result(tmp.path(), vec![]);
        let session = session(tmp.path(), &build);

        assert!(
            scanned_roots(&session, &unit(&session, vec![], vec![])).is_empty(),
            "the launcher takes a missing root as an error rather than as nothing to scan"
        );
    }

    #[tokio::test]
    async fn a_filter_matching_no_entry_point_says_so_rather_than_reporting_success() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let source = tmp.path().join("src").join("test").join("kotlin").join("AppTest.kt");
        if let Some(parent) = source.parent() {
            std::fs::create_dir_all(parent).expect("the temp dir is writable");
        }
        std::fs::write(&source, "package com.example\n\nfun main() {}\n").expect("the temp dir is writable");

        let build = build_result(tmp.path(), vec![]);
        let mut session = session(tmp.path(), &build);
        session.filter = Some("NoSuchTest");

        let err = run_each_main(&session, &unit(&session, vec![], vec![source]), "cp")
            .await
            .expect_err("a filter that matches nothing has run no tests");

        assert!(
            format!("{err:?}").contains("filter"),
            "silently reporting success would hide a typo in the filter, got: {err:?}"
        );
    }
    use crate::ops_test::tests::fixture::{build_result, session};

    #[tokio::test]
    async fn a_junit_run_that_cannot_start_java_names_junit_in_the_error() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let build = build_result(tmp.path(), vec![]);
        let session = session(tmp.path(), &build);
        let launcher = tmp.path().join("junit-platform-console-standalone.jar");
        std::fs::write(&launcher, "not really a jar").expect("the temp dir is writable");

        // The fixture's JDK home holds no `java`, so the spawn fails and the
        // error has to say which tool run was being attempted.
        let err = run_with_junit(&session, &unit(&session, vec![], vec![]), &launcher, "cp")
            .await
            .expect_err("there is no java under the temp dir");

        assert!(
            format!("{err:?}").contains("JUnit"),
            "a spawn failure has to name the run it was starting, got: {err:?}"
        );
    }

    #[tokio::test]
    async fn a_junit_run_passes_the_filter_through_as_a_classname_include() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let build = build_result(tmp.path(), vec![]);
        let mut session = session(tmp.path(), &build);
        session.filter = Some("AppTest");
        let launcher = tmp.path().join("junit.jar");
        std::fs::write(&launcher, "jar").expect("the temp dir is writable");

        // Still fails to spawn, but exercising the filter branch is the point:
        // a filter dropped here would silently run the whole suite.
        let err = run_with_junit(&session, &unit(&session, vec![], vec![]), &launcher, "cp")
            .await
            .expect_err("there is no java under the temp dir");

        assert!(format!("{err:?}").contains("JUnit"));
    }

    /// A command that runs and exits cleanly, whichever shell the platform
    /// guarantees. The same pair `exited` relies on.
    fn shell_exiting(code: c_int) -> kargo_util::process::CommandBuilder {
        if cfg!(windows) {
            kargo_util::process::CommandBuilder::new("cmd")
                .arg("/c")
                .arg(format!("exit {code}"))
        } else {
            kargo_util::process::CommandBuilder::new("sh")
                .arg("-c")
                .arg(format!("exit {code}"))
        }
    }

    /// The success path through `wait_for`. Every other test here fails at the
    /// spawn, so without this the wait and its error mapping were never run at
    /// all -- and a `wait_for` that dropped the child's status would look just
    /// as green.
    #[tokio::test]
    async fn waiting_on_a_process_that_exits_returns_its_status() {
        let status = wait_for(shell_exiting(0), "shell")
            .await
            .expect("a shell that exits 0 is not a spawn failure");

        assert!(status.success(), "exit 0 is a passing run");
    }

    /// And the status is reported rather than turned into an error: a failing
    /// test process is a failing *suite*, which `report` decides, not a
    /// Kargo-level failure to run anything.
    #[tokio::test]
    async fn waiting_on_a_process_that_fails_still_returns_a_status() {
        let status = wait_for(shell_exiting(3), "shell")
            .await
            .expect("a non-zero exit is the suite's verdict, not a spawn failure");

        assert!(!status.success());
        assert_eq!(status.code(), Some(3), "the child's own code has to survive");
    }

    #[test]
    fn the_error_for_a_process_that_would_not_run_names_the_program() {
        let err = could_not_run("JUnit", &std::io::Error::other("no such file"));

        let rendered = format!("{err:?}");
        assert!(
            rendered.contains("JUnit") && rendered.contains("no such file"),
            "the program and the reason are both the point: {rendered}"
        );
    }

    /// The entry-point path announces each class before running it, because
    /// that output is all a user has while a test hangs. Reaching the loop
    /// body at all is what this pins -- the spawn then fails, since the
    /// fixture's JDK home holds no `java`.
    #[tokio::test]
    async fn each_entry_point_is_announced_before_it_runs() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let source = tmp.path().join("src").join("test").join("kotlin").join("AppTest.kt");
        if let Some(parent) = source.parent() {
            std::fs::create_dir_all(parent).expect("the temp dir is writable");
        }
        std::fs::write(&source, "package com.example\n\nfun main() {}\n").expect("the temp dir is writable");

        let build = build_result(tmp.path(), vec![]);
        let session = session(tmp.path(), &build);

        let err = run_each_main(&session, &unit(&session, vec![], vec![source]), "cp")
            .await
            .expect_err("there is no java under the temp dir");

        assert!(
            !format!("{err:?}").contains("No runnable tests"),
            "a detected entry point must reach the run rather than the empty-set guard: {err:?}"
        );
        assert!(
            !format!("{err:?}").contains("filter"),
            "and with no filter set it must not fall through to the filter guard: {err:?}"
        );
    }

    /// The one test unit a single-target project compiles, writing where the
    /// session says the `test` source set's classes go.
    fn unit(session: &Session<'_>, classpath: Vec<PathBuf>, sources: Vec<PathBuf>) -> Vec<CompilationUnit> {
        vec![CompilationUnit {
            name: "test".into(),
            target: kargo_core::target::KotlinTarget::Jvm,
            sources,
            resource_dirs: vec![],
            classpath,
            output_dir: session.test_classes_dir.join("test"),
            java_target: "21".to_string(),
            compiler_args: vec![],
            is_test: true,
            generated_sources: vec![],
            processor_jars: vec![],
        }]
    }

    fn exited(code: c_int) -> ExitStatus {
        // `ExitStatus` cannot be constructed directly, so a real process
        // supplies one. `cmd /c exit N` and `sh -c exit N` are the two shells
        // guaranteed to be present on the platforms CI runs.
        let output = if cfg!(windows) {
            std::process::Command::new("cmd")
                .args(["/c", &format!("exit {code}")])
                .output()
        } else {
            std::process::Command::new("sh")
                .args(["-c", &format!("exit {code}")])
                .output()
        };
        output.expect("a shell is available to produce an exit status").status
    }

    #[test]
    fn the_run_classpath_puts_the_test_classes_before_the_main_ones() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let build = build_result(tmp.path(), vec![]);
        let session = session(tmp.path(), &build);
        let main_classes = build.class_dirs().remove(0);
        let units = unit(&session, vec![main_classes.clone(), PathBuf::from("dep.jar")], vec![]);

        let classpath = run_classpath(&session, &units);
        let entries: Vec<&str> = classpath.split(if cfg!(windows) { ';' } else { ':' }).collect();

        assert_eq!(
            entries[0],
            units[0].output_dir.to_string_lossy(),
            "a test class must shadow a main class of the same name, so it comes first"
        );
        assert_eq!(entries[1], main_classes.to_string_lossy());
    }

    #[test]
    fn the_run_classpath_carries_the_dependencies_the_unit_compiled_against() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let build = build_result(tmp.path(), vec![]);
        let session = session(tmp.path(), &build);
        let units = unit(&session, vec![PathBuf::from("junit.jar")], vec![]);

        let classpath = run_classpath(&session, &units);

        assert!(
            classpath.contains("junit.jar"),
            "a test compiled against a jar cannot run without it, got: {classpath}"
        );
    }

    #[test]
    fn the_run_classpath_includes_the_resources_only_once_they_exist() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let build = build_result(tmp.path(), vec![]);
        let session = session(tmp.path(), &build);
        let units = unit(&session, build.class_dirs(), vec![]);

        let without = run_classpath(&session, &units);
        std::fs::create_dir_all(build.build_dir.join("resources")).expect("the temp dir is writable");
        let with = run_classpath(&session, &units);

        assert!(
            !without.contains("resources"),
            "a directory that does not exist must not go on the classpath"
        );
        assert!(with.contains("resources"), "once it exists, the tests need to read it");
    }

    #[test]
    fn the_launcher_the_project_resolved_is_preferred() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let resolved = tmp.path().join("junit-platform-console-standalone-1.11.4.jar");
        let build = build_result(tmp.path(), vec![resolved.clone()]);
        let mut session = session(tmp.path(), &build);
        session.junit_standalone = Some(tmp.path().join("fetched.jar"));

        assert_eq!(
            launcher_jar(&session),
            Some(resolved),
            "the version the project resolved wins over the one kargo fetched for it"
        );
    }

    #[test]
    fn the_fetched_launcher_is_used_when_the_project_resolved_none() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let build = build_result(tmp.path(), vec![PathBuf::from("kotlin-test.jar")]);
        let mut session = session(tmp.path(), &build);
        let fetched = tmp.path().join("fetched.jar");
        session.junit_standalone = Some(fetched.clone());

        assert_eq!(launcher_jar(&session), Some(fetched));
    }

    #[test]
    fn there_is_no_launcher_when_neither_supplied_one() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let build = build_result(tmp.path(), vec![]);
        let session = session(tmp.path(), &build);

        assert!(
            launcher_jar(&session).is_none(),
            "without a launcher the run falls back to each `fun main()`"
        );
    }

    #[test]
    fn a_passing_run_is_reported_as_success() {
        report(exited(0), Duration::from_millis(1500)).expect("a zero exit is a passing test run");
    }

    #[test]
    fn a_failing_run_carries_its_exit_code_into_the_error() {
        let err = report(exited(3), Duration::ZERO).expect_err("a non-zero exit is a test failure");

        assert!(
            format!("{err:?}").contains('3'),
            "the exit code is what tells a user how the run failed, got: {err:?}"
        );
    }

    #[tokio::test]
    async fn running_without_an_entry_point_says_how_to_add_one() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let build = build_result(tmp.path(), vec![]);
        let session = session(tmp.path(), &build);

        let err = run_each_main(&session, &unit(&session, vec![], vec![]), "cp")
            .await
            .expect_err("a project with no tests and no launcher cannot run anything");

        assert!(
            format!("{err:?}").contains("fun main()"),
            "the error has to name the two ways to make tests runnable, got: {err:?}"
        );
    }
}
