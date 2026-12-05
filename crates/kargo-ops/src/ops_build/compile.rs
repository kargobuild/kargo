//! Phase 2 of the build: fingerprint each unit, consult the cache, and invoke
//! the compiler on the ones neither says are already current.

use std::path::PathBuf;

use kargo_compiler::buildtools;
use kargo_compiler::diagnostics;
use kargo_compiler::dispatch;
use kargo_compiler::fingerprint;
use kargo_compiler::incremental::{self, Decision};
use kargo_compiler::plugins;
use kargo_compiler::unit::CompilationUnit;
use kargo_util::errors::KargoError;
use kargo_util::ui;

use super::annotation_processing;
use super::progress;
use super::units::{self, progress_message};
use super::Phase;

/// Output from the compilation phase: the units the build described, and what
/// became of each.
pub(super) struct CompilationOutput {
    /// Every main unit, in compile order. Packaging reads its resource roots
    /// and output directories off these.
    pub(super) units: Vec<CompilationUnit>,
    /// One entry per unit, in the same order.
    pub(super) outcomes: Vec<Done>,
}

impl CompilationOutput {
    /// Whether any unit was compiled, which is what decides whether the jar
    /// has to be rebuilt.
    pub(super) fn compiled(&self) -> bool {
        self.outcomes.iter().any(|done| done.compiled)
    }

    /// Whether the build-tools backend compiled any of them, rather than the
    /// launcher it falls back to. The `Finished` line reports this, so it has
    /// to be what happened and not merely what was available.
    pub(super) fn incremental(&self) -> bool {
        self.outcomes.iter().any(|done| done.incremental)
    }

    /// How many source files the units that did compile hold.
    pub(super) fn compiled_sources(&self) -> usize {
        self.zipped()
            .filter(|(_, done)| done.compiled)
            .map(|(unit, _)| unit.sources.len())
            .sum()
    }

    /// The units that were already current, named so the closing line can say
    /// which work it did not have to do.
    pub(super) fn skipped(&self) -> Vec<&str> {
        self.zipped()
            .filter(|(_, done)| !done.compiled)
            .map(|(unit, _)| unit.name.as_str())
            .collect()
    }

    fn zipped(&self) -> impl Iterator<Item = (&CompilationUnit, &Done)> {
        self.units.iter().zip(&self.outcomes)
    }
}

/// Compile every main source set whose unit is not already current.
pub(super) fn run_main_compilation(phase: Phase<'_>) -> miette::Result<CompilationOutput> {
    let units = units::assemble_units(phase)?;
    let mut outcomes = Vec::with_capacity(units.len());

    for unit in &units {
        outcomes.push(compile_if_stale(phase, unit)?);
    }

    Ok(CompilationOutput { units, outcomes })
}

pub(super) struct Done {
    /// Whether anything was compiled at all.
    pub(super) compiled: bool,
    /// Whether the build-tools backend did it.
    pub(super) incremental: bool,
}

// A unit the fingerprint says is current produces nothing, which is what the
// caller reads as "up-to-date".
fn compile_if_stale(phase: Phase<'_>, unit: &CompilationUnit) -> miette::Result<Done> {
    let ctx = phase.ctx;
    let kotlin_version = ctx.preflight.toolchain.version.to_string();
    let fp_dir = fingerprint::storage_dir(&ctx.project_dir, ctx.target.kebab_name(), &ctx.profile_name);

    let stale = match incremental::check(unit, &fp_dir, &kotlin_version) {
        Decision::UpToDate => {
            ui::detail(&format!("{}: up-to-date (skipped)", unit.name));
            // Only under `-v`, because that is the only time a compile that
            // *did* run would have printed them. A skip has to look like the
            // run it stands in for.
            if phase.opts.verbose {
                print_diagnostics(&diagnostics::load(&fp_dir, &unit.name).unwrap_or_default());
            }
            return Ok(Done {
                compiled: false,
                incremental: false,
            });
        }
        Decision::NeedsRebuild(stale) => stale,
    };

    let build_cache = crate::build_cache(&ctx.config);
    if build_cache.restore(&stale.fingerprint, &unit.output_dir)? {
        ui::detail(&format!("{}: restored from cache", unit.name));
        // The restored classes are not the ones the incremental state
        // describes, and nothing in that state can notice: the next build
        // would compile a delta on top of another build's output.
        buildtools::state::discard(&restore_invalidates(ctx, unit))?;
        incremental::mark_complete(&fp_dir, &unit.name, &stale)?;
        // No record is written: nothing compiled, so there are no diagnostics
        // to keep. `diagnostics::load` checks the fingerprint it was saved
        // against, so an older one cannot be mistaken for this build's.
        return Ok(Done {
            compiled: true,
            incremental: false,
        });
    }

    let invoked = invoke_compiler(phase, unit, &stale.sources)?;
    diagnostics::save(&fp_dir, &unit.name, &stale.fingerprint, &invoked.output.diagnostics)?;
    let _ = build_cache.put(&stale.fingerprint, &unit.output_dir);
    incremental::mark_complete(&fp_dir, &unit.name, &stale)?;
    Ok(Done {
        compiled: true,
        incremental: invoked.incremental,
    })
}

struct Invoked {
    output: kargo_compiler::unit::CompilationOutput,
    incremental: bool,
}

// The compile is the longest stretch of a build with nothing on the stream, so
// `progress` names it while it runs.
fn invoke_compiler(phase: Phase<'_>, unit: &CompilationUnit, sources: &[PathBuf]) -> miette::Result<Invoked> {
    let ctx = phase.ctx;
    let (output, incremental) = match compile_incrementally(phase, unit, sources)? {
        Some(output) => (output, true),
        None => {
            let compiler = dispatch::resolve(dispatch::Request {
                target: ctx.target,
                toolchain: ctx.preflight.toolchain.clone(),
                jdk_home: ctx.preflight.jdk.home.clone(),
                daemon: phase.daemon.cloned(),
            });
            let output = progress::during(phase, &progress_message("Compiling", unit), || {
                compiler.compile(unit, sources, &ctx.env)
            })?;
            (output, false)
        }
    };

    if !output.success {
        print_diagnostics(&output.diagnostics);
        return Err(KargoError::Compilation {
            message: "see the diagnostics above".into(),
        }
        .into());
    }

    if !output.diagnostics.is_empty() && phase.opts.verbose {
        print_diagnostics(&output.diagnostics);
    }

    compile_generated_java(phase, unit)?;
    Ok(Invoked { output, incremental })
}

// `None` means the caller compiles by spawning `kotlinc` -- either because this
// build was never a candidate for the backend, or because the one it was given
// could not run. The second case is a warning rather than an error for the
// reason `backend` provisions optimistically: being the default, the backend
// must never be the thing that fails a build.
fn compile_incrementally(
    phase: Phase<'_>,
    unit: &CompilationUnit,
    sources: &[PathBuf],
) -> miette::Result<Option<kargo_compiler::unit::CompilationOutput>> {
    let ctx = phase.ctx;
    let Some(toolchain) = phase.buildtools else {
        return Ok(None);
    };

    let job = buildtools::Job {
        unit,
        sources,
        project_dir: &ctx.project_dir,
        profile: &ctx.profile_name,
        kotlin_version: &ctx.preflight.toolchain.version.to_string(),
    };

    let outcome = progress::during(phase, &progress_message("Compiling", unit), || {
        toolchain.compile(job, &ctx.env)
    })?;

    Ok(compiled_or_fallback(outcome))
}

// The warning is the only sign a build took the slow path, so it carries the
// backend's own reason: "it fell back" without a cause is a bug report nobody
// can act on.
fn compiled_or_fallback(outcome: buildtools::Outcome) -> Option<kargo_compiler::unit::CompilationOutput> {
    match outcome {
        buildtools::Outcome::Compiled(output) => Some(output),
        buildtools::Outcome::Unavailable(why) => {
            ui::status_warn(
                "Warning",
                &format!("the build-tools backend could not compile, falling back to kotlinc: {why}"),
            );
            None
        }
    }
}

// The same path the backend compiles against, asked of the same function, so a
// restore cannot leave state behind by discarding somewhere else. Only the path
// is wanted, so there are no sources to name.
fn restore_invalidates(ctx: &crate::BuildContext, unit: &CompilationUnit) -> PathBuf {
    buildtools::Job {
        unit,
        sources: &[],
        project_dir: &ctx.project_dir,
        profile: &ctx.profile_name,
        kotlin_version: &ctx.preflight.toolchain.version.to_string(),
    }
    .state_dir()
}

// Whatever KAPT generated, which javac has to see after kotlinc. Only the unit
// the generated sources were attached to has any, so the other units of a
// multiplatform build do not each compile them again.
fn compile_generated_java(phase: Phase<'_>, unit: &CompilationUnit) -> miette::Result<()> {
    let ctx = phase.ctx;
    if unit.generated_sources.is_empty() {
        return Ok(());
    }

    let kapt_sources = plugins::KaptPaths::new(&ctx.generated_dir).sources;
    if kapt_sources.is_dir() && plugins::walkdir_has_java(&kapt_sources) {
        annotation_processing::compile_kapt_java(&annotation_processing::KaptJavac {
            processors: phase.processors,
            jdk_home: &ctx.preflight.jdk.home,
            generated_dir: &ctx.generated_dir,
            java_source_dir: &kapt_sources,
            classes_dir: &unit.output_dir,
            classpath: &unit.classpath,
            java_target: &ctx.preflight.java_target,
        })?;
    }

    Ok(())
}

pub(super) fn print_diagnostics(diagnostics: &[kargo_compiler::unit::Diagnostic]) {
    for d in diagnostics {
        ui::diagnostic(&diagnostic_line(d));
    }
}

// The `file:line: severity: message` shape editors parse. A diagnostic missing
// its line, or its file as well, drops that much of the prefix rather than
// printing a placeholder an editor would try to jump to.
fn diagnostic_line(d: &kargo_compiler::unit::Diagnostic) -> String {
    use kargo_compiler::unit::DiagnosticSeverity;

    let severity = match d.severity {
        DiagnosticSeverity::Error => "error",
        DiagnosticSeverity::Warning => "warning",
        DiagnosticSeverity::Info => "info",
    };
    let location = match (&d.file, d.line) {
        (Some(f), Some(l)) => format!("{f}:{l}: "),
        (Some(f), None) => format!("{f}: "),
        _ => String::new(),
    };

    format!("{location}{severity}: {}", d.message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops_build::tests::fixture;
    use std::path::Path;

    #[test]
    fn a_unit_already_marked_complete_is_not_recompiled() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let ctx = fixture::context(tmp.path(), fixture::manifest(""));
        let cache = kargo_maven::cache::LocalCache::new(tmp.path());
        let opts = crate::ops_build::BuildOptions::default();
        let source = tmp.path().join("Main.kt");
        write(&source, "fun main() {}");
        let sources = vec![fixture::source_set("main", vec![source])];
        let phase = Phase {
            main_sources: &sources,
            ..fixture::phase(&ctx, &cache, &opts)
        };
        let unit = units::assemble_units(phase)
            .expect("one source set collides with nothing")
            .remove(0);

        let fp_dir = fingerprint::storage_dir(&ctx.project_dir, "jvm", "dev");
        let kotlin_version = ctx.preflight.toolchain.version.to_string();
        write(&unit.output_dir.join("Marker.class"), "");
        if let Decision::NeedsRebuild(stale) = incremental::check(&unit, &fp_dir, &kotlin_version) {
            incremental::mark_complete(&fp_dir, "main", &stale).expect("the fingerprint directory is writable");
        }

        // No compiler exists under the temp dir, so reaching one would fail.
        let done = compile_if_stale(phase, &unit).expect("an up-to-date unit is not recompiled");

        assert!(
            !done.compiled,
            "a unit the fingerprint says is current produces nothing, which is what makes the \
             build report `up-to-date` instead of a file count"
        );
    }

    #[test]
    fn one_source_sets_markers_do_not_answer_for_another() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let ctx = fixture::context(tmp.path(), fixture::manifest(""));
        let cache = kargo_maven::cache::LocalCache::new(tmp.path());
        let opts = crate::ops_build::BuildOptions::default();
        let common = tmp.path().join("Common.kt");
        let jvm = tmp.path().join("Jvm.kt");
        write(&common, "fun shared() {}");
        write(&jvm, "fun platform() {}");
        let sources = vec![
            fixture::source_set("commonMain", vec![common]),
            fixture::source_set("jvmMain", vec![jvm]),
        ];
        let phase = Phase {
            main_sources: &sources,
            ..fixture::phase(&ctx, &cache, &opts)
        };
        let units = units::assemble_units(phase).expect("no two source sets collide");

        let fp_dir = fingerprint::storage_dir(&ctx.project_dir, "jvm", "dev");
        let kotlin_version = ctx.preflight.toolchain.version.to_string();
        for unit in &units {
            write(&unit.output_dir.join("Marker.class"), "");
        }
        if let Decision::NeedsRebuild(stale) = incremental::check(&units[0], &fp_dir, &kotlin_version) {
            incremental::mark_complete(&fp_dir, "commonMain", &stale).expect("the directory is writable");
        }

        assert!(
            matches!(
                incremental::check(&units[1], &fp_dir, &kotlin_version),
                Decision::NeedsRebuild(_)
            ),
            "marking commonMain complete must not make jvmMain look built, or a flat `main` \
             marker is all this change bought"
        );
    }

    #[test]
    fn the_phase_reports_which_units_compiled_and_which_were_skipped() {
        let output = CompilationOutput {
            units: vec![named_unit("commonMain", 2), named_unit("jvmMain", 3)],
            outcomes: vec![
                Done {
                    compiled: false,
                    incremental: false,
                },
                Done {
                    compiled: true,
                    incremental: true,
                },
            ],
        };

        assert!(output.compiled(), "one unit compiling is enough to repackage the jar");
        assert!(output.incremental());
        assert_eq!(
            output.compiled_sources(),
            3,
            "counting the skipped unit's files would report work the build did not do"
        );
        assert_eq!(output.skipped(), vec!["commonMain"]);
    }

    #[test]
    fn a_build_that_compiled_nothing_skipped_everything() {
        let output = CompilationOutput {
            units: vec![named_unit("main", 4)],
            outcomes: vec![Done {
                compiled: false,
                incremental: false,
            }],
        };

        assert!(!output.compiled());
        assert_eq!(output.compiled_sources(), 0);
        assert_eq!(output.skipped(), vec!["main"]);
    }

    fn named_unit(name: &str, sources: usize) -> CompilationUnit {
        CompilationUnit {
            name: name.into(),
            target: kargo_core::target::KotlinTarget::Jvm,
            sources: vec![PathBuf::from("Main.kt"); sources],
            resource_dirs: vec![],
            classpath: vec![],
            output_dir: PathBuf::from("out").join(name),
            java_target: "21".to_string(),
            compiler_args: vec![],
            is_test: false,
            generated_sources: vec![],
            processor_jars: vec![],
        }
    }

    #[test]
    fn a_diagnostic_line_carries_the_location_the_severity_and_the_message() {
        use kargo_compiler::unit::{Diagnostic, DiagnosticSeverity};

        let line = diagnostic_line(&Diagnostic {
            severity: DiagnosticSeverity::Error,
            message: "unresolved reference".into(),
            file: Some("Main.kt".into()),
            line: Some(7),
        });

        assert_eq!(
            line, "Main.kt:7: error: unresolved reference",
            "editors parse this shape to jump to the failure"
        );
    }

    #[test]
    fn a_diagnostic_without_a_line_keeps_only_its_file() {
        use kargo_compiler::unit::{Diagnostic, DiagnosticSeverity};

        let line = diagnostic_line(&Diagnostic {
            severity: DiagnosticSeverity::Warning,
            message: "unused variable".into(),
            file: Some("Main.kt".into()),
            line: None,
        });

        assert_eq!(
            line, "Main.kt: warning: unused variable",
            "a zero placeholder would send an editor to the wrong line"
        );
    }

    #[test]
    fn a_diagnostic_with_no_location_is_just_the_severity_and_message() {
        use kargo_compiler::unit::{Diagnostic, DiagnosticSeverity};

        let line = diagnostic_line(&Diagnostic {
            severity: DiagnosticSeverity::Info,
            message: "note".into(),
            file: None,
            line: None,
        });

        assert_eq!(line, "info: note", "no file means no location prefix at all");
    }

    #[test]
    fn a_compiled_outcome_is_the_one_the_build_uses() {
        let outcome = buildtools::Outcome::Compiled(kargo_compiler::unit::CompilationOutput {
            classes_dir: PathBuf::from("/out"),
            success: true,
            diagnostics: vec![],
        });

        let output = compiled_or_fallback(outcome).expect("the backend compiled");

        assert_eq!(
            output.classes_dir,
            Path::new("/out"),
            "the backend's own output is what packaging and the cache read"
        );
    }

    #[test]
    fn an_unavailable_backend_hands_the_compile_back() {
        let outcome = buildtools::Outcome::Unavailable("NoClassDefFoundError: a/b/C".to_string());

        assert!(
            compiled_or_fallback(outcome).is_none(),
            "`None` is what sends the caller to kotlinc; an error would fail a build that can \
             still be built"
        );
    }

    fn write(path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("the temp parent directory is writable");
        }
        std::fs::write(path, content).expect("the temp file is writable");
    }
}
