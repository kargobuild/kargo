//! Build fingerprinting for incremental compilation decisions.
//!
//! Two-tier strategy:
//! 1. **Fast mtime check** — compare the newest source file's modification time
//!    against a stored timestamp. If nothing is newer, skip the expensive hash.
//! 2. **Full SHA-256 hash** — deterministic hash of all compilation inputs
//!    (source contents, dependency versions, compiler args, Kotlin version, profile).
//!
//! Fingerprint data is stored under `.kargo/fingerprints/` (project-level) so
//! that the `build/` directory contains only compilation output.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use sha2::{Digest, Sha256};

use crate::unit::CompilationUnit;

mod digest;

/// A computed build fingerprint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fingerprint {
    /// Hex SHA-256 over every input that affects the output. Equal digests mean nothing needs
    /// recompiling.
    pub hash: String,
}

/// Derive the fingerprint storage directory for a given project, target, and profile.
///
/// Layout: `<project>/.kargo/fingerprints/<target>/<profile>/`
pub fn storage_dir(project_dir: &Path, target: &str, profile: &str) -> PathBuf {
    kargo_core::project::Metadata::Fingerprints
        .path(project_dir)
        .join(target)
        .join(profile)
}

/// Compute a fingerprint for a compilation unit.
pub fn compute(unit: &CompilationUnit, kotlin_version: &str) -> Fingerprint {
    compute_over(unit, &unit.all_sources(), kotlin_version)
}

/// [`compute`], over sources the caller has already expanded.
///
/// `all_sources` walks every generated directory, and the incremental check
/// needs the same list for its mtime pass, so one expansion serves both.
pub fn compute_over(unit: &CompilationUnit, sources: &[PathBuf], kotlin_version: &str) -> Fingerprint {
    let mut hasher = Sha256::new();

    hash_settings(&mut hasher, unit, kotlin_version);

    let mut sorted: Vec<&PathBuf> = sources.iter().collect();
    sorted.sort();
    for (src, digest) in sorted.iter().zip(digest::all(&sorted)) {
        if let Some(digest) = digest {
            hasher.update(b"src:");
            hasher.update(src.to_string_lossy().as_bytes());
            hasher.update(b":");
            hasher.update(digest);
            hasher.update(b"\n");
        }
    }

    hash_processor_jars(&mut hasher, unit);

    let result = hasher.finalize();
    Fingerprint {
        hash: kargo_util::hash::hex(&result),
    }
}

/// Hash of every input to [`compute`] except the source file contents.
///
/// This is what lets the mtime fast path in
/// [`incremental::check`](crate::incremental::check) notice a change that
/// leaves every source file untouched — a Kotlin upgrade, or compiler args
/// edited in `Kargo.toml`. Neither the manifest nor the toolchain is covered by
/// [`max_mtime`], so without this the fast path would skip a build that is
/// genuinely out of date.
///
/// Cheap for the ordinary unit: it reads no sources, only the unit's own
/// settings and the names already on its classpath. A classpath *directory*
/// is the one entry whose contents it reads.
pub fn settings_hash(unit: &CompilationUnit, kotlin_version: &str) -> String {
    let mut hasher = Sha256::new();
    hash_settings(&mut hasher, unit, kotlin_version);
    hash_processor_jars(&mut hasher, unit);
    kargo_util::hash::hex(&hasher.finalize())
}

/// Hash of the resource files that go into a jar beside the classes.
///
/// Deliberately not part of [`compute`]: nothing under a resource directory
/// reaches the compiler, so folding resources into the compile fingerprint
/// would recompile a whole source set to repackage a one-line config edit.
/// Packaging compares this on its own, which is what lets a resource-only
/// change rebuild the jar without invoking the compiler at all.
///
/// The roots are every source set's, because one jar is packaged from all of
/// them. They are hashed by content and in sorted order, because what ends up
/// in the jar is their contents merged into one staged directory — which root
/// a file came from, and in what order they were discovered, does not show up
/// there.
pub fn resources_hash(roots: &[PathBuf]) -> String {
    let mut digests: Vec<String> = roots.iter().map(|dir| digest::tree(dir)).collect();
    digests.sort();

    let mut hasher = Sha256::new();
    for digest in &digests {
        hasher.update(b"res:");
        hasher.update(digest.as_bytes());
        hasher.update(b"\n");
    }
    kargo_util::hash::hex(&hasher.finalize())
}

fn hash_settings(hasher: &mut Sha256, unit: &CompilationUnit, kotlin_version: &str) {
    hasher.update(b"unit:");
    hasher.update(unit.name.as_bytes());
    hasher.update(b"\n");

    hasher.update(b"kotlin:");
    hasher.update(kotlin_version.as_bytes());
    hasher.update(b"\n");

    hasher.update(b"target:");
    hasher.update(unit.target.kebab_name().as_bytes());
    hasher.update(b"\n");

    hasher.update(b"jvm-target:");
    hasher.update(unit.java_target.as_bytes());
    hasher.update(b"\n");

    for flag in crate::kotlinc::ADDED_FLAGS {
        hasher.update(b"flag:");
        hasher.update(flag.as_bytes());
        hasher.update(b"\n");
    }

    hasher.update(b"test:");
    hasher.update(if unit.is_test {
        "true".as_bytes()
    } else {
        "false".as_bytes()
    });
    hasher.update(b"\n");

    for arg in &unit.compiler_args {
        hasher.update(b"arg:");
        hasher.update(arg.as_bytes());
        hasher.update(b"\n");
    }

    let mut cp: Vec<String> = unit
        .classpath
        .iter()
        .filter_map(|p| classpath_entry(p.as_path()))
        .collect();
    cp.sort();
    for entry in &cp {
        hasher.update(b"cp:");
        hasher.update(entry.as_bytes());
        hasher.update(b"\n");
    }
}

fn classpath_entry(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_string_lossy().to_string();
    // A directory is named by a constant this build wrote, so only its
    // contents identify it.
    if path.is_dir() {
        return Some(format!("{name}:{}", digest::tree(path)));
    }
    // Every API level publishes one `android.jar`, under `android-<level>`.
    let parent = path.parent().and_then(Path::file_name)?.to_string_lossy().to_string();
    Some(format!("{parent}/{name}"))
}

fn hash_processor_jars(hasher: &mut Sha256, unit: &CompilationUnit) {
    let mut proc_jars: Vec<String> = unit
        .processor_jars
        .iter()
        .filter_map(|p| p.file_name().map(|f| f.to_string_lossy().to_string()))
        .collect();
    proc_jars.sort();
    for jar in &proc_jars {
        hasher.update(b"proc:");
        hasher.update(jar.as_bytes());
        hasher.update(b"\n");
    }
}

/// Compute the maximum modification time across all source files in a unit.
/// Returns nanoseconds since the epoch, or 0 if no files have metadata.
pub fn max_mtime(unit: &CompilationUnit) -> u64 {
    max_mtime_of(&unit.all_sources())
}

/// [`max_mtime`], over sources the caller has already expanded.
///
/// One stat per source, and no second walk of the generated directories the
/// expanded list has already been through.
///
/// The list is the Kotlin and Java files, which is the same set [`compute`]
/// hashes. A generated file outside it moves neither value, so the two tiers
/// agree about what a unit is made of.
pub fn max_mtime_of(sources: &[PathBuf]) -> u64 {
    sources.iter().filter_map(|src| mtime_nanos(src)).max().unwrap_or(0)
}

fn mtime_nanos(path: &Path) -> Option<u64> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    Some(
        modified
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0),
    )
}

fn mtime_path(fp_dir: &Path, unit_name: &str) -> PathBuf {
    fp_dir.join(format!("{unit_name}.mtime"))
}

/// Load the previously stored mtime and source count for a unit.
pub fn load_mtime(fp_dir: &Path, unit_name: &str) -> Option<(u64, usize)> {
    let path = mtime_path(fp_dir, unit_name);
    let content = std::fs::read_to_string(path).ok()?;
    let trimmed = content.trim();
    if let Some((mtime_str, count_str)) = trimmed.split_once(' ') {
        let mtime = mtime_str.parse().ok()?;
        let count = count_str.parse().ok()?;
        Some((mtime, count))
    } else {
        // Backward compat: old markers without a count
        let mtime = trimmed.parse().ok()?;
        Some((mtime, 0))
    }
}

/// Save the mtime marker and source count after a successful compilation.
///
/// # Errors
///
/// `KargoError::Io` if the marker cannot be written.
pub fn save_mtime(fp_dir: &Path, unit_name: &str, mtime: u64, source_count: usize) -> miette::Result<()> {
    let path = mtime_path(fp_dir, unit_name);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(kargo_util::errors::KargoError::Io)?;
    }
    std::fs::write(&path, format!("{mtime} {source_count}")).map_err(|e| {
        kargo_util::errors::KargoError::Fs {
            message: format!("Failed to write mtime marker: {e}"),
        }
        .into()
    })
}

// A file per kind rather than more fields in the mtime marker, so that a marker
// written by an older Kargo keeps parsing.
fn marker_path(fp_dir: &Path, unit_name: &str, kind: &str) -> PathBuf {
    fp_dir.join(format!("{unit_name}.{kind}"))
}

// `None` when nothing wrote it — a unit built before the marker existed, or a
// cleaned `.kargo/`. Every caller reads that as "may be stale", which costs one
// redundant build rather than trusting a hash nobody stored.
fn load_marker(fp_dir: &Path, unit_name: &str, kind: &str) -> Option<String> {
    let content = std::fs::read_to_string(marker_path(fp_dir, unit_name, kind)).ok()?;
    let trimmed = content.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn save_marker(fp_dir: &Path, unit_name: &str, kind: &str, hash: &str) -> miette::Result<()> {
    let path = marker_path(fp_dir, unit_name, kind);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(kargo_util::errors::KargoError::Io)?;
    }
    std::fs::write(&path, hash).map_err(|e| {
        kargo_util::errors::KargoError::Fs {
            message: format!("Failed to write {kind} marker: {e}"),
        }
        .into()
    })
}

/// Load the settings hash stored after the last successful compilation.
///
/// `None` for a unit built before this marker existed, which sends
/// [`incremental::check`](crate::incremental::check) down the slow path once.
pub fn load_settings(fp_dir: &Path, unit_name: &str) -> Option<String> {
    load_marker(fp_dir, unit_name, "settings")
}

/// Save the settings hash after a successful compilation.
///
/// # Errors
///
/// `KargoError::Io` if the marker cannot be written.
pub fn save_settings(fp_dir: &Path, unit_name: &str, hash: &str) -> miette::Result<()> {
    save_marker(fp_dir, unit_name, "settings", hash)
}

/// Load the resources hash the unit's jar was last packaged from.
pub fn load_resources(fp_dir: &Path, unit_name: &str) -> Option<String> {
    load_marker(fp_dir, unit_name, "resources")
}

/// Save the resources hash a jar was just packaged from.
///
/// # Errors
///
/// `KargoError::Io` if the marker cannot be written.
pub fn save_resources(fp_dir: &Path, unit_name: &str, hash: &str) -> miette::Result<()> {
    save_marker(fp_dir, unit_name, "resources", hash)
}

/// Path where a fingerprint is stored for a given unit.
pub fn path(fp_dir: &Path, unit_name: &str) -> PathBuf {
    fp_dir.join(format!("{unit_name}.txt"))
}

/// Load a previously stored fingerprint, if it exists.
pub fn load(fp_dir: &Path, unit_name: &str) -> Option<Fingerprint> {
    let file = path(fp_dir, unit_name);
    std::fs::read_to_string(file).ok().map(|hash| Fingerprint {
        hash: hash.trim().to_string(),
    })
}

/// Save a fingerprint to disk.
///
/// # Errors
///
/// `KargoError::Io` if the directory cannot be created, or `KargoError::Fs` if
/// the fingerprint cannot be written.
pub fn save(fp_dir: &Path, unit_name: &str, fp: &Fingerprint) -> miette::Result<()> {
    let file = path(fp_dir, unit_name);
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent).map_err(kargo_util::errors::KargoError::Io)?;
    }
    std::fs::write(&file, &fp.hash).map_err(|e| {
        kargo_util::errors::KargoError::Fs {
            message: format!("Failed to write fingerprint: {e}"),
        }
        .into()
    })
}
