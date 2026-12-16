//! `--conflicts` once reported `none` whenever a lockfile existed.
//!
//! `version_for` rewrote a transitive dependency's requested version to the
//! locked one before the graph saw it, so every request for a locked
//! coordinate arrived carrying the same version and there was nothing left to
//! compare. The flag could only ever fire on a project's first resolution --
//! and the existing unit tests all resolve without a lockfile, which is why it
//! went unnoticed.
//!
//! The fixture POM `com.example:app:1.0.0` depends on `com.example:core:2.5.0`.
//! A lockfile pinning `core` to something else is the whole setup.

use std::path::{Path, PathBuf};

use kargo_core::lockfile::{LockedPackage, Lockfile};
use kargo_core::manifest::{Manifest, RepositoryEntry};
use kargo_maven::cache::LocalCache;
use kargo_maven::download::build_client;
use kargo_maven::repository::Repository;
use kargo_resolver::resolver::{self, Request, ResolutionResult};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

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

fn locking(group: &str, artifact: &str, version: &str) -> Lockfile {
    Lockfile {
        targets: Vec::new(),
        package: vec![LockedPackage {
            pom_fallback: false,
            name: artifact.to_string(),
            group: group.to_string(),
            version: version.to_string(),
            checksum: None,
            source: None,
            scope: kargo_core::lockfile::Scopes::default(),
            targets: Vec::new(),
            packaging: None,
            dependencies: Vec::new(),
            selection: Vec::new(),
        }],
    }
}

async fn resolve_with(server: &MockServer, lockfile: Option<&Lockfile>) -> ResolutionResult {
    let manifest = Manifest::parse_toml(
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nkotlin = \"2.3.0\"\n\
         \n[dependencies]\napp = \"com.example:app:1.0.0\"\n",
    )
    .expect("the test manifest is valid TOML");
    let tmp = tempfile::tempdir().expect("a temp dir for the cache");
    let cache = LocalCache::new(tmp.path());
    let client = build_client().expect("the client builder is given no invalid option");
    let repos = [Repository::from_entry("mock", &RepositoryEntry::Url(server.uri()))];

    resolver::resolve(&Request {
        manifest: &manifest,
        repos: &repos,
        cache: &cache,
        lockfile,
        pin_versions: true,
        client: &client,
    })
    .await
    .expect("resolution against a served graph succeeds")
}

#[tokio::test]
async fn a_lockfile_pin_over_a_declared_version_is_reported() {
    let server = repository().await;
    let locked = locking("com.example", "core", "2.0.0");

    let result = resolve_with(&server, Some(&locked)).await;

    assert!(
        !result.conflicts.is_empty(),
        "the POM asked for core 2.5.0 and the lockfile answered 2.0.0; the \
         command whose job is to say so said nothing"
    );
    let reported = &result.conflicts.conflicts[0];
    assert_eq!(reported.artifact, "core");
    assert_eq!(reported.requested, "2.5.0", "what the POM asked for");
    assert_eq!(reported.resolved, "2.0.0", "what the lockfile pinned");
    assert!(
        reported.reason.contains("Kargo.lock"),
        "the reason has to say the lockfile decided, not that something was \
         nearer the root: {}",
        reported.reason
    );
}

/// And both versions are on the record, so `--duplicates` sees the
/// disagreement too — it reads the same map and was equally silent.
#[tokio::test]
async fn both_versions_are_recorded_as_requested() {
    let server = repository().await;
    let locked = locking("com.example", "core", "2.0.0");

    let result = resolve_with(&server, Some(&locked)).await;

    let requested = result
        .version_requests
        .get("com.example:core")
        .expect("core was asked for");
    assert!(
        requested.contains("2.5.0") && requested.contains("2.0.0"),
        "the declared version and the pin are both requests that were made: {requested:?}"
    );
}

#[tokio::test]
async fn a_lockfile_that_agrees_reports_nothing() {
    let server = repository().await;
    let locked = locking("com.example", "core", "2.5.0");

    let result = resolve_with(&server, Some(&locked)).await;

    assert!(
        result.conflicts.is_empty(),
        "a pin that matches what the POM asked for is not a disagreement: {:?}",
        result.conflicts.conflicts
    );
}
