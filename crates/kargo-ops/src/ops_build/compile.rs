//! Phase 2 of the build: fingerprint each unit, consult the cache, and invoke
//! the compiler on the ones neither says are already current.

use std::path::PathBuf;

use kargo_compiler::buildtools;
use kargo_compiler::diagnostics;
use kargo_compiler::dispatch;
use kargo_compiler::fingerprint;
use kargo_compiler::incremental::{self, Decision};
use kargo_compiler::job_queue;
use kargo_compiler::plugins;
use kargo_compiler::unit::CompilationUnit;
use kargo_compiler::unit_graph;
use kargo_util::errors::KargoError;
use kargo_util::ui;

use super::annotation_processing;
use super::progress;
use super::units::{self, progress_message};
use super::Phase;

/// Output from the compilation phase: the units the build described, and what
/// became of each.
pub(crate) struct CompilationOutput {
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

/// Compile every main source set whose unit is not already current, running
/// units that nothing orders against each other at the same time.
pub(super) fn run_main_compilation(phase: Phase<'_>) -> miette::Result<CompilationOutput> {
    let plan = plan(phase)?;
    let compiling = Phase {
        concurrent: plan.len() > 1,
        ..phase
    };

    let outcomes = job_queue::run(&plan, phase.ctx.config.build.jobs as usize, |_, unit| {
        compile_if_stale(compiling, unit)
    })?;

    Ok(CompilationOutput {
        units: plan.into_units(),
        outcomes,
    })
}

// One unit per main source set, each ordered after the sets whose output it
// compiles against. A cycle among them is reported from here, before the first
// compiler is launched.
fn plan(phase: Phase<'_>) -> miette::Result<unit_graph::Plan> {
    let ctx = phase.ctx;
    unit_graph::UnitGraph::of(units::assemble_units(phase)?, |unit| {
        ctx.discovered
            .main_ancestors_of(&unit.name, ctx.target)
            .iter()
            .map(|ancestor| unit_graph::key_of(unit.target, &ancestor.name))
            .collect()
    })
    .plan()
}

pub(super) struct Done {
    /// Whether anything was compiled at all.
    pub(super) compiled: bool,
    /// Whether the build-tools backend did it.
    pub(super) incremental: bool,
}

pub(super) fn compile_if_stale(phase: Phase<'_>, unit: &CompilationUnit) -> miette::Result<Done> {
    bring_up_to_date(phase, unit).map_err(|report| blamed_on(report, &unit.name))
}

// A cache that could not be read, a marker that could not be written, a
// compiler that could not be launched: each arrives from a layer that never
// knew which unit it was working for, and with several in flight the message is
// the only thing that could say. The variant is kept either way, because
// `exit_code` reads it and those codes are a documented interface -- `Fs`
// shares `Io`'s.
fn blamed_on(report: miette::Report, unit: &str) -> miette::Report {
    match report.downcast_ref::<KargoError>() {
        Some(KargoError::Io(_) | KargoError::Fs { .. }) => KargoError::Fs {
            message: format!("{unit}: {report}"),
        }
        .into(),
        Some(KargoError::ProcessSpawn { program, message }) => KargoError::ProcessSpawn {
            program: program.clone(),
            message: format!("{unit}: {message}"),
        }
        .into(),
        _ => report,
    }
}

// A unit the fingerprint says is current produces nothing, which is what the
// caller reads as "up-to-date".
fn bring_up_to_date(phase: Phase<'_>, unit: &CompilationUnit) -> miette::Result<Done> {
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

    // After the decision, so a build that found every unit current does not
    // report compiling four of them.
    progress::announce(phase, unit);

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
            message: format!("in {}, see the diagnostics above", unit.name),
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
    ui::diagnostics(&diagnostics.iter().map(diagnostic_line).collect::<Vec<_>>());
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

    #[test]
    fn a_failure_with_no_context_of_its_own_is_blamed_on_its_unit() {
        let io = KargoError::Io(std::io::Error::other("the cache entry could not be read"));

        let blamed = blamed_on(io.into(), "jvmMain");

        assert!(
            format!("{blamed:?}").contains("jvmMain"),
            "with several units in flight, a cache or marker failure names no unit at all and \
             the message is the only thing that could: {blamed:?}"
        );
        assert_eq!(
            blamed.downcast_ref::<KargoError>().map(KargoError::exit_code),
            Some(kargo_util::errors::EXIT_FAILURE),
            "`Fs` is used for the retag because it shares `Io`'s exit code, which is a \
             documented interface"
        );
    }

    #[test]
    fn a_failure_that_already_names_its_unit_is_left_alone() {
        let compilation = KargoError::Compilation {
            message: "in jvmMain, see the diagnostics above".to_string(),
        };

        let left = blamed_on(compilation.into(), "jvmMain");

        assert!(
            !format!("{left:?}").contains("jvmMain, see the diagnostics above: in jvmMain"),
            "the compiler's own failure already names the unit: {left:?}"
        );
    }

    #[test]
    fn a_compiler_that_could_not_be_launched_is_blamed_on_its_unit_at_its_own_exit_code() {
        let spawn = KargoError::ProcessSpawn {
            program: "kotlinc".to_string(),
            message: "no such file or directory".to_string(),
        };

        let blamed = blamed_on(spawn.into(), "jvmMain");

        assert!(
            format!("{blamed:?}").contains("jvmMain"),
            "a spawn failure names the program and the OS error, neither of which is the unit: \
             {blamed:?}"
        );
        assert_eq!(
            blamed.downcast_ref::<KargoError>().map(KargoError::exit_code),
            Some(kargo_util::errors::EXIT_TOOLCHAIN),
            "the variant is kept, or a missing compiler would report as a plain failure instead \
             of the toolchain code the command reference documents"
        );
    }

    #[test]
    fn a_unit_is_planned_after_the_sets_whose_output_it_compiles_against() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let mut ctx = fixture::context(tmp.path(), fixture::manifest(""));
        fixture::main_chain(&mut ctx, &["commonMain", "jvmMain"]);
        let cache = kargo_maven::cache::LocalCache::new(tmp.path());
        let opts = crate::ops_build::BuildOptions::default();
        let sources = vec![
            fixture::source_set("commonMain", vec![tmp.path().join("Common.kt")]),
            fixture::source_set("jvmMain", vec![tmp.path().join("Jvm.kt")]),
        ];
        let phase = Phase {
            main_sources: &sources,
            ..fixture::phase(&ctx, &cache, &opts)
        };

        let planned = plan(phase).expect("the chain is acyclic");

        assert_eq!(
            planned.units().iter().map(|u| u.name.as_str()).collect::<Vec<_>>(),
            vec!["commonMain", "jvmMain"],
            "packaging and the test classpath read the plan in order, so the root has to come \
             out first"
        );
        assert_eq!(
            planned.after(1),
            [0],
            "jvmMain compiles against commonMain's classes, so dispatching the two together \
             would read a directory that is still being written: {:?}",
            planned.after(1)
        );
    }

    /// Code generation is a prerequisite of the plan rather than a node in it.
    ///
    /// A unit is described partly *from* what KSP, KAPT and `BuildConfig`
    /// wrote, so there is no graph to put them in until they are on disk --
    /// and `plan` cannot be reached without them, because the `Phase` it takes
    /// is borrowed from what `prepare` returns. This is that ordering seen from
    /// the other end: the planned units carry the generated sources.
    #[test]
    fn the_planned_units_carry_what_code_generation_wrote() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let mut ctx = fixture::context(tmp.path(), fixture::manifest(""));
        fixture::main_chain(&mut ctx, &["commonMain", "jvmMain"]);
        let generated = ctx.generated_dir.join("BuildConfig.kt");
        write(&generated, "object BuildConfig");
        let cache = kargo_maven::cache::LocalCache::new(tmp.path());
        let opts = crate::ops_build::BuildOptions::default();
        let sources = vec![
            fixture::source_set("commonMain", vec![tmp.path().join("Common.kt")]),
            fixture::source_set("jvmMain", vec![tmp.path().join("Jvm.kt")]),
        ];
        let phase = Phase {
            main_sources: &sources,
            ..fixture::phase(&ctx, &cache, &opts)
        };

        let planned = plan(phase).expect("the chain is acyclic");

        assert!(
            planned
                .units()
                .first()
                .is_some_and(|unit| unit.sources.contains(&generated)),
            "a plan made before code generation would compile units that cannot resolve \
             BuildConfig, and would fingerprint them without it: {:?}",
            planned.units().first().map(|unit| &unit.sources)
        );
    }

    #[test]
    fn two_source_sets_beside_each_other_are_planned_with_nothing_between_them() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let mut ctx = fixture::context(tmp.path(), fixture::manifest(""));
        let src = tmp.path().join("src");
        ctx.discovered.main_sources = vec![
            kargo_core::source_set::SourceSet::new("commonMain", src.clone()),
            kargo_core::source_set::SourceSet::new("asideMain", src.clone()).with_depends_on("commonMain"),
            kargo_core::source_set::SourceSet::new("jvmMain", src).with_depends_on("commonMain"),
        ];
        let cache = kargo_maven::cache::LocalCache::new(tmp.path());
        let opts = crate::ops_build::BuildOptions::default();
        let sources = vec![
            fixture::source_set("commonMain", vec![tmp.path().join("Common.kt")]),
            fixture::source_set("asideMain", vec![tmp.path().join("Aside.kt")]),
            fixture::source_set("jvmMain", vec![tmp.path().join("Jvm.kt")]),
        ];
        let phase = Phase {
            main_sources: &sources,
            ..fixture::phase(&ctx, &cache, &opts)
        };

        let planned = plan(phase).expect("two siblings under one root are acyclic");

        assert_eq!(planned.after(1), [0]);
        assert_eq!(
            planned.after(2),
            [0],
            "neither sibling compiles against the other, and these two overlapping is the whole \
             point of planning from a graph: {:?}",
            planned.after(2)
        );
    }

    #[test]
    fn a_build_whose_units_are_all_current_reports_every_one_of_them_skipped() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let mut ctx = fixture::context(tmp.path(), fixture::manifest(""));
        fixture::main_chain(&mut ctx, &["commonMain", "jvmMain"]);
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

        let fp_dir = fingerprint::storage_dir(&ctx.project_dir, "jvm", "dev");
        let kotlin_version = ctx.preflight.toolchain.version.to_string();
        for unit in &units::assemble_units(phase).expect("no two source sets collide") {
            write(&unit.output_dir.join("Marker.class"), "");
            if let Decision::NeedsRebuild(stale) = incremental::check(unit, &fp_dir, &kotlin_version) {
                incremental::mark_complete(&fp_dir, &unit.name, &stale).expect("the directory is writable");
            }
        }

        // No compiler exists under the temp dir, so a unit the queue dispatched
        // and did not find current would fail here.
        let output = run_main_compilation(phase).expect("every unit is up-to-date");

        assert_eq!(
            output.skipped(),
            vec!["commonMain", "jvmMain"],
            "the outcomes come back from the queue and are paired with the plan's units by \
             position, so a reordered result reports the wrong source set"
        );
        assert!(!output.compiled(), "nothing was compiled, so the jar stays as it is");
    }

    fn write(path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("the temp parent directory is writable");
        }
        std::fs::write(path, content).expect("the temp file is writable");
    }
}
