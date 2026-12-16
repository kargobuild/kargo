//! A compile path's artifact must not stay test-scoped because a nearer test
//! path reached it first. Spring Boot's shape: `starter-test` depends on
//! `spring-core` directly, nearer than `starter-web -> starter -> spring-core`.
//! Served from wiremock, so nothing here reaches a real repository.

use kargo_core::manifest::{Manifest, RepositoryEntry};
use kargo_maven::cache::LocalCache;
use kargo_maven::download::build_client;
use kargo_maven::repository::Repository;
use kargo_resolver::resolver::{self, Request, ResolutionResult};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn pom(group: &str, artifact: &str, version: &str, deps: &[(&str, &str, &str)]) -> String {
    let deps: String = deps
        .iter()
        .map(|(g, a, v)| {
            format!(
                "<dependency><groupId>{g}</groupId><artifactId>{a}</artifactId>\
                 <version>{v}</version><scope>compile</scope></dependency>"
            )
        })
        .collect();
    format!(
        "<project><modelVersion>4.0.0</modelVersion>\
         <groupId>{group}</groupId><artifactId>{artifact}</artifactId>\
         <version>{version}</version><packaging>jar</packaging>\
         <dependencies>{deps}</dependencies></project>"
    )
}

async fn serve(server: &MockServer, artifact: &str, version: &str, deps: &[(&str, &str, &str)]) {
    let layout = format!("/org/example/{artifact}/{version}/{artifact}-{version}.pom");
    Mock::given(method("GET"))
        .and(path(layout))
        .respond_with(ResponseTemplate::new(200).set_body_string(pom("org.example", artifact, version, deps)))
        .mount(server)
        .await;
}

/// `core` at depth 2 through the test starter, depth 3 through the web one, and
/// at a different version down each path with a different child under each.
async fn repository() -> MockServer {
    let server = MockServer::start().await;

    serve(
        &server,
        "web-starter",
        "1.0",
        &[("org.example", "starter", "1.0"), ("org.example", "proc", "1.0")],
    )
    .await;
    serve(&server, "starter", "1.0", &[("org.example", "core", "2.0")]).await;
    serve(&server, "test-starter", "1.0", &[("org.example", "core", "1.0")]).await;
    serve(&server, "core", "1.0", &[("org.example", "jcl", "1.0")]).await;
    serve(&server, "core", "2.0", &[("org.example", "unreached", "1.0")]).await;
    serve(&server, "jcl", "1.0", &[]).await;
    serve(&server, "unreached", "1.0", &[]).await;
    serve(&server, "proc", "1.0", &[]).await;

    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    server
}

async fn resolve(server: &MockServer, dependencies: &str) -> ResolutionResult {
    let manifest = Manifest::parse_toml(&format!(
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nkotlin = \"2.4.21\"\n{dependencies}"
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
        pin_versions: true,
        client: &client,
    })
    .await
    .expect("every coordinate in the fixture is served")
}

fn version_of(result: &ResolutionResult, artifact: &str) -> String {
    result
        .artifacts
        .iter()
        .find(|a| a.artifact == artifact)
        .map(|a| a.version.clone())
        .unwrap_or_else(|| panic!("{artifact} is missing from the resolution"))
}

/// The scopes the lockfile would record for the artifact.
fn scopes_of(result: &ResolutionResult, artifact: &str) -> Vec<String> {
    let found = result
        .artifacts
        .iter()
        .find(|a| a.artifact == artifact)
        .unwrap_or_else(|| panic!("{artifact} is missing from the resolution"));
    found.scope.all().into_iter().map(ToString::to_string).collect()
}

const BOTH: &str = "\n[dependencies]\n\
     web-starter = \"org.example:web-starter:1.0\"\n\
     \n[dev-dependencies]\n\
     test-starter = \"org.example:test-starter:1.0\"\n\
     \n[ksp]\n\
     proc = \"org.example:proc:1.0\"\n";

#[tokio::test]
async fn a_nearer_test_path_does_not_take_an_artifact_off_the_compile_classpath() {
    let server = repository().await;

    let result = resolve(&server, BOTH).await;

    assert_eq!(
        scopes_of(&result, "core"),
        vec!["compile".to_string()],
        "the web starter needs it to run, so a test path reaching it first cannot demote it"
    );
}

#[tokio::test]
async fn widening_an_artifact_widens_what_it_brought_with_it() {
    let server = repository().await;

    let result = resolve(&server, BOTH).await;

    assert_eq!(
        scopes_of(&result, "jcl"),
        vec!["compile".to_string()],
        "a subtree is only as broad as the path that placed it, so widening has to reach it"
    );
}

#[tokio::test]
async fn an_artifact_only_a_test_path_reaches_stays_test_scoped() {
    let server = repository().await;

    let result = resolve(&server, BOTH).await;

    assert_eq!(
        scopes_of(&result, "test-starter"),
        vec!["test".to_string()],
        "widening must not put every test dependency on the compile classpath"
    );
}

#[tokio::test]
async fn the_nearest_version_still_decides() {
    let server = repository().await;

    let result = resolve(&server, BOTH).await;

    assert_eq!(
        version_of(&result, "core"),
        "1.0",
        "the test path is nearer, so widening its scope must not move its version"
    );
    assert_eq!(
        result.artifacts.iter().filter(|a| a.artifact == "core").count(),
        1,
        "widening reuses the node the nearer path placed rather than adding a second"
    );
}

#[tokio::test]
async fn the_subtree_replayed_is_the_one_the_chosen_version_declares() {
    let server = repository().await;

    let result = resolve(&server, BOTH).await;

    assert_eq!(
        scopes_of(&result, "jcl"),
        vec!["compile".to_string()],
        "jcl is what core 1.0 depends on, and 1.0 is the version that won"
    );
    assert!(
        !result.artifacts.iter().any(|a| a.artifact == "unreached"),
        "core 2.0 lost, so replaying the widened subtree must not walk its POM"
    );
}

/// `proc` is declared under `[ksp]` and the web starter depends on it to
/// compile. Both are true at once, and one scope per package kept whichever
/// arrived first: either the processor path lost it or the compile classpath
/// did.
#[tokio::test]
async fn a_processor_the_code_also_compiles_against_keeps_both_scopes() {
    let server = repository().await;

    let result = resolve(&server, BOTH).await;
    let scopes = scopes_of(&result, "proc");

    assert!(
        scopes.contains(&"ksp".to_string()) && scopes.contains(&"compile".to_string()),
        "a processor jar the code compiles against belongs on both paths: {scopes:?}"
    );
}

/// A library one target compiles against and another only tests with: one
/// scope list for the coordinate answered for both at once, putting a test-only
/// jar on a classpath that target never asked for it on.
#[tokio::test]
async fn a_scope_one_target_has_does_not_follow_the_others() {
    let server = repository().await;
    let split = "
[targets.jvm]

[targets.ios-arm64]

[dev-dependencies]
core = \"org.example:core:1.0\"

[target.jvm.dependencies]
core = \"org.example:core:1.0\"
";

    let result = resolve(&server, split).await;
    let core = result
        .artifacts
        .iter()
        .find(|a| a.artifact == "core")
        .expect("core is declared twice over");

    assert_eq!(
        core.scope.for_target("jvm"),
        vec!["compile"],
        "the JVM declared it as a dependency: {:?}",
        core.scope
    );
    assert_eq!(
        core.scope.for_target("ios-arm64"),
        vec!["test"],
        "iOS asked for it to test with, and nothing else reached it there: {:?}",
        core.scope
    );
}

/// Nothing widens one scope into another: a processor is on the compile
/// classpath only because something declared it as a dependency.
#[tokio::test]
async fn a_processor_nothing_compiles_against_stays_off_the_compile_classpath() {
    let server = repository().await;
    let ksp_only = "
[ksp]
proc = \"org.example:proc:1.0\"
";

    let result = resolve(&server, ksp_only).await;

    assert_eq!(
        scopes_of(&result, "proc"),
        vec!["ksp".to_string()],
        "nothing declared it as a dependency, so nothing puts it on a classpath"
    );
}
