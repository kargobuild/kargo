//! Operation: type-check without producing output artifacts.
//!
//! Runs the compiler in check-only mode to validate sources and report
//! diagnostics without writing .class files to the build directory.
//!
//! The sources it checks are the build's: [`ops_build::prepare`] generates
//! `BuildConfig.kt` and runs the annotation processors first, and
//! [`ops_build::assemble_flat_unit`] describes what the compiler is handed. A
//! check that assembled its own reported unresolved references to code the
//! build compiles.
//!
//! It is also gated: [`Gate`] keeps a fingerprint of the unit it last checked
//! successfully, under its own key so the build's marker and this one cannot
//! satisfy each other.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use kargo_compiler::diagnostics;
use kargo_compiler::dispatch;
use kargo_compiler::fingerprint::{self, Fingerprint};
use kargo_compiler::incremental::{self, Decision};
use kargo_compiler::unit::{CompilationOutput, CompilationUnit, Diagnostic, DiagnosticSeverity};
use kargo_core::target::KotlinTarget;
use kargo_util::errors::KargoError;
use kargo_util::ui;

use crate::ops_build::{self, BuildOptions};
use crate::ops_setup;
use crate::BuildContext;

// The name the check unit is fingerprinted under. Must not be `main`: the
// markers for every unit share one directory and are keyed by this name, so a
// check that recorded `main` would make the next `build` skip compiling and
// leave `classes/` empty.
const CHECK_UNIT: &str = "check";

/// Whether the compiler ran, or the fingerprint already had the answer.
pub enum Verdict {
    /// The type-check ran, over the sources [`Checked::sources`] counts.
    Passed,
    /// Nothing the last successful check reads had changed since it ran.
    UpToDate,
}

/// What the closing line reports: how much was checked, what it was checked
/// for, and how long it took.
///
/// Shaped like the build's `Finished` line so a slow check leaves a number to
/// compare against the next one.
pub struct Checked<'a> {
    /// How many source files the compiler was handed.
    pub sources: usize,
    /// The target that was checked.
    pub target: KotlinTarget,
    /// The profile whose compiler arguments and generated sources were used.
    pub profile: &'a str,
    /// Wall time of the whole command.
    pub elapsed: Duration,
    /// Whether that time was spent type-checking or answering from the marker.
    pub verdict: Verdict,
}

/// Render one diagnostic in the `file:line: severity: message` shape editors
/// parse. A diagnostic missing a line keeps the file, and one missing both
/// keeps neither rather than printing an empty location.
pub fn format_diagnostic(diagnostic: &Diagnostic) -> String {
    let severity = match diagnostic.severity {
        DiagnosticSeverity::Error => "error",
        DiagnosticSeverity::Warning => "warning",
        DiagnosticSeverity::Info => "info",
    };
    let location = match (&diagnostic.file, diagnostic.line) {
        (Some(file), Some(line)) => format!("{file}:{line}: "),
        (Some(file), None) => format!("{file}: "),
        _ => String::new(),
    };
    format!("{location}{severity}: {}", diagnostic.message)
}

/// What the `Finished` line says: the verdict, how much was checked, for which
/// target and profile, and how long it took.
pub fn outcome_summary(checked: &Checked<'_>) -> String {
    let what = match checked.verdict {
        Verdict::Passed => format!("check passed: {} source file(s)", checked.sources),
        Verdict::UpToDate => "check up-to-date".to_string(),
    };

    format!(
        "{what} [{} {}] in {}",
        checked.target,
        checked.profile,
        ui::elapsed(checked.elapsed)
    )
}

/// Print the diagnostics and turn the compiler's verdict into the command's.
///
/// Diagnostics are printed either way: a warning on a successful check is
/// still worth seeing.
///
/// # Errors
///
/// `KargoError::Compilation` when the type-check failed, after its
/// diagnostics have been printed.
pub fn report(output: &CompilationOutput, checked: &Checked<'_>) -> miette::Result<()> {
    for diagnostic in &output.diagnostics {
        ui::diagnostic(&format_diagnostic(diagnostic));
    }

    if output.success {
        ui::status("Finished", &outcome_summary(checked));
        Ok(())
    } else {
        Err(KargoError::Compilation {
            message: "type-check failed".into(),
        }
        .into())
    }
}

/// Type-check the project without producing output artifacts.
///
/// # Errors
///
/// Whatever loading the context and preparing the generated sources report,
/// and `KargoError::Compilation` if the code does not type-check.
pub async fn check(project_dir: &Path, verbose: bool) -> miette::Result<()> {
    let start = Instant::now();
    let ctx = crate::BuildContext::load(project_dir, None, None, false).await?;

    if verbose {
        ops_setup::print_preflight_summary(&ctx.preflight);
        ui::blank();
    }

    ui::status(
        "Checking",
        &format!(
            "{} v{} ({} {})",
            ctx.manifest.package.name, ctx.manifest.package.version, ctx.target, ctx.profile_name
        ),
    );

    let opts = BuildOptions {
        verbose,
        ..BuildOptions::default()
    };
    let prepared = ops_build::prepare(&ctx, &opts).await?;
    if !prepared.has_sources() {
        ui::status_warn("Warning", "no Kotlin source files to check");
        return Ok(());
    }

    let phase = prepared.phase(&ctx, &opts);
    // The `output_dir` the unit carries is never written: `check_only`
    // compiles into a temporary directory it discards, which is what makes
    // this a check rather than a build.
    let unit = ops_build::assemble_flat_unit(phase, CHECK_UNIT);

    run_gated(phase, &unit, start)
}

// A struct rather than three arguments threaded through: the directory and the
// Kotlin version have to be the same ones on the way in and on the way out, or a
// check would consult one marker and record another.
struct Gate {
    dir: PathBuf,
    kotlin_version: String,
}

impl Gate {
    fn new(ctx: &BuildContext) -> Self {
        Self {
            dir: fingerprint::storage_dir(&ctx.project_dir, ctx.target.kebab_name(), &ctx.profile_name),
            kotlin_version: ctx.preflight.toolchain.version.to_string(),
        }
    }

    fn decide(&self, unit: &CompilationUnit) -> Decision {
        incremental::check_without_output(unit, &self.dir, &self.kotlin_version)
    }

    fn mark(&self, unit: &CompilationUnit, stale: &incremental::Stale) -> miette::Result<()> {
        incremental::mark_complete(&self.dir, &unit.name, stale)
    }

    // Kept so a skipped check can say it again.
    fn remember(&self, unit: &CompilationUnit, fp: &Fingerprint, output: &CompilationOutput) -> miette::Result<()> {
        diagnostics::save(&self.dir, &unit.name, fp, &output.diagnostics)
    }

    fn recall(&self, unit: &CompilationUnit) -> Vec<Diagnostic> {
        diagnostics::load(&self.dir, &unit.name).unwrap_or_default()
    }
}

// `check` is the command meant to be run on every save, so a repeat run over an
// unchanged tree is the common case and the one worth not paying for. The marker
// is written only once the compiler has returned success: a check that recorded
// a failing run would report `up-to-date` over code that does not compile.
fn run_gated(phase: ops_build::Phase<'_>, unit: &CompilationUnit, start: Instant) -> miette::Result<()> {
    let ctx = phase.ctx;
    let summary = |verdict| Checked {
        sources: unit.sources.len(),
        target: ctx.target,
        profile: &ctx.profile_name,
        elapsed: start.elapsed(),
        verdict,
    };

    let gate = Gate::new(ctx);
    let pending = match gate.decide(unit) {
        Decision::UpToDate => {
            // Reprinted verbatim, not annotated: an editor matches on
            // `file:line: severity:` and a cached warning is about the same
            // line as a fresh one. The `up-to-date` summary below is what says
            // no compiler ran.
            for diagnostic in gate.recall(unit) {
                ui::diagnostic(&format_diagnostic(&diagnostic));
            }
            ui::status("Finished", &outcome_summary(&summary(Verdict::UpToDate)));
            return Ok(());
        }
        Decision::NeedsRebuild(stale) => stale,
    };

    let output = type_check(phase, unit, &pending.sources)?;
    if output.success {
        gate.remember(unit, &pending.fingerprint, &output)?;
        gate.mark(unit, &pending)?;
    }
    report(&output, &summary(Verdict::Passed))
}

// The type-check is the whole of this command's runtime and prints nothing until
// it ends, so without the spinner a slow check is indistinguishable from a hang.
// Shared with the build's phases rather than spun here, so that what `--quiet`
// and a redirected stream do to a spinner is decided once.
fn type_check(
    phase: ops_build::Phase<'_>,
    unit: &CompilationUnit,
    sources: &[PathBuf],
) -> miette::Result<CompilationOutput> {
    let ctx = phase.ctx;
    let compiler = dispatch::resolve(dispatch::Request {
        target: ctx.target,
        toolchain: ctx.preflight.toolchain.clone(),
        jdk_home: ctx.preflight.jdk.home.clone(),
        daemon: phase.daemon.cloned(),
    });

    ops_build::progress::during(phase, &ops_build::progress_message("Type-checking", unit), || {
        compiler.check_only(unit, sources, &ctx.env)
    })
}
