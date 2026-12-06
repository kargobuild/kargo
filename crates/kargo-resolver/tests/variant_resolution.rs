//! Resolving a multiplatform coordinate: the `.module` file decides which
//! platform artifact each target takes, and `Kargo.lock` records the choice.
//!
//! `com.example:lib` is the shape every Kotlin Multiplatform library is
//! published in: a root module whose POM names only the JVM artifact, and a
//! `.module` beside it pointing each platform at an artifact of its own. The
//! per-platform files name the root as their `component`, as real publications
//! do.
//!
//! Served entirely from wiremock, and `repos` is passed to the resolver
//! directly rather than through `build_repos`, so no part of this reaches a
//! real repository.

use kargo_core::manifest::{Manifest, RepositoryEntry};
use kargo_maven::cache::LocalCache;
use kargo_maven::download::build_client;
use kargo_maven::repository::Repository;
use kargo_resolver::resolver::{self, Request, ResolutionResult, ResolvedArtifact};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const MARKER: &str = "<!-- do_not_remove: published-with-gradle-metadata -->";

fn pom(artifact: &str, version: &str, marked: bool, deps: &[&str]) -> String {
    let marker = if marked { MARKER } else { "" };
    let deps: String = deps
        .iter()
        .map(|a| {
            format!(
                "<dependency><groupId>com.example</groupId><artifactId>{a}</artifactId>\
                 <version>{version}</version><scope>compile</scope></dependency>"
            )
        })
        .collect();
    format!(
        "<project>{marker}<modelVersion>4.0.0</modelVersion>\
         <groupId>com.example</groupId><artifactId>{artifact}</artifactId>\
         <version>{version}</version><dependencies>{deps}</dependencies></project>"
    )
}

fn redirecting_variant(name: &str, platform: &str, native: Option<&str>, to: &str) -> String {
    let native = native.map_or(String::new(), |t| {
        format!(r#", "org.jetbrains.kotlin.native.target": "{t}""#)
    });
    format!(
        r#"{{"name": "{name}",
            "attributes": {{"org.gradle.category": "library", "org.gradle.usage": "java-api",
                            "org.jetbrains.kotlin.platform.type": "{platform}"{native}}},
            "available-at": {{"url": "../x", "group": "com.example", "module": "{to}",
                              "version": "1.0.0"}}}}"#
    )
}

fn own_variant(name: &str, platform: &str, native: Option<&str>) -> String {
    let native = native.map_or(String::new(), |t| {
        format!(r#", "org.jetbrains.kotlin.native.target": "{t}""#)
    });
    format!(
        r#"{{"name": "{name}",
            "attributes": {{"org.gradle.category": "library", "org.gradle.usage": "java-api",
                            "org.jetbrains.kotlin.platform.type": "{platform}"{native}}},
            "files": [{{"name": "x.jar", "url": "x.jar"}}]}}"#
    )
}

fn module(component: &str, variants: &[String]) -> String {
    format!(
        r#"{{"formatVersion": "1.1",
            "component": {{"group": "com.example", "module": "{component}", "version": "1.0.0"}},
            "variants": [{}]}}"#,
        variants.join(", ")
    )
}

async fn serve(server: &MockServer, artifact: &str, extension: &str, body: String) {
    let layout = format!("/com/example/{artifact}/1.0.0/{artifact}-1.0.0.{extension}");
    Mock::given(method("GET"))
        .and(path(layout))
        .respond_with(ResponseTemplate::new(200).set_body_string(body))
        .mount(server)
        .await;
}

async fn serve_multiplatform(server: &MockServer) {
    serve(server, "lib", "pom", pom("lib", "1.0.0", true, &["lib-jvm"])).await;
    serve(
        server,
        "lib",
        "module",
        module(
            "lib",
            &[
                redirecting_variant("jvmApiElements-published", "jvm", None, "lib-jvm"),
                redirecting_variant("iosArm64ApiElements-published", "native", Some("ios_arm64"), "lib-ios"),
            ],
        ),
    )
    .await;

    serve(server, "lib-jvm", "pom", pom("lib-jvm", "1.0.0", true, &["leaf"])).await;
    serve(
        server,
        "lib-jvm",
        "module",
        module("lib", &[own_variant("jvmApiElements-published", "jvm", None)]),
    )
    .await;

    serve(server, "lib-ios", "pom", pom("lib-ios", "1.0.0", true, &["leaf"])).await;
    serve(
        server,
        "lib-ios",
        "module",
        module(
            "lib",
            &[own_variant(
                "iosArm64ApiElements-published",
                "native",
                Some("ios_arm64"),
            )],
        ),
    )
    .await;

    serve(server, "leaf", "pom", pom("leaf", "1.0.0", false, &[])).await;
}

async fn serve_jvm_only(server: &MockServer) {
    serve(server, "jvmonly", "pom", pom("jvmonly", "1.0.0", true, &[])).await;
    serve(
        server,
        "jvmonly",
        "module",
        module("jvmonly", &[own_variant("jvmApiElements", "jvm", None)]),
    )
    .await;

    serve(server, "plain", "pom", pom("plain", "1.0.0", false, &[])).await;
    serve(
        server,
        "plain",
        "module",
        module("plain", &[own_variant("jvmApiElements", "jvm", None)]),
    )
    .await;
}

async fn repository() -> MockServer {
    let server = MockServer::start().await;

    serve_multiplatform(&server).await;
    serve_jvm_only(&server).await;

    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    server
}

async fn resolve(server: &MockServer, manifest_body: &str) -> miette::Result<ResolutionResult> {
    let manifest = Manifest::parse_toml(&format!(
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nkotlin = \"2.3.0\"\n{manifest_body}"
    ))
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
        client: &client,
    })
    .await
}

const DECLARES_LIB: &str = "\n[dependencies]\nlib = \"com.example:lib:1.0.0\"\n";

fn names(result: &ResolutionResult) -> Vec<&str> {
    let mut names: Vec<&str> = result.artifacts.iter().map(|a| a.artifact.as_str()).collect();
    names.sort_unstable();
    names
}

fn artifact<'a>(result: &'a ResolutionResult, name: &str) -> &'a ResolvedArtifact {
    result
        .artifacts
        .iter()
        .find(|a| a.artifact == name)
        .unwrap_or_else(|| panic!("{name} is not in the resolution: {:?}", names(result)))
}

#[tokio::test]
async fn one_coordinate_resolves_to_the_platform_artifact_for_the_target() {
    let server = repository().await;

    let result = resolve(&server, DECLARES_LIB).await.expect("every file is served");

    assert_eq!(
        names(&result),
        vec!["leaf", "lib-jvm"],
        "the root module is a pointer, so what lands on the classpath is the JVM artifact it \
         points at and that artifact's own dependencies"
    );
}

#[tokio::test]
async fn the_lockfile_records_which_variant_named_the_coordinate() {
    let server = repository().await;

    let result = resolve(&server, DECLARES_LIB).await.expect("every file is served");

    assert_eq!(
        artifact(&result, "lib-jvm").variants.get("jvm").map(String::as_str),
        Some("jvmApiElements-published"),
        "no POM names this coordinate for the JVM target, so the choice is only reproducible \
         if the lockfile says which variant made it"
    );
    assert!(
        artifact(&result, "leaf").variants.is_empty(),
        "a coordinate reached through POMs alone has no variant selection to record"
    );
}

#[tokio::test]
async fn a_single_target_project_records_no_targets() {
    let server = repository().await;

    let result = resolve(&server, DECLARES_LIB).await.expect("every file is served");

    assert!(
        artifact(&result, "lib-jvm").targets.is_empty(),
        "every target the project has needs this jar, and empty is how the lockfile says so"
    );
}

#[tokio::test]
async fn each_target_gets_its_own_platform_artifact() {
    let server = repository().await;
    let two_targets = format!("\n[targets.jvm]\n\n[targets.ios-arm64]\n{DECLARES_LIB}");

    let result = resolve(&server, &two_targets).await.expect("every file is served");

    assert_eq!(
        names(&result),
        vec!["leaf", "lib-ios", "lib-jvm"],
        "one declaration, one artifact per platform: resolving from the POM alone would have \
         put the JVM jar in the iOS build"
    );
    assert_eq!(artifact(&result, "lib-jvm").targets, vec!["jvm"]);
    assert_eq!(artifact(&result, "lib-ios").targets, vec!["ios-arm64"]);
}

#[tokio::test]
async fn a_dependency_both_platforms_share_is_recorded_for_both() {
    let server = repository().await;
    let two_targets = format!("\n[targets.jvm]\n\n[targets.ios-arm64]\n{DECLARES_LIB}");

    let result = resolve(&server, &two_targets).await.expect("every file is served");

    assert_eq!(
        artifact(&result, "leaf").targets,
        vec!["ios-arm64", "jvm"],
        "nearest-wins keeps one entry per coordinate, and dropping the second path would under-\
         record which targets need the jar"
    );
}

#[tokio::test]
async fn a_coordinate_no_variant_fits_fails_naming_the_variants_there_are() {
    let server = repository().await;
    let ios_only = "\n[targets.ios-arm64]\n\n[dependencies]\njvmonly = \"com.example:jvmonly:1.0.0\"\n";

    let outcome = resolve(&server, ios_only).await;

    let Err(err) = outcome else {
        panic!("a JVM-only library cannot be compiled into an iOS binary");
    };
    let report = format!("{err:?}");
    assert!(
        report.contains("com.example:jvmonly:1.0.0") && report.contains("jvmApiElements"),
        "the failure has to name the coordinate and what it publishes: {report}"
    );
}

#[tokio::test]
async fn a_pom_that_claims_no_module_metadata_resolves_from_the_pom() {
    let server = repository().await;
    let declares_plain = "\n[dependencies]\nplain = \"com.example:plain:1.0.0\"\n";

    let result = resolve(&server, declares_plain).await.expect("every file is served");

    assert!(
        artifact(&result, "plain").variants.is_empty(),
        "`plain` publishes a `.module` file but its POM carries no marker, so resolution never \
         asks for it -- the same promise Gradle reads, and what keeps a POM-only graph to one \
         request per coordinate"
    );
}

#[tokio::test]
async fn a_platform_artifact_is_not_sent_back_to_the_root_it_belongs_to() {
    let server = repository().await;

    let result = resolve(&server, DECLARES_LIB).await.expect("every file is served");

    assert_eq!(
        artifact(&result, "lib-jvm").version,
        "1.0.0",
        "a per-platform `.module` names the root module as its component, so placing a variant          by that rather than by the coordinate asked for bounces the two forever"
    );
    assert!(
        !names(&result).contains(&"lib"),
        "and the root would reappear in the graph on the way back: {:?}",
        names(&result)
    );
}
