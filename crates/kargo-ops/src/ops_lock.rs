//! Operation: resolve all dependencies and regenerate Kargo.lock.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::time::Instant;

use kargo_core::lockfile::Lockfile;
use kargo_core::manifest::Manifest;
use kargo_maven::cache::LocalCache;
use kargo_maven::download;
use kargo_resolver::resolver;
use kargo_util::ui;

use crate::ops_fetch::resolution_to_lockfile_packages;

// `lock` downloads nothing, so an artifact the cache does not hold is locked
// without a checksum rather than fetched for one. Hashing is CPU-bound and
// independent per file, so the jars are hashed on a thread each.
fn cached_checksums(result: &resolver::ResolutionResult, cache: &LocalCache) -> HashMap<String, (PathBuf, String)> {
    let jars: Vec<(String, PathBuf)> = result
        .artifacts
        .iter()
        .filter_map(|artifact| {
            cache
                .get_artifact(
                    &artifact.group,
                    &artifact.artifact,
                    &artifact.version,
                    &artifact.packaging,
                )
                .map(|jar_path| {
                    let key = format!("{}:{}:{}", artifact.group, artifact.artifact, artifact.version);
                    (key, jar_path)
                })
        })
        .collect();

    std::thread::scope(|scope| {
        let handles: Vec<_> = jars
            .iter()
            .map(|(key, jar_path)| {
                let key = key.clone();
                let jar_path = jar_path.clone();
                scope.spawn(move || {
                    let digest = kargo_util::hash::sha256_file_streaming(&jar_path).ok()?;
                    Some((key, (jar_path, digest)))
                })
            })
            .collect();

        handles
            .into_iter()
            .filter_map(|h| h.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic)))
            .collect()
    })
}

// What a reader cannot get from "Resolved N dependencies", which is the same
// line whether the target list moved or not: adding a target changes what
// resolution produces without changing how much of it there is.
//
// A file written before the target set was recorded says nothing rather than
// saying "no targets", so there is nothing to have moved and nothing to report.
fn targets_moved(previous: Option<&Lockfile>, now: &[String]) -> Option<String> {
    let before = previous
        .map(|lockfile| lockfile.targets.as_slice())
        .filter(|before| !before.is_empty())?;
    // Which targets, not the order they are listed in: a manifest key sorts by
    // the spelling it was written in, so renaming `ios-x64` to the `iosX64` the
    // parser accepts just as well reorders the list without changing what the
    // resolution covered.
    let covered = |targets: &[String]| -> BTreeSet<String> { targets.iter().cloned().collect() };
    (covered(before) != covered(now)).then(|| format!("covers {} (was {})", now.join(", "), before.join(", ")))
}

/// Force re-resolve all dependencies and regenerate `Kargo.lock`.
///
/// # Errors
///
/// `KargoError::Manifest` if the manifest cannot be read, whatever resolution
/// reports, `Integrity::Cached` if a cached jar contradicts the digest the
/// file being replaced recorded for it, and `KargoError::Lockfile` if the file
/// cannot be written.
pub async fn lock(project_root: &Path, verbose: bool) -> miette::Result<()> {
    use kargo_util::ui::{spinner, status};

    let started = Instant::now();
    let manifest_path = project_root.join("Kargo.toml");
    let manifest = Manifest::from_path(&manifest_path)?;
    let repos = resolver::build_repos(&manifest);
    let cache = LocalCache::shared(project_root);
    let lockfile_path = project_root.join("Kargo.lock");

    let sp = spinner("Resolving dependencies...");
    let client = download::build_client()?;

    // `kargo lock` fetches nothing, so it learns nothing new about where a jar
    // came from; what the previous lockfile recorded is carried forward and
    // anything else is left unsaid rather than guessed at.
    let existing = crate::load_lockfile(project_root);

    // `pin_versions: false` on purpose: `kargo lock` exists to settle the
    // versions again, so taking its own pin fast-path would make it a no-op.
    // It still reads the file for the variant placements it recorded, which a
    // rebuild has no business changing on metadata it could not reach.
    let result = resolver::resolve(&resolver::Request {
        manifest: &manifest,
        repos: &repos,
        cache: &cache,
        lockfile: existing.as_ref(),
        pin_versions: false,
        client: &client,
    })
    .await?;
    sp.finish_and_clear();

    if !result.conflicts.is_empty() && verbose {
        ui::diagnostic(result.conflicts.to_string().trim_end());
    }

    // Against what the file being replaced recorded, whether or not this Kargo
    // may read its graph: a digest means the same thing whatever wrote it, and
    // `lock` is the way out of a refused lockfile, so it is also where a
    // corrupted cache would otherwise be written down as correct.
    let hashed = cached_checksums(&result, &cache);
    let baseline = kargo_core::lockfile::checksums(&lockfile_path);
    for (key, (jar, hash)) in &hashed {
        if let Some(mismatch) = crate::ops_fetch::contradiction(&baseline, key, hash, jar) {
            return Err(mismatch.into());
        }
    }
    let checksums: HashMap<String, String> = hashed.into_iter().map(|(key, (_, hash))| (key, hash)).collect();

    let sources = crate::ops_fetch::previous_sources(existing.as_ref());
    let mut lock_packages = resolution_to_lockfile_packages(&result, &checksums, &sources);

    // The tool jars are the project's too, and a `lock` that left them out
    // would delete what the last `fetch` recorded. Nothing is provisioned here,
    // so `learned` is empty and the source falls back to the file being
    // rewritten; the digest is hashed from the cache, which is why the baseline
    // goes with it.
    lock_packages.extend(crate::ops_fetch::tools::recorded(
        &crate::ops_fetch::tools::Recording {
            result: &result,
            cache: &cache,
            previous: existing.as_ref(),
            learned: &HashMap::new(),
            baseline: &baseline,
        },
    )?);

    let targets = resolver::target_names(&manifest);
    let moved = targets_moved(existing.as_ref(), &targets);
    let lockfile = Lockfile::generate(lock_packages, targets);
    lockfile.write_to(&lockfile_path)?;

    status(
        "Resolved",
        &format!(
            "{} dependencies in {}",
            result.artifacts.len(),
            ui::elapsed(started.elapsed())
        ),
    );
    if let Some(moved) = moved {
        ui::note(&moved);
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn covering(targets: &[&str]) -> Lockfile {
        Lockfile {
            targets: targets.iter().map(|name| (*name).to_string()).collect(),
            package: Vec::new(),
        }
    }

    fn names(of: &[&str]) -> Vec<String> {
        of.iter().map(|name| (*name).to_string()).collect()
    }

    #[test]
    fn a_target_added_since_the_last_lock_is_reported() {
        let moved = targets_moved(Some(&covering(&["jvm"])), &names(&["jvm", "ios-arm64"]));

        assert_eq!(
            moved.as_deref(),
            Some("covers jvm, ios-arm64 (was jvm)"),
            "the dependency count is the same either way, so it is the only place this is said"
        );
    }

    #[test]
    fn a_target_dropped_since_the_last_lock_is_reported() {
        let moved = targets_moved(Some(&covering(&["jvm", "android"])), &names(&["jvm"]));

        assert_eq!(moved.as_deref(), Some("covers jvm (was jvm, android)"));
    }

    #[test]
    fn the_same_targets_in_another_order_are_not_news() {
        let moved = targets_moved(
            Some(&covering(&["ios-x64", "ios-simulator-arm64"])),
            &names(&["ios-simulator-arm64", "ios-x64"]),
        );

        assert_eq!(
            moved, None,
            "a manifest key sorts by its own spelling, so renaming a target to the other name              the parser takes reorders the list while covering the same targets"
        );
    }

    #[test]
    fn the_same_target_list_is_not_news() {
        assert_eq!(
            targets_moved(Some(&covering(&["jvm"])), &names(&["jvm"])),
            None,
            "a line on every run would stop carrying information"
        );
    }

    #[test]
    fn a_first_lock_has_nothing_to_compare_against() {
        assert_eq!(targets_moved(None, &names(&["jvm"])), None, "there is no previous file");
    }

    #[test]
    fn a_file_written_before_the_field_existed_records_nothing_rather_than_none() {
        assert_eq!(
            targets_moved(Some(&covering(&[])), &names(&["jvm"])),
            None,
            "an empty list is what an older Kargo wrote, so reporting it as a change would name              every target on the first lock after an upgrade"
        );
    }
}
