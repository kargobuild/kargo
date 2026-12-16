//! The `org.jetbrains.kotlin` artifacts have to resolve as one release.
//!
//! Nearest-wins settled `kotlin-stdlib` and `kotlin-reflect` independently, so
//! two direct dependencies disagreeing at the same depth left the two on
//! different versions. The build succeeded and the program died on startup
//! with a `ClassNotFoundException`, because `kotlin-reflect` 2.3.21 loads a
//! stdlib class 2.1.10 does not have.
//!
//! The repro from the ticket, as a fixture: a Ktor artifact asking for the
//! Kotlin release it was built against, and a coroutines artifact asking for
//! an older one. Both at depth 1, so first-seen used to win.
//!
//! Served entirely from wiremock, and `repos` is passed to the resolver
//! directly rather than through `build_repos`, so no part of this reaches a
//! real repository.

use kargo_core::lockfile::{LockedPackage, Lockfile};
use kargo_core::manifest::{Manifest, RepositoryEntry};
use kargo_maven::cache::LocalCache;
use kargo_maven::download::build_client;
use kargo_maven::repository::Repository;
use kargo_resolver::resolver::{self, Request, ResolutionResult};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// The compiler version the project pins, and so the version every
/// `org.jetbrains.kotlin` artifact has to land on.
const KOTLIN: &str = "2.3.0";

/// What the Ktor artifacts were built against: newer than the project's
/// compiler, which is the ordinary case and the one that used to win.
const KTOR_KOTLIN: &str = "2.3.21";

/// What coroutines asks for: older, and the version that used to be picked for
/// `kotlin-stdlib` while `kotlin-reflect` kept [`KTOR_KOTLIN`].
const COROUTINES_KOTLIN: &str = "2.1.10";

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

async fn serve(server: &MockServer, group: &str, artifact: &str, version: &str, deps: &[(&str, &str, &str)]) {
    let layout = format!(
        "/{}/{artifact}/{version}/{artifact}-{version}.pom",
        group.replace('.', "/")
    );
    Mock::given(method("GET"))
        .and(path(layout))
        .respond_with(ResponseTemplate::new(200).set_body_string(pom(group, artifact, version, deps)))
        .mount(server)
        .await;
}

/// The ticket's graph: Ktor and coroutines at depth 1, disagreeing about the
/// Kotlin release at depth 2.
async fn repository() -> MockServer {
    let server = MockServer::start().await;

    serve(
        &server,
        "io.ktor",
        "ktor-server-netty-jvm",
        "3.6.2",
        &[
            ("org.jetbrains.kotlin", "kotlin-stdlib", KTOR_KOTLIN),
            ("org.jetbrains.kotlin", "kotlin-reflect", KTOR_KOTLIN),
        ],
    )
    .await;
    serve(
        &server,
        "org.jetbrains.kotlinx",
        "kotlinx-coroutines-core-jvm",
        "1.11.0",
        &[("org.jetbrains.kotlin", "kotlin-stdlib", COROUTINES_KOTLIN)],
    )
    .await;

    // Every Kotlin release the walk might settle on, so a resolution is never
    // judged by which POMs happen to be absent.
    for version in [KOTLIN, KTOR_KOTLIN, COROUTINES_KOTLIN, "2.1.20"] {
        serve(&server, "org.jetbrains.kotlin", "kotlin-stdlib", version, &[]).await;
        serve(&server, "org.jetbrains.kotlin", "kotlin-reflect", version, &[]).await;
    }

    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    server
}

const BOTH_DIRECT: &str = "\n[dependencies]\n\
     ktor-server-netty = \"io.ktor:ktor-server-netty-jvm:3.6.2\"\n\
     kotlinx-coroutines-core = \"org.jetbrains.kotlinx:kotlinx-coroutines-core-jvm:1.11.0\"\n";

async fn resolve(server: &MockServer, dependencies: &str, lockfile: Option<&Lockfile>) -> ResolutionResult {
    let manifest = Manifest::parse_toml(&format!(
        "[package]\nname = \"ktor-sample\"\nversion = \"0.1.0\"\nkotlin = \"{KOTLIN}\"\n{dependencies}"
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
        lockfile,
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
        .unwrap_or_else(|| {
            panic!(
                "{artifact} is not in the resolution: {:?}",
                result.artifacts.iter().map(|a| &a.artifact).collect::<Vec<_>>()
            )
        })
        .version
        .clone()
}

/// The bug, as the ticket reported it.
#[tokio::test]
async fn the_kotlin_artifacts_resolve_as_one_release() {
    let server = repository().await;

    let result = resolve(&server, BOTH_DIRECT, None).await;

    let stdlib = version_of(&result, "kotlin-stdlib");
    let reflect = version_of(&result, "kotlin-reflect");
    assert_eq!(
        stdlib, reflect,
        "the two ship as one release and read each other's internals; split, the program dies \
         at startup rather than failing the build"
    );
    assert_eq!(
        stdlib, KOTLIN,
        "and the release they land on is the compiler's, which already put its own stdlib on \
         the classpath"
    );
}

/// Before the fix this was the failing half: `kotlin-stdlib` took whichever
/// version it met first at depth 2, independently of `kotlin-reflect`.
#[tokio::test]
async fn the_older_request_no_longer_decides_the_stdlib_on_its_own() {
    let server = repository().await;

    let result = resolve(&server, BOTH_DIRECT, None).await;

    assert_ne!(
        version_of(&result, "kotlin-stdlib"),
        COROUTINES_KOTLIN,
        "an older request at equal depth must not decide the stdlib alone"
    );
}

#[tokio::test]
async fn the_alignment_says_why_in_the_conflict_report() {
    let server = repository().await;

    let result = resolve(&server, BOTH_DIRECT, None).await;

    let aligned: Vec<&kargo_resolver::conflict::Conflict> = result
        .conflicts
        .conflicts
        .iter()
        .filter(|c| c.group == "org.jetbrains.kotlin")
        .collect();

    assert!(
        !aligned.is_empty(),
        "overriding a version the POM asked for is exactly what `kargo tree --conflicts` is \
         for, and the alignment erases itself otherwise: {:?}",
        result.conflicts.conflicts
    );
    assert!(
        aligned.iter().all(|c| c.reason == "aligned to package.kotlin"),
        "a reader has to be able to tell this from a lockfile pin: {aligned:?}"
    );
    assert!(
        aligned.iter().any(|c| c.resolved == KOTLIN),
        "and the report names the version that won: {aligned:?}"
    );
}

/// The workaround the ticket documents: declaring the artifacts directly puts
/// them at depth 1. That is a user overriding this rule on purpose, so it has
/// to keep working.
#[tokio::test]
async fn a_directly_declared_kotlin_artifact_keeps_the_version_the_manifest_gave_it() {
    let server = repository().await;
    let dependencies = format!("{BOTH_DIRECT}kotlin-stdlib = \"org.jetbrains.kotlin:kotlin-stdlib:2.1.20\"\n");

    let result = resolve(&server, &dependencies, None).await;

    assert_eq!(
        version_of(&result, "kotlin-stdlib"),
        "2.1.20",
        "the manifest is the authority over the alignment, not the other way round"
    );
}

/// `org.jetbrains.kotlinx` is released on its own schedule. Aligning it would
/// be a second bug wearing the first one's clothes.
#[tokio::test]
async fn the_kotlinx_artifacts_are_left_alone() {
    let server = repository().await;

    let result = resolve(&server, BOTH_DIRECT, None).await;

    assert_eq!(
        version_of(&result, "kotlinx-coroutines-core-jvm"),
        "1.11.0",
        "coroutines and serialization version independently of the compiler"
    );
}

/// A lockfile written before this rule existed recorded the split versions.
/// Honouring it would reproduce the crash faithfully, which is not what
/// reproducibility is for.
#[tokio::test]
async fn a_lockfile_that_recorded_the_split_is_corrected_rather_than_honoured() {
    let server = repository().await;
    let lockfile = Lockfile {
        targets: Vec::new(),
        package: vec![
            locked("org.jetbrains.kotlin", "kotlin-stdlib", COROUTINES_KOTLIN),
            locked("org.jetbrains.kotlin", "kotlin-reflect", KTOR_KOTLIN),
        ],
    };

    let result = resolve(&server, BOTH_DIRECT, Some(&lockfile)).await;

    assert_eq!(
        version_of(&result, "kotlin-stdlib"),
        KOTLIN,
        "the pin recorded the bug, so reproducing it is the wrong answer"
    );
    assert_eq!(
        version_of(&result, "kotlin-reflect"),
        KOTLIN,
        "and both halves move, or the correction is no correction"
    );
}

fn locked(group: &str, artifact: &str, version: &str) -> LockedPackage {
    LockedPackage {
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
    }
}
