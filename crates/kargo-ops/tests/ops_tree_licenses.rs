//! What `kargo tree --licenses` finds, against the fixture Maven repository
//! under `tests/fixtures/mock-repo`.
//!
//! The lookup is the half of the mode that needs a repository, and the half
//! that was wrong: it read each artifact's own POM file, so an artifact whose
//! license is declared in a parent POM -- which is where a project declares
//! one, and so where most of a real graph's licenses live -- answered
//! "Unknown". `ops_tree.rs` covers the rendering.
//!
//! The fixture `app` POM declares no license and neither does its parent; the
//! grandparent does. `core` is a POM with no parent and no license at all,
//! which is the one artifact that should still read as declaring nothing.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use kargo_core::manifest::RepositoryEntry;
use kargo_maven::cache::LocalCache;
use kargo_maven::download::build_client;
use kargo_maven::pom::effective::Source;
use kargo_maven::repository::Repository;
use kargo_ops::ops_tree::{licenses, Licenses, Licensing};
use kargo_resolver::conflict;
use kargo_resolver::graph::Graph;
use kargo_resolver::resolver::{ResolutionResult, ResolvedArtifact};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// The fixture coordinates this target serves. `app` reaches its license two
/// levels up, so the whole chain has to be on the server.
const FIXTURES: [(&str, &str, &str); 5] = [
    ("com.example", "app", "1.0.0"),
    ("com.example", "sibling", "1.0.0"),
    ("com.example", "parent", "1.0.0"),
    ("com.example", "grandparent", "1.0.0"),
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

/// Serve one fixture POM at its Maven layout path, optionally asserting how
/// many times it is asked for.
async fn serve(server: &MockServer, group: &str, artifact: &str, version: &str, requests: Option<u64>) {
    let layout = format!(
        "{}/{artifact}/{version}/{artifact}-{version}.pom",
        group.replace('.', "/")
    );
    let xml = std::fs::read_to_string(mock_repo().join(&layout))
        .unwrap_or_else(|e| panic!("fixture {layout} is missing: {e}"));

    let mock = Mock::given(method("GET"))
        .and(path(format!("/{layout}")))
        .respond_with(ResponseTemplate::new(200).set_body_string(xml));
    match requests {
        Some(times) => mock.expect(times).mount(server).await,
        None => mock.mount(server).await,
    }
}

async fn repository() -> MockServer {
    let server = MockServer::start().await;
    for (group, artifact, version) in FIXTURES {
        serve(&server, group, artifact, version, None).await;
    }
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    server
}

fn artifact(group: &str, name: &str, version: &str) -> ResolvedArtifact {
    ResolvedArtifact {
        pom_fallback: false,
        group: group.into(),
        artifact: name.into(),
        version: version.into(),
        scope: kargo_core::lockfile::Scopes::default(),
        packaging: kargo_core::dependency::JAR_PACKAGING.to_string(),
        source: "mock".into(),
        checksum: None,
        dependencies: vec![],
        targets: vec![],
        selection: Vec::new(),
    }
}

/// A resolution result carrying nothing but the artifacts to look up, which is
/// all the lookup reads.
fn resolved(artifacts: Vec<ResolvedArtifact>) -> ResolutionResult {
    ResolutionResult {
        graph: Graph::new(),
        conflicts: conflict::Report::default(),
        artifacts,
        version_requests: HashMap::new(),
    }
}

/// Look up the licenses of `artifacts` against a throwaway cache.
async fn look_up(server: &MockServer, artifacts: Vec<ResolvedArtifact>) -> Licenses {
    let tmp = tempfile::tempdir().expect("a temp dir for the cache");
    let cache = LocalCache::new(tmp.path());
    let client = build_client().expect("the client builder is given no invalid option");
    let repos = [Repository::from_entry("mock", &RepositoryEntry::Url(server.uri()))];

    licenses(&resolved(artifacts), &Source::new(&client, &repos, &cache)).await
}

#[tokio::test]
async fn a_license_declared_two_levels_up_is_found() {
    let server = repository().await;

    let found = look_up(&server, vec![artifact("com.example", "app", "1.0.0")]).await;

    assert_eq!(
        found.get("com.example:app:1.0.0"),
        Some(&Licensing::Declared("Apache-2.0".to_string())),
        "app's own POM names no license and neither does its parent; reading one \
         file is what answered Unknown for every netty and slf4j artifact"
    );
}

#[tokio::test]
async fn a_pom_that_names_no_license_reads_as_undeclared() {
    let server = repository().await;

    let found = look_up(&server, vec![artifact("com.example", "core", "2.5.0")]).await;

    assert_eq!(
        found.get("com.example:core:2.5.0"),
        Some(&Licensing::Undeclared),
        "core has no parent to inherit from, so there is genuinely nothing \
         declared -- which is an answer, not a gap"
    );
}

#[tokio::test]
async fn an_artifact_with_no_pom_anywhere_reads_as_unreadable() {
    let server = repository().await;

    let found = look_up(&server, vec![artifact("com.example", "absent", "9.9.9")]).await;

    assert_eq!(
        found.get("com.example:absent:9.9.9"),
        Some(&Licensing::Unreadable),
        "nothing could be read, which has to be distinguishable from an \
         artifact that declares no license"
    );
}

#[tokio::test]
async fn every_artifact_gets_an_entry() {
    let server = repository().await;

    let found = look_up(
        &server,
        vec![
            artifact("com.example", "app", "1.0.0"),
            artifact("com.example", "core", "2.5.0"),
            artifact("com.example", "absent", "9.9.9"),
        ],
    )
    .await;

    assert_eq!(
        found.len(),
        3,
        "the listing has one row per resolved artifact, so the lookup cannot \
         skip one: {found:?}"
    );
}

#[tokio::test]
async fn two_modules_of_one_project_fetch_their_shared_chain_once() {
    let server = MockServer::start().await;
    for (group, artifact, version) in FIXTURES.into_iter().filter(|(_, a, _)| *a == "app" || *a == "sibling") {
        serve(&server, group, artifact, version, None).await;
    }
    serve(&server, "com.example", "parent", "1.0.0", Some(1)).await;
    serve(&server, "com.example", "grandparent", "1.0.0", Some(1)).await;

    let found = look_up(
        &server,
        vec![
            artifact("com.example", "app", "1.0.0"),
            artifact("com.example", "sibling", "1.0.0"),
        ],
    )
    .await;

    assert_eq!(
        found.get("com.example:sibling:1.0.0"),
        Some(&Licensing::Declared("Apache-2.0".to_string())),
        "both modules inherit the same license"
    );

    drop(server);
}
