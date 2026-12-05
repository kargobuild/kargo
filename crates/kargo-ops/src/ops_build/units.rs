//! Describing what a build compiles: one unit per main source set, ordered so
//! that a unit comes after everything it compiles against.
//!
//! The unit name is the key to a fingerprint, a build cache entry and an
//! incremental state directory, so naming each unit for its source set is what
//! keeps a change to `commonMain` out of `jvmMain`'s cache entry. Each unit
//! compiles against the output of the sets above it, which is how a leaf
//! resolves the declarations it inherits.

use std::path::{Path, PathBuf};

use kargo_compiler::unit::CompilationUnit;
use kargo_core::lockfile::Lockfile;

use super::Phase;

/// Describe one unit per main source set, in compile order.
///
/// A source set holding no sources is left out: `commonMain` exists in every
/// multiplatform project whether or not the directory does, and an empty unit
/// would be a compiler invocation with no files and an output directory to
/// explain.
pub(crate) fn assemble_units(phase: Phase<'_>) -> miette::Result<Vec<CompilationUnit>> {
    let ctx = phase.ctx;
    let shared = Shared::of(phase);
    let mut units: Vec<CompilationUnit> = Vec::new();

    for set in phase.main_sources.iter().filter(|set| !set.kotlin.is_empty()) {
        let ancestors = ancestor_output(ctx, &set.set, &units);
        let mut unit = shared.unit(ctx, &set.set, set.kotlin.clone(), ctx.classes_dir.join(&set.set));
        unit.compiler_args
            .extend(kargo_compiler::kotlinc::friend_paths(ctx.target, &ancestors));
        unit.classpath = [ancestors, shared.classpath.clone()].concat();
        units.push(unit);
    }

    // The generated tree is per target rather than per source set, and the
    // topmost unit is the one every other compiles against, so attaching it
    // anywhere else would hide `BuildConfig` from the code most likely to read
    // it.
    if let Some(root) = units.first_mut() {
        root.sources.extend(shared.generated_files.clone());
        root.generated_sources = shared.generated_dirs.clone();
        root.processor_jars = shared.processor_jars.clone();
    }

    kargo_compiler::unit::reject_colliding_outputs(&units)?;
    Ok(units)
}

/// Describe every main source set as one unit, under `name`.
///
/// `kargo check` type-checks this rather than the per-source-set units, for
/// the reason it produces no classes: a unit compiled against its ancestors'
/// output would have nothing to resolve them from.
pub(crate) fn assemble_flat_unit(phase: Phase<'_>, name: &str) -> CompilationUnit {
    let ctx = phase.ctx;
    let shared = Shared::of(phase);

    let mut sources = phase.all_sources();
    sources.extend(shared.generated_files.clone());

    let mut unit = shared.unit(ctx, name, sources, ctx.classes_dir.clone());
    unit.classpath = shared.classpath.clone();
    unit.generated_sources = shared.generated_dirs.clone();
    unit.processor_jars = shared.processor_jars.clone();
    unit
}

/// Every resource root the target stages, in chain order, so the most
/// specific source set is copied last and wins a name collision.
///
/// Read from the source sets rather than from the units: a set can own
/// resources and no Kotlin, which is no unit at all, and its files still
/// belong in the jar.
pub(crate) fn resource_roots(ctx: &crate::BuildContext) -> Vec<PathBuf> {
    ctx.discovered
        .main_chain(ctx.target)
        .into_iter()
        .flat_map(|set| set.resource_dirs.clone())
        .collect()
}

// The output of the sets this one sits under, which is what it resolves the
// declarations it inherits from. Only those: a target's chain can hold two
// sets neither of which is above the other.
fn ancestor_output(ctx: &crate::BuildContext, set: &str, built: &[CompilationUnit]) -> Vec<PathBuf> {
    let ancestors = ctx.discovered.main_ancestors_of(set, ctx.target);
    built
        .iter()
        .filter(|unit| ancestors.iter().any(|a| a.name == unit.name))
        .map(|unit| unit.output_dir.clone())
        .collect()
}

// What every unit in one build shares: the jars it compiles against, the
// arguments it compiles with, and whatever the processors generated. Derived
// once so that two units of the same build cannot disagree about any of it.
struct Shared {
    classpath: Vec<PathBuf>,
    compiler_args: Vec<String>,
    generated_dirs: Vec<PathBuf>,
    generated_files: Vec<PathBuf>,
    processor_jars: Vec<PathBuf>,
}

impl Shared {
    fn of(phase: Phase<'_>) -> Self {
        let ctx = phase.ctx;
        let (generated_dirs, generated_files) = collect_generated_sources(&ctx.generated_dir);

        let mut compiler_args = ctx.profile.compiler_args.clone();
        detect_compiler_plugins(&ctx.lockfile, &ctx.preflight.toolchain.home, &mut compiler_args);

        Self {
            classpath: compile_classpath(phase),
            compiler_args,
            generated_dirs,
            generated_files,
            processor_jars: phase
                .processors
                .iter()
                .filter_map(|p| phase.cache.get_jar(&p.group, &p.artifact, &p.version, None))
                .collect(),
        }
    }

    fn unit(
        &self,
        ctx: &crate::BuildContext,
        name: &str,
        sources: Vec<PathBuf>,
        output_dir: PathBuf,
    ) -> CompilationUnit {
        CompilationUnit {
            name: name.to_string(),
            target: ctx.target,
            sources,
            resource_dirs: vec![],
            classpath: vec![],
            output_dir,
            java_target: ctx.preflight.java_target.clone(),
            compiler_args: self.compiler_args.clone(),
            is_test: false,
            generated_sources: vec![],
            processor_jars: vec![],
        }
    }
}

fn compile_classpath(phase: Phase<'_>) -> Vec<PathBuf> {
    let ctx = phase.ctx;
    let mut classpath = ctx.classpath.compile_jars.clone();

    let kotlin_lib = ctx.preflight.toolchain.home.join("lib");
    for jar_name in kargo_compiler::classpath::STDLIB_RUNTIME_JARS {
        let jar = kotlin_lib.join(jar_name);
        if jar.is_file() && !classpath.iter().any(|p| p.file_name() == jar.file_name()) {
            classpath.push(jar);
        }
    }

    // Compiled against, never packaged.
    if ctx.target.is_android() {
        if let Some(ref platform) = ctx.preflight.android_platform {
            classpath.push(platform.jar.clone());
        }
    }

    classpath
}

/// The spinner's message while a unit is compiled or type-checked.
///
/// The count stands in for the position a progress bar would show. One
/// `kotlinc` invocation reports nothing as it goes, so there is no position to
/// track — but the scale of the wait is still worth saying.
pub(crate) fn progress_message(verb: &str, unit: &CompilationUnit) -> String {
    format!("{verb} {} source file(s)...", unit.sources.len())
}

/// Auto-detect Kotlin compiler plugins needed based on resolved dependencies.
pub fn detect_compiler_plugins(lockfile: &Lockfile, kotlin_home: &Path, compiler_args: &mut Vec<String>) {
    let needs_serialization = lockfile
        .package
        .iter()
        .any(|pkg| pkg.group.starts_with("org.jetbrains.kotlinx") && pkg.name.starts_with("kotlinx-serialization"));

    if needs_serialization {
        let plugin_jar = kotlin_home
            .join("lib")
            .join("kotlinx-serialization-compiler-plugin.jar");
        if plugin_jar.is_file() {
            let arg = format!("-Xplugin={}", plugin_jar.to_string_lossy());
            if !compiler_args.contains(&arg) {
                compiler_args.push(arg);
            }
        }
    }
}

/// Collect generated source directories and individual files for compilation.
/// Returns `(directories, individual_files)`.
///
/// Only includes specific known output directories (ksp/kotlin, ksp/java,
/// kapt/sources) to avoid recursing into KSP2 internal directories
/// (caches, backups) that would cause duplicate declarations.
pub(super) fn collect_generated_sources(generated_dir: &Path) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut dirs = Vec::new();
    let mut files = Vec::new();

    let ksp_kotlin = generated_dir.join("ksp").join("kotlin");
    if ksp_kotlin.is_dir() {
        dirs.push(ksp_kotlin);
    }
    let ksp_java = generated_dir.join("ksp").join("java");
    if ksp_java.is_dir() {
        dirs.push(ksp_java);
    }

    let kapt_sources = generated_dir.join("kapt").join("sources");
    if kapt_sources.is_dir() {
        dirs.push(kapt_sources);
    }

    // Top-level files (e.g., BuildConfig.kt) — added individually to avoid
    // recursing into the entire generated_dir.
    if let Ok(entries) = std::fs::read_dir(generated_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() && path.extension().is_some_and(|ext| ext == "kt" || ext == "java") {
                files.push(path);
            }
        }
    }

    if dirs.is_empty() && files.is_empty() {
        dirs.push(generated_dir.to_path_buf());
    }

    (dirs, files)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops_build::tests::fixture;

    #[test]
    fn one_unit_is_described_per_source_set_that_holds_sources() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let ctx = fixture::context(tmp.path(), fixture::manifest(""));
        let cache = kargo_maven::cache::LocalCache::new(tmp.path());
        let opts = crate::ops_build::BuildOptions::default();
        let sources = vec![
            fixture::source_set("commonMain", vec![tmp.path().join("Common.kt")]),
            fixture::source_set("jvmMain", vec![tmp.path().join("Jvm.kt")]),
            fixture::source_set("appleMain", vec![]),
        ];
        let phase = Phase {
            main_sources: &sources,
            ..fixture::phase(&ctx, &cache, &opts)
        };

        let units = assemble_units(phase).expect("no two source sets collide");

        assert_eq!(
            units.iter().map(|u| u.name.as_str()).collect::<Vec<_>>(),
            vec!["commonMain", "jvmMain"],
            "the unit name keys the fingerprint and the cache entry, and an empty set is not a unit"
        );
        assert_eq!(
            units[1].output_dir,
            ctx.classes_dir.join("jvmMain"),
            "two units sharing an output directory would each restore over the other's classes"
        );
    }

    #[test]
    fn a_source_set_owning_only_resources_still_has_them_staged() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let mut ctx = fixture::context(tmp.path(), fixture::manifest(""));
        fixture::main_chain(&mut ctx, &["commonMain", "jvmMain"]);
        let owned = tmp.path().join("src").join("commonMain").join("resources");
        ctx.discovered.main_sources[0].resource_dirs = vec![owned.clone()];

        assert!(
            resource_roots(&ctx).contains(&owned),
            "a set can own resources and no Kotlin, which is no unit at all -- reading the \
             roots off the units would drop its files from the jar: {:?}",
            resource_roots(&ctx)
        );
    }

    #[test]
    fn a_declared_set_twinning_a_discovered_one_by_case_is_refused() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let mut ctx = fixture::context(tmp.path(), fixture::manifest(""));
        // `[source-sets.JvmMain]` beside a `src/jvmMain`: the declaration is
        // matched by exact name, so discovery keeps both. The manifest cannot
        // reject this, because the set it collides with is not declared.
        fixture::main_chain(&mut ctx, &["commonMain", "JvmMain", "jvmMain"]);
        let cache = kargo_maven::cache::LocalCache::new(tmp.path());
        let opts = crate::ops_build::BuildOptions::default();
        let sources = vec![
            fixture::source_set("commonMain", vec![tmp.path().join("Common.kt")]),
            fixture::source_set("JvmMain", vec![tmp.path().join("Declared.kt")]),
            fixture::source_set("jvmMain", vec![tmp.path().join("Jvm.kt")]),
        ];
        let phase = Phase {
            main_sources: &sources,
            ..fixture::phase(&ctx, &cache, &opts)
        };

        let err = assemble_units(phase).expect_err("the two claim one directory");

        assert!(
            format!("{err:?}").contains("differ only in case"),
            "a cache hit empties the directory before restoring, so one set's classes would \
             disappear rather than fail: {err:?}"
        );
    }

    #[test]
    fn a_unit_compiles_against_only_the_sets_it_sits_under() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let mut ctx = fixture::context(tmp.path(), fixture::manifest(""));
        // Two groupings can name one target, which puts them in its chain
        // without either sitting above the other.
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

        let units = assemble_units(phase).expect("no two source sets collide");

        let aside = ctx.classes_dir.join("asideMain");
        assert!(
            !units[2].classpath.contains(&aside),
            "jvmMain does not depend on asideMain, so resolving against it would compile code \
             that cannot see it, and carry its output in jvmMain's fingerprint: {:?}",
            units[2].classpath
        );
        assert!(
            units[2].classpath.contains(&ctx.classes_dir.join("commonMain")),
            "the set it does sit under still has to be there: {:?}",
            units[2].classpath
        );
    }

    #[test]
    fn a_unit_compiles_against_the_output_of_the_sets_above_it() {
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

        let units = assemble_units(phase).expect("no two source sets collide");

        assert_eq!(
            units[1].classpath.first(),
            Some(&ctx.classes_dir.join("commonMain")),
            "without commonMain's output ahead of the jars, jvmMain cannot resolve what it \
             inherits: {:?}",
            units[1].classpath
        );
        assert!(
            units[0].classpath.iter().all(|p| p != &ctx.classes_dir.join("jvmMain")),
            "the root compiles against nothing of its own project's"
        );
        assert!(
            units[1]
                .compiler_args
                .iter()
                .any(|a| a == &format!("-Xfriend-paths={}", ctx.classes_dir.join("commonMain").display())),
            "`internal` in commonMain is visible from jvmMain, which separate invocations hide \
             without this: {:?}",
            units[1].compiler_args
        );
    }

    #[test]
    fn the_generated_sources_go_to_the_unit_every_other_one_sees() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let ctx = fixture::context(tmp.path(), fixture::manifest(""));
        let generated = ctx.generated_dir.join("BuildConfig.kt");
        std::fs::write(&generated, "object BuildConfig").expect("the temp file is writable");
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

        let units = assemble_units(phase).expect("no two source sets collide");

        assert!(
            units[0].sources.contains(&generated),
            "BuildConfig is read from common code, so the root unit is what compiles it: {:?}",
            units[0].sources
        );
        assert!(
            !units[1].sources.contains(&generated),
            "compiling it twice is a duplicate declaration"
        );
    }

    #[test]
    fn an_android_unit_compiles_against_the_platform_jar() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let mut ctx = fixture::context(tmp.path(), fixture::manifest(""));
        ctx.target = kargo_core::target::KotlinTarget::Android;
        ctx.preflight.android_platform = Some(kargo_toolchain::sdk::Platform {
            api: 36,
            jar: tmp.path().join("platforms").join("android-36").join("android.jar"),
        });
        let cache = kargo_maven::cache::LocalCache::new(tmp.path());
        let opts = crate::ops_build::BuildOptions::default();

        let unit = assemble_flat_unit(fixture::phase(&ctx, &cache, &opts), "check");

        assert_eq!(
            unit.classpath.last(),
            ctx.preflight.android_platform.as_ref().map(|p| &p.jar),
            "the platform is compiled against and never packaged, so it goes behind \
             the project's own dependencies: {:?}",
            unit.classpath
        );
    }

    #[test]
    fn a_jvm_unit_leaves_the_platform_jar_off_its_classpath() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let mut ctx = fixture::context(tmp.path(), fixture::manifest(""));
        ctx.preflight.android_platform = Some(kargo_toolchain::sdk::Platform {
            api: 36,
            jar: tmp.path().join("platforms").join("android-36").join("android.jar"),
        });
        let cache = kargo_maven::cache::LocalCache::new(tmp.path());
        let opts = crate::ops_build::BuildOptions::default();

        let unit = assemble_flat_unit(fixture::phase(&ctx, &cache, &opts), "check");

        assert!(
            !unit.classpath.iter().any(|p| p.ends_with("android.jar")),
            "a JVM target compiles against no Android platform: {:?}",
            unit.classpath
        );
    }

    #[test]
    fn the_flat_unit_carries_every_source_set_at_once() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let ctx = fixture::context(tmp.path(), fixture::manifest(""));
        let cache = kargo_maven::cache::LocalCache::new(tmp.path());
        let opts = crate::ops_build::BuildOptions::default();
        let common = tmp.path().join("Common.kt");
        let jvm = tmp.path().join("Jvm.kt");
        let sources = vec![
            fixture::source_set("commonMain", vec![common.clone()]),
            fixture::source_set("jvmMain", vec![jvm.clone()]),
        ];
        let phase = Phase {
            main_sources: &sources,
            ..fixture::phase(&ctx, &cache, &opts)
        };

        let unit = assemble_flat_unit(phase, "check");

        assert_eq!(unit.name, "check");
        assert!(!unit.is_test, "a check is not a test compilation");
        assert!(
            unit.sources.contains(&common) && unit.sources.contains(&jvm),
            "a check that saw one source set at a time would report unresolved references to \
             the others: {:?}",
            unit.sources
        );
        assert!(
            unit.classpath.iter().all(|p| !p.starts_with(&ctx.classes_dir)),
            "nothing is compiled, so there is no output of its own to compile against"
        );
    }

    #[test]
    fn collect_generated_sources_picks_the_known_output_dirs_and_top_level_files() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let generated = tmp.path().join("generated");
        write(&generated.join("ksp").join("kotlin").join("Gen.kt"), "");
        write(&generated.join("ksp").join("java").join("Gen.java"), "");
        write(&generated.join("kapt").join("sources").join("Dag.java"), "");
        // KSP2 keeps internal state next to its output; recursing into it would
        // feed the compiler duplicate declarations.
        write(&generated.join("ksp").join("caches").join("state.bin"), "");
        write(&generated.join("BuildConfig.kt"), "");
        write(&generated.join("README.md"), "");

        let (dirs, files) = collect_generated_sources(&generated);

        assert_eq!(
            dirs,
            vec![
                generated.join("ksp").join("kotlin"),
                generated.join("ksp").join("java"),
                generated.join("kapt").join("sources"),
            ],
            "only the three known output roots are passed to the compiler"
        );
        assert_eq!(
            files,
            vec![generated.join("BuildConfig.kt")],
            "a top-level generated source is added as a file, and README.md is not a source"
        );
    }

    #[test]
    fn collect_generated_sources_falls_back_to_the_whole_dir_when_empty() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let generated = tmp.path().join("generated");
        std::fs::create_dir_all(&generated).expect("the temp dir is writable");

        let (dirs, files) = collect_generated_sources(&generated);

        assert_eq!(
            dirs,
            vec![generated],
            "with nothing recognised the directory itself is the input"
        );
        assert!(files.is_empty(), "no individual files were found");
    }

    #[test]
    fn the_progress_message_carries_the_verb_and_the_scale_of_the_wait() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let ctx = fixture::context(tmp.path(), fixture::manifest(""));
        let cache = kargo_maven::cache::LocalCache::new(tmp.path());
        let opts = crate::ops_build::BuildOptions::default();
        let sources = vec![fixture::source_set(
            "main",
            vec![tmp.path().join("A.kt"), tmp.path().join("B.kt")],
        )];
        let phase = Phase {
            main_sources: &sources,
            ..fixture::phase(&ctx, &cache, &opts)
        };

        let unit = assemble_flat_unit(phase, "check");

        assert_eq!(
            progress_message("Type-checking", &unit),
            "Type-checking 2 source file(s)...",
            "the count is the only scale a single opaque `kotlinc` invocation can report"
        );
    }

    fn write(path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("the temp parent directory is writable");
        }
        std::fs::write(path, content).expect("the temp file is writable");
    }
}
