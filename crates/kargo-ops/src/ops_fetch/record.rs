//! What a resolution becomes in `Kargo.lock`.
//!
//! Two inputs and one rule: the resolution says which packages there are, and
//! the lockfile being replaced says everything this run did not learn for
//! itself. Nothing is guessed at -- `source` used to be -- so a field with no
//! evidence behind it is left unsaid.

use std::collections::HashMap;

use kargo_core::lockfile::{LockedPackage, Lockfile, ResolvedPackageInfo};
use kargo_resolver::resolver::ResolutionResult;

use super::fetching;

/// What a fetch records: every resolved artifact, with the checksum and source
/// this run learned or the previous lockfile already held.
///
/// Carrying the previous values forward is not a nicety. It is what keeps a
/// narrowed fetch writing the lockfile a full one would: the graph is resolved
/// whole either way, so an artifact this run chose not to download is recorded
/// from what was already known rather than blanked.
pub(super) fn fetched(
    result: &ResolutionResult,
    existing: Option<&Lockfile>,
    verified: HashMap<String, String>,
    downloaded: HashMap<String, fetching::Fetched>,
) -> Vec<ResolvedPackageInfo> {
    let mut sources = previous_sources(result, existing);
    let mut checksums = previous_checksums(result, existing);
    checksums.extend(verified);

    for (key, fetched) in downloaded {
        sources.insert(key.clone(), fetched.source);
        checksums.insert(key, fetched.checksum);
    }

    resolution_to_lockfile_packages(result, &checksums, &sources)
}

/// Convert resolution results into lockfile package descriptors.
pub fn resolution_to_lockfile_packages(
    result: &ResolutionResult,
    checksums: &HashMap<String, String>,
    sources: &HashMap<String, String>,
) -> Vec<ResolvedPackageInfo> {
    result
        .artifacts
        .iter()
        .map(|a| {
            let coord_key = format!("{}:{}:{}", a.group, a.artifact, a.version);
            ResolvedPackageInfo {
                group: a.group.clone(),
                artifact: a.artifact.clone(),
                version: a.version.clone(),
                scope: Some(a.scope.clone()),
                source: sources.get(&coord_key).cloned(),
                checksum: checksums.get(&coord_key).cloned(),
                targets: vec![],
                packaging: Some(a.packaging.clone()).filter(|p| p != kargo_core::dependency::JAR_PACKAGING),
                dependencies: a
                    .dependencies
                    .iter()
                    .map(|d| (d.group.clone(), d.artifact.clone(), d.version.clone()))
                    .collect(),
            }
        })
        .collect()
}

/// What the previous lockfile recorded about where each jar came from.
///
/// Carried forward for every artifact this run found already cached: nothing
/// was fetched, so nothing new was learned, and dropping the field would lose
/// provenance on every build after the first.
pub(crate) fn previous_sources(result: &ResolutionResult, existing: Option<&Lockfile>) -> HashMap<String, String> {
    previous(result, existing, |pkg| pkg.source.clone())
}

/// The checksums recorded by the previous lockfile.
pub(crate) fn previous_checksums(result: &ResolutionResult, existing: Option<&Lockfile>) -> HashMap<String, String> {
    previous(result, existing, |pkg| pkg.checksum.clone())
}

// A JAR and an AAR at the same coordinate are different files. Carry
// evidence over only when the resolved packaging still agrees as well.
fn previous<F>(result: &ResolutionResult, existing: Option<&Lockfile>, field: F) -> HashMap<String, String>
where
    F: Fn(&LockedPackage) -> Option<String>,
{
    let Some(lock) = existing else {
        return HashMap::new();
    };
    let packaging: HashMap<_, _> = result
        .artifacts
        .iter()
        .map(|a| (super::cached::coord_key(a), a.packaging.as_str()))
        .collect();
    lock.package
        .iter()
        .filter_map(|pkg| {
            let key = format!("{}:{}:{}", pkg.group, pkg.name, pkg.version);
            if packaging.get(&key).copied() != Some(pkg.packaging()) {
                return None;
            }
            field(pkg).map(|value| (key, value))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops_fetch::DEV_SCOPE;

    fn locked(name: &str, scope: &str, checksum: Option<&str>, source: Option<&str>) -> LockedPackage {
        LockedPackage {
            name: name.into(),
            group: "com.example".into(),
            version: "1.0.0".into(),
            checksum: checksum.map(str::to_string),
            source: source.map(str::to_string),
            scope: Some(scope.into()),
            targets: vec![],
            packaging: None,
            dependencies: vec![],
        }
    }

    fn resolution(artifacts: &[(&str, &str)]) -> ResolutionResult {
        ResolutionResult {
            graph: kargo_resolver::graph::Graph::new(),
            conflicts: kargo_resolver::conflict::Report::default(),
            artifacts: artifacts
                .iter()
                .map(|(name, scope)| kargo_resolver::resolver::ResolvedArtifact {
                    group: "com.example".into(),
                    artifact: (*name).into(),
                    version: "1.0.0".into(),
                    scope: (*scope).into(),
                    packaging: kargo_core::dependency::JAR_PACKAGING.to_string(),
                    source: String::new(),
                    checksum: None,
                    dependencies: vec![],
                })
                .collect(),
            version_requests: HashMap::new(),
        }
    }

    /// The invariant behind the two flags: the resolution is walked whole, so
    /// what a narrowed fetch records is what a full one would. Everything the
    /// narrowed run did not download is carried forward from the lockfile it
    /// started from, rather than blanked.
    #[test]
    fn a_narrowed_fetch_records_what_it_did_not_download() {
        let existing = Lockfile {
            package: vec![locked("kotlin-test", DEV_SCOPE, Some("dev-sum"), Some("central"))],
        };
        let result = resolution(&[("kotlin-test", DEV_SCOPE)]);

        let recorded = fetched(&result, Some(&existing), HashMap::new(), HashMap::new());

        assert_eq!(recorded.len(), 1, "the lockfile stays complete");
        assert_eq!(
            (recorded[0].checksum.as_deref(), recorded[0].source.as_deref()),
            (Some("dev-sum"), Some("central")),
            "a --skip-dev run must not blank what the previous lockfile knew"
        );
    }

    #[test]
    fn previous_checksums_require_a_matching_artifact_and_a_recorded_checksum() {
        let result = resolution(&[("library", "compile"), ("no-checksum", "compile")]);
        assert!(previous_checksums(&result, None).is_empty());
        let existing = Lockfile {
            package: vec![
                locked("library", "compile", Some("deadbeef"), None),
                locked("no-checksum", "compile", None, None),
            ],
        };
        let sums = previous_checksums(&result, Some(&existing));
        assert_eq!(sums.len(), 1);
        assert_eq!(
            sums.get("com.example:library:1.0.0").map(String::as_str),
            Some("deadbeef")
        );
    }

    #[test]
    fn changing_packaging_does_not_carry_the_old_files_checksum_or_source() {
        let existing = Lockfile {
            package: vec![locked("library", "compile", Some("jar-sum"), Some("central"))],
        };
        let mut result = resolution(&[("library", "compile")]);
        result.artifacts[0].packaging = "aar".to_string();

        let recorded = fetched(&result, Some(&existing), HashMap::new(), HashMap::new());

        assert_eq!(recorded[0].packaging.as_deref(), Some("aar"));
        assert_eq!(
            (recorded[0].checksum.as_ref(), recorded[0].source.as_ref()),
            (None, None)
        );
    }

    #[test]
    fn a_coordinate_at_a_new_version_inherits_nothing() {
        let existing = Lockfile {
            package: vec![locked("guava", "compile", Some("old-sum"), Some("central"))],
        };
        let mut result = resolution(&[("guava", "compile")]);
        result.artifacts[0].version = "34.0.0".to_string();

        let recorded = fetched(&result, Some(&existing), HashMap::new(), HashMap::new());

        assert_eq!(
            (recorded[0].checksum.as_ref(), recorded[0].source.as_ref()),
            (None, None),
            "the old entry describes a different jar, so carrying it forward would lie"
        );
    }

    /// A tool jar is in the file but in no resolution, so nothing it records
    /// may leak into a dependency's entry.
    #[test]
    fn a_tool_entry_in_the_previous_lockfile_is_carried_by_nothing() {
        let mut launcher = locked(
            "junit-platform-console-standalone",
            kargo_core::lockfile::TOOL_SCOPE,
            Some("tool-sum"),
            Some("central"),
        );
        launcher.group = "org.junit.platform".into();
        let existing = Lockfile {
            package: vec![launcher],
        };

        let recorded = fetched(
            &resolution(&[("kotlin-test", DEV_SCOPE)]),
            Some(&existing),
            HashMap::new(),
            HashMap::new(),
        );

        assert_eq!(
            recorded.len(),
            1,
            "the resolution decides what is recorded here; the launcher is appended by \
             `tools::recorded` instead"
        );
        assert_eq!(
            recorded[0].checksum, None,
            "a coordinate the previous file did not hold inherits nothing"
        );
    }
}
