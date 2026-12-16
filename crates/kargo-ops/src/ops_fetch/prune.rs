//! Which cached artifacts a fetch is allowed to delete.
//!
//! Pruning keeps the cache from growing without bound, but resolution is not
//! the only thing that puts jars there: `kargo test` provisions a JUnit
//! launcher and annotation processing provisions a KSP toolchain, neither of
//! which appears in any lockfile. [`tools`](super::tools) is the one list of
//! those, shared with the fetch that acquires them -- keeping and acquiring
//! are the same question, and this module used to be the only one with an
//! answer.
//!
//! None of it applies to a store the machine shares. The keep set is one
//! project's, and a fetch that honoured it there would delete the dependencies
//! of every other checkout -- re-downloading what this crate's own rule says
//! is never re-fetched once verified.

use std::collections::HashSet;

use kargo_core::manifest::Manifest;
use kargo_maven::cache::LocalCache;
use kargo_resolver::resolver::ResolutionResult;

use super::tools::{self, Coord};

/// Drop what this resolution no longer needs, and report how many version
/// directories went.
///
/// Nothing is dropped from a machine-wide store, and the keep set is not even
/// computed for one: the artifacts outside it belong to other checkouts.
pub(super) fn stale_artifacts(cache: &LocalCache, manifest: &Manifest, result: &ResolutionResult) -> u32 {
    if cache.is_machine_wide() {
        return 0;
    }
    cache.prune(&keep_set(manifest, result, cache))
}

// Everything that must survive a prune: the resolution's own artifacts plus
// whatever is provisioned outside it.
fn keep_set(manifest: &Manifest, result: &ResolutionResult, cache: &LocalCache) -> HashSet<Coord> {
    let mut keep: HashSet<Coord> = result
        .artifacts
        .iter()
        .map(|a| (a.group.clone(), a.artifact.clone(), a.version.clone()))
        .collect();

    keep.extend(tools::needed(manifest, result, cache));
    keep
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(body: &str) -> Manifest {
        Manifest::parse_toml(&format!(
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nkotlin = \"2.3.0\"\n{body}"
        ))
        .expect("the fixture parses")
    }

    /// A resolution that needs nothing, so a prune that runs deletes whatever
    /// it is pointed at.
    fn resolves_to_nothing() -> ResolutionResult {
        ResolutionResult {
            graph: kargo_resolver::graph::Graph::new(),
            conflicts: kargo_resolver::conflict::Report::default(),
            artifacts: Vec::new(),
            version_requests: std::collections::HashMap::new(),
        }
    }

    /// Put a jar in a cache's own store, the way a fetch would have.
    fn store_a_jar(cache: &LocalCache) {
        cache
            .put_jar("io.ktor", "ktor-server-netty-jvm", "3.6.2", None, b"netty")
            .expect("the cache is writable");
    }

    /// The keep set is this project's, and on a store every checkout shares,
    /// everything outside it is another project's dependency graph. A fetch in
    /// one checkout used to empty the store for all of them.
    ///
    /// Asserted through `is_machine_wide` rather than by relocating
    /// `KARGO_HOME`: the variable belongs to the process, and the rest of this
    /// binary's tests read it. That a machine-wide prune deletes nothing is
    /// pinned where a store can be relocated safely, in `cache_sharing.rs`.
    #[test]
    fn a_machine_wide_store_is_never_pruned_by_a_fetch() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let shared = LocalCache::shared(tmp.path());

        assert!(shared.is_machine_wide(), "LocalCache::shared is the machine-wide one");
        assert_eq!(
            stale_artifacts(&shared, &manifest(""), &resolves_to_nothing()),
            0,
            "a fetch may not delete from a store the other checkouts are reading"
        );
    }

    /// The other half: a cache that owns its store still gets thinned out, so
    /// the guard above is a guard and not the end of pruning.
    #[test]
    fn a_cache_that_owns_its_store_still_prunes() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let own = LocalCache::new(tmp.path());
        store_a_jar(&own);

        assert_eq!(
            stale_artifacts(&own, &manifest(""), &resolves_to_nothing()),
            1,
            "the one version directory nothing resolves to goes"
        );
    }

    /// The keep set comes from the resolution, which is walked whole whatever
    /// `--skip-dev` or `--dev-only` narrowed the downloads to.
    /// Deriving it from what was fetched instead would have a `--skip-dev` run
    /// delete the test jars an earlier `--dev-only` run put there.
    #[test]
    fn the_keep_set_holds_the_dev_scope_whichever_mode_fetched() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let own = LocalCache::new(tmp.path());
        let mut resolved = resolves_to_nothing();
        resolved.artifacts.push(kargo_resolver::resolver::ResolvedArtifact {
            scope: kargo_core::lockfile::Scopes::default(),
            pom_fallback: false,
            group: "io.ktor".into(),
            artifact: "ktor-server-netty-jvm".into(),
            version: "3.6.2".into(),
            packaging: kargo_core::dependency::JAR_PACKAGING.to_string(),
            source: String::new(),
            checksum: None,
            dependencies: vec![],
            targets: vec![],
            selection: Vec::new(),
        });
        store_a_jar(&own);

        assert_eq!(
            stale_artifacts(&own, &manifest(""), &resolved),
            0,
            "a dev-dependency the resolution names is kept, cached or not"
        );
    }

    /// The tool jars `fetch` acquires are the ones a prune has to leave
    /// alone, because the two read one list. What that list holds is `tools`'
    /// own concern and tested there; what matters here is that the keep set
    /// carries it.
    #[test]
    fn the_keep_set_holds_the_tool_jars_the_same_fetch_acquired() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let own = LocalCache::new(tmp.path());
        let mut resolved = resolves_to_nothing();
        resolved.artifacts.push(kargo_resolver::resolver::ResolvedArtifact {
            scope: kargo_core::lockfile::Scopes::default(),
            pom_fallback: false,
            group: "org.jetbrains.kotlin".into(),
            artifact: "kotlin-test".into(),
            version: "2.3.0".into(),
            packaging: kargo_core::dependency::JAR_PACKAGING.to_string(),
            source: String::new(),
            checksum: None,
            dependencies: vec![],
            targets: vec![],
            selection: Vec::new(),
        });
        own.put_jar(
            crate::ops_test::JUNIT_PLATFORM_GROUP,
            crate::ops_test::JUNIT_PLATFORM_STANDALONE,
            crate::ops_test::JUNIT_PLATFORM_VERSION,
            None,
            b"launcher",
        )
        .expect("the cache is writable");

        assert_eq!(
            stale_artifacts(&own, &manifest(""), &resolved),
            0,
            "deleting the launcher a fetch just downloaded would make every cycle re-download it"
        );
    }

    /// The build-tools backend's jars are provisioned outside any resolution
    /// too, and its implementation is 58MB -- a prune that deleted it would
    /// have the next build fetch it again.
    #[test]
    fn the_keep_set_holds_what_the_build_tools_backend_provisioned() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let own = LocalCache::new(tmp.path());
        own.put_jar("org.jetbrains.kotlin", "kotlin-build-tools-api", "2.3.0", None, b"api")
            .expect("the cache is writable");

        assert_eq!(
            stale_artifacts(&own, &manifest(""), &resolves_to_nothing()),
            0,
            "the backend provisioned this for the project's own Kotlin version, so it stays"
        );
    }

    /// And the keep set is still a keep set: a tool jar for a project that
    /// cannot use one goes, so the clause above is a clause and not a blanket.
    #[test]
    fn a_launcher_cached_for_a_project_that_runs_no_junit_tests_is_pruned() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let own = LocalCache::new(tmp.path());
        own.put_jar(
            crate::ops_test::JUNIT_PLATFORM_GROUP,
            crate::ops_test::JUNIT_PLATFORM_STANDALONE,
            crate::ops_test::JUNIT_PLATFORM_VERSION,
            None,
            b"launcher",
        )
        .expect("the cache is writable");

        assert_eq!(
            stale_artifacts(&own, &manifest(""), &resolves_to_nothing()),
            1,
            "nothing in this project will ever run the launcher"
        );
    }
}
