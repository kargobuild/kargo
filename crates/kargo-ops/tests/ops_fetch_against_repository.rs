//! `kargo fetch` end to end against a mock Maven repository.
//!
//! Resolution, download, cache population and lockfile writing are one chain,
//! and every link needed a repository. The pure helpers are covered in
//! `ops_fetch.rs`; this covers the chain.
//!
//! `build_repos` appends the real Maven Central unless the manifest already
//! names a URL containing `repo.maven.apache.org`, and a 404 from one
//! repository means "try the next one" rather than "give up". A catch-all
//! 404 on the mock is therefore not enough on its own: a lookup that misses
//! would fall through to the network and, sooner or later, a 429. Each
//! project here declares a second repository whose URL carries that
//! substring and still points at the mock, so the real Central is never in
//! the list.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use kargo_core::lockfile::Lockfile;
use kargo_ops::ops_fetch::{fetch, verify_checksums, FetchOptions, Scope};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn pom_xml(group: &str, artifact: &str, version: &str, deps: &str) -> String {
    format!(
        r#"<project>
  <modelVersion>4.0.0</modelVersion>
  <groupId>{group}</groupId>
  <artifactId>{artifact}</artifactId>
  <version>{version}</version>
  <packaging>jar</packaging>
  <dependencies>{deps}</dependencies>
</project>"#
    )
}

fn dep_xml(group: &str, artifact: &str, version: &str) -> String {
    format!(
        "<dependency><groupId>{group}</groupId><artifactId>{artifact}</artifactId>\
         <version>{version}</version><scope>compile</scope></dependency>"
    )
}

/// Serve the POM and JAR for one coordinate at the standard Maven layout.
async fn serve_artifact(server: &MockServer, group: &str, artifact: &str, version: &str, deps: &str, jar: &[u8]) {
    let dir = format!("/{}/{artifact}/{version}", group.replace('.', "/"));

    Mock::given(method("GET"))
        .and(path(format!("{dir}/{artifact}-{version}.pom")))
        .respond_with(ResponseTemplate::new(200).set_body_string(pom_xml(group, artifact, version, deps)))
        .mount(server)
        .await;

    Mock::given(method("GET"))
        .and(path(format!("{dir}/{artifact}-{version}.jar")))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(jar.to_vec()))
        .mount(server)
        .await;
}

/// Mounted last, so anything the specific mocks above do not serve is absent.
/// Absent means "not in this repository", which is why the manifest also has to
/// keep the real Central out of the repository list.
async fn serve_rest_as_missing(server: &MockServer) {
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(404))
        .mount(server)
        .await;
}

fn project(dir: &Path, repo_url: &str, body: &str) {
    std::fs::write(
        dir.join("Kargo.toml"),
        format!(
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nkotlin = \"2.3.0\"\n\n\
             [repositories]\nmock = \"{repo_url}\"\n\
             central = \"{repo_url}/repo.maven.apache.org/maven2\"\n{body}"
        ),
    )
    .expect("the temp file is writable");
}

fn lockfile(dir: &Path) -> Lockfile {
    Lockfile::from_path(&dir.join("Kargo.lock")).expect("fetch should have written a lockfile")
}

/// Where a fetched jar lands: the store, which is machine-wide rather than a
/// directory under the project.
fn cached_jar(group: &str, artifact: &str, version: &str) -> std::path::PathBuf {
    kargo_maven::cache::shared_store()
        .join(group.replace('.', "/"))
        .join(artifact)
        .join(version)
        .join(format!("{artifact}-{version}.jar"))
}

/// Relocate the artifact store, once, into this target's temporary directory.
///
/// Every test here has to call it before it fetches, because the store is
/// machine-wide and the default one is the developer's own: these tests would
/// read and write the cache their machine builds against.
///
/// Relocating it once per process rather than once per test is the whole
/// point. `KARGO_HOME` belongs to the process, so a store per test means
/// writing the variable while another test is reading it -- which is what a
/// lock around these tests was papering over, at the cost of running them one
/// at a time and of every new test having to remember to take it. What keeps
/// them out of each other's way instead is that each one names a coordinate of
/// its own, below: a jar another test downloaded cannot answer for the one
/// this test is asking about.
fn store() -> &'static Path {
    static STORE: OnceLock<PathBuf> = OnceLock::new();
    STORE.get_or_init(|| {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("fetch-store");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the target directory is writable");
        std::env::set_var("KARGO_HOME", &dir);
        dir
    })
}

/// A plain `kargo fetch`: the whole graph, quietly.
fn all() -> FetchOptions {
    FetchOptions::default()
}

/// The same, under `-v`, which is what makes a fetch name the coordinates no
/// repository served.
fn verbose() -> FetchOptions {
    FetchOptions {
        verbose: true,
        ..FetchOptions::default()
    }
}

/// A fetch narrowed to one half of the graph.
fn narrowed(scope: Scope) -> FetchOptions {
    FetchOptions { verbose: false, scope }
}

const JAR: &[u8] = b"PK\x03\x04 pretend this is a jar";

#[tokio::test]
async fn a_declared_dependency_is_downloaded_cached_and_locked() {
    store();
    let server = MockServer::start().await;
    serve_artifact(&server, "com.example", "declared", "1.0.0", "", JAR).await;
    serve_rest_as_missing(&server).await;

    let tmp = tempfile::tempdir().expect("a temp dir is available");
    project(
        tmp.path(),
        &server.uri(),
        "\n[dependencies]\ndeclared = \"com.example:declared:1.0.0\"\n",
    );

    fetch(tmp.path(), &all())
        .await
        .expect("a reachable repository serving the coordinate");

    assert!(
        cached_jar("com.example", "declared", "1.0.0").is_file(),
        "the JAR lands in the store, which is what the compiler reads"
    );

    let lock = lockfile(tmp.path());
    let pkg = lock
        .package
        .iter()
        .find(|p| p.name == "declared")
        .expect("the dependency is locked");
    assert_eq!(pkg.group, "com.example");
    assert_eq!(pkg.version, "1.0.0");
    assert!(
        pkg.checksum.as_deref().is_some_and(|c| c.len() == 64),
        "a locked package carries the sha256 of what was downloaded: {:?}",
        pkg.checksum
    );
}

#[tokio::test]
async fn a_transitive_dependency_is_resolved_and_locked_too() {
    store();
    let server = MockServer::start().await;
    serve_artifact(
        &server,
        "com.example",
        "importer",
        "1.0.0",
        &dep_xml("com.example", "imported", "2.0.0"),
        JAR,
    )
    .await;
    serve_artifact(&server, "com.example", "imported", "2.0.0", "", JAR).await;
    serve_rest_as_missing(&server).await;

    let tmp = tempfile::tempdir().expect("a temp dir is available");
    project(
        tmp.path(),
        &server.uri(),
        "\n[dependencies]\nimporter = \"com.example:importer:1.0.0\"\n",
    );

    fetch(tmp.path(), &all()).await.expect("both coordinates are served");

    let lock = lockfile(tmp.path());
    let names: Vec<&str> = lock.package.iter().map(|p| p.name.as_str()).collect();
    assert!(
        names.contains(&"importer") && names.contains(&"imported"),
        "a dependency of a dependency still has to be downloaded and locked: {names:?}"
    );
    assert!(
        cached_jar("com.example", "imported", "2.0.0").is_file(),
        "the transitive JAR is needed on the classpath as much as the direct one"
    );
}

#[tokio::test]
async fn a_second_fetch_uses_the_cache_instead_of_downloading_again() {
    store();
    let server = MockServer::start().await;
    serve_artifact(&server, "com.example", "fetched-twice", "1.0.0", "", JAR).await;
    serve_rest_as_missing(&server).await;

    let tmp = tempfile::tempdir().expect("a temp dir is available");
    project(
        tmp.path(),
        &server.uri(),
        "\n[dependencies]\nfetched-twice = \"com.example:fetched-twice:1.0.0\"\n",
    );

    fetch(tmp.path(), &all()).await.expect("the first fetch");
    let first = lockfile(tmp.path());

    fetch(tmp.path(), &verbose())
        .await
        .expect("the second fetch finds everything cached");
    let second = lockfile(tmp.path());

    assert_eq!(
        first.package.len(),
        second.package.len(),
        "re-fetching an unchanged project must not change what is locked"
    );
    assert_eq!(
        first.package.first().and_then(|p| p.checksum.clone()),
        second.package.first().and_then(|p| p.checksum.clone()),
        "the checksum of a cached JAR is recomputed, and has to agree"
    );
}

#[tokio::test]
async fn a_fetch_over_a_corrupted_cache_replaces_the_jar() {
    store();
    let server = MockServer::start().await;
    serve_artifact(&server, "com.example", "tampered-with", "1.0.0", "", JAR).await;
    serve_rest_as_missing(&server).await;

    let tmp = tempfile::tempdir().expect("a temp dir is available");
    project(
        tmp.path(),
        &server.uri(),
        "\n[dependencies]\ntampered-with = \"com.example:tampered-with:1.0.0\"\n",
    );
    fetch(tmp.path(), &all()).await.expect("the first fetch");

    // Tamper with the cached JAR, leaving the lockfile's checksum in place.
    let jar = cached_jar("com.example", "tampered-with", "1.0.0");
    std::fs::write(&jar, b"tampered").expect("the cached file is writable");

    fetch(tmp.path(), &verbose())
        .await
        .expect("a cache that disagrees with the lockfile is repaired, not fatal");

    verify_checksums(tmp.path()).expect("after re-fetching, the cache and the lockfile agree again");
}

/// A JAR that is absent from every repository is a warning, not an error:
/// BOMs and parent POMs are published without one, and failing the fetch would
/// make them unusable. The cost is that a typo in a coordinate is only visible
/// under `-v`, and then at compile time.
#[tokio::test]
async fn a_dependency_with_no_jar_anywhere_is_locked_without_a_checksum() {
    store();
    let server = MockServer::start().await;
    serve_rest_as_missing(&server).await;

    let tmp = tempfile::tempdir().expect("a temp dir is available");
    project(
        tmp.path(),
        &server.uri(),
        "\n[dependencies]\nnowhere = \"com.example:nowhere:1.0.0\"\n",
    );

    fetch(tmp.path(), &verbose())
        .await
        .expect("a POM-only artifact must not fail the fetch");

    assert!(
        !cached_jar("com.example", "nowhere", "1.0.0").exists(),
        "nothing was served, so nothing should have been cached"
    );
    let lock = lockfile(tmp.path());
    let pkg = lock
        .package
        .iter()
        .find(|p| p.name == "nowhere")
        .expect("the declared coordinate is still locked");
    assert_eq!(
        pkg.checksum, None,
        "with no JAR there is nothing to hash, and a checksum here would be a lie"
    );
}

#[tokio::test]
async fn a_project_with_no_dependencies_writes_an_empty_lockfile() {
    store();
    let server = MockServer::start().await;
    serve_rest_as_missing(&server).await;

    let tmp = tempfile::tempdir().expect("a temp dir is available");
    project(tmp.path(), &server.uri(), "");

    fetch(tmp.path(), &all())
        .await
        .expect("a project with nothing to fetch still succeeds");

    assert!(
        lockfile(tmp.path()).package.is_empty(),
        "an empty lockfile is still a lockfile, and its absence would re-resolve"
    );
}

#[tokio::test]
async fn a_dev_dependency_is_fetched_as_well() {
    store();
    let server = MockServer::start().await;
    serve_artifact(&server, "junit", "junit", "4.13.2", "", JAR).await;
    serve_rest_as_missing(&server).await;

    let tmp = tempfile::tempdir().expect("a temp dir is available");
    project(
        tmp.path(),
        &server.uri(),
        "\n[dev-dependencies]\njunit = \"junit:junit:4.13.2\"\n",
    );

    fetch(tmp.path(), &all())
        .await
        .expect("the test classpath needs its dependencies too");

    assert!(cached_jar("junit", "junit", "4.13.2").is_file());
}

/// Two coordinates, one per section, so one fetch can be asked for half of
/// them.
fn prod_and_dev(dir: &Path, repo_url: &str, prefix: &str) {
    project(
        dir,
        repo_url,
        &format!(
            "\n[dependencies]\n{prefix}-prod = \"com.example:{prefix}-prod:1.0.0\"\n\
             \n[dev-dependencies]\n{prefix}-dev = \"com.example:{prefix}-dev:1.0.0\"\n"
        ),
    );
}

async fn serve_prod_and_dev(server: &MockServer, prefix: &str) {
    serve_artifact(server, "com.example", &format!("{prefix}-prod"), "1.0.0", "", JAR).await;
    serve_artifact(server, "com.example", &format!("{prefix}-dev"), "1.0.0", "", JAR).await;
    serve_rest_as_missing(server).await;
}

/// `--skip-dev` narrows what is downloaded and nothing else. A release image
/// layer has no classpath to put a test jar on, and used to download the whole
/// test graph anyway.
#[tokio::test]
async fn skip_dev_downloads_the_production_half_and_locks_both() {
    store();
    let server = MockServer::start().await;
    serve_prod_and_dev(&server, "skipdev").await;

    let tmp = tempfile::tempdir().expect("a temp dir is available");
    prod_and_dev(tmp.path(), &server.uri(), "skipdev");

    fetch(tmp.path(), &narrowed(Scope::SkipDev))
        .await
        .expect("a narrowed fetch is still a fetch");

    assert!(
        cached_jar("com.example", "skipdev-prod", "1.0.0").is_file(),
        "the build's own dependencies are exactly what --skip-dev keeps"
    );
    assert!(
        !cached_jar("com.example", "skipdev-dev", "1.0.0").exists(),
        "the dev-dependency is what --skip-dev is for not downloading"
    );

    let lock = lockfile(tmp.path());
    let names: Vec<&str> = lock.package.iter().map(|p| p.name.as_str()).collect();
    assert!(
        names.contains(&"skipdev-prod") && names.contains(&"skipdev-dev"),
        "a partial fetch must never write a partial lockfile: {names:?}"
    );
}

/// The other half of the pair, for the test stage of a layered build.
#[tokio::test]
async fn dev_only_downloads_the_dev_half_and_locks_both() {
    store();
    let server = MockServer::start().await;
    serve_prod_and_dev(&server, "devonly").await;

    let tmp = tempfile::tempdir().expect("a temp dir is available");
    prod_and_dev(tmp.path(), &server.uri(), "devonly");

    fetch(tmp.path(), &narrowed(Scope::DevOnly))
        .await
        .expect("a narrowed fetch is still a fetch");

    assert!(
        cached_jar("com.example", "devonly-dev", "1.0.0").is_file(),
        "the test stage is what --dev-only fills the cache for"
    );
    assert!(
        !cached_jar("com.example", "devonly-prod", "1.0.0").exists(),
        "the layer below already has the production jars, so they are not re-downloaded"
    );

    let lock = lockfile(tmp.path());
    let names: Vec<&str> = lock.package.iter().map(|p| p.name.as_str()).collect();
    assert!(
        names.contains(&"devonly-prod") && names.contains(&"devonly-dev"),
        "a partial fetch must never write a partial lockfile: {names:?}"
    );
}

/// The invariant that makes the two flags safe to reach for: run a full fetch,
/// drop the dev jar from the cache, re-fetch with `--skip-dev`, and the
/// lockfile is the same bytes. The graph is resolved whole either way, so what
/// the narrowed run did not download is carried forward rather than blanked.
#[tokio::test]
async fn a_narrowed_fetch_leaves_the_lockfile_a_full_one_wrote_untouched() {
    store();
    let server = MockServer::start().await;
    serve_prod_and_dev(&server, "identical").await;

    let tmp = tempfile::tempdir().expect("a temp dir is available");
    prod_and_dev(tmp.path(), &server.uri(), "identical");
    let lock_path = tmp.path().join("Kargo.lock");

    fetch(tmp.path(), &all()).await.expect("the full fetch");
    let after_full = std::fs::read_to_string(&lock_path).expect("the lockfile is readable");

    std::fs::remove_file(cached_jar("com.example", "identical-dev", "1.0.0"))
        .expect("the cached dev jar is this test's to delete");

    fetch(tmp.path(), &narrowed(Scope::SkipDev))
        .await
        .expect("the narrowed fetch");

    assert_eq!(
        std::fs::read_to_string(&lock_path).expect("the lockfile is readable"),
        after_full,
        "--skip-dev narrows the downloads, so the checksum of a jar it chose not \
         to fetch has to survive from the lockfile it started from"
    );
    assert!(
        !cached_jar("com.example", "identical-dev", "1.0.0").exists(),
        "and the jar itself stays absent, which is the point of the flag"
    );
}

/// The coordinate here is this test's alone, and that is load-bearing: a 5xx
/// is only fatal while nothing has the jar on disk, so a coordinate another
/// test downloads would let this one pass out of the store and assert nothing.
#[tokio::test]
async fn a_repository_that_is_down_fails_the_fetch() {
    store();
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;

    let tmp = tempfile::tempdir().expect("a temp dir is available");
    project(
        tmp.path(),
        &server.uri(),
        "\n[dependencies]\nunreachable = \"com.example:unreachable:1.0.0\"\n",
    );

    assert!(
        fetch(tmp.path(), &all()).await.is_err(),
        "a 5xx from the only repository is not a resolvable project"
    );
}

#[tokio::test]
async fn a_missing_manifest_is_an_error() {
    store();
    let tmp = tempfile::tempdir().expect("a temp dir is available");

    assert!(fetch(tmp.path(), &all()).await.is_err(), "there is nothing to fetch");
}

/// Guards the premise every test in this file rests on. If the manifest stops
/// suppressing the real Maven Central, these tests start reaching the network
/// and fail on someone else's rate limit rather than on a change here.
#[test]
fn the_test_project_never_resolves_against_the_real_maven_central() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    project(tmp.path(), "http://127.0.0.1:1", "");

    let manifest = kargo_core::manifest::Manifest::from_path(&tmp.path().join("Kargo.toml")).unwrap();
    let repos = kargo_resolver::resolver::build_repos(&manifest);

    assert!(
        repos.iter().all(|r| r.url.starts_with("http://127.0.0.1:")),
        "every repository has to point at the mock: {:?}",
        repos.iter().map(|r| r.url.clone()).collect::<Vec<_>>()
    );
}

/// The lockfile's `source` was once `repos.first()` for every package, whoever
/// served it. Wrong for everything behind a secondary repository, and silently
/// plausible, because it always named a repository the project does use. Two
/// repositories where only the second has the jar is the case that tells them
/// apart.
#[tokio::test]
async fn the_lockfile_names_the_repository_that_served_the_jar() {
    store();
    let empty = MockServer::start().await;
    serve_rest_as_missing(&empty).await;

    let serving = MockServer::start().await;
    serve_artifact(&serving, "com.example", "served-by-the-second", "1.0.0", "", JAR).await;
    serve_rest_as_missing(&serving).await;

    let tmp = tempfile::tempdir().expect("a temp dir is available");
    std::fs::write(
        tmp.path().join("Kargo.toml"),
        format!(
            "[package]\nname = \"svc\"\nversion = \"0.1.0\"\nkotlin = \"2.3.0\"\n\n\
             [repositories]\nfirst = \"{}\"\nsecond = \"{}\"\n\
             central = \"{}/repo.maven.apache.org\"\n\n\
             [dependencies]\nserved-by-the-second = \"com.example:served-by-the-second:1.0.0\"\n",
            empty.uri(),
            serving.uri(),
            empty.uri(),
        ),
    )
    .expect("the temp dir is writable");

    fetch(tmp.path(), &all()).await.expect("the second repository has it");

    let lockfile = Lockfile::from_path(&tmp.path().join("Kargo.lock")).expect("a lockfile was written");
    let locked = lockfile
        .package
        .iter()
        .find(|p| p.name == "served-by-the-second")
        .expect("the dependency is locked");

    assert_eq!(
        locked.source.as_deref(),
        Some(serving.uri().as_str()),
        "the field reads as provenance, so it has to name the repository that \
         actually answered, not the first one configured"
    );
}

/// A POM that resolves and a jar that is throttled, so the rate limit lands on
/// the download rather than on resolution.
async fn serve_pom_and_throttle_the_jar(server: &MockServer, group: &str, artifact: &str, version: &str) {
    let dir = format!("/{}/{artifact}/{version}", group.replace('.', "/"));

    Mock::given(method("GET"))
        .and(path(format!("{dir}/{artifact}-{version}.pom")))
        .respond_with(ResponseTemplate::new(200).set_body_string(pom_xml(group, artifact, version, "")))
        .mount(server)
        .await;

    // `Retry-After: 0` so the three attempts take no wall-clock time; the
    // header is honoured as given, which is what makes this testable at all.
    Mock::given(method("GET"))
        .and(path(format!("{dir}/{artifact}-{version}.jar")))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "0"))
        .mount(server)
        .await;
}

#[tokio::test]
async fn a_coordinate_every_repository_throttles_says_so() {
    store();
    let server = MockServer::start().await;
    serve_pom_and_throttle_the_jar(&server, "com.example", "throttled", "1.0.0").await;
    serve_rest_as_missing(&server).await;

    let tmp = tempfile::tempdir().expect("a temp dir is available");
    project(
        tmp.path(),
        &server.uri(),
        "\n[dependencies]\nthrottled = \"com.example:throttled:1.0.0\"\n",
    );

    let err = fetch(tmp.path(), &all())
        .await
        .expect_err("a jar no repository will serve is a failed fetch");

    assert_eq!(
        err.code().map(|code| code.to_string()).as_deref(),
        Some("kargo::rate_limited"),
        "a throttled fetch used to arrive as a connection problem, whose help is to check the \
         proxy: {err:?}"
    );
}
