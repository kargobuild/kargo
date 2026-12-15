//! Shared harness for the opt-in end-to-end tests.
//!
//! Both `e2e_*` targets drive the real `kargo` binary against the sample
//! projects in `tests/projects/`, so the copy-the-sample, run-the-binary and
//! skip-unless-opted-in machinery lives here instead of in each of them.
//!
//! Every target links its own copy of this module and uses a subset of it, so
//! the unused parts are not dead code in any meaningful sense.
#![allow(dead_code)]

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use assert_cmd::Command;
use tempfile::TempDir;

/// Whether the opt-in end-to-end tests should run.
pub fn enabled() -> bool {
    match std::env::var("KARGO_E2E") {
        Ok(value) => !value.is_empty() && value != "0",
        Err(_) => false,
    }
}

/// Return early from the calling test unless `KARGO_E2E` is set.
///
/// A target that wants this declares the module as `#[macro_use] mod support;`.
macro_rules! require_e2e {
    ($name:expr) => {
        if !$crate::support::enabled() {
            eprintln!("skipping {}: set KARGO_E2E=1 to run it", $name);
            return;
        }
    };
}

/// The `tests/projects/` directory at the repository root.
pub fn samples_dir() -> PathBuf {
    // crates/kargo-cli -> repository root.
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("tests")
        .join("projects")
}

/// Copy a sample project into a temporary directory, skipping build output.
///
/// The sample's `.kargo/` dependency cache comes along if it is there, so a
/// developer or a CI job that has fetched the samples once pays no download,
/// and the sample itself is never modified by a test.
pub fn copy_sample(name: &str) -> TempDir {
    let source = samples_dir().join(name);
    assert!(
        source.is_dir(),
        "sample project {name} is missing at {}",
        source.display()
    );

    let tmp = TempDir::new().expect("create temp dir");
    copy_tree(&source, tmp.path());
    tmp
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("create destination directory");
    for entry in fs::read_dir(from).expect("read sample directory").flatten() {
        let path = entry.path();
        let name = entry.file_name();
        if name == "build" {
            continue;
        }
        let target = to.join(&name);
        if path.is_dir() {
            copy_tree(&path, &target);
        } else {
            fs::copy(&path, &target).expect("copy sample file");
        }
    }
}

#[allow(deprecated)]
pub fn kargo_in(dir: &Path) -> Command {
    let mut cmd = Command::cargo_bin("kargo").expect("kargo binary");
    cmd.current_dir(dir);
    // Downloading a toolchain and a dozen processor JARs is slow, and a cold
    // cache on a slow link should not read as a failure.
    cmd.timeout(std::time::Duration::from_secs(900));
    cmd
}

/// Start `kargo <args>` in `dir` with both its streams redirected to `log`,
/// and return the handle without waiting for it.
///
/// `kargo_ok` and friends run a command to completion, which cannot answer
/// what a program has printed *while it is still running*. One file for both
/// streams is the shell redirection such a program is normally watched
/// through, `kargo run > run.log 2>&1`, and it keeps the two streams in the
/// order the program wrote them.
/// The child inherits this process's environment, so `cleared` names what has
/// to be absent from it -- a `PORT` in the shell running the tests would
/// otherwise reach a service a test means to leave unconfigured.
pub fn kargo_spawn(
    dir: &Path,
    args: &[&str],
    env: &[(&str, &str)],
    cleared: &[&str],
    log: &Path,
) -> std::process::Child {
    let out = fs::File::create(log).unwrap_or_else(|e| panic!("create {}: {e}", log.display()));
    let err = out.try_clone().expect("a second handle onto the log file");

    let mut cmd = std::process::Command::new(assert_cmd::cargo::cargo_bin("kargo"));
    for name in cleared {
        cmd.env_remove(name);
    }
    cmd.args(args)
        .envs(env.iter().copied())
        .current_dir(dir)
        .stdout(std::process::Stdio::from(out))
        .stderr(std::process::Stdio::from(err))
        .spawn()
        .expect("spawn kargo")
}

/// Poll `log` until `needle` has appeared `times` times, and answer whether it
/// got there while `child` was still running.
///
/// `times` counts cumulatively from the start of the log, so a watch session's
/// second startup is `times = 2`. A child that exits before the count is
/// reached answers false immediately rather than waiting out the deadline.
pub fn appears_while_running(child: &mut std::process::Child, log: &Path, needle: &str, times: usize) -> bool {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(180);

    while std::time::Instant::now() < deadline {
        let running = child.try_wait().expect("query the child").is_none();
        if fs::read_to_string(log).unwrap_or_default().matches(needle).count() >= times {
            return running;
        }
        if !running {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }

    false
}

/// Ask `child` to stop the way a supervisor would, and wait for it to exit.
///
/// Answers whether it exited by itself. A `kargo watch` that is killed instead
/// never gets to stop the program it started, so the service it launched is
/// orphaned -- and an instrumented binary that is killed never writes its
/// coverage profile either, which is why the watch tests ask rather than kill.
///
/// Falls back to [`kill_tree`] when the ask goes unanswered, so a hung session
/// still cannot outlive the test. Windows has no SIGTERM, so there the ask is
/// the fallback.
pub fn stop_politely(child: &mut std::process::Child) -> bool {
    #[cfg(unix)]
    {
        let _ = std::process::Command::new("kill")
            .args(["-TERM", &child.id().to_string()])
            .output();

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while std::time::Instant::now() < deadline {
            if child.try_wait().expect("query the child").is_some() {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
    }

    kill_tree(child);
    false
}

/// Poll until something is listening on `port`, and answer whether it got there
/// while `child` was still running.
///
/// A log line is not the same as a bound socket: Spring Boot reports the port
/// it was given before Tomcat binds it.
pub fn binds_while_running(child: &mut std::process::Child, port: u16) -> bool {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(180);

    while std::time::Instant::now() < deadline {
        let running = child.try_wait().expect("query the child").is_none();
        if !port_is_free(port) {
            return running;
        }
        if !running {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }

    false
}

/// Whether a TCP port on loopback can be bound, which is how the watch tests
/// tell a stopped service from an orphaned one.
pub fn port_is_free(port: u16) -> bool {
    std::net::TcpListener::bind(("127.0.0.1", port)).is_ok()
}

/// Kill `child` and whatever it started.
///
/// `kargo run` spawns the program as a direct child on Kargo's own streams, so
/// killing Kargo alone would leave a server behind still holding its port.
pub fn kill_tree(child: &mut std::process::Child) {
    let pid = child.id().to_string();

    #[cfg(windows)]
    let mut reaper = std::process::Command::new("taskkill");
    #[cfg(windows)]
    reaper.args(["/T", "/F", "/PID", &pid]);

    #[cfg(unix)]
    let mut reaper = std::process::Command::new("pkill");
    #[cfg(unix)]
    reaper.args(["-9", "-P", &pid]);

    let _ = reaper.output();
    let _ = child.kill();
    let _ = child.wait();
}

/// What one `kargo` invocation produced.
pub struct Run {
    pub stdout: String,
    pub stderr: String,
    pub success: bool,
}

impl Run {
    /// Both streams, for assertions that do not care which one carried the
    /// text. Status lines go to stderr and the built program's own output to
    /// stdout, and a few assertions want either.
    pub fn combined(&self) -> String {
        format!("{}{}", self.stdout, self.stderr)
    }
}

/// Run `kargo <args>` in `dir` without asserting anything about the outcome.
pub fn kargo(dir: &Path, args: &[&str]) -> Run {
    let output = kargo_in(dir).args(args).output().expect("run kargo");
    Run {
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        success: output.status.success(),
    }
}

/// Run `kargo <args>` in `dir` and require it to succeed.
pub fn kargo_ok(dir: &Path, args: &[&str]) -> Run {
    let run = kargo(dir, args);
    assert!(run.success, "kargo {} failed:\n{}", args.join(" "), run.combined());
    run
}

/// Run `kargo <args>` in `dir` and require it to fail.
pub fn kargo_err(dir: &Path, args: &[&str]) -> Run {
    let run = kargo(dir, args);
    assert!(
        !run.success,
        "kargo {} should have failed:\n{}",
        args.join(" "),
        run.combined()
    );
    run
}

/// `build/jvm/<profile>` inside a project.
pub fn variant_dir(project: &Path, profile: &str) -> PathBuf {
    project.join("build").join("jvm").join(profile)
}

/// Where the dev build puts generated sources.
pub fn generated(project: &Path) -> PathBuf {
    variant_dir(project, "dev").join("generated")
}

pub fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

pub fn write(path: &Path, contents: &str) {
    fs::write(path, contents).unwrap_or_else(|e| panic!("write {}: {e}", path.display()));
}

/// Every file under `dir`, recursively. An unreadable directory yields nothing,
/// which lets a caller assert on "nothing was generated here" without first
/// checking that the directory exists.
pub fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            out.extend(walk(&path));
        } else {
            out.push(path);
        }
    }
    out
}

/// Entry names inside a jar, in archive order.
pub fn jar_entries(jar: &Path) -> Vec<String> {
    let archive = archive(jar);
    archive
        .file_names()
        .map(|name| {
            name.unwrap_or_else(|e| panic!("entry name in {}: {e}", jar.display()))
                .into_owned()
        })
        .collect()
}

/// The contents of one jar entry, as text.
pub fn jar_entry_text(jar: &Path, entry: &str) -> String {
    let mut archive = archive(jar);
    let mut file = archive
        .by_name(entry)
        .unwrap_or_else(|e| panic!("{entry} in {}: {e}", jar.display()));
    let mut contents = String::new();
    file.read_to_string(&mut contents)
        .unwrap_or_else(|e| panic!("read {entry} from {}: {e}", jar.display()));
    contents
}

fn archive(jar: &Path) -> zip::ZipArchive<fs::File> {
    let file = fs::File::open(jar).unwrap_or_else(|e| panic!("open {}: {e}", jar.display()));
    zip::ZipArchive::new(file).unwrap_or_else(|e| panic!("read {} as a jar: {e}", jar.display()))
}

/// Read a lockfile with its line endings normalized and `kargo-version`
/// dropped.
///
/// Kargo writes `\n`, but `core.autocrlf=true` is the common Windows default
/// and rewrites the committed file to `\r\n` on checkout. Comparing raw bytes
/// would fail on every Windows developer's machine for a reason that has
/// nothing to do with the lockfile's contents.
///
/// `kargo-version` records which Kargo wrote the file, so a release would
/// otherwise show up as a diff in every committed sample while saying nothing
/// about the resolution being compared.
pub fn lockfile_text(path: &Path) -> String {
    read(path)
        .replace("\r\n", "\n")
        .lines()
        .filter(|line| !line.starts_with("kargo-version = "))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The Android SDK root, from the environment variables Kargo itself reads.
pub fn android_sdk_root() -> Option<PathBuf> {
    ["ANDROID_HOME", "ANDROID_SDK_ROOT"]
        .into_iter()
        .filter_map(|var| std::env::var(var).ok())
        .map(PathBuf::from)
        .find(|root| root.join("platforms").is_dir())
}

/// The API levels whose `android.jar` is installed, highest first.
pub fn installed_android_platforms() -> Vec<u32> {
    let Some(root) = android_sdk_root() else {
        return Vec::new();
    };
    let mut levels: Vec<u32> = fs::read_dir(root.join("platforms"))
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let level: u32 = name.strip_prefix("android-")?.parse().ok()?;
            entry.path().join("android.jar").is_file().then_some(level)
        })
        .collect();
    levels.sort_unstable_by(|a, b| b.cmp(a));
    levels
}

/// Point a scaffolded project's `compile-sdk` at a given API level, so a test
/// never triggers an SDK download.
pub fn set_compile_sdk(project: &Path, level: u32) {
    let manifest = project.join("Kargo.toml");
    let edited: Vec<String> = read(&manifest)
        .lines()
        .map(|line| match line.trim_start().starts_with("compile-sdk") {
            true => format!("compile-sdk = {level}"),
            false => line.to_string(),
        })
        .collect();
    write(
        &manifest,
        &format!(
            "{}
",
            edited.join(
                "
"
            )
        ),
    );
}

/// Pin a scaffolded project's `java-target`, so no test downloads a JDK.
pub fn set_java_target(project: &Path, release: &str) {
    let manifest = project.join("Kargo.toml");
    let edited: Vec<String> = read(&manifest)
        .lines()
        .map(|line| match line.trim_start().starts_with("java-target") {
            true => format!("java-target = \"{release}\""),
            false => line.to_string(),
        })
        .collect();
    write(&manifest, &edited.join("\n"));
}

/// Return early from the calling test unless `KARGO_E2E` is set and the
/// Android SDK has at least `$platforms` installed platforms.
#[allow(unused_macros)]
macro_rules! require_android_platforms {
    ($name:expr, $platforms:expr) => {
        require_e2e!($name);
        if $crate::support::installed_android_platforms().len() < $platforms {
            eprintln!(
                "skipping {}: needs {} installed Android platform(s), found {:?} (set ANDROID_HOME)",
                $name,
                $platforms,
                $crate::support::installed_android_platforms()
            );
            return;
        }
    };
}
