//! Where `.module` files come from, and what happens when they are not there.

use kargo_core::manifest::RepositoryEntry;
use kargo_maven::cache::LocalCache;
use kargo_maven::download::build_client;
use kargo_maven::module;
use kargo_maven::repository::Repository;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const LAYOUT: &str = "/com/example/lib/1.0.0/lib-1.0.0.module";

fn metadata() -> String {
    r#"{"formatVersion": "1.1",
        "component": {"group": "com.example", "module": "lib", "version": "1.0.0"},
        "variants": [{"name": "jvmApiElements", "attributes": {"org.gradle.usage": "java-api"}}]}"#
        .to_string()
}

async fn serving(body: Option<String>) -> MockServer {
    let server = MockServer::start().await;
    if let Some(body) = body {
        Mock::given(method("GET"))
            .and(path(LAYOUT))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
            .expect(1)
            .mount(&server)
            .await;
    }
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    server
}

async fn serving_garbage() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(LAYOUT))
        .respond_with(ResponseTemplate::new(200).set_body_string("<html>404 not found</html>"))
        .mount(&server)
        .await;
    server
}

struct Fixture {
    _tmp: tempfile::TempDir,
    cache: LocalCache,
    client: reqwest::Client,
    repos: Vec<Repository>,
}

fn searching(servers: &[&MockServer]) -> Fixture {
    let tmp = tempfile::tempdir().expect("a temp dir for the cache");
    Fixture {
        cache: LocalCache::new(tmp.path()),
        _tmp: tmp,
        client: build_client().expect("the client builder is given no invalid option"),
        repos: servers
            .iter()
            .map(|server| Repository::from_entry("mock", &RepositoryEntry::Url(server.uri())))
            .collect(),
    }
}

fn fixture(server: &MockServer) -> Fixture {
    searching(&[server])
}

impl Fixture {
    async fn resolve(&self) -> Option<module::Module> {
        module::resolve(&self.client, &self.repos, &self.cache, "com.example", "lib", "1.0.0").await
    }
}

#[tokio::test]
async fn a_coordinate_with_no_module_file_is_a_miss() {
    let server = serving(None).await;
    let fixture = fixture(&server);

    assert!(
        fixture.resolve().await.is_none(),
        "most of Maven Central is POM-only, and a 404 here is that rather than a failure"
    );
}

#[tokio::test]
async fn a_served_module_is_cached_so_the_second_lookup_asks_for_nothing() {
    let server = serving(Some(metadata())).await;
    let fixture = fixture(&server);

    let first = fixture.resolve().await.expect("the server has it");
    let second = module::cached(&fixture.cache, "com.example", "lib", "1.0.0").expect("the first call cached it");

    assert_eq!(first.coordinate(), "com.example:lib:1.0.0");
    assert_eq!(second.coordinate(), first.coordinate());
    assert_eq!(
        fixture.resolve().await.expect("still resolvable").variants.len(),
        1,
        "the mock is mounted with expect(1), so a second request would fail the test on drop"
    );
}

#[tokio::test]
async fn a_module_file_that_does_not_parse_is_a_miss() {
    let server = serving(Some("not json".to_string())).await;
    let fixture = fixture(&server);

    assert!(
        fixture.resolve().await.is_none(),
        "a malformed `.module` must fall back to the POM rather than fail a build the POM resolves"
    );
}

#[tokio::test]
async fn a_repository_serving_an_unusable_file_does_not_end_the_search() {
    let mirror = serving_garbage().await;
    let central = serving(Some(metadata())).await;
    let fixture = searching(&[&mirror, &central]);

    let found = fixture.resolve().await;

    assert_eq!(
        found.map(|module| module.coordinate()),
        Some("com.example:lib:1.0.0".to_string()),
        "a mirror serving a truncated file or an error page must not settle what the next          repository could have answered"
    );
    assert!(
        module::cached(&fixture.cache, "com.example", "lib", "1.0.0").is_some(),
        "and what is cached is the file that parsed"
    );
}

#[tokio::test]
async fn an_unusable_file_is_not_cached() {
    let server = serving_garbage().await;
    let fixture = fixture(&server);

    let _ = fixture.resolve().await;

    assert!(
        fixture
            .cache
            .file("com.example", "lib", "1.0.0", "lib-1.0.0.module")
            .is_none(),
        "caching a file known not to parse writes garbage into a store every checkout shares,          and a parse miss on the way back would hide it"
    );
    assert!(module::cached(&fixture.cache, "com.example", "lib", "1.0.0").is_none());
}
