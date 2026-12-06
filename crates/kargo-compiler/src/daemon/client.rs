//! Compiling through the daemon client the Kotlin distribution ships.
//!
//! This is the daemon for the `kotlinc` path, and it needs no code of Kargo's
//! on the JVM: `kotlin-daemon-client.jar` has a `main` that starts or finds a
//! daemon, hands it the compiler arguments, and prints what came back. So the
//! path that cannot use the build-tools API -- an older Kotlin, or a build
//! that asked for the launcher -- still gets a warm compiler, which on a full
//! recompile is most of the wall clock.
//!
//! The daemon is started by Kargo rather than by the client, and that is the
//! whole reason this works: a daemon shuts down when its initiator's marker
//! file disappears, and a client's marker disappears when the client exits --
//! seconds after the build, before the next one can reuse it. Kargo's marker
//! outlives the build, so the daemon does too. See [`ensure_running`].
//!
//! Two things about the client have to be handled rather than assumed:
//!
//! - **Its exit status does not report the compilation.** It exits 0 and
//!   prints `result code: 1`, so success is read from the output.
//! - **It reformats the compiler's messages** into `ERROR\t<file>:<line>
//!   \t<message>`, which is not the shape `kotlinc` writes and
//!   [`kotlinc::parse_diagnostics`](crate::kotlinc) reads. [`translate`] puts
//!   them back, so there is one diagnostic parser rather than two.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant};

use kargo_util::errors::KargoError;

use super::{Daemon, INITIATOR, LOG};

// The client's entry point, which is also what shuts a daemon down.
const MAIN_CLASS: &str = "org.jetbrains.kotlin.daemon.client.KotlinCompilerClient";

const CLIENT_JARS: [&str; 3] = ["kotlin-daemon-client.jar", "kotlin-compiler.jar", "kotlin-stdlib.jar"];

// `kotlin-daemon.jar` carries the daemon's own `main`, which the client does
// not add for you: without it the daemon dies on startup with
// `ClassNotFoundException: KotlinCompileDaemon`.
const DAEMON_JARS: [&str; 2] = ["kotlin-compiler.jar", "kotlin-daemon.jar"];

const DAEMON_MAIN_CLASS: &str = "org.jetbrains.kotlin.daemon.KotlinCompileDaemon";

// Deliberately no heap or GC flags. The client checks that a running daemon's
// JVM options are at least what it would have asked for, and what it asks for is
// its own JVM's ergonomic defaults -- which a daemon started on the same JDK
// with no flags already has. Setting a heap here is how a daemon gets rejected
// and a second one started beside it.
const DAEMON_JVM_FLAGS: [&str; 3] = [
    "-Djava.awt.headless=true",
    "-Djava.rmi.server.hostname=127.0.0.1",
    "--add-exports=java.base/sun.nio.ch=ALL-UNNAMED",
];

const READY_TIMEOUT: Duration = Duration::from_secs(30);
const READY_POLL: Duration = Duration::from_millis(50);

/// A distribution and a JDK, as the client needs them named.
pub struct Invocation<'a> {
    /// The Kotlin distribution whose `lib/` holds the client and the daemon.
    pub kotlin_home: &'a Path,
    /// The JDK that runs the client, and that the daemon inherits.
    pub jdk_home: &'a Path,
    /// The daemon to reach: its run directory and how long it lives.
    pub daemon: &'a Daemon,
}

impl Invocation<'_> {
    /// Whether this distribution can be driven through a daemon at all.
    ///
    /// Checked rather than assumed: the jars have moved between Kotlin
    /// versions before, and a missing one has to mean "compile the old way"
    /// rather than a failed build.
    pub fn available(kotlin_home: &Path) -> bool {
        CLIENT_JARS
            .iter()
            .chain(DAEMON_JARS.iter())
            .all(|jar| kotlin_home.join("lib").join(jar).is_file())
    }

    /// The `java` that runs the client.
    pub fn java(&self) -> PathBuf {
        kargo_toolchain::sdk::jdk_tool(self.jdk_home, "java")
    }

    /// The arguments that compile `argfile` through the daemon.
    ///
    /// `argfile` is the same `@file` the launcher is given: the client passes
    /// an argument it does not recognise straight to the compiler, and the
    /// compiler expands it. Which is what makes this work at all -- a project
    /// of any size has a source list past the Windows command-line limit.
    pub fn compile_args(&self, argfile: &str) -> Vec<String> {
        let mut args = self.base_args();
        args.push(argfile.to_string());
        args
    }

    /// The arguments that start a daemon Kargo owns.
    ///
    /// `initiator` is the file whose existence keeps it alive, which is what
    /// makes this daemon outlive the build that started it.
    pub fn start_args(&self, initiator: &Path) -> Vec<String> {
        let mut args = vec!["-cp".to_string(), self.classpath(&DAEMON_JARS)];
        args.extend(DAEMON_JVM_FLAGS.iter().map(ToString::to_string));
        args.extend(self.daemon.jvm_args.iter().cloned());
        args.push(format!(
            "-Dkotlin.daemon.initiator.marker.file={}",
            initiator.to_string_lossy()
        ));
        args.push(DAEMON_MAIN_CLASS.to_string());
        args.push("--daemon-runFilesPath".to_string());
        args.push(self.daemon.run_dir.to_string_lossy().to_string());
        args.push(format!(
            "--daemon-autoshutdownIdleSeconds={}",
            self.daemon.idle.as_secs()
        ));
        args.push("--daemon-compilerClasspath".to_string());
        args.push(self.classpath(&DAEMON_JARS));
        args
    }

    /// The arguments that stop the daemon, if one is running.
    pub fn stop_args(&self) -> Vec<String> {
        let mut args = self.base_args();
        args.push("--daemon-stop".to_string());
        args
    }

    fn base_args(&self) -> Vec<String> {
        vec![
            "-cp".to_string(),
            self.classpath(&CLIENT_JARS),
            MAIN_CLASS.to_string(),
            "--daemon-compilerClasspath".to_string(),
            self.classpath(&DAEMON_JARS),
            "--daemon-runFilesPath".to_string(),
            self.daemon.run_dir.to_string_lossy().to_string(),
            format!("--daemon-autoshutdownIdleSeconds={}", self.daemon.idle.as_secs()),
        ]
    }

    fn classpath(&self, jars: &[&str]) -> String {
        let lib = self.kotlin_home.join("lib");
        let paths: Vec<PathBuf> = jars.iter().map(|jar| lib.join(jar)).collect();
        crate::classpath::to_classpath_string(&paths)
    }
}

/// Make sure a daemon is running for this invocation, starting one if not.
///
/// Returns whether there is one to talk to. `false` is the caller's cue to
/// spawn the launcher instead: a daemon that will not start is a slower build,
/// never a failed one.
///
/// Kargo starts it rather than letting the client do it, because the client
/// makes itself the daemon's initiator and a daemon dies with its initiator.
/// The marker named here is Kargo's, and nothing removes it until
/// `kargo cache stop-daemon` does.
pub fn ensure_running(invocation: &Invocation<'_>) -> bool {
    let run_dir = &invocation.daemon.run_dir;
    if super::has_run_file(run_dir) {
        return true;
    }

    // One start per run directory, and the units behind it share its outcome.
    // Two cold units would otherwise each launch a detached JVM over the same
    // startup log, and the one that lost the race would hold its heap until the
    // idle timeout. Serialising alone is not enough: a daemon that never
    // advertises itself costs `READY_TIMEOUT` per unit, one wait after another,
    // for a daemon that is not coming -- so a start that failed is remembered
    // and not repeated.
    let mut failed = FAILED.lock().unwrap_or_else(PoisonError::into_inner);
    if super::has_run_file(run_dir) {
        return true;
    }
    if failed.contains(run_dir) {
        return false;
    }

    let started = match start(invocation) {
        Ok(()) => wait_until_ready(run_dir),
        Err(e) => {
            tracing::debug!("could not start a compiler daemon: {e}");
            false
        }
    };
    if !started {
        failed.insert(run_dir.clone());
    }
    started
}

// The run directories this process tried and failed to start a daemon in.
// Only failures: a daemon that started advertises itself with a run file, and
// remembering that it did would outlive the daemon itself -- `forget_stale`
// drops the run file of one that stopped answering, and the next unit has to be
// free to start another.
static FAILED: LazyLock<Mutex<HashSet<PathBuf>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

fn start(invocation: &Invocation<'_>) -> miette::Result<()> {
    let run_dir = &invocation.daemon.run_dir;
    std::fs::create_dir_all(run_dir).map_err(KargoError::Io)?;
    let initiator = run_dir.join(INITIATOR);
    std::fs::write(&initiator, b"kargo").map_err(KargoError::Io)?;
    if let Err(e) = super::mark(run_dir, &invocation.daemon.description) {
        tracing::debug!("could not record what {} holds: {e}", run_dir.display());
    }

    let mut cmd = kargo_util::process::CommandBuilder::new(invocation.java().to_string_lossy().to_string());
    for arg in invocation.start_args(&initiator) {
        cmd = cmd.arg(arg);
    }

    tracing::debug!("starting a compiler daemon in {}", run_dir.display());
    cmd.start_logging_to(&run_dir.join(LOG))
        .map_err(|e| KargoError::ProcessSpawn {
            program: "java".to_string(),
            message: e.to_string(),
        })?;
    Ok(())
}

// The run file is what the client discovers a daemon by, so writing it is the
// daemon saying it is up.
fn wait_until_ready(run_dir: &Path) -> bool {
    let deadline = Instant::now() + READY_TIMEOUT;
    while Instant::now() < deadline {
        if super::has_run_file(run_dir) {
            return true;
        }
        std::thread::sleep(READY_POLL);
    }

    tracing::debug!(
        "no compiler daemon advertised itself in {}; see {}",
        run_dir.display(),
        run_dir.join(LOG).display()
    );
    false
}

/// What the client's output says happened.
pub struct Outcome {
    /// Whether the compilation itself succeeded, from the printed result code.
    pub success: bool,
    /// The diagnostics, in the shape `kotlinc` would have written them.
    pub diagnostics: String,
    /// Whether the client started a daemon of its own.
    ///
    /// Which means Kargo's did not answer: a run file left behind by a daemon
    /// that died abruptly says one is running when none is. The client's own
    /// daemon dies with it, so a build that sees this got no warmth and the
    /// stale file has to go before the next one.
    pub started_own_daemon: bool,
}

/// Read the client's output: did it compile, and what did the compiler say.
///
/// A missing result code is a failure. The client prints one whenever it
/// reached the daemon, so its absence means it did not -- and treating that as
/// success would land a build with no output and no error.
pub fn read(stdout: &str, stderr: &str) -> Outcome {
    let combined = format!("{stdout}\n{stderr}");
    Outcome {
        success: result_code(&combined) == Some(0),
        started_own_daemon: combined.contains("trying to start a new compiler daemon"),
        diagnostics: translate(&combined),
    }
}

/// Forget a daemon that is not there.
///
/// Removes the run files a dead daemon left behind, so the next build starts
/// one Kargo owns instead of skipping the start and finding nothing. Kargo's
/// own files stay: the marker says what the directory is for, and the
/// initiator is what a daemon started here will watch.
pub fn forget_stale(run_dir: &Path) {
    // Whatever [`ensure_running`] remembered about a start that failed here no
    // longer explains an empty directory, so the next unit is free to try
    // again. Cleared here rather than wherever a run file is found, which would
    // take the lock on every warm compile to answer a question this is the only
    // thing that changes.
    FAILED.lock().unwrap_or_else(PoisonError::into_inner).remove(run_dir);

    let Ok(entries) = std::fs::read_dir(run_dir) else {
        return;
    };

    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() && !entry.file_name().to_string_lossy().starts_with(super::OURS) {
            if let Err(e) = std::fs::remove_file(&path) {
                tracing::debug!("could not remove the stale run file {}: {e}", path.display());
            }
        }
    }
}

/// What the client's output says about a stop.
pub fn stopped(output: &str) -> bool {
    !output.contains("No daemon found to shut down")
}

// The client prints `result code: N` for the compilation it ran.
fn result_code(output: &str) -> Option<i32> {
    output
        .lines()
        .rev()
        .find_map(|line| line.rsplit_once("result code:"))
        .and_then(|(_, code)| code.trim().parse().ok())
}

// Rewrites the client's reports into the lines `kotlinc` writes:
// `ERROR\t<file>:<line> \t<message>` becomes `<file>:<line>: error: <message>`.
// Lines that are not reports are kept as they are: a failure with nothing
// parseable is dumped raw by the caller, so throwing them away would throw away
// the only explanation.
fn translate(output: &str) -> String {
    output.lines().map(translate_line).collect::<Vec<_>>().join("\n")
}

fn translate_line(line: &str) -> String {
    let Some((severity, rest)) = line.split_once('\t') else {
        return line.to_string();
    };
    let severity = match severity.trim() {
        "ERROR" => "error",
        "WARNING" => "warning",
        "INFO" => "info",
        _ => return line.to_string(),
    };

    // `<location> \t<message>`, where the location may be absent -- the client
    // writes a bare tab for a message about the invocation rather than a file.
    let (location, message) = match rest.split_once('\t') {
        Some((location, message)) => (location.trim(), message.trim()),
        None => ("", rest.trim()),
    };

    if location.is_empty() || location == ":" {
        // What kotlinc writes for a diagnostic with no position of its own.
        return format!("{}: {severity}: {message}", &severity[..1]);
    }
    format!("{location}: {severity}: {message}")
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::time::Duration;

    fn daemon() -> Daemon {
        Daemon {
            run_dir: PathBuf::from("/home/.kargo/daemon/abc123"),
            idle: Duration::from_secs(900),
            jvm_args: vec![],
            description: "Kotlin 2.4.21, JDK at /jdks/25".to_string(),
        }
    }

    fn invocation<'a>(daemon: &'a Daemon, kotlin_home: &'a Path) -> Invocation<'a> {
        Invocation {
            kotlin_home,
            jdk_home: Path::new("/jdks/25"),
            daemon,
        }
    }

    /// A distribution `lib/` holding every jar but the named one.
    fn distribution(root: &Path, without: Option<&str>) -> PathBuf {
        let lib = root.join("lib");
        std::fs::create_dir_all(&lib).expect("the temp dir is writable");
        for jar in CLIENT_JARS.iter().chain(DAEMON_JARS.iter()) {
            if Some(*jar) == without {
                continue;
            }
            std::fs::write(lib.join(jar), b"jar").expect("the temp dir is writable");
        }
        root.to_path_buf()
    }

    #[test]
    fn a_distribution_with_every_jar_can_run_a_daemon() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");

        assert!(Invocation::available(&distribution(tmp.path(), None)));
    }

    #[test]
    fn a_distribution_without_the_daemon_jar_cannot() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let home = distribution(tmp.path(), Some("kotlin-daemon.jar"));

        assert!(
            !Invocation::available(&home),
            "the daemon's own main class lives there, so without it the daemon dies on startup \
             and the build has to take the launcher instead"
        );
    }

    #[test]
    fn the_compile_arguments_name_the_daemon_and_end_with_the_argfile() {
        let daemon = daemon();
        let args = invocation(&daemon, Path::new("/kotlin")).compile_args("@/p/build/args.txt");

        assert_eq!(args.first().map(String::as_str), Some("-cp"));
        assert!(
            args.contains(&MAIN_CLASS.to_string()),
            "the client is a class on a classpath, not an executable jar: {args:?}"
        );
        assert!(
            args.iter().any(|a| a == "--daemon-runFilesPath")
                && args.contains(&daemon.run_dir.to_string_lossy().to_string()),
            "Kargo's run directory is what makes the daemon findable again: {args:?}"
        );
        assert!(
            args.contains(&"--daemon-autoshutdownIdleSeconds=900".to_string()),
            "the idle timeout is Kargo's to decide, not the client's default: {args:?}"
        );
        assert_eq!(
            args.last().map(String::as_str),
            Some("@/p/build/args.txt"),
            "the argfile goes last, where the client forwards it to the compiler"
        );
    }

    #[test]
    fn the_daemon_classpath_carries_the_daemon_jar() {
        let daemon = daemon();
        let args = invocation(&daemon, Path::new("/kotlin")).compile_args("@args");
        let index = args
            .iter()
            .position(|a| a == "--daemon-compilerClasspath")
            .expect("the option is passed");

        assert!(
            args[index + 1].contains("kotlin-daemon.jar"),
            "the client does not add it, and the daemon cannot start without it: {}",
            args[index + 1]
        );
    }

    #[test]
    fn the_start_arguments_make_kargo_the_initiator() {
        let daemon = daemon();
        let args = invocation(&daemon, Path::new("/kotlin")).start_args(Path::new("/rd/kargo-initiator"));

        assert!(
            args.contains(&"-Dkotlin.daemon.initiator.marker.file=/rd/kargo-initiator".to_string()),
            "a daemon dies with its initiator, so this file is what keeps it past the build: {args:?}"
        );
        assert!(
            args.contains(&DAEMON_MAIN_CLASS.to_string()),
            "the daemon is started directly, not through the client: {args:?}"
        );
        assert!(
            !args.iter().any(|a| a.starts_with("-Xmx")),
            "a heap flag is how a daemon gets rejected and a second one started beside it: {args:?}"
        );
    }

    #[test]
    fn the_start_arguments_carry_the_lifecycle_kargo_chose() {
        let daemon = daemon();
        let args = invocation(&daemon, Path::new("/kotlin")).start_args(Path::new("/rd/i"));

        assert!(
            args.contains(&"--daemon-autoshutdownIdleSeconds=900".to_string()),
            "how long it lives is Kargo's decision, not the daemon's own two-hour default: {args:?}"
        );
        let run_dir = args
            .iter()
            .position(|a| a == "--daemon-runFilesPath")
            .map(|i| args[i + 1].clone());
        assert_eq!(
            run_dir,
            Some(daemon.run_dir.to_string_lossy().to_string()),
            "it has to advertise itself where the client will look: {args:?}"
        );
    }

    #[test]
    fn configured_jvm_arguments_reach_the_daemon() {
        let daemon = Daemon {
            jvm_args: vec!["-Xmx6g".to_string()],
            ..daemon()
        };
        let args = invocation(&daemon, Path::new("/kotlin")).start_args(Path::new("/rd/i"));

        assert!(
            args.contains(&"-Xmx6g".to_string()),
            "an explicitly configured heap is the user's choice to make: {args:?}"
        );
    }

    #[test]
    fn stopping_asks_the_client_rather_than_compiling() {
        let daemon = daemon();
        let args = invocation(&daemon, Path::new("/kotlin")).stop_args();

        assert_eq!(
            args.last().map(String::as_str),
            Some("--daemon-stop"),
            "`--shutdown` and `-shutdown` are both forwarded to the compiler as arguments it \
             does not understand, which is how a stop silently becomes a compile: {args:?}"
        );
    }

    #[test]
    fn a_daemon_already_running_is_not_started_again() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        std::fs::write(tmp.path().join("kotlin-daemon.17157.run"), b"").expect("the temp dir is writable");
        let daemon = Daemon {
            run_dir: tmp.path().to_path_buf(),
            ..daemon()
        };

        // A java that does not exist: reaching the spawn would fail, so this
        // passing is what proves the run file was enough.
        let running = ensure_running(&Invocation {
            kotlin_home: Path::new("/kotlin"),
            jdk_home: Path::new("/no-such-jdk"),
            daemon: &daemon,
        });

        assert!(
            running,
            "the run file is how a daemon advertises itself, and starting a second one beside it \
             would double the memory for nothing"
        );
    }

    #[test]
    fn a_daemon_that_cannot_be_started_is_reported_rather_than_waited_for() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let daemon = Daemon {
            run_dir: tmp.path().join("run"),
            ..daemon()
        };

        let running = ensure_running(&Invocation {
            kotlin_home: Path::new("/kotlin"),
            jdk_home: Path::new("/no-such-jdk"),
            daemon: &daemon,
        });

        assert!(
            !running,
            "no java to start one with is a slower build, and the caller takes the launcher"
        );
    }

    /// `start` writes the initiator marker before it spawns, so whether the
    /// file comes back is what says a second start was attempted.
    ///
    /// The cost of attempting one twice is not a wasted spawn but a wasted
    /// wait: a daemon that never advertises itself takes `READY_TIMEOUT`, and
    /// every unit behind the first would pay it again in turn.
    #[test]
    fn a_start_that_failed_is_not_attempted_again_for_the_units_behind_it() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let daemon = Daemon {
            run_dir: tmp.path().join("run"),
            ..daemon()
        };
        let attempt = || {
            ensure_running(&Invocation {
                kotlin_home: Path::new("/kotlin"),
                jdk_home: Path::new("/no-such-jdk"),
                daemon: &daemon,
            })
        };
        let initiator = daemon.run_dir.join(INITIATOR);

        assert!(!attempt(), "there is no java to start one with");
        assert!(initiator.is_file(), "the first unit did attempt a start");
        std::fs::remove_file(&initiator).expect("the temp file is removable");

        assert!(!attempt(), "the second unit is told the same thing");

        assert!(
            !initiator.exists(),
            "the second unit started another daemon, and on a start that times out rather than \
             failing outright it would have waited the whole timeout again to do it"
        );

        // A start that timed out can still leave a daemon that advertises
        // itself late, and dropping its run file is what makes the remembered
        // failure a lie: without this the rest of the build takes the launcher.
        forget_stale(&daemon.run_dir);

        assert!(!attempt(), "there is still no java");
        assert!(
            initiator.is_file(),
            "forgetting the run file is the one thing that makes a start worth trying again"
        );
    }

    #[test]
    fn a_client_that_started_its_own_daemon_is_noticed() {
        let outcome = read(
            "DEBUG: trying to start a new compiler daemon\nCompilation succeeded, result code: 0",
            "",
        );

        assert!(
            outcome.started_own_daemon,
            "its daemon dies with it, so this build got no warmth and the run file that said \
             otherwise has to go"
        );
    }

    #[test]
    fn a_client_that_found_kargos_daemon_leaves_the_run_files_alone() {
        let outcome = read("DEBUG: found daemon on port 17157 (653126 ms old)\nresult code: 0", "");

        assert!(
            !outcome.started_own_daemon,
            "the daemon answered, so nothing about it is stale"
        );
    }

    #[test]
    fn forgetting_a_stale_daemon_keeps_kargos_own_files() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        std::fs::write(tmp.path().join(INITIATOR), b"kargo").expect("the temp dir is writable");
        std::fs::write(tmp.path().join(LOG), b"ready").expect("the temp dir is writable");
        std::fs::write(tmp.path().join("kotlin-daemon.17157.run"), b"").expect("the temp dir is writable");

        forget_stale(tmp.path());

        assert!(
            !tmp.path().join("kotlin-daemon.17157.run").exists(),
            "the run file is what made a dead daemon look alive"
        );
        assert!(
            tmp.path().join(INITIATOR).is_file(),
            "the initiator is what a daemon started here will watch, so it stays"
        );
        assert!(
            tmp.path().join(LOG).is_file(),
            "and the log is the record of the last start"
        );
    }

    #[test]
    fn a_stop_that_found_nothing_is_not_reported_as_one() {
        assert!(
            !stopped("EXCEPTION: Failed connecting to the daemon in 1 retries\nNo daemon found to shut down"),
            "the client exits 0 either way, so `Stopped` on the exit status would be a lie"
        );
        assert!(
            stopped("Daemon shut down"),
            "and a stop that did something has to be reported as one"
        );
    }

    #[test]
    fn a_clean_compile_is_read_as_success() {
        let outcome = read("Compilation succeeded, result code: 0\nCompilation time: 2098 ms", "");

        assert!(
            outcome.success,
            "result code 0 is the only thing that means it compiled"
        );
    }

    #[test]
    fn a_failed_compile_is_read_from_the_result_code_not_the_exit_status() {
        let outcome = read("Compilation succeeded, result code: 1", "");

        assert!(
            !outcome.success,
            "a build that failed has to fail, however cheerfully the client puts it"
        );
    }

    #[test]
    fn output_with_no_result_code_is_a_failure() {
        let outcome = read("EXCEPTION: Failed connecting to the daemon in 1 retries", "");

        assert!(
            !outcome.success,
            "the client never reached the daemon, so nothing was compiled and nothing was written"
        );
    }

    #[test]
    fn an_error_is_translated_into_the_shape_kotlinc_writes() {
        let outcome = read("ERROR\tC:/p/Bad.kt:4 \tUnresolved reference 'nope'.", "");

        assert!(
            outcome
                .diagnostics
                .contains("C:/p/Bad.kt:4: error: Unresolved reference 'nope'."),
            "one diagnostic parser reads both paths, so the client's shape has to become \
             kotlinc's: {}",
            outcome.diagnostics
        );
    }

    #[test]
    fn a_warning_keeps_its_severity() {
        let outcome = read("WARNING\t/p/A.kt:7 \tparameter is never used", "");

        assert!(
            outcome
                .diagnostics
                .contains("/p/A.kt:7: warning: parameter is never used"),
            "a warning reported as an error would fail builds that pass: {}",
            outcome.diagnostics
        );
    }

    #[test]
    fn a_report_about_the_invocation_keeps_kotlincs_prefix() {
        let outcome = read("ERROR\t\tNo source files", "");

        assert!(
            outcome.diagnostics.contains("e: error: No source files"),
            "kotlinc writes `e:` for a diagnostic with no file, and the parser knows that \
             shape: {}",
            outcome.diagnostics
        );
    }

    #[test]
    fn lines_that_are_not_reports_survive_untouched() {
        let outcome = read("DEBUG: connected to the daemon\nCompilation time: 2098 ms", "");

        assert!(
            outcome.diagnostics.contains("DEBUG: connected to the daemon"),
            "a failure with nothing parseable is dumped raw, so this is the only explanation \
             there would be: {}",
            outcome.diagnostics
        );
    }
}
