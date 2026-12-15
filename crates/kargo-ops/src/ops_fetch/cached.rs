//! Deciding which resolved artifacts are already on disk and still intact.
//!
//! A jar in the cache is only reusable if it still hashes to what the lockfile
//! recorded; a mismatch means the file was corrupted or tampered with, so it
//! is deleted and re-downloaded rather than trusted.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use kargo_core::lockfile::Lockfile;
use kargo_maven::cache::LocalCache;
use kargo_resolver::resolver::{ResolutionResult, ResolvedArtifact};

/// `group:artifact:version`, the key everything here is indexed by.
pub(super) fn coord_key(artifact: &ResolvedArtifact) -> String {
    format!("{}:{}:{}", artifact.group, artifact.artifact, artifact.version)
}

/// The digests this fetch verifies cached jars against, and records where it
/// finds none.
///
/// A readable lockfile is the baseline. Where there is none, the file itself is
/// still read for its digests: one a newer Kargo wrote is refused as a graph,
/// but a coordinate and a digest mean the same thing whatever wrote them, and
/// taking the file as silent would let the cache become its own baseline --
/// a corrupted jar hashed, recorded as correct, and verified ever after against
/// the record it produced.
pub(super) fn baseline(lockfile: Option<&Lockfile>, path: &Path) -> HashMap<String, String> {
    match lockfile {
        Some(lockfile) => locked_checksums(lockfile),
        None => kargo_core::lockfile::checksums(path).into_iter().collect(),
    }
}

/// The checksums a previous resolution recorded, which this one verifies
/// cached jars against.
pub(super) fn locked_checksums(lockfile: &Lockfile) -> HashMap<String, String> {
    lockfile
        .package
        .iter()
        .filter_map(|pkg| {
            pkg.checksum
                .as_ref()
                .map(|cs| (format!("{}:{}:{}", pkg.group, pkg.name, pkg.version), cs.clone()))
        })
        .collect()
}

/// What a fetch found already on disk, and what it still has to download.
pub(super) struct Survey<'a> {
    /// Artifacts whose packaged file is cached, with its path.
    cached: Vec<(&'a ResolvedArtifact, PathBuf)>,
    /// Artifacts with nothing cached.
    pub(super) missing: Vec<&'a ResolvedArtifact>,
}

/// Which resolved artifacts are already cached.
pub(super) fn survey<'a>(result: &'a ResolutionResult, cache: &LocalCache) -> Survey<'a> {
    let mut cached = Vec::new();
    let mut missing = Vec::new();
    for artifact in &result.artifacts {
        match cache.get_artifact(
            &artifact.group,
            &artifact.artifact,
            &artifact.version,
            &artifact.packaging,
        ) {
            Some(path) => cached.push((artifact, path)),
            None => missing.push(artifact),
        }
    }
    Survey { cached, missing }
}

/// What verifying the cached jars concluded.
pub(super) struct Verified<'a> {
    /// Checksums of the jars that are still good.
    pub(super) checksums: HashMap<String, String>,
    /// How many were reusable, which the summary line reports.
    pub(super) up_to_date: u32,
    /// Artifacts whose cached jar was deleted and must be fetched again.
    pub(super) corrupted: Vec<&'a ResolvedArtifact>,
}

impl<'a> Survey<'a> {
    /// Hash every cached jar and compare it to the locked checksum.
    ///
    /// Hashing is CPU-bound and independent per file, so the jars are hashed
    /// on a thread each rather than in sequence.
    pub(super) fn verify(self, locked: &HashMap<String, String>) -> Verified<'a> {
        let hashes: Vec<String> = std::thread::scope(|scope| {
            let handles: Vec<_> = self
                .cached
                .iter()
                .map(|(_, jar)| {
                    let jar = jar.clone();
                    scope.spawn(move || kargo_util::hash::sha256_file_streaming(&jar).ok().unwrap_or_default())
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic)))
                .collect()
        });

        let mut verified = Verified {
            checksums: HashMap::new(),
            up_to_date: 0,
            corrupted: Vec::new(),
        };

        for ((artifact, jar), hash) in self.cached.into_iter().zip(hashes) {
            let key = coord_key(artifact);
            if is_intact(locked.get(&key), &hash) {
                verified.up_to_date += 1;
                if !hash.is_empty() {
                    verified.checksums.insert(key, hash);
                }
                continue;
            }

            tracing::warn!("Cached JAR for {key} has a checksum mismatch -- re-downloading");
            let _ = std::fs::remove_file(&jar);
            verified.corrupted.push(artifact);
        }

        verified
    }
}

// With no prior checksum there is nothing to contradict, so the jar is trusted:
// that is a first fetch, not a mismatch.
fn is_intact(locked: Option<&String>, actual: &str) -> bool {
    match locked {
        Some(expected) if !expected.is_empty() => expected == actual,
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_jar_with_no_locked_checksum_is_trusted() {
        assert!(
            is_intact(None, "abc"),
            "a first fetch has nothing to compare against, which is not a mismatch"
        );
    }

    #[test]
    fn an_empty_locked_checksum_is_trusted() {
        assert!(
            is_intact(Some(&String::new()), "abc"),
            "a lockfile entry with no checksum recorded cannot contradict anything"
        );
    }

    #[test]
    fn a_matching_checksum_is_intact() {
        assert!(is_intact(Some(&"abc".to_string()), "abc"));
    }

    #[test]
    fn a_differing_checksum_is_not_intact() {
        assert!(
            !is_intact(Some(&"abc".to_string()), "def"),
            "a jar that no longer hashes to what was locked must not be reused"
        );
    }

    #[test]
    fn the_baseline_is_empty_without_a_lockfile() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");

        assert!(
            baseline(None, &tmp.path().join("Kargo.lock")).is_empty(),
            "a first resolution has nothing to verify against, and nothing to pretend otherwise"
        );
    }

    /// A lockfile a newer Kargo wrote is refused as a graph, which is what
    /// leaves `lockfile` `None` here. Its digests are still the baseline: the
    /// alternative is hashing whatever is cached and recording that, which
    /// cannot fail and so cannot catch anything.
    #[test]
    fn the_baseline_falls_back_to_the_digests_of_a_file_this_kargo_will_not_read() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let path = tmp.path().join("Kargo.lock");
        std::fs::write(
            &path,
            "kargo-version = \"99.0.0\"

[[package]]
name = \"guava\"
group = \"com.google.guava\"
             version = \"33.0.0\"
checksum = \"deadbeef\"
",
        )
        .expect("the temp dir is writable");

        assert_eq!(
            baseline(None, &path).get("com.google.guava:guava:33.0.0"),
            Some(&"deadbeef".to_string()),
            "a coordinate and a digest mean the same thing whatever wrote them"
        );
    }

    #[test]
    fn locked_checksums_index_by_full_coordinate_and_skip_entries_without_one() {
        let lockfile = Lockfile {
            targets: Vec::new(),
            package: vec![
                kargo_core::lockfile::LockedPackage {
                    name: "guava".into(),
                    group: "com.google.guava".into(),
                    version: "33.0.0".into(),
                    checksum: Some("deadbeef".into()),
                    source: None,
                    scope: None,
                    targets: vec![],
                    packaging: None,
                    dependencies: vec![],
                    selection: None,
                },
                kargo_core::lockfile::LockedPackage {
                    name: "no-checksum".into(),
                    group: "com.example".into(),
                    version: "1.0.0".into(),
                    checksum: None,
                    source: None,
                    scope: None,
                    targets: vec![],
                    packaging: None,
                    dependencies: vec![],
                    selection: None,
                },
            ],
        };

        let locked = locked_checksums(&lockfile);

        assert_eq!(
            locked.get("com.google.guava:guava:33.0.0"),
            Some(&"deadbeef".to_string()),
            "the key has to be the full coordinate, since one artifact can be locked at several"
        );
        assert_eq!(
            locked.len(),
            1,
            "an entry with no checksum contributes nothing to verify against"
        );
    }
}
