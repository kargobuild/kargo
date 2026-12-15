//! Tool jars come from the project's `[repositories]`.
//!
//! `ensure_maven_jar` went straight to a hardcoded Maven Central, so the JUnit
//! launcher, the KSP jars and the compiler plugins all ignored a configured
//! mirror or an authenticated internal repository. A project on a network that
//! allows only its own mirror resolved and built, then failed to test, naming a
//! URL its manifest never mentions.

use kargo_compiler::plugins::ensure_maven_jar;
use kargo_core::manifest::RepositoryEntry;
use kargo_maven::cache::LocalCache;
use kargo_maven::repository::Repository;
use wiremock::matchers::{basic_auth, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const COORD: (&str, &str, &str) = ("org.junit.platform", "junit-platform-console-standalone", "1.11.4");

fn jar_path() -> String {
    let (group, artifact, version) = COORD;
    format!(
        "/{}/{artifact}/{version}/{artifact}-{version}.jar",
        group.replace('.', "/")
    )
}

#[tokio::test]
async fn the_only_configured_repository_serves_the_launcher() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(jar_path()))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"launcher".to_vec()))
        .expect(1)
        .mount(&server)
        .await;

    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let cache = LocalCache::new(tmp.path());
    let repos = [Repository::from_entry("mirror", &RepositoryEntry::Url(server.uri()))];

    let jar = ensure_maven_jar(&cache, &repos, COORD)
        .await
        .expect("the mirror has it")
        .expect("and it was cached");

    assert_eq!(
        std::fs::read(&jar).expect("the cached jar is readable"),
        b"launcher",
        "the bytes have to be the mirror's, which is the whole point of \
         configuring one"
    );
}

/// Credentials reach this path too: `[repositories]` auth was equally
/// unreachable while the repository was hardcoded.
#[tokio::test]
async fn a_repository_that_needs_credentials_gets_them() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(jar_path()))
        .and(basic_auth("ci", "s3cret"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"launcher".to_vec()))
        .expect(1)
        .mount(&server)
        .await;

    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let cache = LocalCache::new(tmp.path());
    let repos = [Repository::from_entry(
        "internal",
        &RepositoryEntry::Detailed {
            url: server.uri(),
            auth: None,
            username: Some("ci".to_string()),
            password: Some("s3cret".to_string()),
        },
    )];

    assert!(
        ensure_maven_jar(&cache, &repos, COORD)
            .await
            .expect("the authenticated repository has it")
            .is_some(),
        "an authenticated-proxy-only setup could not fetch a tool jar at all"
    );
}

#[tokio::test]
async fn repositories_are_tried_in_order_until_one_has_it() {
    let empty = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&empty)
        .await;

    let serving = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(jar_path()))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"launcher".to_vec()))
        .expect(1)
        .mount(&serving)
        .await;

    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let cache = LocalCache::new(tmp.path());
    let repos = [
        Repository::from_entry("first", &RepositoryEntry::Url(empty.uri())),
        Repository::from_entry("second", &RepositoryEntry::Url(serving.uri())),
    ];

    assert!(
        ensure_maven_jar(&cache, &repos, COORD)
            .await
            .expect("the second repository has it")
            .is_some(),
        "a 404 from the first means try the next, the way POM and artifact \
         fetching already did"
    );
}

/// A repository that is throttling used to end the search: `provision_maven_jar`
/// propagated the first failure instead of collecting it, so a mirror two lines
/// down in `[repositories]` could not answer for the jar `kargo test` cannot run
/// without.
#[tokio::test]
async fn a_throttled_repository_does_not_stop_the_next_one_serving() {
    let throttling = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "0"))
        .mount(&throttling)
        .await;

    let serving = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(jar_path()))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"launcher".to_vec()))
        .expect(1)
        .mount(&serving)
        .await;

    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let cache = LocalCache::new(tmp.path());
    let repos = [
        Repository::from_entry("throttling", &RepositoryEntry::Url(throttling.uri())),
        Repository::from_entry("mirror", &RepositoryEntry::Url(serving.uri())),
    ];

    let jar = ensure_maven_jar(&cache, &repos, COORD)
        .await
        .expect("a throttled repository is a reason to ask the next one")
        .expect("which had it");

    assert_eq!(
        std::fs::read(&jar).expect("the cached jar is readable"),
        b"launcher",
        "the mirror's bytes are what a build runs, and configuring one is the documented way out \
         of being throttled"
    );
}
