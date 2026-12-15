//! Deciding which resolved artifacts are already on disk and still intact.
//!
//! A jar in the cache is only reusable if it still hashes to what the lockfile
//! recorded; a mismatch means the file was corrupted or tampered with, so it
//! is deleted and re-downloaded rather than trusted.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use kargo_core::lockfile::Lockfile;
use kargo_maven::cache::LocalCache;
use kargo_resolver::resolver::{ResolutionResult, ResolvedArtifact};
use kargo_util::errors::KargoError;

/// `group:artifact:version`, the key everything here is indexed by.
pub(super) fn coord_key(artifact: &ResolvedArtifact) -> String {
    format!("{}:{}:{}", artifact.group, artifact.artifact, artifact.version)
}

/// The digests a fetch checks cached jars against, and what a mismatch there
/// licenses it to do.
pub(crate) enum Baseline {
    /// Read from a lockfile this Kargo understands. `fetch` exists to repair
    /// against these, so a jar that disagrees is deleted and downloaded again.
    Recorded(BTreeMap<String, String>),
    /// Recovered from a file refused as a graph. Enough to catch a cache that
    /// disagrees, not enough to act on it: this Kargo cannot say which
    /// artifacts that graph still wants, so deleting one out of a store other
    /// checkouts read and installing whatever a repository answers with in its
    /// place would be a guess made with someone else's bytes. It reports
    /// instead.
    Recovered(BTreeMap<String, String>),
}

impl Baseline {
    /// The digests themselves, by `group:artifact:version`.
    pub(crate) fn digests(&self) -> &BTreeMap<String, String> {
        match self {
            Self::Recorded(digests) | Self::Recovered(digests) => digests,
        }
    }
}

/// What a fetch has to go on, and records where it finds nothing.
///
/// A readable lockfile is the baseline. Where there is none, the file itself is
/// still read for its digests: one a newer Kargo wrote is refused as a graph,
/// but a coordinate and a digest mean the same thing whatever wrote them, and
/// taking the file as silent would let the cache become its own baseline --
/// a corrupted jar hashed, recorded as correct, and verified ever after against
/// the record it produced.
pub(crate) fn baseline(lockfile: Option<&Lockfile>, path: &Path) -> Baseline {
    match lockfile {
        Some(lockfile) => Baseline::Recorded(locked_checksums(lockfile)),
        None => Baseline::Recovered(kargo_core::lockfile::checksums(path)),
    }
}

/// The error for a cached file that disagrees with `expected`, if it does.
///
/// Shared by everything that reads a digest out of the file being replaced:
/// the artifacts, the tool jars `fetch` provisions, and `kargo lock`, which
/// downloads nothing and so can only report.
///
/// `at` is the file that was hashed, and the message names it because none of
/// these callers remove it -- the cache is machine-wide and a project's own
/// digest is no licence to empty it for every other checkout. So the next step
/// is the operator's, and they need to be told which of the two places a lookup
/// consults the bytes came from.
pub(crate) fn contradiction(expected: Option<&String>, key: &str, hash: &str, at: &Path) -> Option<KargoError> {
    let expected = expected.filter(|digest| !digest.is_empty())?;
    if expected == hash {
        return None;
    }

    Some(KargoError::Checksum {
        message: format!(
            "Checksum mismatch for {key}\n  \
             expected: {expected}\n  \
             actual:   {hash}\n  \
             cached:   {}\n  \
             Delete that file and fetch again; nothing here removes it, because the cache is \
             shared with every other project on this machine.",
            at.display()
        ),
    })
}

/// The checksums a previous resolution recorded, which this one verifies
/// cached jars against.
pub(super) fn locked_checksums(lockfile: &Lockfile) -> BTreeMap<String, String> {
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
    ///
    /// # Errors
    ///
    /// `KargoError::Checksum` when a jar disagrees with a [`Baseline`] that
    /// does not license repairing it.
    pub(super) fn verify(self, baseline: &Baseline) -> miette::Result<Verified<'a>> {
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
            if is_intact(baseline.digests().get(&key), &hash) {
                verified.up_to_date += 1;
                if !hash.is_empty() {
                    verified.checksums.insert(key, hash);
                }
                continue;
            }

            // `is_intact` said no, so there is a digest and it is not this
            // jar's: the only question left is whether this baseline licenses
            // doing something about it.
            if let Baseline::Recovered(digests) = baseline {
                if let Some(refusal) = contradiction(digests.get(&key), &key, &hash, &jar) {
                    return Err(refusal.into());
                }
            }

            tracing::warn!("Cached JAR for {key} has a checksum mismatch -- re-downloading");
            let _ = std::fs::remove_file(&jar);
            verified.corrupted.push(artifact);
        }

        Ok(verified)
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

    const DIGEST: &str = "8c25c1bf85d4c0d9c0ea0b1a1c60fcca0b7cdbd9ea4f2b0bf1e7eb0ee2d4b40a";

    fn digests(digest: &str) -> BTreeMap<String, String> {
        BTreeMap::from([("com.example:lib:1.0.0".to_string(), digest.to_string())])
    }

    /// One cached jar, and the resolution that asks for it.
    fn one_cached_artifact(project: &Path) -> (ResolutionResult, LocalCache, PathBuf) {
        let jar = project
            .join(".kargo")
            .join("dependencies")
            .join("com/example/lib/1.0.0")
            .join("lib-1.0.0.jar");
        std::fs::create_dir_all(jar.parent().expect("the jar sits in a version directory"))
            .expect("the temp dir is writable");
        std::fs::write(&jar, b"not what was locked").expect("the temp dir is writable");

        let result = ResolutionResult {
            graph: kargo_resolver::graph::Graph::new(),
            conflicts: kargo_resolver::conflict::Report::default(),
            artifacts: vec![ResolvedArtifact {
                group: "com.example".into(),
                artifact: "lib".into(),
                version: "1.0.0".into(),
                scope: "compile".into(),
                packaging: kargo_core::dependency::JAR_PACKAGING.to_string(),
                source: "central".into(),
                checksum: None,
                dependencies: vec![],
                targets: vec![],
                selection: None,
            }],
            version_requests: HashMap::new(),
        };
        (result, LocalCache::new(project), jar)
    }

    /// The point of the distinction: the jar may live in a store other
    /// checkouts read, and a digest recovered from a file this Kargo refused
    /// is not a licence to delete their bytes.
    #[test]
    fn a_recovered_baseline_reports_a_mismatch_instead_of_deleting_the_jar() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let (result, cache, jar) = one_cached_artifact(tmp.path());

        let Err(err) = survey(&result, &cache).verify(&Baseline::Recovered(digests(DIGEST))) else {
            panic!("the cache disagrees with the file, and this baseline cannot repair it");
        };

        assert!(
            format!("{err:?}").contains("com.example:lib:1.0.0"),
            "the message names the artifact: {err:?}"
        );
        assert!(jar.is_file(), "and the bytes are still there: {}", jar.display());
    }

    #[test]
    fn a_recorded_baseline_deletes_the_jar_and_asks_for_it_again() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let (result, cache, jar) = one_cached_artifact(tmp.path());

        let verified = survey(&result, &cache)
            .verify(&Baseline::Recorded(digests(DIGEST)))
            .expect("a lockfile this Kargo read is what `fetch` repairs against");

        assert_eq!(verified.corrupted.len(), 1, "the jar is one to download again");
        assert!(!jar.exists(), "and the one that disagreed is gone: {}", jar.display());
    }

    #[test]
    fn a_cached_jar_matching_the_baseline_contradicts_nothing() {
        assert!(
            contradiction(
                digests(DIGEST).get("com.example:lib:1.0.0"),
                "com.example:lib:1.0.0",
                DIGEST,
                Path::new("lib-1.0.0.jar")
            )
            .is_none(),
            "the cache agrees with the file being replaced, which is the whole point of keeping it"
        );
    }

    #[test]
    fn a_cached_jar_contradicting_the_baseline_is_named_with_both_digests() {
        let err = contradiction(
            digests(DIGEST).get("com.example:lib:1.0.0"),
            "com.example:lib:1.0.0",
            "deadbeef",
            Path::new("/store/com/example/lib/1.0.0/lib-1.0.0.jar"),
        )
        .expect("a digest that disagrees is the one thing this exists to catch");
        let rendered = format!("{err:?}");

        assert!(
            rendered.contains("com.example:lib:1.0.0") && rendered.contains(DIGEST),
            "the message names the artifact and what was expected of it: {rendered}"
        );
        assert!(
            rendered.contains("lib-1.0.0.jar") && rendered.contains("Delete that file"),
            "and which file to delete, since nothing here removes it: {rendered}"
        );
    }

    #[test]
    fn a_coordinate_the_baseline_does_not_name_contradicts_nothing() {
        assert!(
            contradiction(
                None,
                "com.example:other:2.0.0",
                "deadbeef",
                Path::new("other-2.0.0.jar")
            )
            .is_none(),
            "a resolution that moved to another version has nothing to contradict: that is a \
             first record for those bytes, not a mismatch"
        );
    }

    #[test]
    fn an_empty_baseline_entry_contradicts_nothing() {
        assert!(
            contradiction(
                Some(&String::new()),
                "com.example:lib:1.0.0",
                "deadbeef",
                Path::new("lib.jar")
            )
            .is_none(),
            "a package locked without a digest is one whose repository published none"
        );
    }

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
            baseline(None, &tmp.path().join("Kargo.lock")).digests().is_empty(),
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
            baseline(None, &path).digests().get("com.google.guava:guava:33.0.0"),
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
