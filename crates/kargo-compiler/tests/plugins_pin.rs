//! A tool jar is checked against the digest the project records before it is
//! published to the machine-wide cache.
//!
//! `kargo test` takes the launcher by path without hashing it, so a jar that
//! reached the store is a jar every checkout on the machine runs its tests
//! through.

use kargo_compiler::plugins::provision_maven_jar;
use kargo_core::manifest::RepositoryEntry;
use kargo_maven::cache::LocalCache;
use kargo_maven::repository::Repository;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const COORD: (&str, &str, &str) = ("org.junit.platform", "junit-platform-console-standalone", "1.11.4");
const SERVED: &[u8] = b"launcher";
const RECORDED: &str = "0000000000000000000000000000000000000000000000000000000000000000";

fn jar_path() -> String {
    let (group, artifact, version) = COORD;
    format!(
        "/{}/{artifact}/{version}/{artifact}-{version}.jar",
        group.replace('.', "/")
    )
}

async fn serving_the_jar() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(jar_path()))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(SERVED.to_vec()))
        .mount(&server)
        .await;
    server
}

fn digest_of_served() -> String {
    kargo_util::hash::sha256_bytes(SERVED)
}

#[tokio::test]
async fn a_jar_that_is_not_the_recorded_one_never_reaches_the_cache() {
    let server = serving_the_jar().await;
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let cache = LocalCache::new(tmp.path());
    let repos = [Repository::from_entry("mirror", &RepositoryEntry::Url(server.uri()))];

    let err = provision_maven_jar(&cache, &repos, COORD, Some(RECORDED))
        .await
        .expect_err("a jar that disagrees with the lockfile is not a jar to install");

    let (group, artifact, version) = COORD;
    assert!(
        cache.get_jar(group, artifact, version, None).is_none(),
        "the rejected bytes were published anyway, which is what every other \
         checkout on this machine then reads"
    );
    let rendered = format!("{err:?}");
    assert!(
        rendered.contains(RECORDED) && rendered.contains("mirror"),
        "the message has to name the digest that was expected and who answered \
         with something else: {rendered}"
    );
}

#[tokio::test]
async fn the_recorded_jar_is_cached_with_the_repository_that_served_it() {
    let server = serving_the_jar().await;
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let cache = LocalCache::new(tmp.path());
    let repos = [Repository::from_entry("mirror", &RepositoryEntry::Url(server.uri()))];

    let provisioned = provision_maven_jar(&cache, &repos, COORD, Some(&digest_of_served()))
        .await
        .expect("the jar matches what is recorded")
        .expect("so it is cached");

    assert_eq!(
        std::fs::read(&provisioned.path).expect("the cached jar is readable"),
        SERVED,
        "the cached bytes have to be the ones that were checked"
    );
    assert_eq!(
        provisioned.source.as_deref(),
        Some(server.uri()).as_deref(),
        "the lockfile records where a tool jar came from, and only a download \
         knows"
    );
}

#[tokio::test]
async fn a_recorded_empty_digest_is_no_digest() {
    let server = serving_the_jar().await;
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let cache = LocalCache::new(tmp.path());
    let repos = [Repository::from_entry("mirror", &RepositoryEntry::Url(server.uri()))];

    assert!(
        provision_maven_jar(&cache, &repos, COORD, Some(""))
            .await
            .expect("an empty checksum is an accepted lockfile representation")
            .is_some(),
        "taking the empty string for a digest rejects every download for a \
         lockfile the cached path reads as recording none"
    );
}

/// The jar a mirror serves is checked against that mirror's own sidecar before
/// it is cached. Tool jars were cached unverified, which matters more now that
/// a repository refusing is a reason to ask the next one: the bytes that reach
/// the store can be a second repository's.
#[tokio::test]
async fn a_jar_that_fails_its_repositorys_own_sidecar_is_not_cached() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(jar_path()))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(SERVED.to_vec()))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{}.sha256", jar_path())))
        .respond_with(ResponseTemplate::new(200).set_body_string(RECORDED))
        .mount(&server)
        .await;

    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let cache = LocalCache::new(tmp.path());
    let repos = [Repository::from_entry("mirror", &RepositoryEntry::Url(server.uri()))];

    let err = provision_maven_jar(&cache, &repos, COORD, None)
        .await
        .expect_err("bytes that do not match the sidecar beside them are not bytes to install");

    let (group, artifact, version) = COORD;
    assert!(
        cache.get_jar(group, artifact, version, None).is_none(),
        "and every later lookup returns a cached path without hashing it, so the write is the \
         last moment this can be caught: {err}"
    );
}
