//! Resolution against a mock Maven repository: what a managed version does to
//! the graph.
//!
//! The POMs are the fixture repository under `tests/fixtures/mock-repo`, the
//! same one `kargo-maven`'s `pom_effective` target reads. That target checks
//! the effective POM is assembled; this one checks resolution uses it, which
//! is the half that shipped broken: a dependency whose version lives in a
//! parent POM never reached the graph or the lockfile, and nothing said so.

use std::path::{Path, PathBuf};

use kargo_core::manifest::{Manifest, RepositoryEntry};
use kargo_maven::cache::LocalCache;
use kargo_maven::download::build_client;
use kargo_maven::repository::Repository;
use kargo_resolver::resolver::{self, Request};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// The fixture POMs the mock repository serves. Everything else 404s, which
/// for a leaf artifact just means it contributes no dependencies of its own.
const FIXTURES: [(&str, &str, &str); 6] = [
    ("com.example", "app", "1.0.0"),
    ("com.example", "parent", "1.0.0"),
    ("com.example", "grandparent", "1.0.0"),
    ("com.example", "bom", "3.0.0"),
    ("com.example", "nested", "4.0.0"),
    ("com.example", "core", "2.5.0"),
];

fn mock_repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("tests")
        .join("fixtures")
        .join("mock-repo")
}

async fn repository() -> MockServer {
    let server = MockServer::start().await;
    for (group, artifact, version) in FIXTURES {
        let layout = format!(
            "{}/{artifact}/{version}/{artifact}-{version}.pom",
            group.replace('.', "/")
        );
        let xml = std::fs::read_to_string(mock_repo().join(&layout))
            .unwrap_or_else(|e| panic!("fixture {layout} is missing: {e}"));
        Mock::given(method("GET"))
            .and(path(format!("/{layout}")))
            .respond_with(ResponseTemplate::new(200).set_body_string(xml))
            .mount(&server)
            .await;
    }
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    server
}

/// Resolve a one-dependency manifest against the mock repository.
///
/// The repository list is the mock alone, deliberately: `build_repos` would
/// append Maven Central, and a test that reaches the real network is not a
/// test of resolution.
async fn resolve(server: &MockServer) -> Vec<String> {
    let manifest = Manifest::parse_toml(
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nkotlin = \"2.3.0\"\n\
         \n[dependencies]\napp = \"com.example:app:1.0.0\"\n",
    )
    .expect("the test manifest is valid TOML");
    let tmp = tempfile::tempdir().expect("a temp dir for the cache");
    let cache = LocalCache::new(tmp.path());
    let client = build_client().expect("the client builder is given no invalid option");
    let repos = [Repository::from_entry("mock", &RepositoryEntry::Url(server.uri()))];

    let result = resolver::resolve(&Request {
        manifest: &manifest,
        repos: &repos,
        cache: &cache,
        lockfile: None,
        pin_versions: true,
        client: &client,
    })
    .await
    .expect("resolution against a served graph succeeds");

    result
        .artifacts
        .iter()
        .map(|a| format!("{}:{}:{}", a.group, a.artifact, a.version))
        .collect()
}

#[tokio::test]
async fn a_dependency_versioned_by_its_parent_pom_reaches_the_graph() {
    let server = repository().await;

    let resolved = resolve(&server).await;

    assert!(
        resolved.contains(&"com.example:core:2.5.0".to_string()),
        "app declares core with no version and the parent manages it at 2.5.0; \
         dropping it is what left a classpath short of a class: {resolved:?}"
    );
}

#[tokio::test]
async fn a_version_from_two_levels_up_reaches_the_graph() {
    let server = repository().await;

    let resolved = resolve(&server).await;

    assert!(
        resolved.contains(&"com.example:extra:9.9.9".to_string()),
        "extra is managed by the grandparent: {resolved:?}"
    );
}

#[tokio::test]
async fn an_imported_bom_decides_a_version_no_parent_manages() {
    let server = repository().await;

    let resolved = resolve(&server).await;

    assert!(
        resolved.contains(&"org.slf4j:slf4j-api:1.7.36".to_string()),
        "slf4j-api has no version on the dependency, so it comes from \
         management -- the grandparent's, which outranks the imported BOM's \
         2.0.17: {resolved:?}"
    );
}

#[tokio::test]
async fn a_dependency_managed_as_test_stays_off_the_graph() {
    let server = repository().await;

    let resolved = resolve(&server).await;

    assert!(
        !resolved.iter().any(|a| a.starts_with("org.mockito:mockito-core")),
        "app declares mockito-core with neither version nor scope and the \
         parent manages it as test; taking the version without the scope puts \
         it on the compile classpath: {resolved:?}"
    );
}

#[tokio::test]
async fn a_dependency_nothing_manages_is_still_dropped() {
    let server = repository().await;

    let resolved = resolve(&server).await;

    assert!(
        !resolved.iter().any(|a| a.starts_with("com.example:leaf")),
        "core declares leaf with no version and no POM in the chain manages \
         it; there is no version to resolve it at: {resolved:?}"
    );
    assert!(
        resolved.contains(&"com.example:core:2.5.0".to_string()),
        "and the POM that declared it still resolves: {resolved:?}"
    );
}

#[tokio::test]
async fn the_resolved_set_is_exactly_the_four_resolvable_coordinates() {
    let server = repository().await;

    let resolved = resolve(&server).await;

    assert_eq!(
        resolved,
        vec![
            "com.example:app:1.0.0",
            "com.example:core:2.5.0",
            "com.example:extra:9.9.9",
            "org.slf4j:slf4j-api:1.7.36",
        ],
        "the graph is the direct dependency plus the three versions management \
         supplies, and nothing the scope or the missing version ruled out"
    );
}
