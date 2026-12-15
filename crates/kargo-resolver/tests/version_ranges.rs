//! Resolving a dependency whose POM declares a version range.

use kargo_core::manifest::{Manifest, RepositoryEntry};
use kargo_maven::cache::LocalCache;
use kargo_maven::download::build_client;
use kargo_maven::repository::Repository;
use kargo_resolver::resolver::{self, Request, ResolvedArtifact};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const APP: &str = r#"<?xml version="1.0"?>
<project>
    <groupId>com.example</groupId>
    <artifactId>app</artifactId>
    <version>1.0.0</version>
    <dependencies>
        <dependency>
            <groupId>com.example</groupId>
            <artifactId>pinned</artifactId>
            <version>[2.6.1]</version>
        </dependency>
        <dependency>
            <groupId>com.example</groupId>
            <artifactId>spanned</artifactId>
            <version>[1.0,2.0)</version>
        </dependency>
    </dependencies>
</project>"#;

const PINNED: &str = r#"<?xml version="1.0"?>
<project>
    <groupId>com.example</groupId>
    <artifactId>pinned</artifactId>
    <version>2.6.1</version>
    <dependencies>
        <dependency>
            <groupId>com.example</groupId>
            <artifactId>deep</artifactId>
            <version>3.0.0</version>
        </dependency>
    </dependencies>
</project>"#;

fn leaf(artifact: &str, version: &str) -> String {
    format!(
        r#"<?xml version="1.0"?>
<project>
    <groupId>com.example</groupId>
    <artifactId>{artifact}</artifactId>
    <version>{version}</version>
</project>"#
    )
}

async fn repository() -> MockServer {
    let server = MockServer::start().await;
    let served = [
        ("com/example/app/1.0.0/app-1.0.0.pom", APP.to_string()),
        ("com/example/pinned/2.6.1/pinned-2.6.1.pom", PINNED.to_string()),
        ("com/example/deep/3.0.0/deep-3.0.0.pom", leaf("deep", "3.0.0")),
    ];
    for (layout, xml) in served {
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

async fn resolved(server: &MockServer) -> Vec<ResolvedArtifact> {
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
        lockfile: None,
        pin_versions: true,
        client: &client,
    })
    .await
    .expect("resolution against a served graph succeeds")
    .artifacts
}

fn version_of(artifacts: &[ResolvedArtifact], name: &str) -> String {
    artifacts
        .iter()
        .find(|a| a.artifact == name)
        .unwrap_or_else(|| panic!("{name} is not in the resolution: {artifacts:?}"))
        .version
        .clone()
}

#[tokio::test]
async fn a_hard_pinned_transitive_resolves_to_the_version_it_names() {
    let server = repository().await;

    let artifacts = resolved(&server).await;

    assert_eq!(
        version_of(&artifacts, "pinned"),
        "2.6.1",
        "a range naming exactly one version is that version, and a version is what \
         a URL, a cache path and a lockfile can carry"
    );
}

#[tokio::test]
async fn the_graph_below_a_hard_pinned_transitive_is_walked() {
    let server = repository().await;

    let artifacts = resolved(&server).await;

    assert_eq!(
        version_of(&artifacts, "deep"),
        "3.0.0",
        "`deep` is declared only by the pinned library's own POM, so reaching it \
         means that POM was fetched under a version a repository recognises"
    );
}

#[tokio::test]
async fn a_wider_range_is_left_as_it_was() {
    let server = repository().await;

    let artifacts = resolved(&server).await;

    assert_eq!(
        version_of(&artifacts, "spanned"),
        "[1.0,2.0)",
        "still carried through verbatim, and still reported as an artifact no \
         repository served -- which is the state before this change and the \
         ticket that will fix it"
    );
}
