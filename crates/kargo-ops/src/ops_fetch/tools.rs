//! The jars Kargo provisions for itself, outside any resolution.
//!
//! The JUnit console launcher `kargo test` runs tests with and the KSP
//! toolchain annotation processing invokes are not dependencies: they are
//! pinned constants and release archives, in no manifest and no lockfile. So
//! `fetch` could not acquire them, and the first `kargo test` or first KSP
//! build on any fresh checkout reached a repository with a complete lockfile
//! and a full cache sitting right there -- with `--offline` unable to help,
//! because nothing could have put them in the cache ahead of time.
//!
//! [`needed`] is read from both ends, which is the point: [`provision`]
//! downloads it so a later command needs no network, and [`prune`](super::prune)
//! keeps it so the fetch that just acquired it does not delete it again. The
//! two were answering the same question from opposite directions and only
//! pruning had an answer.

use std::collections::{BTreeMap, HashMap};

use kargo_compiler::buildtools;
use kargo_compiler::plugins;
use kargo_core::lockfile::{LockedPackage, Lockfile, ResolvedPackageInfo, TOOL_SCOPE};
use kargo_core::manifest::Manifest;
use kargo_maven::cache::LocalCache;
use kargo_maven::repository::Repository;
use kargo_resolver::resolver::ResolutionResult;

use crate::ops_test::{JUNIT_PLATFORM_GROUP, JUNIT_PLATFORM_STANDALONE, JUNIT_PLATFORM_VERSION};

/// One cached artifact, as the cache identifies it.
pub(super) type Coord = (String, String, String);

/// What acquiring the tool jars needs to know.
pub(super) struct Request<'a> {
    pub(super) manifest: &'a Manifest,
    pub(super) result: &'a ResolutionResult,
    pub(super) cache: &'a LocalCache,
    pub(super) repos: &'a [Repository],
    /// What the file being replaced recorded, so a jar that disagrees is never
    /// written to the store in the first place. The recorder checks the same
    /// digests, and only one of the two can act before the bytes are published.
    pub(super) baseline: &'a BTreeMap<String, String>,
    /// That same file, for the fields a provision learns nothing about.
    pub(super) previous: Option<&'a Lockfile>,
}

/// Every tool jar this project's commands will provision.
///
/// The KSP2 coroutines version here comes from a cached POM, so on a cold
/// cache this list names the fallback version rather than the one a provision
/// will settle on. That costs an over-count in the line [`provision`] reports
/// and nothing else: the jar is kept by the next fetch's keep set, which runs
/// after the POM is on disk.
pub(super) fn needed(manifest: &Manifest, result: &ResolutionResult, cache: &LocalCache) -> Vec<Coord> {
    let mut coords = Vec::new();

    if needs_launcher(result) {
        coords.push((
            JUNIT_PLATFORM_GROUP.into(),
            JUNIT_PLATFORM_STANDALONE.into(),
            JUNIT_PLATFORM_VERSION.into(),
        ));
    }

    if let Some(version) = ksp_version(manifest) {
        coords.extend(plugins::auto_provisioned_ksp_jars(&version, cache));
    }

    // Only what the build-tools backend has already provisioned, which is why
    // this needs no reading of `[build] compiler-backend`: a machine that
    // never selected the backend has nothing cached to name.
    coords.extend(buildtools::provisioned_jars(&manifest.package.kotlin, cache));

    coords
}

/// What a provision did: how many jars arrived, and where the ones it
/// downloaded came from.
#[derive(Default)]
pub(super) struct Provisioned {
    /// How many of the missing jars are now in the cache.
    pub(super) count: u32,
    /// `group:artifact:version` to the repository that served it, for the
    /// jars this run actually downloaded. A jar the cache already held is
    /// absent: nothing was learned about it.
    pub(super) sources: HashMap<String, String>,
}

/// Download the tool jars this project's commands provision for themselves,
/// and report how many arrived.
///
/// Through the same `ensure_*` functions the commands use rather than through
/// [`super::fetching`]: the launcher is cache-first by coordinate, and KSP2's
/// jars come from a GitHub release archive instead of a repository, so neither
/// is reachable from a list of Maven coordinates alone.
pub(super) async fn provision(request: &Request<'_>) -> miette::Result<Provisioned> {
    let wanted = needed(request.manifest, request.result, request.cache);
    let missing: Vec<Coord> = wanted.into_iter().filter(|c| !is_cached(c, request.cache)).collect();
    if missing.is_empty() {
        return Ok(Provisioned::default());
    }

    let mut sources = HashMap::new();
    if needs_launcher(request.result) {
        let coord = (JUNIT_PLATFORM_GROUP, JUNIT_PLATFORM_STANDALONE, JUNIT_PLATFORM_VERSION);
        let locked = super::cached::recorded_digest(request.baseline, &coord_key(coord));
        if let Some(provisioned) = plugins::provision_maven_jar(request.cache, request.repos, coord, locked).await? {
            if let Some(source) = provisioned.source {
                sources.insert(coord_key(coord), source);
            }
        }
    }

    if let Some(version) = ksp_version(request.manifest) {
        plugins::ensure_ksp_toolchain(request.cache, request.repos, &version).await?;
    }

    Ok(Provisioned {
        count: missing.iter().filter(|c| is_cached(c, request.cache)).count() as u32,
        sources,
    })
}

/// The tool jars `Kargo.lock` records, as the lockfile's own package list.
///
/// A strict subset of [`needed`], and the difference is the whole of the
/// design: a lockfile has to be a function of the manifest and the resolution,
/// and two of the three sources `needed` reads are not.
/// `buildtools::provisioned_jars` reports what *this machine* has already
/// provisioned -- empty until the backend has run once -- and KSP2's
/// coroutines version is read from a cached POM with a hardcoded fallback. Two
/// checkouts of one commit would record different files, and `kargo lock`
/// would stop being idempotent on a cold cache. The launcher has neither
/// problem: pinned constants, and a predicate over the resolution.
///
/// `checksum` is the digest of the jar in the cache, and `source` the
/// repository `learned` says served it; either falls back to what the previous
/// lockfile recorded rather than being blanked, because an uncached jar is no
/// evidence that the one it names has a different digest.
pub(crate) fn recorded(record: &Recording<'_>) -> miette::Result<Vec<ResolvedPackageInfo>> {
    lockable(record.result)
        .into_iter()
        .map(|coord| {
            let key = coord_key((&coord.0, &coord.1, &coord.2));
            let cached = cached_digest(&coord, record.cache);

            // The launcher is cached and recorded like any other jar, so it is
            // blessed like any other jar unless asked: nothing downstream knows
            // that the digest about to be written came from hashing whatever
            // was on disk. `provision` has already put it there, and replacing
            // it is not this function's to decide, so a contradiction is
            // reported rather than repaired.
            if let Some((jar, hash)) = cached.as_ref() {
                if let Some(refusal) = super::cached::contradiction(record.baseline, &key, hash, jar) {
                    return Err(refusal.into());
                }
            }

            Ok(ResolvedPackageInfo {
                pom_fallback: false,
                scope: kargo_core::lockfile::Scopes::Every(vec![TOOL_SCOPE.to_string()]),
                checksum: cached
                    .map(|(_, digest)| digest)
                    .or_else(|| previous(record, &key, |pkg| &pkg.checksum)),
                source: record
                    .learned
                    .get(&key)
                    .cloned()
                    .or_else(|| previous(record, &key, |pkg| &pkg.source)),
                group: coord.0,
                artifact: coord.1,
                version: coord.2,
                targets: vec![],
                packaging: None,
                dependencies: vec![],
                selection: Vec::new(),
            })
        })
        .collect()
}

/// What recording the tool jars needs to know.
pub(crate) struct Recording<'a> {
    pub(crate) result: &'a ResolutionResult,
    pub(crate) cache: &'a LocalCache,
    /// The lockfile being replaced, whose checksums and sources carry forward.
    pub(crate) previous: Option<&'a Lockfile>,
    /// What this run's own downloads learned, empty for a command that
    /// downloaded nothing.
    pub(crate) learned: &'a HashMap<String, String>,
    /// The digests the file being replaced recorded, which a cached tool jar
    /// has to agree with before its own is written down.
    pub(crate) baseline: &'a BTreeMap<String, String>,
}

fn lockable(result: &ResolutionResult) -> Vec<Coord> {
    if !needs_launcher(result) {
        return Vec::new();
    }
    vec![(
        JUNIT_PLATFORM_GROUP.into(),
        JUNIT_PLATFORM_STANDALONE.into(),
        JUNIT_PLATFORM_VERSION.into(),
    )]
}

fn previous(record: &Recording<'_>, key: &str, field: impl Fn(&LockedPackage) -> &Option<String>) -> Option<String> {
    record
        .previous?
        .package
        .iter()
        .find(|pkg| coord_key((&pkg.group, &pkg.name, &pkg.version)) == key)
        .and_then(|pkg| field(pkg).clone())
}

// Hashed from the file rather than taken from a repository's own sidecar: a tool
// jar is provisioned through the cache-first `ensure_*` path, which does not
// fetch one. So this catches a cache that changed under the project -- what
// `verify_cached_checksums` is for -- and not a bad download.
// The path as well as the digest: a jar that disagrees with the file being
// replaced is reported rather than removed, so the message has to say which
// file to look at.
fn cached_digest(coord: &Coord, cache: &LocalCache) -> Option<(std::path::PathBuf, String)> {
    let (group, artifact, version) = coord;
    let jar = cache.get_jar(group, artifact, version, None)?;
    let digest = kargo_util::hash::sha256_file_streaming(&jar).ok()?;
    Some((jar, digest))
}

fn coord_key(coord: (&str, &str, &str)) -> String {
    format!("{}:{}:{}", coord.0, coord.1, coord.2)
}

// Read from the resolution's artifact names, which is the same input
// `kargo test` reads from the lockfile, through the same predicate. The two used
// to disagree -- one matched the manifest's dev-dependency coordinates and did
// not know `jupiter` -- so a project whose framework arrived under a name the
// manifest does not spell would be told by one that the launcher was needed and
// by the other that it was safe to prune.
fn needs_launcher(result: &ResolutionResult) -> bool {
    crate::ops_test::needs_launcher(result.artifacts.iter().map(|a| a.artifact.as_str()))
}

// `resolve_ksp_version` rather than `package.ksp_version`, because that is what
// the build calls: a project with `[ksp]` processors and no explicit version
// provisions against its Kotlin version, and the keep set used to miss those
// jars entirely -- so every fetch deleted what the next build downloaded again.
fn ksp_version(manifest: &Manifest) -> Option<String> {
    if manifest.ksp.is_empty() {
        return None;
    }
    Some(plugins::resolve_ksp_version(manifest))
}

fn is_cached(coord: &Coord, cache: &LocalCache) -> bool {
    let (group, artifact, version) = coord;
    cache.get_jar(group, artifact, version, None).is_some()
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

    fn resolved(artifacts: &[&str]) -> ResolutionResult {
        ResolutionResult {
            graph: kargo_resolver::graph::Graph::new(),
            conflicts: kargo_resolver::conflict::Report::default(),
            artifacts: artifacts
                .iter()
                .map(|name| kargo_resolver::resolver::ResolvedArtifact {
                    scope: kargo_core::lockfile::Scopes::default(),
                    pom_fallback: false,
                    group: "com.example".into(),
                    artifact: (*name).into(),
                    version: "1.0.0".into(),
                    packaging: kargo_core::dependency::JAR_PACKAGING.to_string(),
                    source: String::new(),
                    checksum: None,
                    dependencies: vec![],
                    targets: vec![],
                    selection: Vec::new(),
                })
                .collect(),
            version_requests: std::collections::HashMap::new(),
        }
    }

    fn cache() -> (tempfile::TempDir, LocalCache) {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let cache = LocalCache::new(tmp.path());
        (tmp, cache)
    }

    #[test]
    fn a_project_with_no_test_framework_and_no_processor_needs_no_tool_jars() {
        let (_tmp, cache) = cache();

        assert!(
            needed(&manifest(""), &resolved(&["kotlinx-coroutines-core"]), &cache).is_empty(),
            "nothing should be downloaded for a project that can use neither"
        );
    }

    #[test]
    fn the_launcher_is_needed_by_every_spelling_of_a_test_framework() {
        let (_tmp, cache) = cache();

        for name in ["kotlin-test", "kotlin-test-junit5", "junit", "junit-jupiter-api"] {
            let coords = needed(&manifest(""), &resolved(&[name]), &cache);

            assert_eq!(
                coords,
                vec![(
                    JUNIT_PLATFORM_GROUP.to_string(),
                    JUNIT_PLATFORM_STANDALONE.to_string(),
                    JUNIT_PLATFORM_VERSION.to_string(),
                )],
                "`{name}` means the tests run through the JUnit platform, so the launcher \
                 has to be fetchable and un-prunable"
            );
        }
    }

    /// The input is the resolution rather than the manifest, which is what
    /// makes a transitively-acquired framework count. The manifest-reading
    /// predicate this replaced saw nothing here.
    #[test]
    fn a_framework_the_manifest_does_not_spell_still_needs_the_launcher() {
        let (_tmp, cache) = cache();

        assert!(
            !needed(
                &manifest(""),
                &resolved(&["some-wrapper", "junit-jupiter-engine"]),
                &cache
            )
            .is_empty(),
            "the manifest names a wrapper, and the framework arrives underneath it"
        );
    }

    #[test]
    fn a_declared_processor_needs_the_ksp_toolchain() {
        let (_tmp, cache) = cache();
        let m = manifest("[ksp]\nkoin = \"io.insert-koin:koin-ksp-compiler:2.1.0\"\n");

        let coords = needed(&m, &resolved(&[]), &cache);

        assert!(
            !coords.is_empty()
                && coords
                    .iter()
                    .all(|(group, ..)| group.contains("ksp") || group.contains("kotlinx")),
            "the KSP jars are provisioned outside resolution, so they are this list's too: {coords:?}"
        );
    }

    /// The keep set used to read `package.ksp-version` while the build read
    /// `resolve_ksp_version`, so a project with processors and no explicit
    /// version had its KSP jars deleted by every fetch and re-downloaded by
    /// every build.
    #[test]
    fn a_processor_without_an_explicit_ksp_version_falls_back_to_the_kotlin_one() {
        let m = manifest("[ksp]\nkoin = \"io.insert-koin:koin-ksp-compiler:2.1.0\"\n");

        assert_eq!(
            ksp_version(&m).as_deref(),
            Some("2.3.0"),
            "this is the version the build provisions for, so it is the one to keep"
        );
    }

    #[test]
    fn a_ksp_version_without_a_processor_provisions_nothing() {
        let m = manifest("");

        assert!(
            ksp_version(&m).is_none(),
            "annotation processing only runs for a declared processor, so nothing is fetched \
             for a project that declares none"
        );
    }

    /// The launcher's coordinate, as the lockfile records it.
    fn launcher_key() -> String {
        format!("{JUNIT_PLATFORM_GROUP}:{JUNIT_PLATFORM_STANDALONE}:{JUNIT_PLATFORM_VERSION}")
    }

    /// The empty baseline: a file that recorded no digest for the launcher
    /// cannot contradict one, which is every case here but the two that say so.
    static NOTHING_RECORDED: std::sync::LazyLock<BTreeMap<String, String>> = std::sync::LazyLock::new(BTreeMap::new);

    fn recording<'a>(
        result: &'a ResolutionResult,
        cache: &'a LocalCache,
        previous: Option<&'a Lockfile>,
        learned: &'a HashMap<String, String>,
    ) -> Recording<'a> {
        Recording {
            result,
            cache,
            previous,
            learned,
            baseline: &NOTHING_RECORDED,
        }
    }

    /// [`recorded`] where nothing in the file being replaced disagrees.
    fn recording_packages(record: &Recording<'_>) -> Vec<ResolvedPackageInfo> {
        recorded(record).expect("no baseline entry means nothing to contradict")
    }

    /// A lockfile already recording the launcher, as a previous fetch left it.
    fn previously_locked(checksum: Option<&str>, source: Option<&str>) -> Lockfile {
        Lockfile {
            targets: Vec::new(),
            package: vec![LockedPackage {
                pom_fallback: false,
                name: JUNIT_PLATFORM_STANDALONE.into(),
                group: JUNIT_PLATFORM_GROUP.into(),
                version: JUNIT_PLATFORM_VERSION.into(),
                checksum: checksum.map(str::to_string),
                source: source.map(str::to_string),
                scope: kargo_core::lockfile::Scopes::Every(vec![TOOL_SCOPE.into()]),
                targets: vec![],
                packaging: None,
                dependencies: vec![],
                selection: Vec::new(),
            }],
        }
    }

    #[test]
    fn the_launcher_is_recorded_under_the_tool_scope() {
        let (_tmp, cache) = cache();
        let result = resolved(&["kotlin-test"]);

        let packages = recording_packages(&recording(&result, &cache, None, &HashMap::new()));

        assert_eq!(packages.len(), 1, "one tool jar belongs in the file");
        assert_eq!(packages[0].group, JUNIT_PLATFORM_GROUP);
        assert_eq!(packages[0].artifact, JUNIT_PLATFORM_STANDALONE);
        assert_eq!(packages[0].version, JUNIT_PLATFORM_VERSION);
        assert_eq!(
            packages[0].scope.all(),
            vec![TOOL_SCOPE],
            "the scope is what every reader tells a tool jar apart by"
        );
        assert!(
            packages[0].dependencies.is_empty(),
            "nothing resolved it, so it pulled nothing in"
        );
    }

    #[test]
    fn a_project_with_no_test_framework_records_no_tool_jar() {
        let (_tmp, cache) = cache();
        let result = resolved(&["kotlinx-coroutines-core"]);

        assert!(
            recording_packages(&recording(&result, &cache, None, &HashMap::new())).is_empty(),
            "the launcher is recorded only where `kargo test` would provision one"
        );
    }

    /// The determinism rule: `needed` reads the cache, and a lockfile cannot.
    #[test]
    fn the_cache_derived_tool_jars_are_not_recorded() {
        let (_tmp, cache) = cache();
        let m = manifest(
            "[ksp]
koin = \"io.insert-koin:koin-ksp-compiler:2.1.0\"
",
        );
        let result = resolved(&["kotlin-test"]);

        let needed = needed(&m, &result, &cache);
        let packages = recording_packages(&recording(&result, &cache, None, &HashMap::new()));

        assert!(
            needed.len() > packages.len(),
            "the KSP toolchain is provisioned and kept, so `needed` names it: {needed:?}"
        );
        assert!(
            packages.iter().all(|pkg| pkg.artifact == JUNIT_PLATFORM_STANDALONE),
            "the KSP jars' coordinates come from a cached POM, and the build-tools jars from \
             what this machine already provisioned, so recording either would make the \
             lockfile a record of the machine that wrote it: {:?}",
            packages.iter().map(|pkg| &pkg.artifact).collect::<Vec<_>>()
        );
    }

    #[test]
    fn the_recorded_checksum_is_the_digest_of_the_cached_jar() {
        let (_tmp, cache) = cache();
        cache
            .put_jar(
                JUNIT_PLATFORM_GROUP,
                JUNIT_PLATFORM_STANDALONE,
                JUNIT_PLATFORM_VERSION,
                None,
                b"launcher",
            )
            .expect("the cache is writable");
        let result = resolved(&["kotlin-test"]);

        let packages = recording_packages(&recording(&result, &cache, None, &HashMap::new()));

        assert_eq!(
            packages[0].checksum.as_deref(),
            Some(kargo_util::hash::sha256_bytes(b"launcher").as_str()),
            "this digest is what `verify_cached_checksums` compares a later build against, \
             which is the point of recording the jar at all"
        );
    }

    /// The launcher is hashed out of the cache like any other jar, so without
    /// this it is blessed like any other jar: the digest written down is of
    /// whatever was on disk, and the next build verifies the cache against the
    /// record those same bytes produced.
    #[test]
    fn a_cached_jar_that_contradicts_the_file_being_replaced_stops_the_command() {
        let (_tmp, cache) = cache();
        cache
            .put_jar(
                JUNIT_PLATFORM_GROUP,
                JUNIT_PLATFORM_STANDALONE,
                JUNIT_PLATFORM_VERSION,
                None,
                b"not the launcher that was locked",
            )
            .expect("the cache is writable");
        let result = resolved(&["kotlin-test"]);
        let baseline = BTreeMap::from([(launcher_key(), "d1ge57".to_string())]);

        let Err(err) = recorded(&Recording {
            result: &result,
            cache: &cache,
            previous: None,
            learned: &HashMap::new(),
            baseline: &baseline,
        }) else {
            panic!("the jar on disk is not the one the file names, and this cannot replace it");
        };

        let rendered = format!("{err:?}");
        assert!(
            rendered.contains(JUNIT_PLATFORM_GROUP) && rendered.contains("d1ge57"),
            "the message names the jar and the digest the file recorded for it: {rendered}"
        );
    }

    #[test]
    fn an_uncached_jar_keeps_what_the_previous_lockfile_recorded() {
        let (_tmp, cache) = cache();
        let previous = previously_locked(Some("d1ge57"), Some("https://mirror.example/maven2"));
        let result = resolved(&["kotlin-test"]);

        let packages = recording_packages(&recording(&result, &cache, Some(&previous), &HashMap::new()));

        assert_eq!(
            (packages[0].checksum.as_deref(), packages[0].source.as_deref()),
            (Some("d1ge57"), Some("https://mirror.example/maven2")),
            "a cache that does not hold the jar is no evidence that the jar it names has a \
             different digest, so blanking the fields would lose both on every cold relock"
        );
    }

    #[test]
    fn a_download_this_run_made_names_the_repository_that_served_it() {
        let (_tmp, cache) = cache();
        let previous = previously_locked(None, Some("https://repo.maven.apache.org/maven2"));
        let mut learned = HashMap::new();
        learned.insert(launcher_key(), "https://mirror.example/maven2".to_string());
        let result = resolved(&["kotlin-test"]);

        let packages = recording_packages(&recording(&result, &cache, Some(&previous), &learned));

        assert_eq!(
            packages[0].source.as_deref(),
            Some("https://mirror.example/maven2"),
            "what this run observed outranks what an older file said, or a project moved to a \
             mirror would keep claiming Central served its launcher"
        );
    }

    #[tokio::test]
    async fn a_project_needing_no_tool_jars_contacts_no_repository() {
        let (_tmp, cache) = cache();
        let m = manifest("");
        let result = resolved(&["kotlinx-serialization-json"]);

        let fetched = provision(&Request {
            manifest: &m,
            result: &result,
            cache: &cache,
            repos: &[],
            baseline: &NOTHING_RECORDED,
            previous: None,
        })
        .await
        .expect("having nothing to do is not a failure");

        assert_eq!(fetched.count, 0, "an empty list must not turn into an empty download");
    }
}
