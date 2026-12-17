//! Operation: build the project (resolve, fetch, compile, link).
//!
//! `build` is the orchestration only. Each phase it drives owns a module:
//! [`annotation_processing`] runs KSP and KAPT, [`compile`] fingerprints and
//! invokes the compiler, [`package`] copies resources and builds the jar,
//! [`buildconfig`] generates `BuildConfig.kt`, and [`ap_cache`] decides
//! whether annotation processing can be skipped at all. [`progress`] is how
//! each of them says so while it runs.

mod annotation_processing;
mod ap_cache;
mod backend;
mod buildconfig;
mod compile;
mod fanout;
mod package;
pub(crate) mod progress;
mod schedule;
mod units;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use kargo_compiler::plugins;
use kargo_compiler::source_set_discovery::Files;
use kargo_compiler::unit::CompilationUnit;
use kargo_core::lockfile::Lockfile;
use kargo_core::manifest::Manifest;
use kargo_core::target::KotlinTarget;
use kargo_util::ui;

use crate::ops_setup;

pub use fanout::{build_all, Built, Skip};
pub use units::detect_compiler_plugins;
pub(crate) use units::{assemble_flat_unit, progress_message};

/// Options for a build invocation.
#[derive(Default)]
pub struct BuildOptions {
    /// Target to build; the manifest's first target when absent.
    pub target: Option<String>,
    /// Profile to build; `dev`, or `release` when `release` is set.
    pub profile: Option<String>,
    /// Build the `release` profile.
    pub release: bool,
    /// Print the preflight summary and the compiler's own warnings.
    pub verbose: bool,
    /// Print a timing breakdown after the build.
    pub timings: bool,
    /// Resolve from the local cache only, reaching no repository.
    pub offline: bool,
    /// Suppress non-error output (used by `kargo run` / `kargo test`).
    pub quiet: bool,
}

/// Result of a build operation, carrying enough context for downstream ops.
pub struct BuildResult {
    /// The target that was built.
    pub target: KotlinTarget,
    /// The profile that was built.
    pub profile_name: String,
    /// The release this target's classes were emitted at, which its test units
    /// have to match.
    pub java_target: String,
    /// Root of this target and profile's build output.
    pub build_dir: PathBuf,
    /// The units that were compiled, in compile order. Each owns the
    /// directory its classes went to, which is what `run` and `test` put on a
    /// classpath.
    pub main_units: Vec<CompilationUnit>,
    /// Path to the packaged output JAR, if produced.
    pub output_jar: Option<PathBuf>,
    /// Whether the build completed. A failure is reported as an error
    /// instead, so a returned result is never `false` today.
    pub success: bool,
    /// Manifest loaded during build (avoids re-parsing in test/run).
    pub manifest: Manifest,
    /// Lockfile loaded during build (avoids re-parsing in test/run).
    pub lockfile: Lockfile,
    /// Preflight result (toolchain info) for reuse.
    pub preflight: crate::ops_setup::PreflightResult,
    /// Assembled classpath for reuse by run/test.
    pub classpath: kargo_compiler::classpath::Classpath,
    /// Discovered source sets for reuse by test.
    pub discovered: kargo_compiler::source_set_discovery::DiscoveredSources,
}

impl BuildResult {
    /// Where each unit's classes are, in the order they must be read in.
    pub fn class_dirs(&self) -> Vec<PathBuf> {
        self.main_units.iter().map(|unit| unit.output_dir.clone()).collect()
    }
}

/// What a build phase needs beyond the context it was loaded with.
///
/// Grouped because all of it travels together through every phase, and a phase
/// handed a different set than its neighbours would be working on a different
/// build.
#[derive(Clone, Copy)]
pub(super) struct Phase<'a> {
    pub(super) ctx: &'a crate::BuildContext,
    pub(super) processors: &'a [plugins::ProcessorInfo],
    pub(super) main_sources: &'a [Files],
    pub(super) cache: &'a kargo_maven::cache::LocalCache,
    pub(super) opts: &'a BuildOptions,
    /// The build-tools backend, when the build is using one. `None` compiles
    /// by spawning `kotlinc`, which is what every phase used to do.
    pub(super) buildtools: Option<&'a kargo_compiler::buildtools::Toolchain>,
    /// The daemon to compile in. Used by whichever backend runs: the
    /// build-tools one asks the API for it, and the `kotlinc` path goes
    /// through the daemon client.
    pub(super) daemon: Option<&'a kargo_compiler::daemon::Daemon>,
    /// Whether several units are compiling at once, which is what decides
    /// whether a step may own the one line a spinner redraws.
    pub(super) concurrent: bool,
}

impl Phase<'_> {
    /// Every main source set's files in one list, for a step that runs over
    /// the whole project rather than one unit at a time.
    pub(super) fn all_sources(&self) -> Vec<PathBuf> {
        self.main_sources.iter().flat_map(|set| set.kotlin.clone()).collect()
    }
}

/// What [`prepare`] found and put in place, owning what a [`Phase`] borrows.
pub(crate) struct Prepared {
    /// The hand-written Kotlin sources, by the source set that holds them.
    main_sources: Vec<Files>,
    processors: Vec<plugins::ProcessorInfo>,
    cache: kargo_maven::cache::LocalCache,
}

impl Prepared {
    /// The artifact cache this preparation built, for a step that runs
    /// between it and the first phase.
    pub(crate) fn cache(&self) -> &kargo_maven::cache::LocalCache {
        &self.cache
    }

    /// Whether any source set holds a file to compile. Nothing does on an
    /// empty project, which is a warning rather than a failure.
    pub(crate) fn has_sources(&self) -> bool {
        self.main_sources.iter().any(|set| !set.kotlin.is_empty())
    }

    /// Borrow this preparation as the argument every phase takes.
    pub(crate) fn phase<'a>(&'a self, ctx: &'a crate::BuildContext, opts: &'a BuildOptions) -> Phase<'a> {
        Phase {
            ctx,
            processors: &self.processors,
            main_sources: &self.main_sources,
            cache: &self.cache,
            opts,
            buildtools: None,
            daemon: None,
            concurrent: false,
        }
    }
}

/// Put everything the compiler's source list needs on disk: `BuildConfig.kt`,
/// and whatever KSP and KAPT generate.
///
/// `kargo check` runs this too, and that is the point of it being one function
/// rather than a step inside [`build`]: a check that skipped it type-checked
/// without the generated sources and reported unresolved references to code the
/// build compiles. Annotation processing is still gated by [`ap_cache`], so
/// only the first check on a clean tree runs a processor.
pub(crate) async fn prepare(ctx: &crate::BuildContext, opts: &BuildOptions) -> miette::Result<Prepared> {
    let kotlin_dirs: Vec<PathBuf> = ctx
        .discovered
        .main_chain(ctx.target)
        .into_iter()
        .flat_map(|ss| ss.kotlin_dirs.clone())
        .collect();
    let cache = kargo_maven::cache::LocalCache::shared(&ctx.project_dir);

    let prepared = Prepared {
        main_sources: ctx.discovered.main_files(ctx.target),
        processors: plugins::detect_processors(&ctx.manifest, &cache),
        cache,
    };

    if !prepared.has_sources() {
        return Ok(prepared);
    }

    // Named under `-v` rather than spun over: one small file, so it is never
    // the phase a build is stuck in.
    ui::detail("generating BuildConfig.kt");
    buildconfig::generate_build_config(ctx, &ctx.profile_name)?;
    annotation_processing::run_annotation_processing(prepared.phase(ctx, opts), &kotlin_dirs).await?;

    Ok(prepared)
}

/// Run the full build pipeline.
///
/// # Errors
///
/// Whatever loading the context, preparing the generated sources, compiling
/// and packaging report: a missing toolchain, a dependency that cannot be
/// fetched, code that does not compile, or a jar that cannot be written.
pub async fn build(project_dir: &Path, opts: &BuildOptions) -> miette::Result<BuildResult> {
    let start = Instant::now();

    // Before resolution rather than after: resolution is the step most likely
    // to want something the cache does not have, and a build that happened to
    // find everything should be distinguishable from one that was allowed to
    // go and get it.
    if opts.offline && !opts.quiet {
        ui::status_info("Offline", "resolving from the local cache only");
    }

    let ctx = crate::BuildContext::load(
        project_dir,
        opts.target.as_deref(),
        opts.profile.as_deref(),
        opts.release,
    )
    .await?;

    if opts.verbose {
        ops_setup::print_preflight_summary(&ctx.preflight);
        ui::blank();
    }

    if !opts.quiet {
        ui::status(
            "Compiling",
            &format!(
                "{} v{} ({} {})",
                ctx.manifest.package.name, ctx.manifest.package.version, ctx.target, ctx.profile_name
            ),
        );
    }

    let prepared = prepare(&ctx, opts).await?;
    if !prepared.has_sources() {
        ui::status_warn("Warning", "no Kotlin source files to compile");
        return Ok(result_of(ctx, vec![], None));
    }

    let daemon = backend::daemon(&ctx);
    let buildtools = backend::provision(&ctx, prepared.cache(), daemon.clone()).await;
    let phase = Phase {
        buildtools: buildtools.as_ref(),
        daemon: daemon.as_ref(),
        ..prepared.phase(&ctx, opts)
    };
    let compilation = compile::run_main_compilation(phase).inspect_err(|_| package::invalidate(&ctx))?;
    let output_jar = package::package_output(
        phase,
        &compilation.units,
        &units::resource_roots(&ctx),
        compilation.compiled(),
    )?;

    if !opts.quiet {
        report_outcome(phase, &compilation, output_jar.as_deref(), start.elapsed());
    }

    Ok(result_of(ctx, compilation.units, output_jar))
}

// `build` returns before compiling when there is nothing to compile, and the
// two exits must agree on what they hand back.
fn result_of(ctx: crate::BuildContext, main_units: Vec<CompilationUnit>, output_jar: Option<PathBuf>) -> BuildResult {
    BuildResult {
        target: ctx.target,
        java_target: ctx.java_target,
        profile_name: ctx.profile_name,
        build_dir: ctx.build_dir,
        main_units,
        output_jar,
        success: true,
        manifest: ctx.manifest,
        lockfile: ctx.lockfile,
        preflight: ctx.preflight,
        classpath: ctx.classpath,
        discovered: ctx.discovered,
    }
}

fn report_outcome(
    phase: Phase<'_>,
    compilation: &compile::CompilationOutput,
    output_jar: Option<&Path>,
    elapsed: Duration,
) {
    ui::status("Finished", &outcome_summary(phase, compilation, elapsed));

    if let Some(jar) = output_jar {
        ui::status_info("Output", &jar.display().to_string());
    }

    if phase.opts.timings {
        ui::note("timing breakdown:");
        ui::note(&format!("  total: {}", ui::elapsed(elapsed)));
    }
}

// A build that compiled nothing says `up-to-date` rather than `0 source
// file(s)`, so a no-op build does not read as one that found no sources.
//
// The count is the size of the units that compiled, which under the default
// backend is also what was recompiled. The build-tools backend recompiles a
// subset it decides on itself, so the line says `incremental` rather than
// letting the count be read as the work done.
fn outcome_summary(phase: Phase<'_>, compilation: &compile::CompilationOutput, elapsed: Duration) -> String {
    let what = work_done(&Work {
        compiled: compilation.compiled(),
        sources: compilation.compiled_sources(),
        skipped: compilation.skipped(),
        incremental: compilation.incremental(),
    });

    format!(
        "{what} [{} {}] in {}",
        phase.ctx.target,
        phase.ctx.profile_name,
        ui::elapsed(elapsed)
    )
}

// What a build did, and what it found it did not have to do. Grouped because
// they are read together: the count means nothing without knowing which units
// it covers.
struct Work<'a> {
    compiled: bool,
    sources: usize,
    skipped: Vec<&'a str>,
    incremental: bool,
}

// A multiplatform build compiles one source set and skips another, so the
// units it skipped are named: a count alone would read as the whole project.
fn work_done(work: &Work<'_>) -> String {
    if !work.compiled {
        return "up-to-date".to_string();
    }

    let mut what = format!("{} source file(s)", work.sources);
    if work.incremental {
        what.push_str(", incremental");
    }
    if !work.skipped.is_empty() {
        what.push_str(&format!(" ({} up-to-date)", work.skipped.join(", ")));
    }
    what
}

#[cfg(test)]
mod tests {
    pub(super) mod fixture {
        //! A `BuildContext` over a temporary directory.
        //!
        //! `BuildContext::load` needs a toolchain, a JDK and a resolved lockfile,
        //! so the orchestration around it had no way to be tested. Every field is
        //! public and every type it holds is constructible, so a context can be
        //! described directly instead.

        use std::path::{Path, PathBuf};

        use kargo_compiler::classpath::Classpath;
        use kargo_compiler::env::BuildEnv;
        use kargo_compiler::source_set_discovery::{DiscoveredSources, Files};
        use kargo_core::lockfile::Lockfile;
        use kargo_core::manifest::Manifest;
        use kargo_core::target::KotlinTarget;

        use crate::ops_setup::PreflightResult;
        use crate::BuildContext;

        use super::super::{BuildOptions, Phase};

        pub(crate) fn manifest(body: &str) -> Manifest {
            Manifest::parse_toml(&format!(
                "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nkotlin = \"2.3.0\"\n{body}"
            ))
            .expect("the fixture parses")
        }

        /// The argument every build phase takes, over a project with no
        /// processors and no hand-written sources. A test that needs either
        /// fills that field in: `Phase { main_sources: &sources, ..phase(..) }`.
        pub(crate) fn phase<'a>(
            ctx: &'a BuildContext,
            cache: &'a kargo_maven::cache::LocalCache,
            opts: &'a BuildOptions,
        ) -> Phase<'a> {
            Phase {
                ctx,
                processors: &[],
                main_sources: &[],
                cache,
                opts,
                buildtools: None,
                daemon: None,
                concurrent: false,
            }
        }

        /// One source set's contribution, as `prepare` would have collected
        /// it.
        pub(crate) fn source_set(name: &str, kotlin: Vec<PathBuf>) -> Files {
            Files {
                set: name.to_string(),
                kotlin,
                resources: vec![],
            }
        }

        /// Point `ctx.discovered` at a main chain, each set depending on the
        /// one before it.
        ///
        /// Which sets sit above which is what decides a unit's classpath and
        /// its friend paths, so a test about either has to say.
        pub(crate) fn main_chain(ctx: &mut BuildContext, names: &[&str]) {
            let src = ctx.project_dir.join("src");
            ctx.discovered.main_sources = names
                .iter()
                .enumerate()
                .map(|(i, name)| {
                    let set = kargo_core::source_set::SourceSet::new(*name, src.clone());
                    match i.checked_sub(1).and_then(|p| names.get(p)) {
                        Some(parent) => set.with_depends_on(*parent),
                        None => set,
                    }
                })
                .collect();
        }

        /// The one unit a single-target build assembles.
        ///
        /// Resource roots are packaging's own argument rather than the unit's,
        /// because a source set can own resources and no Kotlin, so a test
        /// that stages resources passes them separately.
        pub(crate) fn main_unit(ctx: &BuildContext) -> kargo_compiler::unit::CompilationUnit {
            kargo_compiler::unit::CompilationUnit {
                name: "main".into(),
                target: ctx.target,
                sources: vec![],
                resource_dirs: vec![],
                classpath: vec![],
                output_dir: ctx.classes_dir.join("main"),
                java_target: "21".to_string(),
                compiler_args: vec![],
                is_test: false,
                generated_sources: vec![],
                processor_jars: vec![],
            }
        }

        /// A context rooted at `root`, with the directories a build would have
        /// created already created.
        pub(crate) fn context(root: &Path, manifest: Manifest) -> BuildContext {
            let build_dir = root.join("build").join("jvm").join("dev");
            let classes_dir = build_dir.join("classes");
            let resources_dir = build_dir.join("resources");
            let generated_dir = build_dir.join("generated");
            for dir in [&classes_dir, &resources_dir, &generated_dir] {
                std::fs::create_dir_all(dir).expect("the temp dir is writable");
            }

            let toolchain = kargo_toolchain::discovery::ToolchainPaths {
                home: root.join("kotlin"),
                version: kargo_toolchain::version::KotlinVersion::new(2, 3, 0),
                kotlinc: root.join("kotlin").join("bin").join("kotlinc"),
                kotlin_native: None,
            };
            let preflight = PreflightResult {
                jdk: kargo_toolchain::sdk::JdkInfo {
                    home: root.join("jdk"),
                    version: "21".to_string(),
                },
                java_target: "21".to_string(),
                android_sdk: None,
                android_platform: None,
                xcode: None,
                toolchain: toolchain.clone(),
            };

            let env = BuildEnv::new(&kargo_compiler::env::BuildFacts {
                manifest: &manifest,
                project_root: root,
                build_dir: &build_dir,
                target_name: "jvm",
                profile: "dev",
                kotlin_version: "2.3.0",
                toolchain_dir: &toolchain.home,
                jobs: 1,
            });

            BuildContext {
                project_dir: root.to_path_buf(),
                java_target: "21".to_string(),
                manifest,
                lockfile: Lockfile {
                    targets: Vec::new(),
                    package: vec![],
                },
                preflight,
                config: kargo_core::config::Global::default(),
                target: KotlinTarget::Jvm,
                profile: kargo_core::profile::Profile::dev(),
                profile_name: "dev".to_string(),
                build_dir,
                classes_dir,
                resources_dir,
                generated_dir,
                classpath: Classpath::default(),
                env,
                discovered: DiscoveredSources::default(),
            }
        }
    }

    use self::fixture::{context, manifest};
    use super::*;

    /// A context whose main source set is one directory holding `Main.kt`.
    ///
    /// `prepare` returns before generating anything when there is nothing to
    /// compile, so a source has to exist on disk for the rest of it to run.
    fn context_with_one_source(root: &Path) -> crate::BuildContext {
        let kotlin = root.join("src").join("main").join("kotlin");
        std::fs::create_dir_all(&kotlin).expect("the temp dir is writable");
        std::fs::write(kotlin.join("Main.kt"), "fun main() {}").expect("the temp file is writable");

        let mut ctx = context(root, manifest("[build-config]\nAPI_URL = \"\\\"x\\\"\"\n"));
        ctx.discovered.main_sources = vec![kargo_core::source_set::SourceSet {
            name: "main".to_string(),
            kotlin_dirs: vec![kotlin],
            resource_dirs: vec![],
            depends_on: std::collections::BTreeSet::new(),
        }];
        ctx
    }

    #[tokio::test]
    async fn preparing_generates_build_config_so_a_check_sees_what_a_build_sees() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let ctx = context_with_one_source(tmp.path());
        let opts = BuildOptions::default();

        let prepared = prepare(&ctx, &opts)
            .await
            .expect("no processors are declared, so nothing reaches a toolchain");

        assert!(
            prepared.has_sources(),
            "the one source on disk has to reach the caller, which decides whether to compile"
        );
        let unit = assemble_flat_unit(prepared.phase(&ctx, &opts), "check");
        assert!(
            unit.sources.contains(&ctx.generated_dir.join("BuildConfig.kt")),
            "`kargo check` assembles this unit, and it reported unresolved references to \
             BuildConfig until the preparation was shared: {:?}",
            unit.sources
        );
    }

    #[tokio::test]
    async fn preparing_a_project_with_no_sources_generates_nothing() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let ctx = context(tmp.path(), manifest("[build-config]\nAPI_URL = \"\\\"x\\\"\"\n"));

        let prepared = prepare(&ctx, &BuildOptions::default())
            .await
            .expect("an empty project is not a failure");

        assert!(
            !prepared.has_sources(),
            "the caller's `no Kotlin source files` warning keys on this"
        );
        assert!(
            !ctx.generated_dir.join("BuildConfig.kt").exists(),
            "a project with nothing to compile has nothing to generate a BuildConfig for"
        );
    }

    fn compilation(compiled: bool, source_count: usize) -> compile::CompilationOutput {
        compile::CompilationOutput {
            units: vec![CompilationUnit {
                name: "main".into(),
                target: KotlinTarget::Jvm,
                sources: vec![PathBuf::from("Main.kt"); source_count],
                resource_dirs: vec![],
                classpath: vec![],
                output_dir: PathBuf::from("out").join("main"),
                java_target: "21".to_string(),
                compiler_args: vec![],
                is_test: false,
                generated_sources: vec![],
                processor_jars: vec![],
            }],
            outcomes: vec![compile::Done {
                compiled,
                incremental: false,
            }],
        }
    }

    #[test]
    fn the_outcome_of_a_build_that_compiled_reports_what_it_compiled() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let ctx = context(tmp.path(), manifest(""));
        let cache = kargo_maven::cache::LocalCache::new(tmp.path());
        let opts = BuildOptions {
            timings: true,
            ..BuildOptions::default()
        };
        let phase = fixture::phase(&ctx, &cache, &opts);
        let jar = ctx.build_dir.join("output").join("demo-0.1.0.jar");

        let summary = outcome_summary(phase, &compilation(true, 3), Duration::from_millis(1500));

        assert_eq!(
            summary, "3 source file(s) [jvm dev] in 1.50s",
            "the line names what was compiled, for which target and profile, and how long it took"
        );
        report_outcome(phase, &compilation(true, 3), Some(&jar), Duration::from_millis(1500));
    }

    #[test]
    fn the_outcome_of_an_up_to_date_build_reports_no_file_count() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let ctx = context(tmp.path(), manifest(""));
        let cache = kargo_maven::cache::LocalCache::new(tmp.path());
        let opts = BuildOptions::default();
        let phase = fixture::phase(&ctx, &cache, &opts);

        let summary = outcome_summary(phase, &compilation(false, 0), Duration::from_millis(5));

        assert_eq!(
            summary, "up-to-date [jvm dev] in 0.01s",
            "a build that compiled nothing must not read as one that found no sources"
        );
        report_outcome(phase, &compilation(false, 0), None, Duration::from_millis(5));
    }

    #[test]
    fn an_incremental_build_does_not_let_its_count_read_as_the_work() {
        assert_eq!(
            work_done(&Work {
                compiled: true,
                sources: 400,
                skipped: vec![],
                incremental: true,
            }),
            "400 source file(s), incremental",
            "the backend recompiles a subset it chooses, so the count is the unit's size and              the line has to say so"
        );
        assert_eq!(
            work_done(&Work {
                compiled: true,
                sources: 400,
                skipped: vec![],
                incremental: false,
            }),
            "400 source file(s)",
            "under the default backend the count is the work, and qualifying it would be noise"
        );
        assert_eq!(
            work_done(&Work {
                compiled: false,
                sources: 0,
                skipped: vec!["main"],
                incremental: true,
            }),
            "up-to-date",
            "a build that compiled nothing compiled nothing incrementally either"
        );
        assert_eq!(
            work_done(&Work {
                compiled: true,
                sources: 3,
                skipped: vec!["commonMain"],
                incremental: false,
            }),
            "3 source file(s) (commonMain up-to-date)",
            "a count alone would read as the whole project when only one source set changed"
        );
    }

    #[test]
    fn the_result_carries_the_context_the_build_ran_in() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let ctx = context(tmp.path(), manifest(""));
        let jar = ctx.build_dir.join("output").join("demo-0.1.0.jar");

        let result = result_of(ctx, vec![], Some(jar.clone()));

        assert_eq!(result.target, KotlinTarget::Jvm);
        assert_eq!(result.profile_name, "dev");
        assert_eq!(result.output_jar, Some(jar));
        assert!(
            result.success,
            "a build that reached the end succeeded; a failure is returned as an error"
        );
    }

    #[test]
    fn a_build_with_nothing_to_package_reports_no_classes_to_read() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let ctx = context(tmp.path(), manifest(""));

        let result = result_of(ctx, vec![], None);

        assert!(
            result.class_dirs().is_empty(),
            "a build that described no unit compiled nothing, and `kargo test` must not put a \
             directory that was never written on a classpath"
        );
        assert!(result.output_jar.is_none());
    }

    #[test]
    fn the_result_carries_the_directory_each_unit_wrote_to() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let ctx = context(tmp.path(), manifest(""));
        let classes = ctx.classes_dir.clone();
        let units = vec![fixture::main_unit(&ctx)];

        let result = result_of(ctx, units, None);

        assert_eq!(
            result.class_dirs(),
            vec![classes.join("main")],
            "`run` and `test` build a classpath from these, so a unit missing from them is code \
             that does not load"
        );
    }
}
