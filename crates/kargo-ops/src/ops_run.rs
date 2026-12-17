//! Operation: build and run the project.
//!
//! Compiles main sources via `ops_build`, then invokes `java` with the
//! compiled classpath to run the application.

use std::path::Path;
use std::process::ExitStatus;

use kargo_compiler::classpath;
use kargo_util::errors::KargoError;
use kargo_util::ui;
use tokio::process::Child;

use crate::ops_build::{self, BuildOptions, BuildResult};

/// What to run, and how.
#[derive(Debug, Clone, Copy, Default)]
pub struct Options<'a> {
    /// The target to build for, or the manifest's first.
    pub target: Option<&'a str>,
    /// Arguments for the program itself, from after `--`.
    pub args: &'a [String],
    /// Pass `--verbose` down to the build.
    pub verbose: bool,
}

/// A request to stop what is running, from whoever is listening for the
/// operating system's signal.
///
/// A type rather than a bare channel because of [`requested`](Self::requested):
/// the rule it encodes is easy to get wrong and is needed by everything that
/// holds a [`Program`].
#[derive(Debug)]
pub struct Stop(tokio::sync::mpsc::UnboundedReceiver<()>);

impl Stop {
    /// Take the receiving half of the channel the listener sends on.
    pub fn new(requests: tokio::sync::mpsc::UnboundedReceiver<()>) -> Self {
        Self(requests)
    }

    /// Resolve only when a stop is actually requested.
    ///
    /// A closed channel means no request can ever arrive, which must not read
    /// as one: a listener that failed to register would otherwise stop
    /// everything the moment it started. Cancel safe, so losing a race to the
    /// program's own exit costs nothing.
    pub async fn requested(&mut self) {
        if self.0.recv().await.is_none() {
            std::future::pending::<()>().await;
        }
    }
}

/// A program Kargo started, which the caller waits for, races, or stops.
///
/// Its output goes straight to the terminal rather than through Kargo, so
/// there is nothing here to read: the handle exists to end the program, to
/// learn when it ends by itself, and to pass its exit status on. Dropping it
/// kills the program -- see `kargo_util::process::CommandBuilder::spawn`.
#[derive(Debug)]
pub struct Program {
    child: Child,
    main_class: String,
}

impl Program {
    /// Wait for the program to exit, and fail with its code if it did.
    ///
    /// # Errors
    ///
    /// `KargoError::Io` if the child cannot be waited on, or
    /// `KargoError::ProgramFailed` carrying the program's own exit code.
    pub async fn wait(&mut self) -> miette::Result<()> {
        let status = self.child.wait().await.map_err(KargoError::Io)?;
        mirror(&status)
    }

    /// Resolve when the program ends by itself, having said how it ended.
    ///
    /// `kargo watch` races this against the next file change, which is what
    /// makes a crash visible: the watcher does not mirror the program's exit
    /// status onto its own, so a program that died would otherwise be
    /// indistinguishable from one still serving until the next save.
    ///
    /// Cancel safe, so losing the race costs nothing: the child is left
    /// unreaped for whoever asks next.
    pub async fn exited(&mut self) {
        match self.child.wait().await {
            Ok(status) => report_exit(&self.main_class, &status),
            Err(e) => ui::status_warn("Error", &format!("cannot tell how {} ended: {e}", self.main_class)),
        }
    }

    /// End the program, and say which one, so the output that follows is
    /// readable as the next program's rather than this one's.
    ///
    /// This is a kill rather than a polite shutdown request: there is no
    /// portable way to send SIGTERM, and a watch cycle cannot wait on a
    /// shutdown hook that may never finish. A program with state to flush
    /// should be run under `kargo run`, not `kargo watch`.
    ///
    /// # Errors
    ///
    /// `KargoError::Io` if the child cannot be inspected or killed. A program
    /// that had already exited is reported, not failed.
    pub async fn stop(&mut self) -> miette::Result<()> {
        if let Some(status) = self.child.try_wait().map_err(KargoError::Io)? {
            report_exit(&self.main_class, &status);
            return Ok(());
        }

        ui::status("Stopping", &self.main_class);
        self.child.kill().await.map_err(KargoError::Io)?;
        Ok(())
    }
}

/// Run the project after building, until the program exits or Kargo is asked
/// to stop.
///
/// Being asked to stop is not a failed run: the program is stopped and the
/// command succeeds. Falling through to [`Program::wait`] instead would report
/// the kill Kargo itself delivered as the program's own failure.
///
/// # Errors
///
/// Whatever [`start`] reports, and `KargoError::ProgramFailed` when the
/// program exits non-zero on its own.
pub async fn run(project_dir: &Path, options: &Options<'_>, stop: &mut Stop) -> miette::Result<()> {
    let mut program = start(project_dir, options).await?;

    tokio::select! {
        outcome = program.wait() => return outcome,
        () = stop.requested() => {}
    }

    program.stop().await
}

/// Build the project and start its program, without waiting for it.
///
/// `kargo watch` needs the watcher to stay responsive while the program runs,
/// so it keeps the handle and stops it when the next change arrives. [`run`]
/// is this plus a wait.
///
/// # Errors
///
/// Whatever the build reports, `KargoError::MainClassNotFound` if no entry
/// point can be determined, and `KargoError::ProcessSpawn` if `java` cannot
/// be started.
pub async fn start(project_dir: &Path, options: &Options<'_>) -> miette::Result<Program> {
    let build = ops_build::build(
        project_dir,
        &BuildOptions {
            target: options.target.map(String::from),
            verbose: options.verbose,
            quiet: true,
            ..Default::default()
        },
    )
    .await?;

    require_success(&build)?;
    let main_class = main_class(&build)?;
    invoke(&build, &main_class, options.args)
}

// A build that failed leaves stale or missing classes, so running it would
// report something other than what the sources say.
fn require_success(build: &BuildResult) -> miette::Result<()> {
    if build.success {
        return Ok(());
    }

    Err(KargoError::Compilation {
        message: "the build failed, so there is nothing to run".into(),
    }
    .into())
}

// What `[package]` declares, or the one source file with a `fun main`.
fn main_class(build: &BuildResult) -> miette::Result<String> {
    build
        .manifest
        .package
        .main_class
        .clone()
        .or_else(|| detect_main_class(build))
        .ok_or_else(|| KargoError::MainClassNotFound.into())
}

// Processor JARs are deliberately absent -- they exist to generate code, and
// putting them here would load a compiler plugin into the program.
fn runtime_classpath(build: &BuildResult) -> String {
    let mut parts: Vec<String> = build
        .class_dirs()
        .iter()
        .map(|dir| dir.to_string_lossy().to_string())
        .collect();

    let resources = build.build_dir.join("resources");
    if resources.is_dir() {
        parts.push(resources.to_string_lossy().to_string());
    }

    let kotlin_lib = build.preflight.toolchain.home.join("lib");
    parts.extend(
        kargo_compiler::classpath::STDLIB_RUNTIME_JARS
            .iter()
            .map(|jar_name| kotlin_lib.join(jar_name))
            .filter(|jar| jar.is_file())
            .map(|jar| jar.to_string_lossy().to_string()),
    );

    if !build.classpath.compile_jars.is_empty() {
        parts.push(classpath::to_classpath_string(&build.classpath.compile_jars));
    }

    parts.join(if cfg!(windows) { ";" } else { ":" })
}

// Kargo's own streams, inherited rather than captured, which is what gets a
// server's log onto the terminal while it is up and lets an interactive program
// read its input. Capturing both pipes and relaying them afterwards printed
// nothing until the program exited, so a program that never exits printed
// nothing at all, and it reordered the two streams besides.
fn invoke(build: &BuildResult, main_class: &str, run_args: &[String]) -> miette::Result<Program> {
    let java_bin = kargo_toolchain::sdk::jdk_tool(&build.preflight.jdk.home, "java");

    ui::status("Running", main_class);
    ui::detail(&format!("java: {}", java_bin.display()));

    let child = kargo_util::process::CommandBuilder::new(java_bin.to_string_lossy().to_string())
        .arg("-cp")
        .arg(runtime_classpath(build))
        .arg(main_class)
        .args(run_args.iter().cloned())
        .env("JAVA_HOME", build.preflight.jdk.home.to_string_lossy().to_string())
        .spawn()
        .map_err(|e| KargoError::ProcessSpawn {
            program: "java".to_string(),
            message: e.to_string(),
        })?;

    Ok(Program {
        child,
        main_class: main_class.to_string(),
    })
}

// Under `kargo watch` nothing else reports a program ending: the exit status is
// never mirrored onto Kargo's, which keeps watching, so without this line a
// crashed program is indistinguishable from a running one.
fn report_exit(main_class: &str, status: &ExitStatus) {
    if status.success() {
        ui::status("Exited", main_class);
    } else {
        ui::status_warn("Exited", &format!("{main_class}: {status}"));
    }
}

fn mirror(status: &ExitStatus) -> miette::Result<()> {
    if status.success() {
        return Ok(());
    }

    Err(KargoError::ProgramFailed {
        code: status.code().unwrap_or(1),
    }
    .into())
}

// The roots the build itself compiled, so a project whose sources are declared
// under `[source-sets.*]` is searched where its code actually is, and one
// target's entry point is never found in another target's sources.
fn source_roots(build: &BuildResult) -> Vec<std::path::PathBuf> {
    build
        .discovered
        .main_chain(build.target)
        .into_iter()
        .flat_map(|ss| ss.kotlin_dirs.clone())
        .collect()
}

fn detect_main_class(build: &BuildResult) -> Option<String> {
    let roots = source_roots(build);
    let files = kargo_compiler::source_set_discovery::collect_kotlin_files(&roots);

    for file in &files {
        if let Ok(content) = std::fs::read_to_string(file) {
            if content.contains("fun main(") || content.contains("fun main()") {
                return derive_main_class(file, &content, &roots);
            }
        }
    }

    None
}

fn derive_main_class(file: &std::path::Path, content: &str, roots: &[std::path::PathBuf]) -> Option<String> {
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("package ") {
            let pkg = trimmed.trim_start_matches("package ").trim_end_matches(';').trim();
            let stem = file.file_stem()?.to_string_lossy();
            return Some(format!("{pkg}.{stem}Kt"));
        }
    }

    for root in roots {
        if let Ok(rel) = file.strip_prefix(root) {
            let class = rel
                .with_extension("")
                .to_string_lossy()
                .replace(std::path::MAIN_SEPARATOR, ".");
            return Some(format!("{class}Kt"));
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    use kargo_compiler::classpath::Classpath;
    use kargo_core::lockfile::Lockfile;
    use kargo_core::manifest::Manifest;
    use kargo_core::target::KotlinTarget;
    use kargo_toolchain::discovery::ToolchainPaths;
    use kargo_toolchain::sdk::JdkInfo;
    use kargo_toolchain::version::KotlinVersion;

    /// A finished build over a temporary directory, with no toolchain on disk
    /// unless a test puts one there.
    fn built(root: &Path, main_class: Option<&str>) -> BuildResult {
        built_with(root, main_class, "")
    }

    /// The one main unit a single-target build leaves behind.
    fn main_unit(output_dir: &Path) -> kargo_compiler::unit::CompilationUnit {
        kargo_compiler::unit::CompilationUnit {
            name: "main".into(),
            target: KotlinTarget::Jvm,
            sources: vec![],
            resource_dirs: vec![],
            classpath: vec![],
            output_dir: output_dir.to_path_buf(),
            java_target: "21".to_string(),
            compiler_args: vec![],
            is_test: false,
            generated_sources: vec![],
            processor_jars: vec![],
        }
    }

    /// The same, with extra manifest sections, so a test can declare the
    /// source sets whose directories the detection then has to search.
    fn built_with(root: &Path, main_class: Option<&str>, sections: &str) -> BuildResult {
        let declared = main_class
            .map(|class| format!("main-class = \"{class}\"\n"))
            .unwrap_or_default();
        let manifest = Manifest::parse_toml(&format!(
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nkotlin = \"2.3.0\"\n{declared}\n{sections}"
        ))
        .expect("the fixture manifest is valid TOML");
        let discovered = kargo_compiler::source_set_discovery::discover(root, &manifest);

        BuildResult {
            java_target: "21".to_string(),
            target: KotlinTarget::Jvm,
            profile_name: "dev".to_string(),
            build_dir: root.join("build"),
            main_units: vec![main_unit(&root.join("build").join("classes").join("main"))],
            output_jar: None,
            success: true,
            manifest,
            lockfile: Lockfile {
                targets: Vec::new(),
                package: Vec::new(),
            },
            preflight: crate::ops_setup::PreflightResult {
                toolchain: ToolchainPaths {
                    home: root.join("kotlin"),
                    version: KotlinVersion::new(2, 3, 0),
                    kotlinc: root.join("kotlin").join("bin").join("kotlinc"),
                    kotlin_native: None,
                },
                jdk: JdkInfo {
                    home: root.join("jdk"),
                    version: "21".to_string(),
                },
                java_target: "21".to_string(),
                android_sdk: None,
                android_platform: None,
                xcode: None,
            },
            classpath: Classpath::default(),
            discovered,
        }
    }

    #[cfg(unix)]
    fn exit_status(code: i32) -> ExitStatus {
        use std::os::unix::process::ExitStatusExt;

        // A wait status carries the exit code in its second byte.
        ExitStatus::from_raw(code << 8)
    }

    #[cfg(windows)]
    fn exit_status(code: i32) -> ExitStatus {
        use std::os::windows::process::ExitStatusExt;

        ExitStatus::from_raw(code.unsigned_abs())
    }

    /// A program that will not end on its own: the case `kargo run` used to
    /// print nothing for, and the one `stop` exists to end.
    ///
    /// Spawned directly rather than through a shell, so that killing the
    /// handle kills the process that is actually waiting.
    fn sleeping(main_class: &str) -> Program {
        let sleeper = if cfg!(windows) {
            kargo_util::process::CommandBuilder::new("ping").args(["-n", "60", "127.0.0.1"])
        } else {
            kargo_util::process::CommandBuilder::new("sleep").arg("60")
        };

        Program {
            child: sleeper.spawn().expect("the platform has a way to wait"),
            main_class: main_class.to_string(),
        }
    }

    /// A program that has already ended, cleanly, and been reaped.
    async fn ended(main_class: &str) -> Program {
        let quitter = if cfg!(windows) {
            kargo_util::process::CommandBuilder::new("cmd").args(["/C", "exit", "0"])
        } else {
            kargo_util::process::CommandBuilder::new("sh").args(["-c", "exit 0"])
        };

        let mut program = Program {
            child: quitter.spawn().expect("the platform has a shell"),
            main_class: main_class.to_string(),
        };
        program.child.wait().await.expect("the child is ours to reap");
        program
    }

    fn stop_channel() -> (tokio::sync::mpsc::UnboundedSender<()>, Stop) {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        (tx, Stop::new(rx))
    }

    #[tokio::test]
    async fn a_sent_request_is_a_stop() {
        let (tx, mut stop) = stop_channel();
        tx.send(()).expect("the receiver is alive");

        tokio::time::timeout(std::time::Duration::from_secs(30), stop.requested())
            .await
            .expect("a request that was sent has arrived");
    }

    /// The rule the type exists for: a listener that could not register drops
    /// its sender, and that must not read as everything having been stopped.
    #[tokio::test]
    async fn a_closed_channel_is_never_a_stop() {
        let (tx, mut stop) = stop_channel();
        drop(tx);

        let settled = tokio::time::timeout(std::time::Duration::from_millis(500), stop.requested()).await;

        assert!(
            settled.is_err(),
            "no request can ever arrive on a closed channel, which is not the \
             same as one having arrived"
        );
    }

    #[test]
    fn a_failed_build_is_not_run() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let mut build = built(tmp.path(), Some("demo.MainKt"));
        build.success = false;

        let err = require_success(&build).expect_err("a failed build has nothing to run");

        assert!(
            format!("{err:?}").contains("nothing to run"),
            "running stale classes would report something the sources do not say: {err:?}"
        );
    }

    #[test]
    fn the_declared_main_class_is_used_without_looking_at_the_sources() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let build = built(tmp.path(), Some("demo.CustomKt"));

        let class = main_class(&build).expect("the manifest declares one");

        assert_eq!(
            class, "demo.CustomKt",
            "a declared main class is the answer even when a source file has its own `fun main`"
        );
    }

    #[test]
    fn a_project_with_no_main_class_anywhere_says_so() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let build = built(tmp.path(), None);

        let err = main_class(&build).expect_err("there is nothing to run");

        assert!(
            format!("{err:?}").to_lowercase().contains("main"),
            "the error has to point at the missing main class: {err:?}"
        );
    }

    #[test]
    fn the_main_class_is_detected_from_a_source_file_when_none_is_declared() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let source = tmp.path().join("src").join("main").join("kotlin").join("Main.kt");
        std::fs::create_dir_all(source.parent().expect("the path has a parent")).expect("the temp dir is writable");
        std::fs::write(&source, "package demo\n\nfun main() {}\n").expect("the temp dir is writable");
        let build = built(tmp.path(), None);

        let class = main_class(&build).expect("one source file declares a main");

        assert_eq!(
            class, "demo.MainKt",
            "Kotlin names a file's top-level class after the file, with the package in front"
        );
    }

    #[test]
    fn the_runtime_classpath_starts_with_the_classes_the_build_produced() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let build = built(tmp.path(), Some("demo.MainKt"));

        let classpath = runtime_classpath(&build);

        assert!(
            classpath.starts_with(&build.class_dirs()[0].to_string_lossy().to_string()),
            "the program's own classes have to come first, or a dependency shadows them: {classpath}"
        );
    }

    #[test]
    fn resources_and_the_kotlin_runtime_join_the_classpath_when_they_exist() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let build = built(tmp.path(), Some("demo.MainKt"));
        std::fs::create_dir_all(build.build_dir.join("resources")).expect("the temp dir is writable");
        let stdlib = build.preflight.toolchain.home.join("lib").join(
            kargo_compiler::classpath::STDLIB_RUNTIME_JARS
                .first()
                .expect("the runtime needs at least one jar"),
        );
        std::fs::create_dir_all(stdlib.parent().expect("the path has a parent")).expect("the temp dir is writable");
        std::fs::write(&stdlib, "jar").expect("the temp dir is writable");

        let classpath = runtime_classpath(&build);

        assert!(
            classpath.contains("resources"),
            "a resource the program reads at run time has to be on the classpath: {classpath}"
        );
        assert!(
            classpath.contains(&stdlib.to_string_lossy().to_string()),
            "a Kotlin program cannot start without the stdlib: {classpath}"
        );
    }

    #[test]
    fn a_stdlib_jar_the_toolchain_does_not_ship_is_skipped() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let build = built(tmp.path(), Some("demo.MainKt"));

        let classpath = runtime_classpath(&build);

        assert!(
            !classpath.contains("kotlin-stdlib.jar"),
            "a jar that is not on disk would be an unreadable classpath entry: {classpath}"
        );
    }

    #[tokio::test]
    async fn a_java_that_cannot_be_spawned_names_the_program() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let build = built(tmp.path(), Some("demo.MainKt"));

        let err = invoke(&build, "demo.MainKt", &[]).expect_err("there is no JDK in the temp directory");

        assert!(
            format!("{err:?}").contains("java"),
            "the message has to name what failed to start: {err:?}"
        );
    }

    #[test]
    fn a_program_that_exits_non_zero_fails_with_its_own_code() {
        let err = mirror(&exit_status(3)).expect_err("a non-zero exit is a failure");

        assert!(
            format!("{err:?}").contains('3'),
            "the program's exit code is what the caller propagates: {err:?}"
        );
    }

    #[test]
    fn a_program_that_exits_zero_succeeds() {
        assert!(
            mirror(&exit_status(0)).is_ok(),
            "a program that ran and returned nothing is a successful run"
        );
    }

    #[tokio::test]
    async fn a_started_program_is_not_waited_for() {
        let mut program = sleeping("demo.ServerKt");

        assert!(
            program.child.try_wait().expect("the child is ours to query").is_none(),
            "`start` has to return while the program is still up, or a watch \
             session blocks forever on a server"
        );

        program.stop().await.expect("a running child can be killed");
    }

    #[tokio::test]
    async fn stopping_a_program_ends_it() {
        let mut program = sleeping("demo.ServerKt");

        program.stop().await.expect("a running child can be killed");

        assert!(
            program.child.try_wait().expect("the child is ours to query").is_some(),
            "a program left running would hold its port against the one replacing it"
        );
    }

    #[tokio::test]
    async fn waiting_on_a_program_reports_how_it_ended() {
        let mut program = sleeping("demo.ServerKt");
        program.child.start_kill().expect("a running child can be killed");

        assert!(
            program.wait().await.is_err(),
            "a program that did not exit cleanly is a failed run"
        );
    }

    /// The point of `exited`: it resolves as soon as the program ends, which is
    /// what lets the watcher report a crash then rather than at the next save.
    #[tokio::test]
    async fn exited_resolves_when_the_program_ends_on_its_own() {
        let mut program = sleeping("demo.ServerKt");
        program.child.start_kill().expect("a running child can be killed");

        tokio::time::timeout(std::time::Duration::from_secs(30), program.exited())
            .await
            .expect("a program that has been killed has ended");
    }

    /// And losing the race costs nothing: `exited` is awaited inside a
    /// `select!`, so it is dropped unfinished every time a file changes first.
    #[tokio::test]
    async fn an_exited_that_loses_its_race_leaves_the_program_alone() {
        let mut program = sleeping("demo.ServerKt");

        tokio::select! {
            () = program.exited() => panic!("the sleeper has 60 seconds left to run"),
            () = tokio::time::sleep(std::time::Duration::from_millis(50)) => {}
        }

        assert!(
            program.child.try_wait().expect("the child is ours to query").is_none(),
            "a cancelled wait has to leave the program running and askable about again"
        );
        program.stop().await.expect("a running child can be killed");
    }

    #[tokio::test]
    async fn stopping_a_program_that_already_exited_is_not_an_error() {
        let mut program = ended("demo.MainKt").await;

        assert!(
            program.stop().await.is_ok(),
            "killing a process that has already gone fails outright on Windows, \
             and a program under `kargo watch` exiting is not a watch failure"
        );
    }

    #[tokio::test]
    async fn stopping_a_program_that_crashed_is_not_an_error_either() {
        let mut program = sleeping("demo.ServerKt");
        program.child.kill().await.expect("a running child can be killed");

        assert!(
            program.stop().await.is_ok(),
            "a crashed program is reported, not propagated: the watch session \
             continues so the fix can retrigger it"
        );
    }

    use std::path::PathBuf;

    /// The default JVM main source root, assembled with the platform separator
    /// so the separator-sensitive fallback in `derive_main_class` is exercised
    /// the way it is at run time.
    fn main_kotlin(project: &Path) -> PathBuf {
        project.join("src").join("main").join("kotlin")
    }

    fn write(path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("the temp parent directory is writable");
        }
        std::fs::write(path, content).expect("the temp file is writable");
    }

    #[test]
    fn derive_main_class_prefers_the_declared_package() {
        let project = Path::new("/project");
        let file = main_kotlin(project).join("App.kt");

        let class = derive_main_class(
            &file,
            "package com.example.app\n\nfun main() {}\n",
            &[main_kotlin(project)],
        );

        assert_eq!(
            class,
            Some("com.example.app.AppKt".to_string()),
            "the JVM class name is the package plus the file stem plus `Kt`"
        );
    }

    #[test]
    fn derive_main_class_tolerates_a_trailing_semicolon() {
        let project = Path::new("/project");
        let file = main_kotlin(project).join("App.kt");

        let class = derive_main_class(
            &file,
            "  package com.example;  \nfun main() {}",
            &[main_kotlin(project)],
        );

        assert_eq!(
            class,
            Some("com.example.AppKt".to_string()),
            "a semicolon-terminated package declaration is still valid Kotlin"
        );
    }

    #[test]
    fn derive_main_class_falls_back_to_the_path_under_a_source_root() {
        let project = Path::new("/project");
        let file = main_kotlin(project).join("com").join("example").join("App.kt");

        let class = derive_main_class(&file, "fun main() {}", &[main_kotlin(project)]);

        assert_eq!(
            class,
            Some("com.example.AppKt".to_string()),
            "with no package declaration the directories under the source root name the class"
        );
    }

    #[test]
    fn derive_main_class_handles_each_source_root_layout() {
        let project = Path::new("/project");
        for root in ["commonMain", "jvmMain"] {
            let kotlin = project.join("src").join(root).join("kotlin");
            let file = kotlin.join("Main.kt");
            assert_eq!(
                derive_main_class(&file, "fun main() {}", &[kotlin]),
                Some("MainKt".to_string()),
                "src/{root}/kotlin is a recognised source root"
            );
        }
    }

    #[test]
    fn derive_main_class_gives_up_outside_every_source_root() {
        let project = Path::new("/project");
        let file = project.join("scripts").join("Tool.kt");

        assert!(
            derive_main_class(&file, "fun main() {}", &[main_kotlin(project)]).is_none(),
            "a file outside the compiled roots has no derivable class name"
        );
    }

    #[test]
    fn detect_main_class_finds_the_entry_point_on_disk() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let project = tmp.path();
        write(
            &main_kotlin(project).join("com").join("example").join("App.kt"),
            "package com.example\n\nfun main() {\n    println(\"hi\")\n}\n",
        );

        assert_eq!(
            detect_main_class(&built(project, None)),
            Some("com.example.AppKt".to_string()),
            "a `fun main(` in a main source set is the project's entry point"
        );
    }

    #[test]
    fn detect_main_class_ignores_sources_without_a_main_function() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let project = tmp.path();
        write(
            &main_kotlin(project).join("Util.kt"),
            "package com.example\n\nfun helper() {}\n",
        );

        assert!(
            detect_main_class(&built(project, None)).is_none(),
            "a library with no entry point reports none rather than guessing"
        );
    }

    #[test]
    fn detect_main_class_on_a_project_with_no_sources_is_none() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");

        assert!(
            detect_main_class(&built(tmp.path(), None)).is_none(),
            "there is nothing to scan, which is not an error"
        );
    }

    #[test]
    fn detect_main_class_searches_a_declared_source_root() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let project = tmp.path();
        write(
            &project.join("legacy").join("src").join("java").join("App.kt"),
            "package com.example\n\nfun main() {}\n",
        );
        let build = built_with(project, None, "[source-sets.main]\nkotlin = [\"legacy/src/java\"]\n");

        assert_eq!(
            detect_main_class(&build),
            Some("com.example.AppKt".to_string()),
            "the whole point of declaring a source root is that the code is not under src/"
        );
    }

    #[test]
    fn detect_main_class_ignores_a_root_the_build_no_longer_compiles() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let project = tmp.path();
        write(
            &main_kotlin(project).join("App.kt"),
            "package com.example\n\nfun main() {}\n",
        );
        let build = built_with(project, None, "[source-sets.main]\nkotlin = [\"legacy/src/java\"]\n");

        assert!(
            detect_main_class(&build).is_none(),
            "a declaration replaces src/main/kotlin, so an entry point left behind there is not compiled and must not be run"
        );
    }
}
