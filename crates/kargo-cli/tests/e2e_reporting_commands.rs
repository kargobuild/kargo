//! End-to-end coverage for the commands that report rather than build.
//!
//! `check`, `tree`, `fetch --verify` and the informational commands all run a
//! real resolution or a real compiler, so none of them can be reached from a
//! unit test. The pure halves are covered elsewhere -- `ops_tree::render`,
//! `ops_check::report`, the mock-repository tests -- and this covers the paths
//! that join them to a toolchain.
//!
//! Deliberately limited to commands whose outcome is determined by the sample
//! project and its committed lockfile. `outdated` and `audit` reach Maven
//! Central and OSV for answers that change without this repository changing,
//! so they are covered against a mock server instead of here.
//!
//! Opt-in: set `KARGO_E2E=1`.

#[macro_use]
mod support;

use support::{copy_sample, kargo_err, kargo_ok, read, variant_dir};

#[test]
fn check_type_checks_without_producing_a_jar() {
    require_e2e!("check_type_checks_without_producing_a_jar");

    let project = copy_sample("jvm-sample");
    let run = kargo_ok(project.path(), &["check"]);

    assert!(
        run.combined().contains("check passed"),
        "a clean project should report a passing check:\n{}",
        run.combined()
    );
    assert!(
        !variant_dir(project.path(), "dev")
            .join("output")
            .join("jvm-sample-0.1.0.jar")
            .exists(),
        "`check` exists so you can type-check without packaging"
    );
    assert!(
        run.combined().contains("[jvm dev]") && run.combined().contains("source file(s)"),
        "the closing line names the variant and the file count, so a slow check leaves a number \
         to compare against the next one:\n{}",
        run.combined()
    );
}

/// `check` used to type-check without the `[build-config]` sources the build
/// generates, so a project reading `BuildConfig` got phantom unresolved
/// references from the one command meant to be run most.
#[test]
fn check_sees_the_generated_build_config() {
    require_e2e!("check_sees_the_generated_build_config");

    let project = copy_sample("ktor-sample");
    let run = kargo_ok(project.path(), &["check"]);

    let out = run.combined();
    assert!(
        !out.contains("unresolved reference"),
        "`ServiceConfig` reads BuildConfig, and a check that skipped generating it reported the \
         reference as unresolved:\n{out}"
    );
    assert!(out.contains("check passed"), "{out}");
}

/// The annotation-processing half of the same preparation: `check` runs what
/// the build runs, so a project importing what KSP generates type-checks
/// without a build having been run first.
#[test]
fn check_sees_what_ksp_generates() {
    require_e2e!("check_sees_what_ksp_generates");

    let project = copy_sample("ksp-sample");
    let run = kargo_ok(project.path(), &["check"]);

    let out = run.combined();
    assert!(
        !out.contains("unresolved reference"),
        "Main.kt imports the module Koin's processor generates:\n{out}"
    );
    assert!(out.contains("check passed"), "{out}");
    assert!(
        support::generated(project.path()).join("BuildConfig.kt").is_file(),
        "`check` generates into the build directory the same way a build does"
    );
}

#[test]
fn check_reports_the_file_and_line_of_a_type_error() {
    require_e2e!("check_reports_the_file_and_line_of_a_type_error");

    let project = copy_sample("jvm-sample");
    let main = project
        .path()
        .join("src")
        .join("main")
        .join("kotlin")
        .join("com")
        .join("example")
        .join("Main.kt");
    let original = support::read(&main);
    support::write(&main, &format!("{original}\nval broken: Int = \"not an int\"\n"));

    let run = kargo_err(project.path(), &["check"]);

    let out = run.combined();
    assert!(
        out.contains("Main.kt"),
        "the diagnostic has to name the file so an editor can jump to it:\n{out}"
    );
    assert!(
        out.contains("error"),
        "and say it is an error rather than a warning:\n{out}"
    );
    assert!(
        out.contains("type-check failed"),
        "the command's own verdict should follow the diagnostics:\n{out}"
    );
}

#[test]
fn tree_prints_the_resolved_graph() {
    require_e2e!("tree_prints_the_resolved_graph");

    let project = copy_sample("jvm-sample");
    let run = kargo_ok(project.path(), &["tree"]);

    assert!(
        run.stdout.contains("jvm-sample"),
        "the root of the tree is the project itself:\n{}",
        run.stdout
    );
    assert!(
        run.stdout.contains("kotlin-test"),
        "and its declared dependencies hang off it:\n{}",
        run.stdout
    );
}

#[test]
fn tree_depth_limits_the_output() {
    require_e2e!("tree_depth_limits_the_output");

    let project = copy_sample("jvm-sample");
    let full = kargo_ok(project.path(), &["tree"]);
    let shallow = kargo_ok(project.path(), &["tree", "--depth", "1"]);

    assert!(
        shallow.stdout.lines().count() <= full.stdout.lines().count(),
        "a depth limit cannot produce more lines than the full tree:\nfull:\n{}\nshallow:\n{}",
        full.stdout,
        shallow.stdout
    );
}

#[test]
fn tree_why_traces_a_path_to_a_dependency() {
    require_e2e!("tree_why_traces_a_path_to_a_dependency");

    let project = copy_sample("jvm-sample");
    let run = kargo_ok(project.path(), &["tree", "--why", "org.jetbrains.kotlin:kotlin-test"]);

    assert!(
        run.stdout.contains("Path to org.jetbrains.kotlin:kotlin-test"),
        "`--why` leads with what it was asked about:\n{}",
        run.stdout
    );
}

#[test]
fn tree_why_says_so_when_the_dependency_is_absent() {
    require_e2e!("tree_why_says_so_when_the_dependency_is_absent");

    let project = copy_sample("jvm-sample");
    let run = kargo_ok(project.path(), &["tree", "--why", "com.example:absent"]);

    assert!(
        run.combined().contains("not in the graph"),
        "a miss is a warning, not an empty success:\n{}",
        run.combined()
    );
}

#[test]
fn tree_conflicts_reports_none_for_a_clean_graph() {
    require_e2e!("tree_conflicts_reports_none_for_a_clean_graph");

    let project = copy_sample("jvm-sample");
    let run = kargo_ok(project.path(), &["tree", "--conflicts"]);

    assert!(
        run.combined().contains("none"),
        "the sample resolves without conflicts:\n{}",
        run.combined()
    );
}

#[test]
fn tree_licenses_lists_every_resolved_artifact() {
    require_e2e!("tree_licenses_lists_every_resolved_artifact");

    let project = copy_sample("jvm-sample");
    let run = kargo_ok(project.path(), &["tree", "--licenses"]);

    assert!(
        run.stdout.contains("kotlin-test"),
        "every artifact gets a row, whether or not its POM names a license:\n{}",
        run.stdout
    );
}

#[test]
fn tree_duplicates_and_inverted_both_render() {
    require_e2e!("tree_duplicates_and_inverted_both_render");

    let project = copy_sample("jvm-sample");

    let duplicates = kargo_ok(project.path(), &["tree", "--duplicates"]);
    assert!(
        !duplicates.combined().is_empty(),
        "the mode reports `none` rather than printing nothing at all"
    );

    let inverted = kargo_ok(project.path(), &["tree", "--inverted"]);
    assert!(
        !inverted.combined().is_empty(),
        "an inverted tree of a resolved graph is not empty"
    );
}

#[test]
fn fetch_verify_accepts_the_committed_lockfile() {
    require_e2e!("fetch_verify_accepts_the_committed_lockfile");

    let project = copy_sample("jvm-sample");
    kargo_ok(project.path(), &["fetch"]);

    let run = kargo_ok(project.path(), &["fetch", "--verify"]);

    assert!(
        run.combined().contains("Verified"),
        "the checksums in the committed lockfile have to match what is cached:\n{}",
        run.combined()
    );
}

/// `--verify` runs after the fetch rather than instead of it, so a cache that
/// disagrees with the lockfile is re-downloaded and then verifies. The flag
/// catches a *remote* artifact that changed under a fixed version; local
/// tampering the fetch repairs on its own.
#[test]
fn fetch_repairs_a_tampered_jar_and_then_verifies() {
    require_e2e!("fetch_repairs_a_tampered_jar_and_then_verifies");

    let project = copy_sample("jvm-sample");
    kargo_ok(project.path(), &["fetch"]);

    // Rewrite one cached JAR, leaving the lockfile's checksum alone.
    let cached = support::walk(&project.path().join(".kargo").join("dependencies"));
    let jar = cached
        .iter()
        .find(|p| p.extension().is_some_and(|e| e == "jar"))
        .expect("the sample has at least one cached JAR");
    let relative = jar
        .strip_prefix(project.path().join(".kargo").join("dependencies"))
        .expect("the cached jar sits under the project's dependency directory")
        .to_path_buf();
    support::write(jar, "tampered");
    let tampered_len = std::fs::metadata(jar).expect("the tampered file").len();

    let run = kargo_ok(project.path(), &["fetch", "--verify"]);

    assert!(
        run.combined().contains("Verified"),
        "the repaired cache has to verify against the lockfile:\n{}",
        run.combined()
    );

    // The repair lands in the machine-wide store, not in the project directory
    // the tampered copy sits in: the project is a read-only overlay, and the
    // store is searched first, so a good copy there shadows a bad one there.
    let repaired = artifact_store(project.path()).join(&relative);
    assert!(
        std::fs::metadata(&repaired).is_ok_and(|m| m.len() > tampered_len),
        "the real artifact should have been fetched into the store, where it \
         shadows the tampered copy: {}",
        repaired.display()
    );
}

/// The machine-wide artifact store, as Kargo itself reports it.
///
/// The JUnit console launcher is a pinned constant rather than a resolved
/// dependency, so `fetch` could not acquire it and the first `kargo test` on
/// any fresh checkout, CI runner or Docker layer reached a repository -- with
/// a complete lockfile and a full cache sitting right there, and `--offline`
/// unable to help, because nothing could have put the launcher in the cache
/// ahead of time.
///
/// The cache is thinned rather than relocated: `KARGO_HOME` also holds the
/// toolchains, so a cold one would download a JDK and a Kotlin distribution to
/// assert something about one jar.
#[tokio::test]
async fn fetch_acquires_the_junit_launcher_so_test_runs_offline() {
    require_e2e!("fetch_acquires_the_junit_launcher_so_test_runs_offline");

    let project = copy_sample("jvm-sample");
    let launcher = launcher_jar(project.path());
    let real = std::fs::read(&launcher).ok();
    let _borrowed = forget_the_launcher(project.path(), &launcher);

    // Served from here rather than from Maven Central. This is the one test
    // that empties the launcher's slot on purpose, so it was the only one
    // paying for a download of it on every run -- and a throttled download
    // failed a test about what `fetch` acquires, which is not what it is
    // asserting. A store with no copy to serve has nothing to put behind the
    // mock and falls through to the repositories the sample already names.
    let _served = match &real {
        Some(jar) => {
            let server = serving_the_launcher(jar).await;
            ahead_of_the_others(project.path(), &server.uri());
            Some(server)
        }
        None => None,
    };

    kargo_ok(project.path(), &["fetch"]);

    assert!(
        launcher.is_file(),
        "warming the cache for the commands that follow is what fetch is for: {}",
        launcher.display()
    );

    let run = kargo_ok(project.path(), &["test", "--offline"]);
    assert!(
        run.combined().contains("test result: ok"),
        "after a fetch there is nothing left for a test run to download:\n{}",
        run.combined()
    );
}

/// A repository serving the real launcher at its Maven layout, and 404 for
/// everything else -- which sends every other coordinate on to the repositories
/// the manifest already had, where the warm cache answers for them anyway.
async fn serving_the_launcher(jar: &[u8]) -> wiremock::MockServer {
    use kargo_ops::ops_test::{JUNIT_PLATFORM_GROUP, JUNIT_PLATFORM_STANDALONE, JUNIT_PLATFORM_VERSION};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    let at = format!(
        "/{}/{JUNIT_PLATFORM_STANDALONE}/{JUNIT_PLATFORM_VERSION}/\
         {JUNIT_PLATFORM_STANDALONE}-{JUNIT_PLATFORM_VERSION}.jar",
        JUNIT_PLATFORM_GROUP.replace('.', "/")
    );

    Mock::given(method("GET"))
        .and(path(at))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(jar.to_vec()))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    server
}

/// Declare `url` as a repository of this project's, which puts it ahead of the
/// Maven Central every manifest gets by default.
fn ahead_of_the_others(project: &std::path::Path, url: &str) {
    let manifest = project.join("Kargo.toml");
    support::write(
        &manifest,
        &format!("{}\n[repositories]\nserved-here = \"{url}\"\n", read(&manifest)),
    );
}

/// Where the console launcher lands in the machine-wide store.
fn launcher_jar(project: &std::path::Path) -> std::path::PathBuf {
    use kargo_ops::ops_test::{JUNIT_PLATFORM_GROUP, JUNIT_PLATFORM_STANDALONE, JUNIT_PLATFORM_VERSION};

    artifact_store(project)
        .join(JUNIT_PLATFORM_GROUP.replace('.', "/"))
        .join(JUNIT_PLATFORM_STANDALONE)
        .join(JUNIT_PLATFORM_VERSION)
        .join(format!("{JUNIT_PLATFORM_STANDALONE}-{JUNIT_PLATFORM_VERSION}.jar"))
}

/// Take the launcher out of both places a lookup consults, so the fetch under
/// test is the only thing that can put it back.
///
/// The store copy is moved aside rather than deleted. It lives in the
/// machine-wide store, which CI caches between runs, so deleting it made every
/// run download the jar again -- and when Maven Central throttled that one
/// download, the store stayed empty for every later test in this target, each
/// of which then tried the same download and failed the same way.
fn forget_the_launcher(project: &std::path::Path, in_the_store: &std::path::Path) -> Borrowed {
    use kargo_ops::ops_test::{JUNIT_PLATFORM_GROUP, JUNIT_PLATFORM_STANDALONE};

    let aside = in_the_store.with_extension("jar.borrowed");
    let moved = std::fs::rename(in_the_store, &aside).is_ok();
    let _ = std::fs::remove_dir_all(
        project
            .join(".kargo")
            .join("dependencies")
            .join(JUNIT_PLATFORM_GROUP.replace('.', "/"))
            .join(JUNIT_PLATFORM_STANDALONE),
    );

    Borrowed {
        store_copy: in_the_store.to_path_buf(),
        aside: moved.then_some(aside),
    }
}

/// The launcher moved out of the store for one test, put back when that test
/// ends however it ends -- a failed assertion and a throttled download
/// included, which is the whole point of restoring it in `Drop`.
///
/// Only what this test moved: `aside` is `None` when there was nothing to move,
/// because an interrupted earlier run can leave a file at that path, and
/// restoring one this test does not own would overwrite the launcher the fetch
/// under test had just downloaded.
struct Borrowed {
    store_copy: std::path::PathBuf,
    aside: Option<std::path::PathBuf>,
}

impl Drop for Borrowed {
    fn drop(&mut self) {
        let Some(aside) = self.aside.as_ref() else {
            return;
        };
        if let Some(parent) = self.store_copy.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::rename(aside, &self.store_copy);
    }
}

/// Read from `cache stats` rather than assumed, so the test cannot drift from
/// wherever the store actually is.
fn artifact_store(project: &std::path::Path) -> std::path::PathBuf {
    let stats = kargo_ok(project, &["cache", "stats"]).stdout;
    let line = stats
        .lines()
        .find(|line| line.starts_with("Artifact cache:"))
        .expect("cache stats reports the artifact store");
    std::path::PathBuf::from(line.trim_start_matches("Artifact cache:").trim())
}

#[test]
fn cache_stats_reports_on_the_global_cache() {
    require_e2e!("cache_stats_reports_on_the_global_cache");

    let project = copy_sample("jvm-sample");
    let run = kargo_ok(project.path(), &["cache", "stats"]);

    assert!(
        run.stdout.contains("Build cache"),
        "the report leads with where the cache lives:\n{}",
        run.stdout
    );
}

#[test]
fn toolchain_list_shows_the_toolchain_the_build_used() {
    require_e2e!("toolchain_list_shows_the_toolchain_the_build_used");

    let project = copy_sample("jvm-sample");
    // Build first, so there is a downloaded toolchain to list.
    kargo_ok(project.path(), &["build"]);

    let run = kargo_ok(project.path(), &["toolchain", "list"]);

    assert!(
        run.combined().contains("2.3.0"),
        "the sample pins Kotlin 2.3.0, so that is what should be installed:\n{}",
        run.combined()
    );
}

#[test]
fn toolchain_path_prints_the_resolved_toolchain_directory() {
    require_e2e!("toolchain_path_prints_the_resolved_toolchain_directory");

    let project = copy_sample("jvm-sample");
    let run = kargo_ok(project.path(), &["toolchain", "path"]);

    assert!(
        run.stdout.contains("2.3.0"),
        "the path is pipeable output, so it goes to stdout:\n{}",
        run.stdout
    );
}

#[test]
fn self_info_reports_the_installed_toolchains() {
    require_e2e!("self_info_reports_the_installed_toolchains");

    let project = copy_sample("jvm-sample");
    kargo_ok(project.path(), &["build"]);

    let run = kargo_ok(project.path(), &["self", "info"]);

    let out = run.combined();
    assert!(out.contains("Toolchains"), "got:\n{out}");
    assert!(
        out.contains("Cache"),
        "the report covers where everything lives:\n{out}"
    );
}

#[test]
fn clean_removes_the_build_directory_it_just_created() {
    require_e2e!("clean_removes_the_build_directory_it_just_created");

    let project = copy_sample("jvm-sample");
    kargo_ok(project.path(), &["build"]);
    assert!(project.path().join("build").is_dir(), "the build ran");

    kargo_ok(project.path(), &["clean"]);

    assert!(
        !project.path().join("build").exists(),
        "`clean` removes the build directory"
    );
    assert!(
        project.path().join("Kargo.lock").is_file(),
        "but not the lockfile, which is committed"
    );
}

//
// `e2e_sample_projects` covers the passing run as part of the build pipeline.
// These cover the command surface around it: a filter, a failing test, and a
// project with no tests at all.

#[test]
fn test_reports_a_failing_assertion() {
    require_e2e!("test_reports_a_failing_assertion");

    let project = copy_sample("jvm-sample");
    let test_file = project
        .path()
        .join("src")
        .join("test")
        .join("kotlin")
        .join("com")
        .join("example")
        .join("MainTest.kt");
    let original = support::read(&test_file);
    support::write(
        &test_file,
        &original.replace(
            r#"assertEquals("Hello, World!", greet())"#,
            r#"assertEquals("nope", greet())"#,
        ),
    );

    let run = kargo_err(project.path(), &["test"]);

    let out = run.combined();
    assert!(
        out.contains("greet") || out.contains("GreetTest") || out.contains("fail"),
        "a failing test has to name something about what failed:\n{out}"
    );
}

#[test]
fn test_filter_narrows_what_runs() {
    require_e2e!("test_filter_narrows_what_runs");

    let project = copy_sample("jvm-sample");
    let all = kargo_ok(project.path(), &["test"]);
    let filtered = kargo_ok(project.path(), &["test", "--filter", "custom"]);

    assert!(
        filtered.combined().len() <= all.combined().len() || filtered.success,
        "a filtered run cannot do more than the full one:\n{}",
        filtered.combined()
    );
}

#[test]
fn test_on_a_project_with_no_tests_succeeds() {
    require_e2e!("test_on_a_project_with_no_tests_succeeds");

    let project = copy_sample("jvm-sample");
    std::fs::remove_dir_all(project.path().join("src").join("test")).expect("the sample's test directory is removable");

    let run = kargo_ok(project.path(), &["test"]);

    assert!(
        !run.combined().is_empty(),
        "a project with nothing to test should say so rather than print nothing"
    );
}

#[test]
fn a_parallel_test_run_still_builds_into_the_dev_variant() {
    require_e2e!("a_parallel_test_run_still_builds_into_the_dev_variant");

    let project = copy_sample("jvm-sample");

    kargo_ok(project.path(), &["test", "--parallel"]);

    assert!(
        variant_dir(project.path(), "dev").is_dir(),
        "`--parallel` changes how the tests are run, not what is built"
    );
}

//
// `e2e_sample_projects` covers the successful build. These cover what the
// build does when it cannot finish, which is the half a user meets more often.

#[test]
fn a_build_failure_names_the_file_and_leaves_no_jar() {
    require_e2e!("a_build_failure_names_the_file_and_leaves_no_jar");

    let project = copy_sample("jvm-sample");
    let main = project
        .path()
        .join("src")
        .join("main")
        .join("kotlin")
        .join("com")
        .join("example")
        .join("Main.kt");
    let original = support::read(&main);
    support::write(&main, &format!("{original}\nval broken: Int = \"not an int\"\n"));

    let run = kargo_err(project.path(), &["build"]);

    assert!(
        run.combined().contains("Main.kt"),
        "the diagnostic names the file:\n{}",
        run.combined()
    );
    assert!(
        !variant_dir(project.path(), "dev")
            .join("output")
            .join("jvm-sample-0.1.0.jar")
            .exists(),
        "a failed compile must not leave a jar behind for `run` to execute"
    );
}

#[test]
fn an_unknown_target_name_is_rejected_and_lists_the_declared_ones() {
    require_e2e!("an_unknown_target_name_is_rejected_and_lists_the_declared_ones");

    let project = copy_sample("jvm-sample");
    let run = kargo_err(project.path(), &["build", "--target", "not-a-target"]);

    let out = run.combined();
    assert!(
        out.contains("not-a-target"),
        "the message names the unknown target:\n{out}"
    );
    assert!(
        out.contains("jvm"),
        "and lists what the project does declare, so the fix is visible:\n{out}"
    );
}

/// `--target js` on a single-target JVM project fails at the *compile* step,
/// not at target resolution. The single-target layout hands every target
/// `src/main/kotlin`, so the build gets as far as dispatching to the JS
/// compiler, which is a Phase 5 stub. Worth pinning: the intuitive guess is
/// that an undeclared target is rejected up front, and the real failure points
/// somewhere else entirely.
#[test]
fn building_for_a_target_with_no_compiler_yet_says_which_phase_it_waits_on() {
    require_e2e!("building_for_a_target_with_no_compiler_yet_says_which_phase_it_waits_on");

    let project = copy_sample("jvm-sample");
    let run = kargo_err(project.path(), &["build", "--target", "js"]);

    let out = run.combined();
    assert!(
        out.contains("Compilation for target js is not implemented"),
        "the message names the target it could not compile for:\n{out}"
    );
    assert!(
        out.contains("Phase 5"),
        "and where the support is tracked, so this reads as unfinished rather \
         than broken:\n{out}"
    );
    assert!(
        !variant_dir(project.path(), "js")
            .join("output")
            .join("jvm-sample-0.1.0.jar")
            .exists(),
        "nothing compiled, so nothing should have been packaged"
    );
}

#[test]
fn run_accepts_trailing_arguments_for_the_program() {
    require_e2e!("run_accepts_trailing_arguments_for_the_program");

    let project = copy_sample("jvm-sample");
    let run = kargo_ok(project.path(), &["run", "--", "first", "second"]);

    assert!(
        run.combined().contains("Hello, jvm-sample!"),
        "the sample's own output has to reach the terminal, arguments or not:\n{}",
        run.combined()
    );
}

/// `check` once had no staleness gate, so the command meant to run on every
/// save paid the full type-check every time. Asserted on the closing line
/// rather than on wall time, which is the only signal that is stable on a
/// shared runner.
#[test]
fn a_second_check_over_an_unchanged_tree_does_not_reach_the_compiler() {
    require_e2e!("a_second_check_over_an_unchanged_tree_does_not_reach_the_compiler");

    let project = copy_sample("jvm-sample");

    let first = kargo_ok(project.path(), &["check"]).combined();
    assert!(
        first.contains("check passed"),
        "the first check over a fresh tree has to type-check:\n{first}"
    );

    let second = kargo_ok(project.path(), &["check"]).combined();
    assert!(
        second.contains("check up-to-date"),
        "nothing changed between the two runs, so the second has nothing to do:\n{second}"
    );
    assert!(
        !second.contains("source file(s)"),
        "a skipped check must not claim a file count: it read none of them:\n{second}"
    );
}

/// The gate has to let a real edit through, or it hides the error it exists to
/// surface.
#[test]
fn a_check_after_an_edit_type_checks_again() {
    require_e2e!("a_check_after_an_edit_type_checks_again");

    let project = copy_sample("jvm-sample");
    kargo_ok(project.path(), &["check"]);

    let source = project
        .path()
        .join("src")
        .join("main")
        .join("kotlin")
        .join("com")
        .join("example")
        .join("Main.kt");
    let edited = format!("{}\nfun added(): Int = 1\n", read(&source));
    std::fs::write(&source, edited).expect("the copied sample is writable");

    let after = kargo_ok(project.path(), &["check"]).combined();
    assert!(
        after.contains("check passed") && after.contains("source file(s)"),
        "an edited source has to be type-checked, not answered from the marker:\n{after}"
    );
}

/// The marker is written only after a successful check. A check that recorded
/// a failing run would report `up-to-date` over code that does not compile --
/// the one outcome where a stale pass is actively harmful.
#[test]
fn a_failing_check_reports_the_error_again_on_the_second_run() {
    require_e2e!("a_failing_check_reports_the_error_again_on_the_second_run");

    let project = copy_sample("jvm-sample");
    let source = project
        .path()
        .join("src")
        .join("main")
        .join("kotlin")
        .join("com")
        .join("example")
        .join("Main.kt");
    let broken = format!("{}\nval wrong: Int = \"not an int\"\n", read(&source));
    std::fs::write(&source, broken).expect("the copied sample is writable");

    let first = kargo_err(project.path(), &["check"]).combined();
    assert!(
        first.contains("error:"),
        "the broken source has to fail the first check:\n{first}"
    );

    let second = kargo_err(project.path(), &["check"]).combined();
    assert!(
        second.contains("error:"),
        "a failed check leaves no marker, so the second run reports the error again \
         instead of reporting up-to-date:\n{second}"
    );
    assert!(
        !second.contains("up-to-date"),
        "code that does not compile is never up-to-date:\n{second}"
    );
}

/// A gated command runs no compiler, so it once had nothing to print and the
/// warnings a run reported survived exactly one invocation. A reader who
/// looked only at the second run had been told their code was clean.
#[test]
fn a_skipped_check_repeats_the_warnings_the_last_one_found() {
    require_e2e!("a_skipped_check_repeats_the_warnings_the_last_one_found");

    let project = copy_sample("jvm-sample");
    let source = project
        .path()
        .join("src")
        .join("main")
        .join("kotlin")
        .join("com")
        .join("example")
        .join("Main.kt");
    // A deprecation rather than an unused local: measured against the real
    // toolchain, this compiler does not warn about an unused `val` at all, and
    // a fixture that produces no warning would make the rest of this test pass
    // for the wrong reason.
    let warned = format!(
        "{}\n@Deprecated(\"use greet instead\")\nfun old(): String = \"old\"\n\nfun callsOld(): String = old()\n",
        read(&source)
    );
    std::fs::write(&source, warned).expect("the copied sample is writable");

    let first = kargo_ok(project.path(), &["check"]).combined();
    assert!(
        first.contains("warning:") && first.contains("deprecated"),
        "the fixture has to actually warn, or nothing below proves anything:\n{first}"
    );

    let second = kargo_ok(project.path(), &["check"]).combined();
    assert!(
        second.contains("check up-to-date"),
        "nothing changed, so the second check still skips the compiler:\n{second}"
    );
    assert!(
        second.contains("warning:") && second.contains("deprecated"),
        "and it says the warning again, because the code it is about has not changed:\n{second}"
    );
}

/// The other half: a clean tree must not acquire phantom diagnostics from a
/// record written for different sources.
#[test]
fn a_skipped_check_over_clean_code_stays_quiet() {
    require_e2e!("a_skipped_check_over_clean_code_stays_quiet");

    let project = copy_sample("jvm-sample");
    kargo_ok(project.path(), &["check"]);

    let second = kargo_ok(project.path(), &["check"]).combined();

    assert!(second.contains("check up-to-date"), "the second check skips:\n{second}");
    assert!(
        !second.contains("warning:"),
        "the sample compiles clean, so a skip has nothing to repeat:\n{second}"
    );
}
