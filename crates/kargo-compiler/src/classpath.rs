//! Classpath assembly from the lockfile and local Maven cache.
//!
//! Separates compile-scoped JARs from test-scoped JARs so that main
//! sources compile against only their declared dependencies and tests
//! get the full classpath.

use std::path::{Path, PathBuf};

use kargo_core::lockfile::{LockedPackage, Lockfile};
use kargo_core::target::KotlinTarget;
use kargo_maven::aar;
use kargo_maven::cache::LocalCache;

/// Assembled classpath for a build.
#[derive(Debug, Clone, Default)]
pub struct Classpath {
    /// JARs required for compiling main sources.
    pub compile_jars: Vec<PathBuf>,
    /// Additional JARs required for compiling test sources (includes compile_jars).
    pub test_jars: Vec<PathBuf>,
    /// JARs for annotation processors (KSP/KAPT) — only needed at build time,
    /// never included in runtime classpath or output JAR.
    pub processor_jars: Vec<PathBuf>,
    /// The `ksp`-scoped subset of `processor_jars`.
    pub ksp_jars: Vec<PathBuf>,
    /// The `kapt`-scoped subset of `processor_jars`.
    ///
    /// KAPT and KSP each get only their own scope: a processor classpath that
    /// carries the other tool's JARs changes which processors are discovered.
    pub kapt_jars: Vec<PathBuf>,
    /// The Android libraries on the classpath, as they were unpacked.
    pub aars: Vec<aar::Unpacked>,
}

/// Build the classpath for one target from the lockfile and local cache.
///
/// Compile-scoped JARs are those with `scope == "compile"` (or no scope).
/// Test-scoped JARs are those with `scope == "test"`.
/// Processor-scoped JARs (`ksp`, `kapt`) are excluded from both — they are
/// only needed during annotation processing which fetches them separately.
/// The `test_jars` vector contains compile + test JARs.
///
/// A package the lockfile records for particular targets is only on `target`'s
/// classpath if it names it: a multiplatform dependency resolves to one
/// artifact per platform, and the other platforms' are not this compiler's to
/// read.
pub fn assemble(project_root: &Path, target: KotlinTarget, lockfile: &Lockfile) -> Classpath {
    let cache = LocalCache::shared(project_root);
    let mut compile_jars = Vec::new();
    let mut test_only_jars = Vec::new();
    let mut ksp_jars = Vec::new();
    let mut kapt_jars = Vec::new();
    let mut aars = Vec::new();

    for pkg in &lockfile.package {
        if pkg.is_tool() {
            continue;
        }
        let wanted = wanted_by(pkg, target);
        if wanted.is_empty() {
            continue;
        }

        let Some(entry) = compiled_classes(&cache, pkg, &mut aars) else {
            continue;
        };

        for scope in wanted {
            match scope {
                "test" => test_only_jars.push(entry.clone()),
                "ksp" => ksp_jars.push(entry.clone()),
                "kapt" => kapt_jars.push(entry.clone()),
                _ => compile_jars.push(entry.clone()),
            }
        }
    }

    aars.sort_by(|a, b| a.root.cmp(&b.root));
    compile_jars.sort();
    test_only_jars.sort();
    ksp_jars.sort();
    kapt_jars.sort();

    let mut processor_jars = ksp_jars.clone();
    processor_jars.extend(kapt_jars.iter().cloned());
    processor_jars.sort();

    let mut test_jars = compile_jars.clone();
    test_jars.extend(test_only_jars);

    Classpath {
        compile_jars,
        test_jars,
        processor_jars,
        ksp_jars,
        kapt_jars,
        aars,
    }
}

// Every scope `target` needs the package in, not one: a processor the code also
// compiles against belongs on the processor path and the compile classpath
// both.
//
// A processor and its transitives run on the JVM whatever the project compiles
// for, and resolution records them for it, so matching a processor scope
// against an Android or native build's own target would drop the processor from
// its own classpath.
fn wanted_by(pkg: &LockedPackage, target: KotlinTarget) -> Vec<&str> {
    let mut wanted: Vec<&str> = recorded_for(pkg, target)
        .into_iter()
        .filter(|scope| !runs_the_processor(scope))
        .collect();
    wanted.extend(
        recorded_for(pkg, KotlinTarget::Jvm)
            .into_iter()
            .filter(|scope| runs_the_processor(scope)),
    );
    wanted
}

fn recorded_for(pkg: &LockedPackage, target: KotlinTarget) -> Vec<&str> {
    if !pkg.serves(target.kebab_name()) {
        return Vec::new();
    }
    pkg.scopes_for(target.kebab_name())
}

fn runs_the_processor(scope: &str) -> bool {
    matches!(scope, "ksp" | "kapt")
}

fn compiled_classes(cache: &LocalCache, pkg: &LockedPackage, aars: &mut Vec<aar::Unpacked>) -> Option<PathBuf> {
    if pkg.packaging() != aar::PACKAGING {
        return cache.get_jar(&pkg.group, &pkg.name, &pkg.version, None);
    }

    let unpacked = match cache.unpack_aar(&pkg.group, &pkg.name, &pkg.version) {
        Ok(unpacked) => unpacked?,
        Err(e) => {
            tracing::warn!("{}:{}:{} could not be unpacked: {e}", pkg.group, pkg.name, pkg.version);
            return None;
        }
    };
    let classes = unpacked.classes.clone();
    aars.push(unpacked);
    classes
}

/// Standard Kotlin stdlib JARs needed for compilation.
pub const STDLIB_JARS: &[&str] = &[
    "kotlin-stdlib.jar",
    "annotations-13.0.jar",
    "kotlin-annotations-jvm.jar",
];

/// Extended stdlib JARs list including JDK-specific variants (for runtime).
pub const STDLIB_RUNTIME_JARS: &[&str] = &["kotlin-stdlib.jar", "kotlin-stdlib-jdk8.jar", "kotlin-stdlib-jdk7.jar"];

/// Append the Kotlin stdlib JARs from `kotlin_home/lib/` to the given JARs,
/// deduplicating by filename.
///
/// The stdlib ships with the toolchain rather than being resolved, so anything
/// that needs it on a classpath has to add it from there.
pub fn with_stdlib(jars: &[PathBuf], kotlin_home: &Path) -> Vec<PathBuf> {
    let kotlin_lib = kotlin_home.join("lib");
    let mut all: Vec<PathBuf> = jars.to_vec();
    for name in STDLIB_JARS {
        let jar = kotlin_lib.join(name);
        if jar.is_file() && !all.iter().any(|p| p.ends_with(name)) {
            all.push(jar);
        }
    }
    all
}

/// Build a classpath string that includes the Kotlin stdlib JARs.
pub fn string_with_stdlib(jars: &[PathBuf], kotlin_home: &Path) -> String {
    to_classpath_string(&with_stdlib(jars, kotlin_home))
}

/// Join JAR paths into a classpath string suitable for `-classpath`.
pub fn to_classpath_string(jars: &[PathBuf]) -> String {
    jars.iter()
        .map(|p| p.to_string_lossy().to_string())
        .collect::<Vec<_>>()
        .join(classpath_separator())
}

fn classpath_separator() -> &'static str {
    if cfg!(windows) {
        ";"
    } else {
        ":"
    }
}
