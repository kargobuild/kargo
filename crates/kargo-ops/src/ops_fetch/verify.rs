//! The standalone `kargo fetch --verify` pass.
//!
//! Every mismatch is reported together rather than failing on the first, so
//! one run tells a user the full extent of a corrupted cache.

use std::path::{Path, PathBuf};

use kargo_core::lockfile::Lockfile;
use kargo_maven::cache::LocalCache;
use kargo_util::ui;

struct Checkable {
    /// `group:artifact:version`, which the report names.
    key: String,
    /// The cached file, under whichever packaging the lockfile recorded.
    artifact: PathBuf,
    expected: String,
}

/// Verify that every cached artifact matches its lockfile checksum.
///
/// # Errors
///
/// `KargoError::Lockfile` if `Kargo.lock` cannot be read, `KargoError::Io` if
/// an artifact cannot be hashed, and `Integrity::Cached` naming every one
/// whose digest disagrees.
pub fn verify_checksums(project_root: &Path) -> miette::Result<()> {
    let lockfile = Lockfile::from_path(&project_root.join("Kargo.lock"))?;
    let cache = LocalCache::shared(project_root);

    let checkable = checkable(&lockfile, &cache);
    let skipped = (lockfile.package.len() - checkable.len()) as u32;
    let mismatches = check_all(&checkable)?;

    if !mismatches.is_empty() {
        return Err(kargo_util::errors::Integrity::Cached {
            message: format!(
                "{} checksum mismatch(es) detected:\n{}",
                mismatches.len(),
                mismatches.join("\n")
            ),
        }
        .into());
    }

    ui::status(
        "Verified",
        &format!(
            "{} checksums ({skipped} skipped, no cached JAR or no checksum)",
            checkable.len()
        ),
    );
    Ok(())
}

// Checkable means a checksum was recorded and the artifact is in the cache.
// Anything else is skipped rather than failed.
fn checkable(lockfile: &Lockfile, cache: &LocalCache) -> Vec<Checkable> {
    lockfile
        .package
        .iter()
        .filter_map(|pkg| {
            let expected = pkg.checksum.clone().filter(|c| !c.is_empty())?;
            let artifact = cache.get_locked(pkg)?;
            Some(Checkable {
                key: format!("{}:{}:{}", pkg.group, pkg.name, pkg.version),
                artifact,
                expected,
            })
        })
        .collect()
}

// Hashing is CPU-bound and independent per file, so each runs on its own thread
// rather than in sequence.
fn check_all(checkable: &[Checkable]) -> miette::Result<Vec<String>> {
    let outcomes: Vec<miette::Result<Option<String>>> = std::thread::scope(|scope| {
        let handles: Vec<_> = checkable.iter().map(|item| scope.spawn(|| check(item))).collect();
        handles
            .into_iter()
            .map(|h| h.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic)))
            .collect()
    });

    let mut mismatches = Vec::new();
    for outcome in outcomes {
        if let Some(mismatch) = outcome? {
            mismatches.push(mismatch);
        }
    }
    Ok(mismatches)
}

// `None` when the artifact matches; otherwise the report line describing how it
// does not.
fn check(item: &Checkable) -> miette::Result<Option<String>> {
    let actual =
        kargo_util::hash::sha256_file_streaming(&item.artifact).map_err(|e| kargo_util::errors::KargoError::Fs {
            message: format!("Failed to read cached artifact {}: {e}", item.key),
        })?;

    if actual == item.expected {
        return Ok(None);
    }
    Ok(Some(format!(
        "{}\n  expected: {}\n  actual:   {actual}",
        item.key, item.expected
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn locked(group: &str, name: &str, checksum: Option<&str>) -> kargo_core::lockfile::LockedPackage {
        kargo_core::lockfile::LockedPackage {
            pom_fallback: false,
            name: name.into(),
            group: group.into(),
            version: "1.0.0".into(),
            checksum: checksum.map(Into::into),
            source: None,
            scope: kargo_core::lockfile::Scopes::default(),
            targets: vec![],
            packaging: None,
            dependencies: vec![],
            selection: Vec::new(),
        }
    }

    #[test]
    fn a_package_without_a_checksum_is_not_checkable() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let lockfile = Lockfile {
            targets: Vec::new(),
            package: vec![locked("com.example", "no-checksum", None)],
        };

        assert!(
            checkable(&lockfile, &LocalCache::new(tmp.path())).is_empty(),
            "there is nothing to compare against, so it is skipped rather than failed"
        );
    }

    #[test]
    fn a_package_with_an_empty_checksum_is_not_checkable() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let lockfile = Lockfile {
            targets: Vec::new(),
            package: vec![locked("com.example", "blank", Some(""))],
        };

        assert!(checkable(&lockfile, &LocalCache::new(tmp.path())).is_empty());
    }

    #[test]
    fn a_package_whose_jar_is_not_cached_is_not_checkable() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let lockfile = Lockfile {
            targets: Vec::new(),
            package: vec![locked("com.example", "absent", Some("deadbeef"))],
        };

        assert!(
            checkable(&lockfile, &LocalCache::new(tmp.path())).is_empty(),
            "a jar that was never downloaded cannot be corrupt"
        );
    }

    #[test]
    fn a_matching_jar_reports_no_mismatch() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let artifact = tmp.path().join("artifact.jar");
        std::fs::write(&artifact, b"contents").expect("the temp dir is writable");
        let expected = kargo_util::hash::sha256_file_streaming(&artifact).expect("the jar is readable");

        let outcome = check(&Checkable {
            key: "com.example:artifact:1.0.0".into(),
            artifact,
            expected,
        })
        .expect("a readable jar can be hashed");

        assert!(outcome.is_none(), "a jar that hashes to its locked digest is intact");
    }

    #[test]
    fn a_differing_jar_reports_both_digests() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let artifact = tmp.path().join("artifact.jar");
        std::fs::write(&artifact, b"tampered").expect("the temp dir is writable");

        let mismatch = check(&Checkable {
            key: "com.example:artifact:1.0.0".into(),
            artifact,
            expected: "deadbeef".into(),
        })
        .expect("a readable jar can be hashed")
        .expect("a jar that does not match its digest is a mismatch");

        assert!(mismatch.contains("com.example:artifact:1.0.0"));
        assert!(
            mismatch.contains("deadbeef"),
            "the report has to show what was expected, got: {mismatch}"
        );
        assert!(
            mismatch.contains("actual"),
            "and what was found, so a user can tell tampering from a stale lockfile"
        );
    }

    #[test]
    fn an_unreadable_jar_is_an_error_rather_than_a_mismatch() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");

        let err = check(&Checkable {
            key: "com.example:gone:1.0.0".into(),
            artifact: tmp.path().join("gone.jar"),
            expected: "deadbeef".into(),
        })
        .expect_err("a jar that cannot be read says so rather than claiming a mismatch");

        assert!(
            format!("{err:?}").contains("gone"),
            "the error has to name the artifact it could not read, got: {err:?}"
        );
    }
}
