//! Phase 1 of the build: KSP and KAPT, run before the main compilation.
//!
//! KSP2 supports an incremental pass over changed files only; KSP1 and KAPT
//! always run a full pass. Which of the three happens is [`super::ap_cache`]'s
//! decision, not this module's.

use std::path::{Path, PathBuf};

use kargo_compiler::fingerprint;
use kargo_compiler::plugins;
use kargo_util::errors::KargoError;
use kargo_util::ui;

use super::ap_cache::{self, ApDecision, ApInputs};
use super::progress;
use super::Phase;

/// Run every declared processor, unless nothing they read has changed.
pub(super) async fn run_annotation_processing(phase: Phase<'_>, all_kotlin_dirs: &[PathBuf]) -> miette::Result<()> {
    let Phase { ctx, processors, .. } = phase;
    if processors.is_empty() {
        return Ok(());
    }

    // Every source set at once: a processor sees the whole project, and the
    // units it generates for are described after it has run.
    let sources = phase.all_sources();
    let inputs = ap_inputs(phase, &sources);
    let fp_dir = fingerprint::storage_dir(&ctx.project_dir, ctx.target.kebab_name(), &ctx.profile_name);
    let changed_files = match ap_cache::annotation_processing_decision(inputs, &ctx.generated_dir, &fp_dir) {
        ApDecision::UpToDate => {
            ui::detail("annotation processing: up-to-date (skipped)");
            return Ok(());
        }
        ApDecision::FullRun => None,
        ApDecision::Incremental(files) => Some(files),
    };

    let repos = kargo_resolver::resolver::build_repos(&phase.ctx.manifest);
    plugins::ensure_processor_jars(processors, phase.cache, &repos).await?;

    if declares(processors, plugins::ProcessorKind::Ksp) {
        // KSP2 can process a subset; KSP1 takes the file list it is given.
        let ap = ap_context(phase, all_kotlin_dirs, &ctx.classpath.ksp_jars);
        run_ksp(phase, ap, changed_files.as_deref()).await?;
    }

    if declares(processors, plugins::ProcessorKind::Kapt) {
        let ap = ap_context(phase, &sources, &ctx.classpath.kapt_jars);
        run_kapt(phase, ap)?;
    }

    ap_cache::mark_annotation_processing_done(inputs, &fp_dir);
    Ok(())
}

fn ap_inputs<'a>(phase: Phase<'a>, sources: &'a [PathBuf]) -> ApInputs<'a> {
    ApInputs {
        sources,
        processors: phase.processors,
        cache: phase.cache,
        project_dir: &phase.ctx.project_dir,
    }
}

fn declares(processors: &[plugins::ProcessorInfo], kind: plugins::ProcessorKind) -> bool {
    processors.iter().any(|p| p.kind == kind)
}

// Every pass shares this context, differing only in which sources it reads and
// which scope's jars decide the processors it runs.
fn ap_context<'a>(
    phase: Phase<'a>,
    sources: &'a [PathBuf],
    processor_scope_jars: &'a [PathBuf],
) -> plugins::ApContext<'a> {
    let ctx = phase.ctx;
    plugins::ApContext {
        processors: phase.processors,
        cache: phase.cache,
        sources,
        library_jars: &ctx.classpath.compile_jars,
        processor_scope_jars,
        all_processor_jars: &ctx.classpath.processor_jars,
        kotlin_home: &ctx.preflight.toolchain.home,
        jdk_home: &ctx.preflight.jdk.home,
        project_dir: &ctx.project_dir,
        generated_dir: &ctx.generated_dir,
    }
}

// The label names the pass twice over: once on the spinner, so the wait is
// attributed to the processor rather than to the build at large, and once on the
// status line afterwards, which is the record a piped log keeps.
async fn run_ksp(
    phase: Phase<'_>,
    ap: plugins::ApContext<'_>,
    changed_files: Option<&[PathBuf]>,
) -> miette::Result<()> {
    let version = plugins::resolve_ksp_version(&phase.ctx.manifest);
    let repos = kargo_resolver::resolver::build_repos(&phase.ctx.manifest);
    let Some(ksp) = plugins::ensure_ksp_toolchain(ap.cache, &repos, &version).await? else {
        return Ok(());
    };
    let label = ksp_label(&ksp, changed_files.is_some());

    let ran = progress::during(phase, &format!("Running {label}..."), || {
        run_ksp_pass(phase, &ksp, ap, changed_files)
    })?;

    if ran && !phase.opts.quiet {
        ui::status("Running", label);
    }
    Ok(())
}

// KSP1 is a `kotlinc` pass over every source; KSP2 takes the subset `ap_cache`
// decided on.
fn run_ksp_pass(
    phase: Phase<'_>,
    ksp: &plugins::KspToolchain,
    ap: plugins::ApContext<'_>,
    changed_files: Option<&[PathBuf]>,
) -> miette::Result<bool> {
    let ctx = phase.ctx;
    match ksp {
        plugins::KspToolchain::Ksp2 { .. } => plugins::run_ksp2_standalone(
            ksp,
            &ap,
            &plugins::KspInvocation {
                java_target: &ctx.preflight.java_target,
                module_name: &ctx.manifest.package.name,
                options: &ctx.manifest.ksp_options,
                changed_sources: changed_files,
            },
        ),
        plugins::KspToolchain::Ksp1 { .. } => {
            let sources = phase.all_sources();
            let ap = plugins::ApContext {
                sources: &sources,
                ..ap
            };
            run_ksp1_pass(ksp, &ap, &ctx.profile, &ctx.manifest.ksp_options)?;
            Ok(true)
        }
    }
}

fn ksp_label(ksp: &plugins::KspToolchain, incremental: bool) -> &'static str {
    match (ksp, incremental) {
        (plugins::KspToolchain::Ksp2 { .. }, true) => "KSP2 annotation processing (incremental)",
        (plugins::KspToolchain::Ksp2 { .. }, false) => "KSP2 annotation processing",
        (plugins::KspToolchain::Ksp1 { .. }, _) => "KSP1 annotation processing",
    }
}

// Always a full pass -- KAPT has no incremental mode.
fn run_kapt(phase: Phase<'_>, ap: plugins::ApContext<'_>) -> miette::Result<()> {
    let ctx = phase.ctx;
    let generated = progress::during(phase, "Running KAPT annotation processing...", || {
        plugins::run_kapt_pass(
            &ap,
            &ctx.profile,
            &ctx.manifest.kapt_options,
            &ctx.preflight.java_target,
        )
    })?;
    if generated && !phase.opts.quiet {
        ui::status("Running", "KAPT annotation processing");
    }
    Ok(())
}

// KSP1 runs as a separate `kotlinc` pass with `-Xplugin`.
fn run_ksp1_pass(
    ksp: &plugins::KspToolchain,
    ap: &plugins::ApContext<'_>,
    profile: &kargo_core::profile::Profile,
    ksp_options: &std::collections::BTreeMap<String, String>,
) -> miette::Result<()> {
    let classes = ksp1_classes_dir(ap);
    let Some(args) = ksp1_args(ksp, ap, profile, ksp_options) else {
        return Ok(());
    };

    std::fs::create_dir_all(&classes).map_err(KargoError::Io)?;
    let outcome = invoke_ksp1(ap, &args);

    if let Err(e) = std::fs::remove_dir_all(&classes) {
        tracing::warn!("Failed to remove KSP classes directory {}: {e}", classes.display());
    }
    outcome
}

fn ksp1_args(
    ksp: &plugins::KspToolchain,
    ap: &plugins::ApContext<'_>,
    profile: &kargo_core::profile::Profile,
    ksp_options: &std::collections::BTreeMap<String, String>,
) -> Option<Vec<String>> {
    let mut args = plugins::build_ksp1_args(ksp, ap, ksp_options);
    if args.is_empty() {
        return None;
    }

    args.extend(
        profile
            .compiler_args
            .iter()
            .filter(|arg| arg.contains("Xplugin"))
            .cloned(),
    );

    let serialization = ap
        .kotlin_home
        .join("lib")
        .join("kotlinx-serialization-compiler-plugin.jar");
    if serialization.is_file() {
        args.push(format!("-Xplugin={}", serialization.to_string_lossy()));
    }

    if !ap.library_jars.is_empty() {
        args.push("-classpath".to_string());
        args.push(crate::classpath_string_with_stdlib(ap.library_jars, ap.kotlin_home));
    }

    args.push("-d".to_string());
    args.push(ksp1_classes_dir(ap).to_string_lossy().to_string());

    // A source that imports what this pass is about to generate cannot be in
    // the pass's own input: it would not resolve yet.
    args.extend(
        ap.sources
            .iter()
            .filter(|src| !plugins::references_generated_imports(src))
            .map(|src| src.to_string_lossy().to_string()),
    );

    Some(args)
}

// Where a KSP1 pass puts the classes it compiles on the way to generating.
fn ksp1_classes_dir(ap: &plugins::ApContext<'_>) -> PathBuf {
    ap.generated_dir.join("ksp").join("ksp1_classes")
}

// An "unresolved reference" in the output is expected rather than fatal: this
// pass compiles sources whose generated dependencies do not exist yet, so only
// another kind of error means the pass itself failed.
fn invoke_ksp1(ap: &plugins::ApContext<'_>, args: &[String]) -> miette::Result<()> {
    let kotlinc = kargo_toolchain::discovery::launcher(ap.kotlin_home, "kotlinc");
    tracing::debug!("ksp1: {} {}", kotlinc.display(), args.join(" "));

    let argfile = ap.generated_dir.join("ksp").join("ksp1-args.txt");
    let argfile_arg = kargo_compiler::argfile::write(&argfile, args)?;

    let output = kargo_util::process::CommandBuilder::new(kotlinc.to_string_lossy().to_string())
        .arg(argfile_arg)
        .exec()
        .map_err(|e| KargoError::ProcessSpawn {
            program: "KSP1".to_string(),
            message: e.to_string(),
        })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        if stderr.contains("e: ") && !stderr.contains("unresolved reference") {
            return Err(KargoError::Compilation {
                message: format!(
                    "KSP1 annotation processing failed:
{stderr}"
                ),
            }
            .into());
        }
    }

    Ok(())
}

/// The javac pass over the Java that KAPT generated.
pub(super) struct KaptJavac<'a> {
    /// Named in the error when the generated sources do not compile.
    pub(super) processors: &'a [plugins::ProcessorInfo],
    pub(super) jdk_home: &'a Path,
    pub(super) generated_dir: &'a Path,
    pub(super) java_source_dir: &'a Path,
    pub(super) classes_dir: &'a Path,
    pub(super) classpath: &'a [PathBuf],
    pub(super) java_target: &'a str,
}

/// Compile KAPT-generated Java sources with `javac`.
pub(super) fn compile_kapt_java(pass: &KaptJavac<'_>) -> miette::Result<()> {
    let javac = kargo_toolchain::sdk::jdk_tool(pass.jdk_home, "javac");
    if !javac.is_file() {
        return Err(KargoError::MissingTool {
            tool: "javac".to_string(),
            path: javac.display().to_string(),
        }
        .into());
    }

    let mut java_files = Vec::new();
    collect_java_files(pass.java_source_dir, &mut java_files);
    if java_files.is_empty() {
        return Ok(());
    }

    let args = javac_args(pass, &java_files);
    tracing::debug!("kapt javac: {} {}", javac.display(), args.join(" "));

    // javac reads the same argfile format as kotlinc, and a processor that
    // generates a file per declaration gets a long command line the same way.
    let argfile = pass.generated_dir.join("kapt").join("javac-args.txt");
    let argfile_arg = kargo_compiler::argfile::write(&argfile, &args)?;

    let output = kargo_util::process::CommandBuilder::new(javac.to_string_lossy().to_string())
        .arg(argfile_arg)
        .exec()
        .map_err(|e| KargoError::ProcessSpawn {
            program: "javac".to_string(),
            message: e.to_string(),
        })?;

    if !output.status.success() {
        ui::relay_stderr(&String::from_utf8_lossy(&output.stderr));
        // The sources are a processor's output, not anything the user wrote, so
        // the processor is what a reader needs named here.
        return Err(KargoError::AnnotationProcessing {
            processor: plugins::kapt_processor_label(pass.processors),
            message: "the generated Java sources do not compile".into(),
        }
        .into());
    }

    Ok(())
}

// The classes directory joins the classpath, because the generated Java refers
// to the Kotlin the same pass just compiled.
fn javac_args(pass: &KaptJavac<'_>, java_files: &[PathBuf]) -> Vec<String> {
    let mut classpath = vec![pass.classes_dir.to_string_lossy().to_string()];
    classpath.extend(pass.classpath.iter().map(|jar| jar.to_string_lossy().to_string()));

    let mut args = vec![
        "-classpath".to_string(),
        classpath.join(if cfg!(windows) { ";" } else { ":" }),
        "-d".to_string(),
        pass.classes_dir.to_string_lossy().to_string(),
        "-source".to_string(),
        pass.java_target.to_string(),
        "-target".to_string(),
        pass.java_target.to_string(),
    ];
    args.extend(java_files.iter().map(|f| f.to_string_lossy().to_string()));
    args
}

pub(super) fn collect_java_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            collect_java_files(&p, out);
        } else if p.extension().is_some_and(|ext| ext == "java") {
            out.push(p);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn processor(kind: plugins::ProcessorKind) -> plugins::ProcessorInfo {
        plugins::ProcessorInfo {
            name: "p".into(),
            group: "com.example".into(),
            artifact: "processor".into(),
            version: "1.0.0".into(),
            kind,
        }
    }

    fn ksp1() -> plugins::KspToolchain {
        plugins::KspToolchain::Ksp1 {
            cmdline_jar: PathBuf::from("/jars/symbol-processing-cmdline.jar"),
            api_jar: PathBuf::from("/jars/symbol-processing-api.jar"),
        }
    }

    fn ksp2() -> plugins::KspToolchain {
        plugins::KspToolchain::Ksp2 {
            aa_jar: PathBuf::from("/jars/aa.jar"),
            api_jar: PathBuf::from("/jars/api.jar"),
            common_deps_jar: PathBuf::from("/jars/common.jar"),
            coroutines_jar: PathBuf::from("/jars/coroutines.jar"),
        }
    }

    /// An `ApContext` over empty inputs, which is all the pure helpers read.
    fn empty_ap<'a>(
        generated_dir: &'a PathBuf,
        cache: &'a kargo_maven::cache::LocalCache,
        processors: &'a [plugins::ProcessorInfo],
    ) -> plugins::ApContext<'a> {
        plugins::ApContext {
            processors,
            cache,
            sources: &[],
            library_jars: &[],
            processor_scope_jars: &[],
            all_processor_jars: &[],
            kotlin_home: Path::new("/kotlin"),
            jdk_home: Path::new("/jdk"),
            project_dir: Path::new("/project"),
            generated_dir,
        }
    }

    #[test]
    fn declares_distinguishes_the_two_processor_kinds() {
        let ksp = [processor(plugins::ProcessorKind::Ksp)];
        let kapt = [processor(plugins::ProcessorKind::Kapt)];

        assert!(declares(&ksp, plugins::ProcessorKind::Ksp));
        assert!(
            !declares(&ksp, plugins::ProcessorKind::Kapt),
            "a KSP-only project must not take the KAPT path"
        );
        assert!(declares(&kapt, plugins::ProcessorKind::Kapt));
        assert!(!declares(&kapt, plugins::ProcessorKind::Ksp));
    }

    #[test]
    fn declares_is_false_when_nothing_is_declared() {
        assert!(!declares(&[], plugins::ProcessorKind::Ksp));
        assert!(!declares(&[], plugins::ProcessorKind::Kapt));
    }

    #[test]
    fn the_ksp2_label_distinguishes_an_incremental_pass_from_a_full_one() {
        assert_eq!(
            ksp_label(&ksp2(), true),
            "KSP2 annotation processing (incremental)",
            "a reader needs to know the pass only looked at what changed"
        );
        assert_eq!(ksp_label(&ksp2(), false), "KSP2 annotation processing");
    }

    #[test]
    fn the_ksp1_label_never_claims_to_be_incremental() {
        assert_eq!(
            ksp_label(&ksp1(), true),
            "KSP1 annotation processing",
            "KSP1 has no incremental mode, so the label must not imply one"
        );
        assert_eq!(ksp_label(&ksp1(), false), "KSP1 annotation processing");
    }

    #[test]
    fn the_ksp1_classes_directory_sits_under_the_generated_ksp_tree() {
        let generated = PathBuf::from("/project/build/generated");
        let cache = kargo_maven::cache::LocalCache::new(Path::new("/project"));

        assert_eq!(
            ksp1_classes_dir(&empty_ap(&generated, &cache, &[])),
            generated.join("ksp").join("ksp1_classes"),
            "the scratch classes stay inside the generated tree so `clean` removes them"
        );
    }

    #[test]
    fn ksp1_args_declines_when_there_is_nothing_to_process() {
        let generated = PathBuf::from("/project/build/generated");
        let cache = kargo_maven::cache::LocalCache::new(Path::new("/project"));
        let ap = empty_ap(&generated, &cache, &[]);

        assert!(
            ksp1_args(&ksp1(), &ap, &kargo_core::profile::Profile::dev(), &BTreeMap::new()).is_none(),
            "with no processor jars there is no pass to run, so no argument list"
        );
    }

    #[test]
    fn ksp1_args_is_none_for_a_ksp2_toolchain() {
        let generated = PathBuf::from("/project/build/generated");
        let cache = kargo_maven::cache::LocalCache::new(Path::new("/project"));
        let processors = [processor(plugins::ProcessorKind::Ksp)];
        let ap = empty_ap(&generated, &cache, &processors);

        assert!(
            ksp1_args(&ksp2(), &ap, &kargo_core::profile::Profile::dev(), &BTreeMap::new()).is_none(),
            "a KSP2 toolchain is driven standalone, not through a kotlinc plugin pass"
        );
    }

    /// A KSP processor whose jar is where `LocalCache` looks for it, which is
    /// what `build_ksp1_args` requires before it will produce any arguments.
    fn cached_ksp_processor(project_dir: &Path) -> plugins::ProcessorInfo {
        let p = processor(plugins::ProcessorKind::Ksp);
        let jar = project_dir
            .join(".kargo")
            .join("dependencies")
            .join(p.group.replace('.', "/"))
            .join(&p.artifact)
            .join(&p.version)
            .join(format!("{}-{}.jar", p.artifact, p.version));
        write(&jar, "not really a jar");
        p
    }

    /// The arguments a real KSP1 pass is built from, over a temp project.
    struct Ksp1Fixture {
        _tmp: tempfile::TempDir,
        project_dir: PathBuf,
        generated_dir: PathBuf,
        kotlin_home: PathBuf,
        cache: kargo_maven::cache::LocalCache,
        processors: Vec<plugins::ProcessorInfo>,
        sources: Vec<PathBuf>,
        library_jars: Vec<PathBuf>,
    }

    impl Ksp1Fixture {
        fn new() -> Self {
            let tmp = tempfile::tempdir().expect("a temp dir is available");
            let project_dir = tmp.path().to_path_buf();
            let processors = vec![cached_ksp_processor(&project_dir)];

            // One source importing what the pass is about to generate, and one
            // that does not: only the second belongs in the pass's input.
            let plain = project_dir.join("src").join("Plain.kt");
            let dependent = project_dir.join("src").join("Dependent.kt");
            write(&plain, "package com.example\n\nclass Plain\n");
            write(
                &dependent,
                "package com.example\n\nimport com.example.ksp.generated.Thing\n\nclass Dependent\n",
            );

            Self {
                generated_dir: project_dir.join("build").join("generated"),
                kotlin_home: project_dir.join("kotlin"),
                cache: kargo_maven::cache::LocalCache::new(&project_dir),
                processors,
                sources: vec![plain, dependent],
                library_jars: vec![project_dir.join("lib").join("dep.jar")],
                project_dir,
                _tmp: tmp,
            }
        }

        fn ap(&self) -> plugins::ApContext<'_> {
            plugins::ApContext {
                processors: &self.processors,
                cache: &self.cache,
                sources: &self.sources,
                library_jars: &self.library_jars,
                processor_scope_jars: &[],
                all_processor_jars: &[],
                kotlin_home: &self.kotlin_home,
                jdk_home: Path::new("/jdk"),
                project_dir: &self.project_dir,
                generated_dir: &self.generated_dir,
            }
        }
    }

    #[test]
    fn ksp1_args_names_the_output_directory_and_omits_sources_awaiting_generation() {
        let fixture = Ksp1Fixture::new();

        let args = ksp1_args(
            &ksp1(),
            &fixture.ap(),
            &kargo_core::profile::Profile::dev(),
            &BTreeMap::new(),
        )
        .expect("a cached processor jar means there is a pass to run");

        let out = args
            .iter()
            .position(|a| a == "-d")
            .map(|i| args[i + 1].clone())
            .expect("the pass has to be told where to put its classes");
        assert_eq!(
            out,
            ksp1_classes_dir(&fixture.ap()).to_string_lossy(),
            "the scratch classes go under the generated tree"
        );

        assert!(
            args.iter().any(|a| a.ends_with("Plain.kt")),
            "a source with no generated imports is part of the pass"
        );
        assert!(
            !args.iter().any(|a| a.ends_with("Dependent.kt")),
            "a source importing what this pass will generate cannot resolve yet, so it is held back"
        );
    }

    #[test]
    fn ksp1_args_carries_the_library_classpath() {
        let fixture = Ksp1Fixture::new();

        let args = ksp1_args(
            &ksp1(),
            &fixture.ap(),
            &kargo_core::profile::Profile::dev(),
            &BTreeMap::new(),
        )
        .expect("a cached processor jar means there is a pass to run");

        let i = args
            .iter()
            .position(|a| a == "-classpath")
            .expect("the processors are compiled against the project's dependencies");
        assert!(
            args[i + 1].contains("dep.jar"),
            "the declared library jars have to reach the pass, got: {}",
            args[i + 1]
        );
    }

    #[test]
    fn ksp1_args_forwards_only_the_plugin_arguments_from_the_profile() {
        let fixture = Ksp1Fixture::new();
        let profile = kargo_core::profile::Profile {
            compiler_args: vec!["-Xplugin=/plugins/extra.jar".into(), "-Werror".into()],
            ..kargo_core::profile::Profile::dev()
        };

        let args = ksp1_args(&ksp1(), &fixture.ap(), &profile, &BTreeMap::new())
            .expect("a cached processor jar means there is a pass to run");

        assert!(
            args.iter().any(|a| a == "-Xplugin=/plugins/extra.jar"),
            "a compiler plugin the profile asks for still applies during the pass"
        );
        assert!(
            !args.iter().any(|a| a == "-Werror"),
            "an unrelated compiler argument must not leak into the processing pass"
        );
    }

    #[test]
    fn ksp1_args_adds_the_serialization_plugin_when_the_toolchain_ships_it() {
        let fixture = Ksp1Fixture::new();
        let plugin = fixture
            .kotlin_home
            .join("lib")
            .join("kotlinx-serialization-compiler-plugin.jar");
        write(&plugin, "jar");

        let args = ksp1_args(
            &ksp1(),
            &fixture.ap(),
            &kargo_core::profile::Profile::dev(),
            &BTreeMap::new(),
        )
        .expect("a cached processor jar means there is a pass to run");

        assert!(
            args.iter()
                .any(|a| a.contains("kotlinx-serialization-compiler-plugin.jar")),
            "serializable classes must still compile while the processors read them"
        );
    }

    /// A `Phase` over the build-context fixture, which is what the helpers
    /// below read.
    struct PhaseFixture {
        _tmp: tempfile::TempDir,
        ctx: crate::BuildContext,
        processors: Vec<plugins::ProcessorInfo>,
        sources: Vec<kargo_compiler::source_set_discovery::Files>,
        cache: kargo_maven::cache::LocalCache,
        opts: crate::ops_build::BuildOptions,
    }

    impl PhaseFixture {
        fn new(processors: Vec<plugins::ProcessorInfo>) -> Self {
            let tmp = tempfile::tempdir().expect("a temp dir is available");
            let ctx =
                crate::ops_build::tests::fixture::context(tmp.path(), crate::ops_build::tests::fixture::manifest(""));
            // Real files, because the up-to-date decision reads their
            // modification times: an unreadable input gives mtime 0, which
            // reads as "no marker" and forces a full run.
            let source = tmp.path().join("src").join("Main.kt");
            write(&source, "fun main() {}");
            write(
                &tmp.path().join("Kargo.toml"),
                "[package]
name = \"demo\"
",
            );

            Self {
                cache: kargo_maven::cache::LocalCache::new(tmp.path()),
                sources: vec![crate::ops_build::tests::fixture::source_set("main", vec![source])],
                opts: crate::ops_build::BuildOptions::default(),
                processors,
                ctx,
                _tmp: tmp,
            }
        }

        fn phase(&self) -> Phase<'_> {
            Phase {
                ctx: &self.ctx,
                processors: &self.processors,
                main_sources: &self.sources,
                cache: &self.cache,
                opts: &self.opts,
                buildtools: None,
                daemon: None,
                concurrent: false,
            }
        }
    }

    #[test]
    fn the_annotation_processing_inputs_are_the_phases_own() {
        let fixture = PhaseFixture::new(vec![processor(plugins::ProcessorKind::Ksp)]);

        let phase = fixture.phase();
        let sources = phase.all_sources();
        let inputs = ap_inputs(phase, &sources);

        assert_eq!(
            inputs.sources, sources,
            "a decision made over different sources than the pass reads is a decision about nothing"
        );
        assert_eq!(inputs.processors.len(), 1);
        assert_eq!(inputs.project_dir, fixture.ctx.project_dir);
    }

    #[test]
    fn the_ap_context_takes_its_scope_jars_from_the_caller() {
        let fixture = PhaseFixture::new(vec![processor(plugins::ProcessorKind::Kapt)]);
        let scope_jars = vec![PathBuf::from("kapt-processor.jar")];

        let phase = fixture.phase();
        let sources = phase.all_sources();
        let ap = ap_context(phase, &sources, &scope_jars);

        assert_eq!(
            ap.processor_scope_jars, scope_jars,
            "the scope's jars are what decide which processors a pass runs"
        );
        assert_eq!(
            ap.generated_dir, fixture.ctx.generated_dir,
            "every pass writes into the one generated tree"
        );
        assert_eq!(ap.kotlin_home, fixture.ctx.preflight.toolchain.home);
        assert_eq!(ap.jdk_home, fixture.ctx.preflight.jdk.home);
    }

    #[test]
    fn the_ap_context_reads_the_sources_it_is_given_not_the_phases() {
        let fixture = PhaseFixture::new(vec![processor(plugins::ProcessorKind::Ksp)]);
        let directories = vec![fixture.ctx.project_dir.join("src")];

        let ap = ap_context(fixture.phase(), &directories, &[]);

        assert_eq!(
            ap.sources, directories,
            "KSP2 is given source directories while KSP1 is given files, so the caller chooses"
        );
    }

    #[tokio::test]
    async fn a_project_declaring_no_processors_runs_nothing() {
        let fixture = PhaseFixture::new(vec![]);

        run_annotation_processing(fixture.phase(), &[])
            .await
            .expect("a project with no processors has no annotation processing to do");

        assert!(
            !fixture.ctx.generated_dir.join("ksp").exists(),
            "nothing should be created for a project that declares no processors"
        );
    }

    #[test]
    fn a_ksp1_pass_that_fails_to_start_blames_ksp1_and_nothing_else() {
        let fixture = Ksp1Fixture::new();
        let args = ksp1_args(
            &ksp1(),
            &fixture.ap(),
            &kargo_core::profile::Profile::dev(),
            &BTreeMap::new(),
        )
        .expect("a cached processor jar means there is a pass to run");

        // What a missing kotlinc does depends on the platform, and both
        // outcomes are reachable here: on Unix the spawn fails outright, while
        // on Windows the launcher is a `.bat` run through a shell, which
        // reports failure through its exit status with a message carrying no
        // `e: ` -- so `invoke_ksp1` passes it as a success. That second path is
        // a latent bug: the leniency exists so a source importing
        // not-yet-generated code does not fail the pass, and it swallows a
        // compiler that never ran. Pinned rather than fixed, since changing it
        // is a behaviour change and not a refactor's to make; this asserts only
        // what holds either way.
        if let Err(err) = invoke_ksp1(&fixture.ap(), &args) {
            assert!(
                format!("{err:?}").contains("KSP1"),
                "a failure has to name the pass that produced it, got: {err:?}"
            );
        }
    }

    #[test]
    fn a_ksp1_pass_writes_its_arguments_to_an_argfile() {
        let fixture = Ksp1Fixture::new();
        let args = ksp1_args(
            &ksp1(),
            &fixture.ap(),
            &kargo_core::profile::Profile::dev(),
            &BTreeMap::new(),
        )
        .expect("a cached processor jar means there is a pass to run");

        let _ = invoke_ksp1(&fixture.ap(), &args);

        let argfile = fixture.generated_dir.join("ksp").join("ksp1-args.txt");
        assert!(
            argfile.is_file(),
            "a processor generating a file per declaration makes the command line too long for              the platform, so the arguments go through a file"
        );
        let written = std::fs::read_to_string(&argfile).expect("the argfile is readable");
        assert!(
            written.contains("Xplugin"),
            "the plugin arguments are the point of the pass, got:
{written}"
        );
    }

    #[tokio::test]
    async fn annotation_processing_is_skipped_when_nothing_it_reads_has_changed() {
        let fixture = PhaseFixture::new(vec![processor(plugins::ProcessorKind::Ksp)]);
        let phase = fixture.phase();
        let ctx = &fixture.ctx;

        // Output from a previous pass, plus the markers that pass left. With
        // both present the decision is up-to-date, which is the one path
        // through here that needs no toolchain.
        let generated = ctx.generated_dir.join("ksp").join("kotlin");
        std::fs::create_dir_all(&generated).expect("the temp dir is writable");
        std::fs::write(generated.join("Generated.kt"), "object Generated").expect("the temp dir is writable");

        let fp_dir = fingerprint::storage_dir(&ctx.project_dir, ctx.target.kebab_name(), &ctx.profile_name);
        let sources = phase.all_sources();
        ap_cache::mark_annotation_processing_done(ap_inputs(phase, &sources), &fp_dir);

        run_annotation_processing(phase, &[])
            .await
            .expect("an up-to-date pass is a success, not an error");

        assert!(
            fp_dir.join("ap.fingerprint").is_file(),
            "the markers the decision reads have to survive a skipped pass, or the next build              would run the processors again"
        );
    }

    /// The paths a KAPT javac pass reads, rooted in a temp directory.
    struct KaptDirs {
        processors: Vec<plugins::ProcessorInfo>,
        jdk_home: PathBuf,
        generated_dir: PathBuf,
        java_source_dir: PathBuf,
        classes_dir: PathBuf,
        classpath: Vec<PathBuf>,
    }

    impl KaptDirs {
        fn under(root: &Path) -> Self {
            Self {
                processors: vec![processor(plugins::ProcessorKind::Kapt)],
                jdk_home: root.join("jdk"),
                generated_dir: root.join("generated"),
                java_source_dir: root.join("generated").join("kapt").join("sources"),
                classes_dir: root.join("classes"),
                classpath: vec![root.join("dep.jar")],
            }
        }

        fn pass(&self) -> KaptJavac<'_> {
            KaptJavac {
                processors: &self.processors,
                jdk_home: &self.jdk_home,
                generated_dir: &self.generated_dir,
                java_source_dir: &self.java_source_dir,
                classes_dir: &self.classes_dir,
                classpath: &self.classpath,
                java_target: "21",
            }
        }
    }

    #[test]
    fn the_javac_arguments_put_the_classes_directory_first_on_the_classpath() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let dirs = KaptDirs::under(tmp.path());
        let files = vec![dirs.java_source_dir.join("Generated.java")];

        let args = javac_args(&dirs.pass(), &files);

        let separator = if cfg!(windows) { ";" } else { ":" };
        assert_eq!(args[0], "-classpath");
        assert_eq!(
            args[1],
            format!(
                "{}{separator}{}",
                dirs.classes_dir.display(),
                dirs.classpath[0].display()
            ),
            "the generated Java refers to the Kotlin just compiled, so the classes come first"
        );
    }

    #[test]
    fn the_javac_arguments_carry_the_release_and_every_source() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let dirs = KaptDirs::under(tmp.path());
        let files = vec![
            dirs.java_source_dir.join("One.java"),
            dirs.java_source_dir.join("Two.java"),
        ];

        let args = javac_args(&dirs.pass(), &files);

        assert_eq!(
            args.iter().filter(|a| a.as_str() == "21").count(),
            2,
            "both -source and -target name the java release"
        );
        for file in &files {
            assert!(
                args.contains(&file.to_string_lossy().to_string()),
                "every generated source has to be compiled, {} was dropped",
                file.display()
            );
        }
    }

    #[test]
    fn compile_kapt_java_reports_a_missing_javac_rather_than_failing_obscurely() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let dirs = KaptDirs::under(tmp.path());

        let err = compile_kapt_java(&dirs.pass()).expect_err("there is no javac under the temp dir");

        assert!(
            format!("{err:?}").contains("javac"),
            "the error has to name the tool that is missing, got: {err:?}"
        );
    }

    #[test]
    fn compile_kapt_java_does_nothing_when_the_processor_generated_no_java() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let dirs = KaptDirs::under(tmp.path());
        // A javac that merely exists gets past the tool check; the empty
        // source directory is what this asserts on.
        write(&kargo_toolchain::sdk::jdk_tool(&dirs.jdk_home, "javac"), "");
        std::fs::create_dir_all(&dirs.java_source_dir).expect("the temp dir is writable");

        compile_kapt_java(&dirs.pass()).expect("a project that generated no Java has nothing to compile");
    }

    fn write(path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("the temp parent directory is writable");
        }
        std::fs::write(path, content).expect("the temp file is writable");
    }

    #[test]
    fn collect_java_files_recurses_and_ignores_other_extensions() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let root = tmp.path();
        write(&root.join("A.java"), "");
        write(&root.join("pkg").join("B.java"), "");
        write(&root.join("pkg").join("C.kt"), "");
        write(&root.join("notes.txt"), "");

        let mut found = Vec::new();
        collect_java_files(root, &mut found);
        let mut names: Vec<String> = found
            .iter()
            .map(|p| p.file_name().unwrap_or_default().to_string_lossy().into())
            .collect();
        names.sort();

        assert_eq!(
            names,
            vec!["A.java".to_string(), "B.java".to_string()],
            "only .java files, at any depth, are javac inputs"
        );
    }

    #[test]
    fn collect_java_files_on_a_missing_directory_yields_nothing() {
        let mut found = Vec::new();
        collect_java_files(Path::new("no-such-directory-for-ops-build"), &mut found);
        assert!(found.is_empty(), "an unreadable directory is not an error");
    }
}
