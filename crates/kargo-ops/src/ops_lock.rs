//! Operation: resolve all dependencies and regenerate Kargo.lock.

use std::collections::HashMap;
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

/// Force re-resolve all dependencies and regenerate `Kargo.lock`.
///
/// # Errors
///
/// `KargoError::Manifest` if the manifest cannot be read, whatever resolution
/// reports, `KargoError::Checksum` if a cached jar contradicts the digest the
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
        if let Some(mismatch) = crate::ops_fetch::contradiction(baseline.get(key), key, hash, jar) {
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

    let lockfile = Lockfile::generate(lock_packages, resolver::target_names(&manifest));
    lockfile.write_to(&lockfile_path)?;

    status(
        "Resolved",
        &format!(
            "{} dependencies in {}",
            result.artifacts.len(),
            ui::elapsed(started.elapsed())
        ),
    );

    Ok(())
}
