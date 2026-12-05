//! JVM Kotlin compiler (kotlinc) invocation and argument building.
//!
//! Implements [`TargetCompiler`] for JVM and Android JVM targets.
//!
//! Two ways to reach the compiler, with the same arguments either way: the
//! `kotlinc` launcher, which starts a JVM and a cold compiler per build, and
//! the [daemon client](crate::daemon::client), which hands those arguments to
//! a compiler that is already warm. The launcher is the fallback -- a
//! distribution without the daemon jars, or a build that asked for no daemon.

use std::path::{Path, PathBuf};

use kargo_core::target::KotlinTarget;
use kargo_toolchain::discovery::ToolchainPaths;
use kargo_util::errors::KargoError;

use crate::argfile;
use crate::classpath::to_classpath_string;
use crate::daemon::{self, Daemon};
use crate::dispatch::TargetCompiler;
use crate::env::BuildEnv;
use crate::unit::{CompilationOutput, CompilationUnit, Diagnostic, DiagnosticSeverity};

struct Compiled {
    success: bool,
    /// Everything the compiler said, in the shape `kotlinc` writes it.
    output: String,
}

/// Compiler backend for JVM and Android JVM targets.
pub struct JvmCompiler {
    target: KotlinTarget,
    toolchain: ToolchainPaths,
    jdk_home: PathBuf,
    /// The daemon to compile in, or `None` to spawn the launcher.
    daemon: Option<Daemon>,
}

impl JvmCompiler {
    /// Bind a JVM compiler to one target, toolchain and JDK home.
    pub fn new(target: KotlinTarget, toolchain: ToolchainPaths, jdk_home: PathBuf) -> Self {
        Self {
            target,
            toolchain,
            jdk_home,
            daemon: None,
        }
    }

    /// Compile in this daemon rather than a fresh JVM per build.
    ///
    /// Ignored when the distribution does not ship the daemon jars, because
    /// the alternative -- failing a build over a missing daemon -- is worse
    /// than compiling it the slow way.
    pub fn with_daemon(mut self, daemon: Daemon) -> Self {
        if daemon::client::Invocation::available(&self.toolchain.home) {
            self.daemon = Some(daemon);
        } else {
            tracing::debug!(
                "no daemon jars in {}, compiling with the kotlinc launcher",
                self.toolchain.home.display()
            );
        }
        self
    }

    fn invoke(
        &self,
        unit: &CompilationUnit,
        sources: &[PathBuf],
        env: &BuildEnv,
        output_dir: &PathBuf,
    ) -> miette::Result<CompilationOutput> {
        if sources.is_empty() {
            return Ok(CompilationOutput {
                classes_dir: output_dir.clone(),
                success: true,
                diagnostics: vec![],
            });
        }

        std::fs::create_dir_all(output_dir).map_err(KargoError::Io)?;

        let args = build_args(unit, sources, output_dir);

        let argfile_path = env.build_dir().join(format!("kotlinc-{}-args.txt", unit.name));
        let argfile_arg = argfile::write(&argfile_path, &args)?;

        let compiled = match &self.daemon {
            Some(daemon) => self.through_daemon(daemon, &argfile_arg, env, &unit.name)?,
            None => self.through_launcher(&argfile_arg, env)?,
        };

        let mut diagnostics = parse_diagnostics(&compiled.output, "");
        if !compiled.success && diagnostics.is_empty() {
            let raw = compiled.output.trim().to_string();
            if !raw.is_empty() {
                diagnostics.push(Diagnostic {
                    severity: DiagnosticSeverity::Error,
                    message: raw,
                    file: None,
                    line: None,
                });
            }
        }

        Ok(CompilationOutput {
            classes_dir: output_dir.clone(),
            success: compiled.success,
            diagnostics,
        })
    }

    fn through_daemon(
        &self,
        daemon: &Daemon,
        argfile_arg: &str,
        env: &BuildEnv,
        unit_name: &str,
    ) -> miette::Result<Compiled> {
        let invocation = daemon::client::Invocation {
            kotlin_home: &self.toolchain.home,
            jdk_home: &self.jdk_home,
            daemon,
        };
        if !daemon::client::ensure_running(&invocation) {
            tracing::debug!("no daemon to compile in, spawning the launcher");
            return self.through_launcher(argfile_arg, env);
        }

        let args = invocation.compile_args(argfile_arg);
        tracing::debug!("daemon client: {} {}", invocation.java().display(), args.join(" "));

        let log = env.build_dir().join(format!("daemon-{unit_name}.log"));
        let logged = self.spawn_logging_to(&invocation.java(), &args, env, &log)?;
        let read = daemon::client::read(&logged.output, "");
        if read.started_own_daemon {
            tracing::debug!("the daemon Kargo recorded did not answer; forgetting it");
            daemon::client::forget_stale(&daemon.run_dir);
        }

        Ok(Compiled {
            success: read.success,
            output: read.diagnostics,
        })
    }

    // The launcher starts a JVM and a cold compiler, which is the cost the
    // daemon path exists to avoid.
    fn through_launcher(&self, argfile_arg: &str, env: &BuildEnv) -> miette::Result<Compiled> {
        let kotlinc_bin = self.compiler_binary(&self.toolchain);
        tracing::debug!("kotlinc: {} {argfile_arg}", kotlinc_bin.display());

        let output = self.spawn(&kotlinc_bin, &[argfile_arg.to_string()], env, "kotlinc")?;
        Ok(Compiled {
            success: output.status.success(),
            output: format!(
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ),
        })
    }

    fn spawn(
        &self,
        program: &Path,
        args: &[String],
        env: &BuildEnv,
        name: &str,
    ) -> miette::Result<std::process::Output> {
        self.command(program, args, env).exec().map_err(|e| {
            KargoError::ProcessSpawn {
                program: name.to_string(),
                message: e.to_string(),
            }
            .into()
        })
    }

    // The child's output goes to `log` rather than a pipe, so a daemon it
    // leaves behind cannot hold Kargo open.
    fn spawn_logging_to(
        &self,
        program: &Path,
        args: &[String],
        env: &BuildEnv,
        log: &Path,
    ) -> miette::Result<kargo_util::process::Logged> {
        self.command(program, args, env)
            .exec_logging_to(log)
            .map_err(|e| KargoError::ProcessSpawn {
                program: "java".to_string(),
                message: e.to_string(),
            })
            .map_err(Into::into)
    }

    fn command(&self, program: &Path, args: &[String], env: &BuildEnv) -> kargo_util::process::CommandBuilder {
        let mut cmd = kargo_util::process::CommandBuilder::new(program.to_string_lossy().to_string())
            .env("JAVA_HOME", self.jdk_home.to_string_lossy().to_string());
        for arg in args {
            cmd = cmd.arg(arg.clone());
        }
        for (k, v) in &env.vars {
            cmd = cmd.env(k, v);
        }
        cmd
    }
}

impl TargetCompiler for JvmCompiler {
    fn compile(
        &self,
        unit: &CompilationUnit,
        sources: &[PathBuf],
        env: &BuildEnv,
    ) -> miette::Result<CompilationOutput> {
        self.invoke(unit, sources, env, &unit.output_dir)
    }

    fn check_only(
        &self,
        unit: &CompilationUnit,
        sources: &[PathBuf],
        env: &BuildEnv,
    ) -> miette::Result<CompilationOutput> {
        let tmp = tempfile::tempdir().map_err(KargoError::Io)?;
        let tmp_out = tmp.path().to_path_buf();
        self.invoke(unit, sources, env, &tmp_out)
    }

    fn target(&self) -> KotlinTarget {
        self.target
    }

    fn compiler_binary(&self, toolchain: &ToolchainPaths) -> PathBuf {
        toolchain.kotlinc.clone()
    }
}

/// Flags Kargo passes whatever the unit, hashed so that editing them recompiles.
/// `-no-reflect` because nothing puts kotlin-reflect on the runtime classpath.
pub const ADDED_FLAGS: [&str; 1] = ["-no-reflect"];

/// The argument that makes `outputs` friends of the unit being compiled, so
/// its `internal` declarations are visible.
///
/// Kotlin scopes `internal` to a module, and a module here is one unit. A
/// source set sees `internal` in the sets above it and a test sees `internal`
/// in the main code it covers, so both are friendships separate compiler
/// invocations would otherwise hide. Only the JVM backends take the flag;
/// anything else pays that visibility rather than failing on an argument its
/// compiler cannot parse.
///
/// Goes in the unit's `compiler_args`, which the fingerprint already covers.
pub fn friend_paths(target: KotlinTarget, outputs: &[PathBuf]) -> Option<String> {
    if outputs.is_empty() || !matches!(target, KotlinTarget::Jvm | KotlinTarget::Android) {
        return None;
    }

    let joined = outputs
        .iter()
        .map(|path| path.to_string_lossy().to_string())
        .collect::<Vec<_>>()
        .join(",");
    Some(format!("-Xfriend-paths={joined}"))
}

/// The `kotlinc` arguments for one unit, in the order they are written to the
/// [argfile](crate::argfile).
///
/// `sources` is the unit's sources already expanded, so that a caller that has
/// to look at the list first — to decide there is nothing to compile — does
/// not walk the generated directories twice.
pub fn build_args(unit: &CompilationUnit, sources: &[PathBuf], output_dir: &Path) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "-d".into(),
        output_dir.to_string_lossy().into(),
        "-jvm-target".into(),
        unit.java_target.clone(),
        "-module-name".into(),
        unit.name.clone(),
    ];
    args.extend(ADDED_FLAGS.iter().map(|flag| (*flag).to_string()));

    if !unit.classpath.is_empty() {
        args.push("-classpath".into());
        args.push(to_classpath_string(&unit.classpath));
    }

    args.extend(unit.compiler_args.iter().cloned());

    for src in sources {
        args.push(src.to_string_lossy().into());
    }

    args
}

/// The diagnostics in a compiler's output.
///
/// `pub(crate)` for the [build-tools backend](crate::buildtools), whose shim
/// prints in this same format so that there is one parser rather than two that
/// could disagree.
pub(crate) fn parse_diagnostics(stdout: &str, stderr: &str) -> Vec<Diagnostic> {
    let mut diagnostics = Vec::new();
    let combined = format!("{stdout}\n{stderr}");

    for line in combined.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        if trimmed.contains(": error:") {
            diagnostics.push(parse_diagnostic_line(trimmed, DiagnosticSeverity::Error));
        } else if trimmed.contains(": warning:") {
            diagnostics.push(parse_diagnostic_line(trimmed, DiagnosticSeverity::Warning));
        } else if trimmed.contains(": info:") {
            diagnostics.push(parse_diagnostic_line(trimmed, DiagnosticSeverity::Info));
        }
    }

    diagnostics
}

fn parse_diagnostic_line(line: &str, severity: DiagnosticSeverity) -> Diagnostic {
    // kotlinc format: "file.kt:line:col: severity: message"
    let parts: Vec<&str> = line
        .splitn(
            2,
            match severity {
                DiagnosticSeverity::Error => ": error:",
                DiagnosticSeverity::Warning => ": warning:",
                DiagnosticSeverity::Info => ": info:",
            },
        )
        .collect();

    let (file, line_num) = parts.first().map(|l| split_location(l)).unwrap_or((None, None));

    let message = parts.get(1).unwrap_or(&line).trim().to_string();

    Diagnostic {
        severity,
        message,
        file,
        line: line_num,
    }
}

// kotlinc writes `file:line:column`, javac `file:line`, and some diagnostics
// carry no position at all. Only a trailing all-digit segment is a position,
// which is what keeps the `C:` of a Windows path part of the file name.
//
// A location with no position yields no file either: what is left is then
// kotlinc's own `e`/`w` severity prefix rather than a path, and reporting that as
// the file is worse than reporting nothing.
fn split_location(location: &str) -> (Option<String>, Option<u32>) {
    let mut rest = location;
    // At most two, since the only positions kotlinc writes are line and column.
    let mut positions: Vec<u32> = Vec::with_capacity(2);

    while positions.len() < 2 {
        let Some((head, tail)) = rest.rsplit_once(':') else {
            break;
        };
        let Ok(value) = tail.parse::<u32>() else {
            break;
        };
        positions.push(value);
        rest = head;
    }

    if positions.is_empty() || rest.is_empty() {
        return (None, None);
    }

    // Collected right to left, so the line is the leftmost — and therefore the
    // last — position found. Taking the first would report the column.
    (Some(rest.to_string()), positions.last().copied())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A distribution `lib/` holding the jars a daemon needs, or all but one.
    fn distribution(root: &std::path::Path, complete: bool) -> PathBuf {
        let lib = root.join("lib");
        std::fs::create_dir_all(&lib).expect("the temp dir is writable");
        let jars = [
            "kotlin-daemon-client.jar",
            "kotlin-compiler.jar",
            "kotlin-stdlib.jar",
            "kotlin-daemon.jar",
        ];
        for jar in jars {
            if !complete && jar == "kotlin-daemon.jar" {
                continue;
            }
            std::fs::write(lib.join(jar), b"jar").expect("the temp dir is writable");
        }
        root.to_path_buf()
    }

    fn compiler(home: PathBuf) -> JvmCompiler {
        JvmCompiler::new(
            KotlinTarget::Jvm,
            ToolchainPaths {
                home,
                version: kargo_toolchain::version::KotlinVersion::new(2, 3, 0),
                kotlinc: PathBuf::from("kotlinc"),
                kotlin_native: None,
            },
            PathBuf::from("/jdks/25"),
        )
    }

    fn daemon(run_dir: PathBuf) -> Daemon {
        Daemon::at(run_dir)
    }

    #[test]
    fn a_distribution_with_the_daemon_jars_compiles_in_a_daemon() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let home = distribution(tmp.path(), true);

        let compiler = compiler(home).with_daemon(daemon(tmp.path().join("rd")));

        assert!(
            compiler.daemon.is_some(),
            "the jars are there, so the build gets a warm compiler"
        );
    }

    #[test]
    fn a_distribution_missing_a_daemon_jar_falls_back_to_the_launcher() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let home = distribution(tmp.path(), false);

        let compiler = compiler(home).with_daemon(daemon(tmp.path().join("rd")));

        assert!(
            compiler.daemon.is_none(),
            "failing a build over a missing daemon jar would be worse than compiling it slowly"
        );
    }

    /// The severities, paired with the marker `kotlinc` writes for each.
    const SEVERITIES: [(DiagnosticSeverity, &str); 3] = [
        (DiagnosticSeverity::Error, "error"),
        (DiagnosticSeverity::Warning, "warning"),
        (DiagnosticSeverity::Info, "info"),
    ];

    #[test]
    fn parse_diagnostics_recognises_each_severity() {
        for (severity, marker) in SEVERITIES {
            let out = format!("Main.kt:3:1: {marker}: something happened");

            let diagnostics = parse_diagnostics(&out, "");

            assert_eq!(diagnostics.len(), 1, "`{marker}` should parse as one entry");
            assert_eq!(diagnostics[0].severity, severity);
            assert_eq!(diagnostics[0].message, "something happened");
        }
    }

    #[test]
    fn parse_diagnostics_reads_both_streams() {
        let diagnostics = parse_diagnostics("Main.kt:1:1: warning: from stdout", "Main.kt:2:1: error: from stderr");

        assert_eq!(
            diagnostics.len(),
            2,
            "kotlinc splits its output across both streams, so both are parsed"
        );
        assert_eq!(diagnostics[0].message, "from stdout");
        assert_eq!(diagnostics[1].message, "from stderr");
    }

    #[test]
    fn parse_diagnostics_ignores_lines_that_are_not_diagnostics() {
        let out = concat!(
            "\n",
            "   \n",
            "warning: this line has no severity marker in kotlinc's format\n",
            "Compilation completed successfully\n",
        );

        assert!(
            parse_diagnostics(out, "").is_empty(),
            "progress chatter must not be reported as a diagnostic"
        );
    }

    #[test]
    fn parse_diagnostics_takes_the_first_matching_severity_on_a_line() {
        // The branches are checked error-first, so a line mentioning both is an
        // error. kotlinc does this when it relays a warning inside an error.
        let diagnostics = parse_diagnostics("Main.kt:1:1: error: see the warning: above", "");

        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].severity, DiagnosticSeverity::Error);
    }

    #[test]
    fn parse_diagnostics_on_empty_output_is_empty() {
        assert!(parse_diagnostics("", "").is_empty());
    }

    #[test]
    fn a_diagnostic_line_keeps_the_file_and_the_message() {
        let d = parse_diagnostic_line(
            "src/Main.kt:7:12: error: unresolved reference: foo",
            DiagnosticSeverity::Error,
        );

        assert_eq!(d.file.as_deref(), Some("src/Main.kt"));
        assert_eq!(
            d.message, "unresolved reference: foo",
            "a message containing a colon has to survive intact"
        );
    }

    #[test]
    fn a_windows_path_is_reconstructed_with_its_drive_letter() {
        let d = parse_diagnostic_line(r"C:\src\Main.kt:7:12: error: boom", DiagnosticSeverity::Error);

        assert_eq!(
            d.file.as_deref(),
            Some(r"C:\src\Main.kt"),
            "the colon after the drive letter must not be mistaken for a position \
             separator, or every Windows diagnostic names the wrong file"
        );
    }

    #[test]
    fn the_line_field_holds_the_line_not_the_column() {
        // The error below is at line 7, column 12. Reporting 12 is what an
        // editor following `ui::diagnostic` would jump to.
        let d = parse_diagnostic_line("Main.kt:7:12: error: boom", DiagnosticSeverity::Error);

        assert_eq!(d.line, Some(7), "the line comes before the column");
    }

    #[test]
    fn a_location_with_no_position_yields_neither_file_nor_line() {
        // kotlinc prefixes a fileless diagnostic with its own `e`/`w`, which is
        // all that is left here once the severity marker is split off.
        let (file, line) = split_location("e");

        assert_eq!(file, None, "`e` is a severity prefix, not a path");
        assert_eq!(line, None);
    }

    #[test]
    fn a_windows_path_with_no_position_is_not_split_at_the_drive_letter() {
        let (file, line) = split_location(r"C:\src\Main.kt");

        assert_eq!(
            (file, line),
            (None, None),
            "the drive letter is not a line number, so there is no position to report"
        );
    }

    #[test]
    fn a_location_whose_trailing_segment_is_not_numeric_has_no_position() {
        let (file, line) = split_location("Main.kt:oops");

        assert_eq!((file, line), (None, None));
    }

    #[test]
    fn a_diagnostic_with_only_a_line_and_no_column_is_parsed() {
        // javac relays its own diagnostics as `file:line:`, with no column.
        let d = parse_diagnostic_line("Gen.java:42: error: boom", DiagnosticSeverity::Error);

        assert_eq!(d.file.as_deref(), Some("Gen.java"));
        assert_eq!(
            d.line,
            Some(42),
            "with one position segment there is nothing to confuse it with"
        );
    }

    #[test]
    fn a_diagnostic_with_no_position_has_no_line() {
        let d = parse_diagnostic_line("e: warning: a global warning", DiagnosticSeverity::Warning);

        assert_eq!(d.line, None, "a diagnostic that names no position must not invent one");
        assert_eq!(d.message, "a global warning");
    }

    #[test]
    fn each_severity_splits_on_its_own_marker() {
        for (severity, marker) in SEVERITIES {
            let d = parse_diagnostic_line(&format!("Main.kt:1:1: {marker}: the message"), severity);

            assert_eq!(
                d.message, "the message",
                "splitting on `: {marker}:` has to leave only the message"
            );
        }
    }
}
