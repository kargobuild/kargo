//! Operation: manage the build cache, compiler metadata, and Kotlin daemon.

use std::iter::once;
use std::path::{Path, PathBuf};

use kargo_compiler::build_cache::BuildCache;
use kargo_compiler::daemon;
use kargo_core::project::Metadata;
use kargo_util::fs::dir_size;
use kargo_util::ui;

/// Print cache statistics.
///
/// # Errors
///
/// Never, today: an unreadable directory is reported as empty rather than as a
/// failure. The signature is a `Result` so a future stat that can fail does
/// not change the caller.
pub fn stats() -> miette::Result<()> {
    let cwd = std::env::current_dir().ok();
    for line in stats_lines(&cache_root(), cwd.as_deref(), &daemon::running()) {
        ui::data(&line);
    }
    Ok(())
}

/// Clear the global build cache, cached dependencies, and project-level metadata.
///
/// # Errors
///
/// `KargoError::Io` if one of the directories cannot be removed.
pub fn clean() -> miette::Result<()> {
    let cwd = std::env::current_dir().ok();
    for removed in clean_at(&cache_root(), cwd.as_deref())? {
        ui::status("Removed", &removed);
    }
    Ok(())
}

// The cache a build would use is the one these commands report on and clear.
// Reading `[cache] dir` here too is what keeps `cache clean` from emptying a
// directory the build never wrote to.
fn cache_root() -> std::path::PathBuf {
    crate::ops_setup::load_config().cache.dir_path()
}

// `project_dir` is optional because the command is legal outside a project,
// where there is no `.kargo/` to report on.
fn stats_lines(cache_root: &Path, project_dir: Option<&Path>, daemons: &[String]) -> Vec<String> {
    let cache = BuildCache::new(cache_root.to_path_buf(), None);

    let artifacts = kargo_maven::cache::shared_store();
    let mut lines = vec![
        format!("Build cache: {}", cache_root.display()),
        format!("  Entries: {}", cache.entry_count()),
        format!("  Size:    {}", format_size(cache.size())),
        String::new(),
        // The larger half, and it long had no command at all.
        format!("Artifact cache: {}", artifacts.display()),
        format!("  Size:    {}", format_size(dir_size(&artifacts))),
    ];

    lines.push(String::new());
    match daemons {
        [] => lines.push("Compiler daemon: not running".to_string()),
        running => {
            lines.push("Compiler daemon:".to_string());
            lines.extend(running.iter().map(|d| format!("  {d}")));
        }
    }

    let Some(project_dir) = project_dir else {
        return lines;
    };

    let present: Vec<Metadata> = Metadata::ALL
        .into_iter()
        .filter(|kind| kind.path(project_dir).is_dir())
        .collect();
    if present.is_empty() {
        return lines;
    }

    lines.push(String::new());
    lines.push("Project metadata (.kargo/):".to_string());
    lines.extend(present.into_iter().map(|kind| {
        let size = format_size(dir_size(&kind.path(project_dir)));
        format!("  {:<14}{size}", format!("{}:", stat_label(kind)))
    }));

    lines
}

fn stat_label(kind: Metadata) -> &'static str {
    match kind {
        Metadata::Dependencies => "Dependencies",
        Metadata::Fingerprints => "Fingerprints",
        Metadata::Incremental => "Incremental",
    }
}

// One description per removal, in the order they happened.
fn clean_at(cache_root: &Path, project_dir: Option<&Path>) -> miette::Result<Vec<String>> {
    let cache = BuildCache::new(cache_root.to_path_buf(), None);
    let freed = cache.clean()?;
    let mut removed = vec![format!("build cache ({} freed)", format_size(freed))];

    let Some(project_dir) = project_dir else {
        return Ok(removed);
    };

    for kind in Metadata::ALL {
        let path = kind.path(project_dir);
        if !path.is_dir() {
            continue;
        }
        let label = clean_label(kind);
        let freed = dir_size(&path);
        if let Err(e) = std::fs::remove_dir_all(&path) {
            tracing::warn!("Failed to remove {} directory {}: {e}", label, path.display());
        }
        if freed > 0 {
            removed.push(format!("{label} ({} freed)", format_size(freed)));
        }
    }

    Ok(removed)
}

fn clean_label(kind: Metadata) -> &'static str {
    match kind {
        Metadata::Dependencies => "cached dependencies",
        Metadata::Fingerprints => "compiler metadata",
        Metadata::Incremental => "incremental state",
    }
}

/// Stop the compiler daemons Kargo started.
///
/// Addressed to the run directories under the Kargo home rather than to the
/// daemon's default location, because those are the ones Kargo owns: this used
/// to look for a `kotlin-daemon-client` launcher that the distribution does
/// not ship, so it reported "not running" on every machine, whatever was
/// running.
///
/// # Errors
///
/// Never: a daemon that cannot be reached, and a run directory that cannot be
/// cleaned up, are both reported as lines rather than as failures.
pub async fn stop_daemon() -> miette::Result<()> {
    let live = daemon::live();
    let tools = if live.is_empty() { None } else { daemon_tools().await };

    let stopping = tools.clone().unwrap_or_default();
    let reported = outcome(&live, tools.is_some(), daemon::running(), |dirs| {
        stop_each(dirs, |run_dir| ask_to_stop(&stopping, run_dir))
    });

    for line in reported {
        line.report();
    }
    Ok(())
}

// `stop` is passed in so the three answers -- nothing running, something running
// that cannot be stopped, and one line per daemon -- are decided here rather than
// inside the process spawn.
fn outcome(
    live: &[PathBuf],
    have_tools: bool,
    running: Vec<String>,
    stop: impl Fn(&[PathBuf]) -> Vec<Stopped>,
) -> Vec<Stopped> {
    match plan(live, have_tools) {
        Stop::Nothing => vec![Stopped::NoneRunning],
        Stop::Unstoppable => once(Stopped::NoTools)
            .chain(running.into_iter().map(Stopped::Also))
            .collect(),
        Stop::These(dirs) => stop(dirs),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Stop<'a> {
    /// No daemon is running.
    Nothing,
    /// One is, and there is nothing to stop it with.
    Unstoppable,
    /// Stop the daemon in each of these run directories.
    These(&'a [PathBuf]),
}

fn plan<'a>(live: &'a [PathBuf], have_tools: bool) -> Stop<'a> {
    match (live.is_empty(), have_tools) {
        (true, _) => Stop::Nothing,
        (false, false) => Stop::Unstoppable,
        (false, true) => Stop::These(live),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Stopped {
    /// Nothing was running.
    NoneRunning,
    /// Something is, and nothing can stop it.
    NoTools,
    /// Named alongside [`NoTools`](Self::NoTools).
    Also(String),
    /// This daemon was stopped.
    Daemon(String),
    /// Its run directory named a daemon that had already gone.
    AlreadyGone,
    /// The client could not be run at all.
    Failed(String),
}

impl Stopped {
    fn report(&self) {
        match self {
            Self::NoneRunning | Self::AlreadyGone => ui::status_info("Daemon", "not running"),
            Self::NoTools => ui::status_warn("Daemon", "no Kotlin toolchain and JDK to stop it with"),
            Self::Also(description) => ui::detail(description),
            Self::Daemon(description) => ui::status_success("Stopped", description),
            Self::Failed(why) => ui::status_warn("Daemon", &format!("could not be stopped: {why}")),
        }
    }
}

// `ask` is the client invocation, injected so that the deciding -- what the
// client's answer means, and what a run directory that named a dead daemon
// leaves behind -- is testable without a JVM.
fn stop_each(dirs: &[PathBuf], ask: impl Fn(&Path) -> Result<String, String>) -> Vec<Stopped> {
    dirs.iter()
        .map(|run_dir| match ask(run_dir) {
            Ok(said) if daemon::client::stopped(&said) => {
                daemon::client::forget_stale(run_dir);
                Stopped::Daemon(daemon::describe(run_dir))
            }
            Ok(_) => {
                daemon::client::forget_stale(run_dir);
                Stopped::AlreadyGone
            }
            Err(why) => Stopped::Failed(why),
        })
        .collect()
}

// Any installed pair will do: a stop connects to whatever is listening in the
// run directory, so this is about having a `java` and the client jar at all.
async fn daemon_tools() -> Option<(PathBuf, PathBuf)> {
    let cwd = std::env::current_dir().ok()?;
    if let Ok(preflight) = crate::ops_setup::preflight(&cwd, &[]).await {
        return Some((preflight.toolchain.home, preflight.jdk.home));
    }

    let kotlinc = any_installed_kotlinc(&kargo_util::dirs_path().join("toolchains"))?;
    // `<home>/bin/kotlinc`, so the distribution is two levels up.
    let kotlin_home = kotlinc.parent()?.parent()?.to_path_buf();
    let jdk = kargo_toolchain::sdk::discover_jdk(None)?;
    Some((kotlin_home, jdk.home))
}

fn ask_to_stop(tools: &(PathBuf, PathBuf), run_dir: &Path) -> Result<String, String> {
    let (kotlin_home, jdk_home) = tools;
    let stopped = daemon::Daemon::at(run_dir.to_path_buf());
    let invocation = daemon::client::Invocation {
        kotlin_home,
        jdk_home,
        daemon: &stopped,
    };

    let mut cmd = kargo_util::process::CommandBuilder::new(invocation.java().to_string_lossy().to_string());
    for arg in invocation.stop_args() {
        cmd = cmd.arg(arg);
    }

    cmd.exec()
        .map(|output| {
            format!(
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            )
        })
        .map_err(|e| e.to_string())
}

fn any_installed_kotlinc(toolchains_dir: &Path) -> Option<std::path::PathBuf> {
    std::fs::read_dir(toolchains_dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| kargo_toolchain::discovery::launcher(&entry.path(), "kotlinc"))
        .find(|bin| bin.is_file())
}

fn format_size(bytes: u64) -> String {
    if bytes >= 1024 * 1024 * 1024 {
        format!("{:.1} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    } else if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn write(path: &Path, bytes: &[u8]) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("the temp parent directory is writable");
        }
        std::fs::write(path, bytes).expect("the temp file is writable");
    }

    /// A project with every kind of `.kargo/` metadata populated.
    fn project_with_metadata(root: &Path) -> PathBuf {
        let kargo_dir = root.join(".kargo");
        write(&kargo_dir.join("dependencies").join("lib.jar"), &[7u8; 2048]);
        write(&kargo_dir.join("fingerprints").join("ap.mtime"), b"1");
        write(
            &kargo_dir
                .join("incremental")
                .join("jvm")
                .join("dev")
                .join("main")
                .join("caches"),
            &[3u8; 4096],
        );
        root.to_path_buf()
    }

    #[test]
    fn format_size_switches_unit_at_each_threshold() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(1023), "1023 B");
        assert_eq!(format_size(1024), "1.0 KB");
        assert_eq!(format_size(1024 * 1024), "1.0 MB");
        assert_eq!(format_size(1024 * 1024 * 1024), "1.0 GB");
        assert_eq!(
            format_size(1024 * 1024 * 1024 * 3 / 2),
            "1.5 GB",
            "sizes are reported to one decimal so a 1.5 GB cache does not read as 1 GB"
        );
    }

    #[test]
    fn stats_lines_reports_an_empty_cache_without_a_project_section() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");

        let lines = stats_lines(&tmp.path().join("build-cache"), None, &[]);

        assert_eq!(
            lines.len(),
            8,
            "the build cache's path, entries and size, the artifact cache's path and size, then              whether a daemon is running: {lines:?}"
        );
        assert!(lines[1].contains("Entries: 0"), "got: {lines:?}");
        assert!(lines[2].contains("0 B"), "got: {lines:?}");
    }

    /// The artifacts are the larger half of what Kargo keeps, and until the
    /// machine-wide store existed no command reported them at all.
    #[test]
    fn stats_lines_reports_the_artifact_cache() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");

        let report = stats_lines(&tmp.path().join("build-cache"), None, &[]).join("\n");

        assert!(report.contains("Artifact cache:"), "got: {report}");
        assert!(
            report.contains(&kargo_maven::cache::shared_store().display().to_string()),
            "the path has to be the one artifacts are actually written to: {report}"
        );
    }

    #[test]
    fn stats_lines_adds_a_project_section_for_cached_metadata() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let project = project_with_metadata(tmp.path());

        let report = stats_lines(&tmp.path().join("build-cache"), Some(&project), &[]).join("\n");

        assert!(report.contains("Project metadata (.kargo/):"), "got: {report}");
        assert!(
            report.contains("Dependencies: 2.0 KB"),
            "the dependency cache size has to be reported: {report}"
        );
        assert!(report.contains("Fingerprints: "), "got: {report}");
        assert!(
            report.contains("Incremental:  4.0 KB"),
            "the incremental state outweighs the fingerprints by orders of magnitude: {report}"
        );
    }

    /// Every project is in this state after a `kargo clean` that predates the
    /// state being reclaimed, and it is where both the missing section and the
    /// missing removal hid.
    #[test]
    fn stats_lines_reports_a_project_holding_only_incremental_state() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let state = tmp.path().join(".kargo").join("incremental").join("jvm").join("dev");
        write(&state.join("main").join("caches"), &[1u8; 1024]);

        let report = stats_lines(&tmp.path().join("build-cache"), Some(tmp.path()), &[]).join("\n");

        assert!(
            report.contains("Project metadata (.kargo/):"),
            "a section gated on the other two kinds claims the project holds nothing: {report}"
        );
        assert!(report.contains("Incremental:  1.0 KB"), "got: {report}");
    }

    #[test]
    fn stats_lines_omits_the_project_section_when_nothing_is_cached() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");

        let lines = stats_lines(&tmp.path().join("build-cache"), Some(tmp.path()), &[]);

        assert_eq!(
            lines.len(),
            8,
            "a project that has never been built adds nothing to the two caches and the daemon              line that are always reported: {lines:?}"
        );
    }

    #[test]
    fn clean_at_removes_the_project_metadata_and_says_what_it_freed() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let project = project_with_metadata(tmp.path());

        let removed =
            clean_at(&tmp.path().join("build-cache"), Some(&project)).expect("cleaning a temp cache succeeds");

        assert!(
            !project.join(".kargo").join("dependencies").exists(),
            "the cached dependencies were not removed"
        );
        assert!(
            !project.join(".kargo").join("fingerprints").exists(),
            "the fingerprints were not removed"
        );
        let report = removed.join("\n");
        assert!(report.contains("build cache"), "got: {report}");
        assert!(
            report.contains("cached dependencies (2.0 KB freed)"),
            "the freed amount is what makes the line worth printing: {report}"
        );
        assert!(report.contains("compiler metadata"), "got: {report}");
        assert!(
            !project.join(".kargo").join("incremental").exists(),
            "no other command reclaims the incremental state, so leaving it leaves it forever"
        );
        assert!(
            report.contains("incremental state (4.0 KB freed)"),
            "the largest of the three has to be accounted for: {report}"
        );
    }

    #[test]
    fn clean_at_outside_a_project_touches_only_the_build_cache() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");

        let removed = clean_at(&tmp.path().join("build-cache"), None).expect("cleaning succeeds");

        assert_eq!(
            removed.len(),
            1,
            "with no project there is only the global cache to report: {removed:?}"
        );
    }

    #[test]
    fn clean_at_reports_nothing_extra_for_an_unbuilt_project() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");

        let removed = clean_at(&tmp.path().join("build-cache"), Some(tmp.path())).expect("cleaning succeeds");

        assert_eq!(
            removed.len(),
            1,
            "absent directories are not reported as removed: {removed:?}"
        );
    }

    #[test]
    fn clean_at_is_idempotent() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let cache_root = tmp.path().join("build-cache");
        let project = project_with_metadata(tmp.path());

        clean_at(&cache_root, Some(&project)).expect("the first clean succeeds");
        let second = clean_at(&cache_root, Some(&project)).expect("cleaning an already-clean cache is not an error");

        assert_eq!(
            second.len(),
            1,
            "a second clean finds only the build cache to report: {second:?}"
        );
    }

    /// A toolchain directory holding a `kotlinc` launcher under both names, so
    /// the fixture works on either platform.
    fn fake_toolchain(root: &Path, name: &str) -> PathBuf {
        let bin = root.join(name).join("bin");
        std::fs::create_dir_all(&bin).expect("the temp dir is writable");
        for launcher in ["kotlinc", "kotlinc.bat"] {
            write(&bin.join(launcher), b"#!/bin/sh\n");
        }
        bin
    }

    #[test]
    fn no_toolchains_directory_yields_no_kotlinc() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");

        assert_eq!(
            any_installed_kotlinc(&tmp.path().join("absent")),
            None,
            "a machine that has never installed a toolchain cannot be running a daemon"
        );
    }

    #[test]
    fn an_empty_toolchains_directory_yields_no_kotlinc() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let toolchains = tmp.path().join("toolchains");
        std::fs::create_dir_all(&toolchains).expect("the temp dir is writable");

        assert_eq!(any_installed_kotlinc(&toolchains), None);
    }

    #[test]
    fn an_installed_toolchain_yields_its_kotlinc() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let toolchains = tmp.path().join("toolchains");
        let bin = fake_toolchain(&toolchains, "kotlin-2.3.0");

        let found = any_installed_kotlinc(&toolchains).expect("the launcher is there");

        assert!(
            found.starts_with(&bin),
            "the launcher should come from the installed toolchain's bin: {}",
            found.display()
        );
    }

    #[test]
    fn a_toolchain_directory_with_no_launcher_is_skipped() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let toolchains = tmp.path().join("toolchains");
        // A half-extracted or hand-deleted toolchain, which is a real state to
        // find on disk after an interrupted install.
        std::fs::create_dir_all(toolchains.join("kotlin-broken").join("bin")).expect("the temp dir is writable");
        fake_toolchain(&toolchains, "kotlin-working");

        let found = any_installed_kotlinc(&toolchains).expect("one of them works");

        assert!(
            found.to_string_lossy().contains("kotlin-working"),
            "the broken directory must not be returned: {}",
            found.display()
        );
    }

    #[test]
    fn nothing_running_is_nothing_to_stop() {
        assert_eq!(
            plan(&[], true),
            Stop::Nothing,
            "a stop on a machine with no daemon has to say so rather than claim a stop"
        );
    }

    #[test]
    fn a_daemon_with_nothing_to_stop_it_with_is_still_reported() {
        let live = [PathBuf::from("/rd/abc")];

        assert_eq!(
            plan(&live, false),
            Stop::Unstoppable,
            "`something is running and I cannot stop it` is the useful answer, not silence"
        );
    }

    #[test]
    fn every_live_run_directory_is_stopped() {
        let live = [PathBuf::from("/rd/abc"), PathBuf::from("/rd/def")];

        assert_eq!(
            plan(&live, true),
            Stop::These(&live),
            "one daemon per compiler version, so a machine that built two projects has two"
        );
    }

    #[test]
    fn a_machine_with_no_daemon_reports_one_line_and_stops_nothing() {
        let reported = outcome(&[], true, vec![], |_| panic!("there is nothing to stop"));

        assert_eq!(reported, vec![Stopped::NoneRunning]);
    }

    #[test]
    fn a_daemon_that_cannot_be_stopped_is_named_anyway() {
        let live = [PathBuf::from("/rd/abc")];
        let running = vec!["Kotlin 2.4.21, JDK at /jdks/25".to_string()];

        let reported = outcome(&live, false, running, |_| panic!("there is nothing to stop it with"));

        assert_eq!(
            reported,
            vec![
                Stopped::NoTools,
                Stopped::Also("Kotlin 2.4.21, JDK at /jdks/25".to_string())
            ],
            "`something is running and I cannot stop it` has to say which something"
        );
    }

    #[test]
    fn daemons_that_can_be_stopped_are_handed_to_the_stopper() {
        let live = [PathBuf::from("/rd/abc")];

        let reported = outcome(&live, true, vec![], |dirs| {
            dirs.iter().map(|_| Stopped::Daemon("a daemon".to_string())).collect()
        });

        assert_eq!(reported, vec![Stopped::Daemon("a daemon".to_string())]);
    }

    #[test]
    fn a_daemon_that_answers_a_stop_is_reported_as_stopped() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let run_dir = tmp.path().join("abc");
        std::fs::create_dir_all(&run_dir).expect("the temp dir is writable");
        std::fs::write(run_dir.join("kotlin-daemon.1.run"), b"").expect("the temp dir is writable");
        daemon::mark(&run_dir, "Kotlin 2.4.21, JDK at /jdks/25").expect("the temp dir is writable");

        let reported = stop_each(std::slice::from_ref(&run_dir), |_| Ok("Daemon shut down".to_string()));

        assert_eq!(
            reported,
            vec![Stopped::Daemon("Kotlin 2.4.21, JDK at /jdks/25".to_string())],
            "what it held is the useful half of the line"
        );
        assert!(
            !run_dir.join("kotlin-daemon.1.run").exists(),
            "the run file described a daemon that is now gone, and leaving it would have the \
             next build skip starting one"
        );
    }

    #[test]
    fn a_run_directory_whose_daemon_had_already_gone_says_so() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let run_dir = tmp.path().join("abc");
        std::fs::create_dir_all(&run_dir).expect("the temp dir is writable");
        std::fs::write(run_dir.join("kotlin-daemon.1.run"), b"").expect("the temp dir is writable");

        let reported = stop_each(std::slice::from_ref(&run_dir), |_| {
            Ok("No daemon found to shut down".to_string())
        });

        assert_eq!(
            reported,
            vec![Stopped::AlreadyGone],
            "the client exits 0 either way, so `Stopped` here would be a claim about nothing"
        );
        assert!(
            !run_dir.join("kotlin-daemon.1.run").exists(),
            "the stale file is what made it look alive"
        );
    }

    #[test]
    fn a_client_that_will_not_run_is_reported_rather_than_swallowed() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");

        let reported = stop_each(&[tmp.path().to_path_buf()], |_| Err("no java".to_string()));

        assert_eq!(
            reported,
            vec![Stopped::Failed("no java".to_string())],
            "a stop that could not be attempted must not read as one that succeeded"
        );
    }

    #[test]
    fn every_daemon_gets_its_own_line() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let dirs = [tmp.path().join("a"), tmp.path().join("b")];
        for dir in &dirs {
            std::fs::create_dir_all(dir).expect("the temp dir is writable");
        }

        let reported = stop_each(&dirs, |_| Ok("Daemon shut down".to_string()));

        assert_eq!(
            reported.len(),
            2,
            "one daemon per compiler version, so a machine that built two projects has two"
        );
    }

    #[test]
    fn the_stats_say_when_no_daemon_is_running() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");

        let lines = stats_lines(&tmp.path().join("cache"), None, &[]);

        assert!(
            lines.contains(&"Compiler daemon: not running".to_string()),
            "a daemon nothing reports on is one nobody knows to stop: {lines:?}"
        );
    }

    #[test]
    fn the_stats_name_every_daemon_that_is_running() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let running = ["Kotlin 2.4.21, JDK at /jdks/25".to_string()];

        let lines = stats_lines(&tmp.path().join("cache"), None, &running);

        assert!(
            lines.iter().any(|line| line.contains("2.4.21")),
            "which compiler it holds is what decides whether it is the one you want: {lines:?}"
        );
    }
}
