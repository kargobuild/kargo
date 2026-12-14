//! End-to-end builds of the sample projects in `tests/projects/`.
//!
//! `kargo build` on a real project is the thing users actually do, and nothing
//! else in the suite covers it: every other target either parses manifests or
//! drives the CLI against a scratch directory with no sources to compile.
//! These tests resolve from Maven Central, download a Kotlin toolchain, run
//! the compiler, and then look at what landed on disk — the artifacts, the
//! lockfile, the program's own output.
//!
//! That makes them opt-in, like the annotation-processing suite next door: set
//! `KARGO_E2E=1` to run them, and `cargo test` otherwise skips them with a
//! note. CI runs them on one leg (see the `e2e` job in `.github/workflows/ci.yml`).
//!
//! Annotation processing has its own target, `e2e_annotation_processing`. This
//! one stays on the plain build path, plus the KSP sample's run and test, so a
//! failure here points at the build pipeline rather than at a processor.

#[macro_use]
mod support;

use support::{
    appears_while_running, copy_sample, generated, jar_entries, jar_entry_text, kargo_err, kargo_in, kargo_ok,
    kargo_spawn, lockfile_text, port_is_free, read, samples_dir, stop_politely, variant_dir, walk, write,
};

/// Every sample under `tests/projects/`. The lockfile check covers all of
/// them; the build checks pick the ones that are not already built by
/// `e2e_annotation_processing`.
const SAMPLES: [&str; 6] = [
    "jvm-sample",
    "kmp-sample",
    "ksp-sample",
    "kapt-sample",
    "ktor-sample",
    "mixed-ap-sample",
];

/// The ports the sample service is told to bind, one per test so a session
/// that outlives its test cannot be mistaken for the next one's. Named because
/// the orphan checks ask whether they were released once Kargo stopped.
const RUN_PORT: u16 = 18087;
const WATCH_PORT: u16 = 18088;

#[test]
fn jvm_sample_builds_runs_and_tests() {
    require_e2e!("jvm_sample_builds_runs_and_tests");
    let project = copy_sample("jvm-sample");
    let dir = project.path();

    let build = kargo_ok(dir, &["build"]);
    assert!(
        build.combined().contains("jvm-sample-0.1.0.jar"),
        "the build did not name the jar it wrote:\n{}",
        build.combined()
    );

    let jar = variant_dir(dir, "dev").join("output").join("jvm-sample-0.1.0.jar");
    assert!(jar.is_file(), "no jar at {}", jar.display());

    // The jar is the deliverable, so assert on its contents rather than on the
    // loose class files: compiled code, the resource directory, and a manifest
    // naming the entry point, which is what makes it runnable.
    let entries = jar_entries(&jar);
    for expected in [
        "com/example/MainKt.class",
        "com/example/BuildConfig.class",
        "application.properties",
    ] {
        assert!(
            entries.iter().any(|e| e == expected),
            "jar is missing {expected}, has: {entries:?}"
        );
    }
    let manifest = jar_entry_text(&jar, "META-INF/MANIFEST.MF");
    assert!(
        manifest.contains("Main-Class: com.example.MainKt"),
        "the jar manifest does not name the entry point:\n{manifest}"
    );

    let run = kargo_ok(dir, &["run"]);
    assert!(
        run.stdout.contains("Hello, jvm-sample!"),
        "the program did not print its greeting:\n{}",
        run.stdout
    );

    let test = kargo_ok(dir, &["test"]);
    let output = test.combined();
    assert!(
        output.contains("3 tests successful"),
        "the sample's three tests did not all run:\n{output}"
    );
    assert!(output.contains("0 tests failed"), "a sample test failed:\n{output}");
}

#[test]
fn kmp_sample_compiles_one_unit_per_source_set() {
    require_e2e!("kmp_sample_compiles_one_unit_per_source_set");
    let project = copy_sample("kmp-sample");
    let dir = project.path();

    let build = kargo_ok(dir, &["build"]);
    let classes = variant_dir(dir, "dev").join("classes");
    for (set, class) in [
        ("commonMain", "GreetingKt.class"),
        ("extraMain", "ExtraKt.class"),
        ("legacyMain", "LegacyKt.class"),
        ("jvmMain", "MainKt.class"),
    ] {
        let compiled = classes.join(set).join("com").join("example").join(class);
        assert!(
            compiled.is_file(),
            "{set} did not compile to its own directory; {} is missing:\n{}",
            compiled.display(),
            build.combined()
        );
    }

    // A build of more than one unit names each as it starts it, which is the
    // only sign on the stream that it planned from the graph rather than
    // walking a list -- and `extraMain` is the unit nothing orders against
    // `legacyMain`, so the two are what the queue has to overlap.
    for set in ["commonMain", "extraMain", "legacyMain", "jvmMain"] {
        assert!(
            build.combined().contains(&format!("Compiling {set} (")),
            "the build did not report starting {set}:\n{}",
            build.combined()
        );
    }

    // `salutation()` is `internal` in commonMain and called from every set
    // below it, and `relocated()` is `internal` in legacyMain and called from
    // jvmMain. Separate compiler invocations hide those without
    // `-Xfriend-paths`, and they would disagree about the mangled names if the
    // units did not share a module name, so running the program proves both.
    let run = kargo_ok(dir, &["run"]);
    for line in [
        "Hello, kmp-sample!",
        "Hello from JVM",
        "Hello from a declared source root",
    ] {
        assert!(
            run.stdout.contains(line),
            "the program did not print {line:?}; every source set in the chain has to reach it:\n{}",
            run.stdout
        );
    }

    let test = kargo_ok(dir, &["test"]);
    let output = test.combined();
    assert!(
        output.contains("5 tests successful"),
        "the tests from both test source sets did not all run:\n{output}"
    );
    assert!(output.contains("0 tests failed"), "a sample test failed:\n{output}");
}

#[test]
fn the_kmp_samples_jar_holds_every_unit_and_the_staged_resources() {
    require_e2e!("the_kmp_samples_jar_holds_every_unit_and_the_staged_resources");
    let project = copy_sample("kmp-sample");
    let dir = project.path();

    kargo_ok(dir, &["build"]);

    // One jar, out of four units that each wrote to their own directory.
    let jar = variant_dir(dir, "dev").join("output").join("kmp-sample-0.1.0.jar");
    let entries = jar_entries(&jar);
    for expected in [
        "com/example/GreetingKt.class",
        "com/example/ExtraKt.class",
        "com/example/LegacyKt.class",
        "com/example/MainKt.class",
        "application.properties",
        "common.properties",
        "jvm.properties",
    ] {
        assert!(
            entries.iter().any(|e| e == expected),
            "jar is missing {expected}, has: {entries:?}"
        );
    }

    // Both sets stage a file of this name, so the more specific one replaces
    // the other -- a collision is resolved per file, not per key.
    let staged = jar_entry_text(&jar, "application.properties");
    assert!(
        staged.contains("owner=jvmMain"),
        "the more specific source set has to win a name collision:\n{staged}"
    );
    assert!(
        jar_entry_text(&jar, "common.properties").contains("owner=commonMain"),
        "a file only the shared set owns still belongs in the jar, or staging is a replacement \
         rather than a merge"
    );
}

#[test]
fn editing_one_source_set_leaves_the_others_cache_entry_alone() {
    require_e2e!("editing_one_source_set_leaves_the_others_cache_entry_alone");
    let project = copy_sample("kmp-sample");
    let dir = project.path();

    kargo_ok(dir, &["build"]);
    let again = kargo_ok(dir, &["build", "-v"]);
    for set in ["commonMain", "extraMain", "legacyMain", "jvmMain"] {
        assert!(
            again.combined().contains(&format!("{set}: up-to-date")),
            "a second build of an unchanged project recompiled {set}:\n{}",
            again.combined()
        );
    }

    // Only the leaf moves. The point of a unit per source set is that the ones
    // above it stay current, which a flattened unit could not express.
    let main = dir
        .join("src")
        .join("jvmMain")
        .join("kotlin")
        .join("com")
        .join("example")
        .join("Main.kt");
    write(&main, &read(&main).replace("from JVM", "from the JVM"));

    let after_edit = kargo_ok(dir, &["build", "-v"]);
    for untouched in ["commonMain", "extraMain", "legacyMain"] {
        assert!(
            after_edit.combined().contains(&format!("{untouched}: up-to-date")),
            "editing jvmMain invalidated {untouched}'s cache entry:\n{}",
            after_edit.combined()
        );
    }
    assert!(
        !after_edit.combined().contains("jvmMain: up-to-date"),
        "the edited source set was served from the build cache:\n{}",
        after_edit.combined()
    );

    let run = kargo_ok(dir, &["run"]);
    assert!(
        run.stdout.contains("Hello from the JVM"),
        "the rebuilt program still prints the old line:\n{}",
        run.stdout
    );
}

#[test]
fn rebuilding_an_untouched_project_recompiles_nothing() {
    require_e2e!("rebuilding_an_untouched_project_recompiles_nothing");
    let project = copy_sample("jvm-sample");
    let dir = project.path();

    kargo_ok(dir, &["build"]);

    let again = kargo_ok(dir, &["build"]);
    assert!(
        again.combined().contains("up-to-date"),
        "a second build of an unchanged project recompiled:\n{}",
        again.combined()
    );

    // Editing a source has to defeat that: a fingerprint that never
    // invalidates is indistinguishable from a working cache until it ships.
    let main = dir
        .join("src")
        .join("main")
        .join("kotlin")
        .join("com")
        .join("example")
        .join("Main.kt");
    let edited = read(&main).replace("jvm-sample", "rebuilt-sample");
    write(&main, &edited);

    let after_edit = kargo_ok(dir, &["build"]);
    assert!(
        !after_edit.combined().contains("up-to-date"),
        "an edited source was served from the build cache:\n{}",
        after_edit.combined()
    );
    let run = kargo_ok(dir, &["run"]);
    assert!(
        run.stdout.contains("Hello, rebuilt-sample!"),
        "the rebuilt program still prints the old greeting:\n{}",
        run.stdout
    );
}

#[test]
fn a_resource_only_edit_reaches_the_jar() {
    require_e2e!("a_resource_only_edit_reaches_the_jar");
    let project = copy_sample("jvm-sample");
    let dir = project.path();

    kargo_ok(dir, &["build"]);
    let jar = variant_dir(dir, "dev").join("output").join("jvm-sample-0.1.0.jar");
    assert!(
        jar_entry_text(&jar, "application.properties").contains("app.name=jvm-sample"),
        "the first build packaged something other than the sample's own resource:\n{}",
        jar_entry_text(&jar, "application.properties")
    );

    // No Kotlin file is touched, so nothing recompiles and the jar step is the
    // only one that can notice. `kargo run` and `kargo test` read
    // the staged copy rather than the jar, which is what made the stale jar
    // invisible from inside the project.
    let resource = dir
        .join("src")
        .join("main")
        .join("resources")
        .join("application.properties");
    write(&resource, &read(&resource).replace("jvm-sample", "repackaged-sample"));

    let rebuild = kargo_ok(dir, &["build"]);

    assert!(
        jar_entry_text(&jar, "application.properties").contains("app.name=repackaged-sample"),
        "the jar still carries the resource from before the edit:\n{}",
        jar_entry_text(&jar, "application.properties")
    );
    assert!(
        rebuild.combined().contains("up-to-date"),
        "a resource edit has to repackage without recompiling the source set:\n{}",
        rebuild.combined()
    );
}

#[test]
fn a_release_build_lands_beside_the_dev_build() {
    require_e2e!("a_release_build_lands_beside_the_dev_build");
    let project = copy_sample("jvm-sample");
    let dir = project.path();

    kargo_ok(dir, &["build"]);
    kargo_ok(dir, &["build", "--release"]);

    for profile in ["dev", "release"] {
        let jar = variant_dir(dir, profile).join("output").join("jvm-sample-0.1.0.jar");
        assert!(jar.is_file(), "the {profile} jar is missing at {}", jar.display());
    }

    // `clean` with no variant takes the whole tree, including both profiles.
    kargo_ok(dir, &["clean"]);
    assert!(!dir.join("build").exists(), "clean left the build directory behind");
}

#[test]
fn ksp_sample_builds_runs_and_tests_against_the_generated_module() {
    require_e2e!("ksp_sample_builds_runs_and_tests_against_the_generated_module");
    let project = copy_sample("ksp-sample");
    let dir = project.path();

    kargo_ok(dir, &["build"]);

    // Koin's processor writes the module Main.kt imports, so a build that
    // produced no Kotlin here cannot have produced a working program either.
    let ksp_kotlin = generated(dir).join("ksp").join("kotlin");
    let generated_kotlin: Vec<_> = walk(&ksp_kotlin)
        .into_iter()
        .filter(|p| p.extension().is_some_and(|ext| ext == "kt"))
        .collect();
    assert!(
        !generated_kotlin.is_empty(),
        "KSP generated nothing into {}",
        ksp_kotlin.display()
    );

    // And the generated Kotlin has to reach the compiler, not just the disk.
    let compiled_generated: Vec<_> = walk(
        &variant_dir(dir, "dev")
            .join("classes")
            .join("main")
            .join("org")
            .join("koin")
            .join("ksp")
            .join("generated"),
    );
    assert!(
        !compiled_generated.is_empty(),
        "the generated Koin module was written but never compiled"
    );

    // The GitHub search in `main` is allowed to fail — it is unauthenticated
    // and rate-limited, and the program catches that itself — so assert on the
    // header, which only prints once Koin has resolved AppConfig through the
    // generated module.
    let run = kargo_ok(dir, &["run"]);
    assert!(
        run.stdout.contains("=== ksp-sample v0.1.0 ==="),
        "the program did not start up against the generated module:\n{}",
        run.stdout
    );

    let test = kargo_ok(dir, &["test"]);
    let output = test.combined();
    assert!(output.contains("0 tests failed"), "a sample test failed:\n{output}");
    assert!(
        output.contains("3 tests successful"),
        "the sample's three tests did not all run:\n{output}"
    );
}

#[test]
fn a_failing_build_on_the_backend_prints_the_error_and_nothing_above_it() {
    require_e2e!("a_failing_build_on_the_backend_prints_the_error_and_nothing_above_it");
    let project = copy_sample("ktor-sample");
    let dir = project.path();

    let source = dir
        .join("src")
        .join("main")
        .join("kotlin")
        .join("com")
        .join("example")
        .join("SelfCheck.kt");
    let broken = format!(
        "{}\nprivate fun needsAnArgument(x: Int) = x\nprivate val missingIt = needsAnArgument()\n",
        read(&source)
    );
    write(&source, &broken);

    let failed = kargo_err(dir, &["build"]);
    let output = failed.combined();

    assert!(
        variant_dir(dir, "dev").join("bta-main-spec.txt").is_file(),
        "the backend never ran, so this output says nothing about it:\n{output}"
    );
    assert!(
        output.contains("No value passed for parameter 'x'"),
        "the compiler's error is the whole reason the diagnostics are printed:\n{output}"
    );
    assert!(
        !output.contains("in the Kotlin home directory"),
        "Kargo supplies the stdlib itself, so nothing should be searching a Kotlin home:\n{output}"
    );

    let ahead: Vec<&str> = output
        .lines()
        .take_while(|line| !line.contains("error:"))
        .filter(|line| line.contains("warning:"))
        .collect();
    assert!(
        ahead.is_empty(),
        "these were printed above the error the user is looking for: {ahead:?}"
    );
}

const REFLECTING_SOURCE: &str = "package com.example

import kotlin.reflect.full.memberProperties

private data class Probe(val reflected: String)

fun reflectedNames(): List<String> = Probe(\"x\")::class.memberProperties.map { it.name }
";

fn reflecting_source(project: &std::path::Path) -> std::path::PathBuf {
    project
        .join("src")
        .join("main")
        .join("kotlin")
        .join("com")
        .join("example")
        .join("Reflecting.kt")
}

fn scaffolded_on_the_default_kotlin(name: &str) -> (tempfile::TempDir, std::path::PathBuf) {
    let tmp = tempfile::TempDir::new().expect("a temp dir is available");
    kargo_ok(tmp.path(), &["new", name]);
    let project = tmp.path().join(name);
    (tmp, project)
}

#[test]
fn neither_backend_supplies_kotlin_reflect_unasked() {
    require_e2e!("neither_backend_supplies_kotlin_reflect_unasked");
    let launcher = copy_sample("jvm-sample");
    let (_parent, backend) = scaffolded_on_the_default_kotlin("reflect-probe");

    for dir in [launcher.path(), backend.as_path()] {
        write(&reflecting_source(dir), REFLECTING_SOURCE);

        let failed = kargo_err(dir, &["build"]);
        let output = failed.combined();

        assert!(
            output.to_lowercase().contains("unresolved reference"),
            "{} compiled kotlin.reflect.full without the dependency, so its backend is still \
             handing the jar out and the program would fail at startup:\n{output}",
            dir.display()
        );
    }

    assert!(
        variant_dir(&backend, "dev").join("bta-main-spec.txt").is_file(),
        "the scaffolded half has to be the backend's, or this checked the launcher twice"
    );
}

#[test]
fn a_declared_kotlin_reflect_reaches_the_compile_and_the_runtime_classpath() {
    require_e2e!("a_declared_kotlin_reflect_reaches_the_compile_and_the_runtime_classpath");
    let project = copy_sample("jvm-sample");
    let dir = project.path();
    write(&reflecting_source(dir), REFLECTING_SOURCE);

    let manifest = dir.join("Kargo.toml");
    let declared = read(&manifest).replace(
        "[dependencies]\n",
        "[dependencies]\nkotlin-reflect = \"org.jetbrains.kotlin:kotlin-reflect:2.3.0\"\n",
    );
    write(&manifest, &declared);

    let main = dir
        .join("src")
        .join("main")
        .join("kotlin")
        .join("com")
        .join("example")
        .join("Main.kt");
    let calling = read(&main).replace(
        "println(greet(\"jvm-sample\"))",
        "println(greet(\"jvm-sample\"))\n    println(reflectedNames())",
    );
    write(&main, &calling);

    let run = kargo_ok(dir, &["run"]);
    assert!(
        run.stdout.contains("[reflected]"),
        "the reflection never produced its property name, so kotlin-reflect reached the compile \
         classpath and not the runtime one:\n{}",
        run.combined()
    );
}

/// A program that does not exit on its own used to print nothing.
///
/// `run` captured both of the child's pipes and relayed them once it had
/// exited, so a server's log accumulated in Kargo's memory for as long as the
/// server was up and was lost with it. The service is asked for a port nobody
/// else is likely to hold, and the whole tree is killed afterwards: a sample
/// that keeps serving would outlive the test that started it.
#[test]
fn ktor_sample_streams_a_servers_log_while_it_is_up() {
    require_e2e!("ktor_sample_streams_a_servers_log_while_it_is_up");
    let project = copy_sample("ktor-sample");
    let dir = project.path();

    // Built first, so what the assertion waits on is the service starting
    // rather than a cold compile.
    kargo_ok(dir, &["build"]);

    let log = dir.join("run.log");
    let port = RUN_PORT.to_string();
    let mut server = kargo_spawn(dir, &["run"], &[("HOST", "127.0.0.1"), ("PORT", &port)], &[], &log);
    let streamed = appears_while_running(&mut server, &log, "Responding at", 1);

    // Asked to stop rather than killed, which is what a supervisor does.
    let stopped_itself = stop_politely(&mut server);
    let written = read(&log);

    assert!(
        streamed,
        "the service never said it was listening while it was up, which is the whole \
         symptom: a server under `kargo run` looks hung. The log held:\n{written}"
    );

    // The orphan half: `kargo run` holds the program, so a Kargo that is asked
    // to stop has to take it down. Otherwise the JVM keeps the port and the
    // next run fails with an address-in-use that has no visible cause.
    if cfg!(unix) {
        assert!(stopped_itself, "`kargo run` did not exit on a stop signal:\n{written}");
        assert!(
            written.contains("Stopping com.example.ApplicationKt"),
            "a stop has to name the program it ended:\n{written}"
        );
    }
    assert!(
        port_is_free(RUN_PORT),
        "port {RUN_PORT} is still held, so the service outlived the `kargo run` \
         that started it:\n{written}"
    );
}

/// The `kargo watch` half of the same defect. `run_cycle` awaited the program,
/// so a server blocked the watcher on its first cycle and no rebuild ever
/// fired.
///
/// One session covers the three things a developer does to it: save a working
/// change, save a broken one, and fix it again.
#[test]
fn watch_restarts_the_server_it_is_running() {
    require_e2e!("watch_restarts_the_server_it_is_running");
    let project = copy_sample("ktor-sample");
    let dir = project.path();

    kargo_ok(dir, &["build"]);

    let log = dir.join("watch.log");
    let source = dir
        .join("src")
        .join("main")
        .join("kotlin")
        .join("com")
        .join("example")
        .join("SelfCheck.kt");
    let original = read(&source);
    let port = WATCH_PORT.to_string();
    let mut watch = kargo_spawn(dir, &["watch"], &[("HOST", "127.0.0.1"), ("PORT", &port)], &[], &log);

    let serving = appears_while_running(&mut watch, &log, "Responding at", 1);

    // A save while the server is up. The watcher was dead to this.
    write(&source, &format!("{original}\n// touched\n"));
    let restarted = appears_while_running(&mut watch, &log, "Responding at", 2);

    // A broken save: the session has to survive it, with no program left to
    // stop on the cycle after.
    write(&source, &format!("{original}\nthis is not kotlin\n"));
    let survived = appears_while_running(&mut watch, &log, "Compilation failed", 1);

    // And the fix starts the service again.
    write(&source, &original);
    let recovered = appears_while_running(&mut watch, &log, "Responding at", 3);

    // Asked to stop rather than killed, which is what a supervisor does and
    // what gives the session a chance to take the service down with it.
    let stopped_itself = stop_politely(&mut watch);
    let written = read(&log);

    assert!(serving, "the service never started under watch:\n{written}");
    assert!(
        restarted,
        "a save did not restart the service, which is the symptom: the watcher \
         was blocked on the program and never saw the change:\n{written}"
    );
    assert!(survived, "a broken build was not reported:\n{written}");
    assert!(recovered, "the session did not recover from a broken build:\n{written}");
    // Three cycles stop a running service: the restart, the broken save --
    // which stops it before it finds out the build fails -- and the session's
    // own exit. A stop the user cannot see reads as a hang, so each has to name
    // what it ended.
    assert_eq!(
        written.matches("Stopping com.example.ApplicationKt").count(),
        3,
        "expected a Stopping line for the restart, the broken save and the exit:\n{written}"
    );

    // The orphan half: a session that is asked to stop has to take the service
    // with it. A JVM still holding the port would fail the next run with an
    // address-in-use that has no visible cause.
    if cfg!(unix) {
        assert!(stopped_itself, "the session did not exit on a stop signal:\n{written}");
    }
    assert!(
        port_is_free(WATCH_PORT),
        "port {WATCH_PORT} is still held, so the service outlived the session \
         that started it:\n{written}"
    );
}

/// A program that dies has to be reported when it dies.
///
/// `watch` never mirrors the program's exit status onto its own, so a crashed
/// service would otherwise be indistinguishable from a serving one until some
/// later save happened to reveal it -- and that save is the one moment the
/// developer is thinking about their edit rather than about the program.
#[test]
fn watch_reports_a_program_that_died_with_no_change_to_reveal_it() {
    require_e2e!("watch_reports_a_program_that_died_with_no_change_to_reveal_it");
    let project = copy_sample("ktor-sample");
    let dir = project.path();

    kargo_ok(dir, &["build"]);

    // Hold the port the service is told to bind. Netty then fails on startup,
    // a second into a run that nothing else is going to report.
    let occupied = std::net::TcpListener::bind("127.0.0.1:0").expect("a free local port");
    let port = occupied
        .local_addr()
        .expect("the listener has an address")
        .port()
        .to_string();

    let log = dir.join("watch.log");
    let mut watch = kargo_spawn(dir, &["watch"], &[("HOST", "127.0.0.1"), ("PORT", &port)], &[], &log);
    let reported = appears_while_running(&mut watch, &log, "Exited", 1);

    stop_politely(&mut watch);
    let written = read(&log);

    assert!(
        reported,
        "nothing changed on disk, so the watcher noticing the exit is the only \
         thing that could tell the developer the service is gone:\n{written}"
    );
    assert!(
        written.contains("com.example.ApplicationKt"),
        "the line has to name the program that ended:\n{written}"
    );
}

#[test]
fn lock_preserves_recorded_checksums_with_an_empty_cache() {
    require_e2e!("lock_preserves_recorded_checksums_with_an_empty_cache");

    let sample = samples_dir().join("jvm-sample");
    let project = tempfile::tempdir().expect("create cold sample directory");
    let dir = project.path();
    for file in ["Kargo.toml", "Kargo.lock"] {
        std::fs::copy(sample.join(file), dir.join(file)).expect("copy sample input");
    }

    kargo_in(dir)
        .env("KARGO_HOME", dir.join("isolated-home"))
        .arg("lock")
        .assert()
        .success();
    assert_eq!(
        lockfile_text(&dir.join("Kargo.lock")),
        lockfile_text(&sample.join("Kargo.lock"))
    );
}

#[test]
fn every_sample_regenerates_its_committed_lockfile() {
    require_e2e!("every_sample_regenerates_its_committed_lockfile");

    for sample in SAMPLES {
        let project = copy_sample(sample);
        let dir = project.path();
        let lockfile = dir.join("Kargo.lock");

        kargo_ok(dir, &["lock"]);
        let regenerated = lockfile_text(&lockfile);

        let committed = lockfile_text(&samples_dir().join(sample).join("Kargo.lock"));
        assert_eq!(
            regenerated, committed,
            "resolving {sample} no longer reproduces its committed lockfile; \
             if the change is intended, commit the new tests/projects/{sample}/Kargo.lock"
        );

        // Resolution feeding its own output back in has to be a fixed point:
        // a lockfile that churns on every `kargo lock` makes every build
        // non-reproducible and every diff noise.
        kargo_ok(dir, &["lock"]);
        assert_eq!(
            lockfile_text(&lockfile),
            regenerated,
            "locking {sample} twice produced two different lockfiles"
        );
    }
}
