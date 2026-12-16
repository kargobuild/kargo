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

fn module_at(component: &str, version: &str, variants: &[String]) -> String {
    format!(
        r#"{{"formatVersion": "1.1",
            "component": {{"group": "com.example", "module": "{component}", "version": "{version}"}},
            "variants": [{}]}}"#,
        variants.join(", ")
    )
}

fn module(component: &str, variants: &[String]) -> String {
    module_at(component, "1.0.0", variants)
}

fn pom_at(artifact: &str, version: &str, marked: bool) -> String {
    pom(artifact, version, marked, &[])
}

async fn serve_at(server: &MockServer, artifact: &str, version: &str, extension: &str, body: String) {
    let layout = format!("/com/example/{artifact}/{version}/{artifact}-{version}.{extension}");
    Mock::given(method("GET"))
        .and(path(layout))
        .respond_with(ResponseTemplate::new(200).set_body_string(body))
        .mount(server)
        .await;
}

async fn serve(server: &MockServer, artifact: &str, extension: &str, body: String) {
    serve_at(server, artifact, "1.0.0", extension, body).await;
}

// `nearer` is declared directly at 1.0.0 and asked for again at 2.0.0 by a
// transitive POM. Only the 2.0.0 metadata is unusable to a JVM build, so a
// resolution that variant-checks the version it is about to discard fails on a
// release it never resolves.
async fn serve_two_versions(server: &MockServer) {
    serve_at(
        server,
        "asks-for-newer",
        "1.0.0",
        "pom",
        "<project><modelVersion>4.0.0</modelVersion><groupId>com.example</groupId>         <artifactId>asks-for-newer</artifactId><version>1.0.0</version><dependencies>         <dependency><groupId>com.example</groupId><artifactId>nearer</artifactId>         <version>2.0.0</version><scope>compile</scope></dependency></dependencies></project>"
            .to_string(),
    )
    .await;

    for version in ["1.0.0", "2.0.0"] {
        serve_at(server, "nearer", version, "pom", pom_at("nearer", version, true)).await;
    }
    serve_at(
        server,
        "nearer",
        "1.0.0",
        "module",
        module_at("nearer", "1.0.0", &[own_variant("jvmApiElements", "jvm", None)]),
    )
    .await;
    serve_at(
        server,
        "nearer",
        "2.0.0",
        "module",
        module_at(
            "nearer",
            "2.0.0",
            &[own_variant("iosArm64ApiElements", "native", Some("ios_arm64"))],
        ),
    )
    .await;
}

// A redirect whose variant is named differently from the one its target
// publishes for itself, which is what makes it visible when the two disagree.
async fn serve_split_names(server: &MockServer) {
    serve(server, "split", "pom", pom("split", "1.0.0", true, &[])).await;
    serve(
        server,
        "split",
        "module",
        module("split", &[redirecting_variant("splitRoot", "jvm", None, "split-jvm")]),
    )
    .await;

    // Reaches the coordinate the redirect points at from a POM, which is the
    // second reach: it chooses the variant published there rather than the one
    // that redirected.
    serve(server, "holder", "pom", pom("holder", "1.0.0", false, &["split-jvm"])).await;

    // Reaches it through the redirect instead, so the edge the redirect's
    // parent needs is this one's to gain.
    serve(server, "holder2", "pom", pom("holder2", "1.0.0", false, &["split"])).await;

    // A second module whose variant names the same artifact as `split`'s, which
    // is the shape that has two declarations answered by one coordinate.
    serve(server, "split-too", "pom", pom("split-too", "1.0.0", true, &[])).await;
    serve(
        server,
        "split-too",
        "module",
        module(
            "split-too",
            &[redirecting_variant("splitTooRoot", "jvm", None, "split-jvm")],
        ),
    )
    .await;

    serve(server, "split-jvm", "pom", pom("split-jvm", "1.0.0", true, &[])).await;
    serve(
        server,
        "split-jvm",
        "module",
        module("split", &[own_variant("splitLeaf", "jvm", None)]),
    )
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

    serve_shared_transitive(server).await;
}

// `leaf` is reached by both platforms, and what it pulls in redirects per
// platform too, so the second path to it has to resolve its subtree as well.
async fn serve_shared_transitive(server: &MockServer) {
    serve(server, "leaf", "pom", pom("leaf", "1.0.0", true, &["deep", "shared"])).await;
    serve(
        server,
        "leaf",
        "module",
        module(
            "leaf",
            &[
                own_variant("jvmApiElements-published", "jvm", None),
                own_variant("iosArm64ApiElements-published", "native", Some("ios_arm64")),
            ],
        ),
    )
    .await;

    serve(server, "deep", "pom", pom("deep", "1.0.0", true, &[])).await;
    serve(
        server,
        "deep",
        "module",
        module(
            "deep",
            &[
                redirecting_variant("jvmApiElements-published", "jvm", None, "deep-jvm"),
                redirecting_variant("iosArm64ApiElements-published", "native", Some("ios_arm64"), "deep-ios"),
            ],
        ),
    )
    .await;
    serve(server, "deep-jvm", "pom", pom("deep-jvm", "1.0.0", false, &[])).await;
    serve(server, "deep-ios", "pom", pom("deep-ios", "1.0.0", false, &[])).await;

    // In place for the JVM and redirecting for iOS, so the second platform to
    // reach it has to run selection on the version already settled rather than
    // inherit the first platform's artifact.
    serve(server, "shared", "pom", pom("shared", "1.0.0", true, &[])).await;
    serve(
        server,
        "shared",
        "module",
        module(
            "shared",
            &[
                own_variant("jvmApiElements-published", "jvm", None),
                redirecting_variant(
                    "iosArm64ApiElements-published",
                    "native",
                    Some("ios_arm64"),
                    "shared-ios",
                ),
            ],
        ),
    )
    .await;
    serve(server, "shared-ios", "pom", pom("shared-ios", "1.0.0", false, &[])).await;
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

    // Two modules pointing at each other, which is the shape a redirect budget
    // exists for.
    for (artifact, to) in [("ouroboros", "snake"), ("snake", "ouroboros")] {
        serve(server, artifact, "pom", pom(artifact, "1.0.0", true, &[])).await;
        serve(
            server,
            artifact,
            "module",
            module(artifact, &[redirecting_variant("jvmApiElements", "jvm", None, to)]),
        )
        .await;
    }

    // Two hops: `relay` points at a coordinate that points on again, which is
    // the shape that loses the declaration if each hop records the last one.
    for (artifact, to) in [("relay", "relay-mid"), ("relay-mid", "relay-jvm")] {
        serve(server, artifact, "pom", pom(artifact, "1.0.0", true, &[])).await;
        serve(
            server,
            artifact,
            "module",
            module(artifact, &[redirecting_variant("jvmApiElements", "jvm", None, to)]),
        )
        .await;
    }
    serve(server, "relay-jvm", "pom", pom("relay-jvm", "1.0.0", true, &[])).await;
    serve(
        server,
        "relay-jvm",
        "module",
        module("relay-jvm", &[own_variant("jvmApiElements", "jvm", None)]),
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
    serve_two_versions(&server).await;
    serve_split_names(&server).await;

    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    server
}

async fn resolve(server: &MockServer, manifest_body: &str) -> miette::Result<ResolutionResult> {
    resolve_from(&[server], manifest_body).await
}

async fn resolve_from(servers: &[&MockServer], manifest_body: &str) -> miette::Result<ResolutionResult> {
    let manifest = Manifest::parse_toml(&format!(
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nkotlin = \"2.3.0\"\n{manifest_body}"
    ))
    .expect("the test manifest is valid TOML");
    let tmp = tempfile::tempdir().expect("a temp dir for the cache");
    let cache = LocalCache::new(tmp.path());
    let client = build_client().expect("the client builder is given no invalid option");
    let repos: Vec<Repository> = servers
        .iter()
        .map(|server| Repository::from_entry("mock", &RepositoryEntry::Url(server.uri())))
        .collect();

    resolver::resolve(&Request {
        manifest: &manifest,
        repos: &repos,
        cache: &cache,
        lockfile: None,
        pin_versions: true,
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
        vec!["deep-jvm", "leaf", "lib-jvm", "shared"],
        "the root module is a pointer, so what lands on the classpath is the JVM artifact it \
         points at and that artifact's own dependencies"
    );
}

#[tokio::test]
async fn the_lockfile_records_which_variant_named_the_coordinate() {
    let server = repository().await;

    let result = resolve(&server, DECLARES_LIB).await.expect("every file is served");

    assert_eq!(
        artifact(&result, "lib-jvm")
            .selection
            .first()
            .and_then(|s| s.variants.get("jvm"))
            .map(String::as_str),
        Some("jvmApiElements-published"),
        "no POM names this coordinate for the JVM target, so the choice is only reproducible \
         if the lockfile says which variant made it"
    );
    assert_eq!(
        artifact(&result, "leaf")
            .selection
            .first()
            .and_then(|s| s.variants.get("jvm"))
            .map(String::as_str),
        Some("jvmApiElements-published"),
        "a coordinate a POM named is still asked which variant the target takes, and the answer          is as worth recording as a redirect's"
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
        vec![
            "deep-ios",
            "deep-jvm",
            "leaf",
            "lib-ios",
            "lib-jvm",
            "shared",
            "shared-ios"
        ],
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
        artifact(&result, "plain").selection.is_empty(),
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

#[tokio::test]
async fn a_shared_dependency_selects_for_every_platform_that_reaches_it() {
    let server = repository().await;
    let two_targets = format!(
        "
[targets.jvm]

[targets.ios-arm64]
{DECLARES_LIB}"
    );

    let result = resolve(&server, &two_targets).await.expect("every file is served");

    assert_eq!(
        artifact(&result, "deep-ios").targets,
        vec!["ios-arm64"],
        "`leaf` is reached by both platforms at the same scope, so merging the second path's          target into it is not enough -- its own subtree has to be resolved for that target too"
    );
    assert_eq!(artifact(&result, "deep-jvm").targets, vec!["jvm"]);
}

#[tokio::test]
async fn a_version_nearest_wins_discards_is_never_asked_for_a_variant() {
    let server = repository().await;
    let both = "
[dependencies]
         nearer = \"com.example:nearer:1.0.0\"
         asks-for-newer = \"com.example:asks-for-newer:1.0.0\"
";

    let result = resolve(&server, both).await.expect("1.0.0 is what resolution keeps");

    assert_eq!(
        artifact(&result, "nearer").version,
        "1.0.0",
        "the manifest's declaration is nearer, so 2.0.0 is discarded"
    );
    assert!(
        !names(&result).contains(&"nearer-ios"),
        "and the release that was discarded must not have been asked whether a JVM build can          consume it: {:?}",
        names(&result)
    );
}

#[tokio::test]
async fn a_redirect_that_never_lands_fails_rather_than_being_accepted() {
    let server = repository().await;
    let circular = "
[dependencies]
ouroboros = \"com.example:ouroboros:1.0.0\"
";

    let outcome = resolve(&server, circular).await;

    let Err(err) = outcome else {
        panic!("a module pointing at a module pointing back never names an artifact");
    };
    let report = format!("{err:?}");
    assert!(
        report.contains("redirect"),
        "accepting the coordinate the chain last reached would put it in the lockfile without          ever asking whether this target can consume it: {report}"
    );
}

/// `jvmonly` publishes a JVM variant at its own coordinate, so nothing
/// redirects and the placement stays where it was asked for. That arm carried
/// the targets across and dropped the variant names with the placement, which
/// left the commonest case of all -- `kotlin-stdlib` among them -- saying
/// nothing about what every build selected.
#[tokio::test]
async fn a_variant_that_keeps_its_own_coordinate_is_recorded_too() {
    let server = repository().await;
    let declares = "
[targets.jvm]

[dependencies]
jvmonly = \"com.example:jvmonly:1.0.0\"
";

    let result = resolve(&server, declares).await.expect("every file is served");
    let selection = artifact(&result, "jvmonly")
        .selection
        .first()
        .expect("a placement that stayed still chose a variant to stay as");

    assert_eq!(
        selection.variants.get("jvm").map(String::as_str),
        Some("jvmApiElements"),
        "the variant the JVM chose is what the module was consulted for"
    );
    assert_eq!(
        selection.from, None,
        "and it answers its own declaration, which the file says by not saying otherwise"
    );
}

/// Recording the variant of a placement that stayed made that placement the
/// first writer of the node's selection, and a redirect arriving afterwards
/// merges only variant names. The declaration that pointed here would be lost,
/// and nothing in the file would answer for it -- which reads as a stale lock
/// and resolves the graph again on every build.
#[tokio::test]
async fn a_redirect_into_a_coordinate_already_placed_keeps_its_declaration() {
    let server = repository().await;
    // The keys order the direct dependencies, so the redirect's target is
    // placed before the declaration that points at it.
    let both = "
[dependencies]
a-target = \"com.example:lib-jvm:1.0.0\"
z-redirects = \"com.example:lib:1.0.0\"
";

    let result = resolve(&server, both).await.expect("every file is served");

    assert!(
        artifact(&result, "lib-jvm")
            .selection
            .iter()
            .any(|s| s.from.as_deref() == Some("com.example:lib:1.0.0")),
        "the coordinate answers two declarations, and nothing else in the file can answer for          the one that pointed here"
    );
}

/// The two reaches disagree about which variant the JVM took, and the file
/// holds one. `merge_reach` replaced what it had, so a coordinate reached by a
/// redirect and then at its own coordinate recorded `from` naming the
/// declaration beside a variant that declaration never offered.
#[tokio::test]
async fn a_redirects_variant_survives_a_later_reach_at_the_coordinate() {
    let server = repository().await;
    // The keys order the direct dependencies, so the redirect is placed first
    // and the coordinate it points at is reached again on its own afterwards.
    let both = "
[dependencies]
a-redirects = \"com.example:split:1.0.0\"
z-holder = \"com.example:holder:1.0.0\"
";

    let result = resolve(&server, both).await.expect("every file is served");
    let selection = artifact(&result, "split-jvm")
        .selection
        .iter()
        .find(|s| s.from.as_deref() == Some("com.example:split:1.0.0"))
        .expect("the redirect recorded one of its own");

    assert_eq!(
        selection.variants.get("jvm").map(String::as_str),
        Some("splitRoot"),
        "the variant that chose this coordinate is the redirect's; the one published here only          confirms where the chain ended, and recording it against the redirect's declaration          would name a variant that declaration never offered"
    );
    assert_eq!(
        selection.from.as_deref(),
        Some("com.example:split:1.0.0"),
        "and the declaration nothing else in the file can answer for is still the one kept"
    );
}

/// A node that learns it answers a declaration it did not before has grown,
/// and `widen` links the parent and replays the subtree only for a reach that
/// grew something. While an own-coordinate placement recorded no selection the
/// adoption was a `None` to `Some`, which counted; recording one made it a
/// field assignment, which did not, and the redirect's parent lost its edge.
#[tokio::test]
async fn a_redirect_into_a_placed_coordinate_still_links_its_parent() {
    let server = repository().await;
    // The keys place the redirect's target first, so the redirect arrives at a
    // node that already carries a selection of its own.
    let both = "
[dependencies]
a-target = \"com.example:split-jvm:1.0.0\"
z-holder = \"com.example:holder2:1.0.0\"
";

    let result = resolve(&server, both).await.expect("every file is served");

    let edges: Vec<&str> = artifact(&result, "holder2")
        .dependencies
        .iter()
        .map(|dep| dep.artifact.as_str())
        .collect();
    assert!(
        edges.contains(&"split-jvm"),
        "the dependency `holder2` declared resolves to this coordinate, so the graph has to          carry the edge: {edges:?}"
    );
}

/// Two declarations whose variants name the same artifact are both answered by
/// the one coordinate, and the file holds a declaration per reach. Keeping only
/// the first left the second answered by nothing, which reads as a stale lock
/// and resolves the graph again on every build.
#[tokio::test]
async fn a_coordinate_two_declarations_point_at_answers_for_both() {
    let server = repository().await;
    let both = "
[dependencies]
split = \"com.example:split:1.0.0\"
split-too = \"com.example:split-too:1.0.0\"
";

    let result = resolve(&server, both).await.expect("every file is served");

    assert_eq!(
        artifact(&result, "split-jvm")
            .selection
            .iter()
            .filter_map(|s| s.from.clone())
            .collect::<Vec<_>>(),
        vec![
            "com.example:split-too:1.0.0".to_string(),
            "com.example:split:1.0.0".to_string()
        ],
        "the coordinate answers both declarations, sorted rather than in the order the walk          happened to reach them"
    );

    let lock = as_lockfile(&result);
    for declaration in ["com.example:split:1.0.0", "com.example:split-too:1.0.0"] {
        assert!(
            lock.covers_declarations(&[(declaration.to_string(), vec!["jvm".to_string()])]),
            "nothing else in the file can answer for {declaration}, so this package has to"
        );
    }
}

#[tokio::test]
async fn a_target_only_dependency_is_resolved_for_that_target_alone() {
    let server = repository().await;
    let per_target = "
[targets.jvm]

[targets.ios-arm64]
         
[target.jvm.dependencies]
jvmonly = \"com.example:jvmonly:1.0.0\"
";

    let result = resolve(&server, per_target)
        .await
        .expect("a JVM-only library declared for the JVM target alone resolves");

    assert_eq!(
        artifact(&result, "jvmonly").targets,
        vec!["jvm"],
        "`[target.jvm.dependencies]` is one target's, so resolving it for the others asks a          library that never published for them for a variant it does not have"
    );
}

#[tokio::test]
async fn the_second_platform_to_reach_a_coordinate_still_gets_its_own_artifact() {
    let server = repository().await;
    let two_targets = format!(
        "
[targets.jvm]

[targets.ios-arm64]
{DECLARES_LIB}"
    );

    let result = resolve(&server, &two_targets).await.expect("every file is served");

    assert_eq!(
        artifact(&result, "shared-ios").targets,
        vec!["ios-arm64"],
        "`shared` was settled for the JVM first, and nearest-wins must decide its version          without also skipping the variant selection that sends iOS somewhere else"
    );
    assert_eq!(
        artifact(&result, "shared").targets,
        vec!["jvm"],
        "so the in-place artifact stays the JVM's alone: {:?}",
        artifact(&result, "shared").targets
    );
}

fn as_lockfile(result: &ResolutionResult) -> kargo_core::lockfile::Lockfile {
    kargo_core::lockfile::Lockfile::generate(
        result
            .artifacts
            .iter()
            .map(|a| kargo_core::lockfile::ResolvedPackageInfo {
                pom_fallback: a.pom_fallback,
                group: a.group.clone(),
                artifact: a.artifact.clone(),
                version: a.version.clone(),
                scope: a.scope.clone(),
                source: None,
                checksum: None,
                targets: a.targets.clone(),
                packaging: None,
                selection: a.selection.clone(),
                dependencies: vec![],
            })
            .collect(),
        Vec::new(),
    )
}

async fn resolve_with(
    server: &MockServer,
    manifest_body: &str,
    lockfile: Option<&kargo_core::lockfile::Lockfile>,
) -> miette::Result<ResolutionResult> {
    resolve_reusing(server, manifest_body, lockfile, true).await
}

async fn resolve_reusing(
    server: &MockServer,
    manifest_body: &str,
    lockfile: Option<&kargo_core::lockfile::Lockfile>,
    pin_versions: bool,
) -> miette::Result<ResolutionResult> {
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
        lockfile,
        pin_versions,
        client: &client,
    })
    .await
}

// The same coordinates, with no module metadata to be had: a repository that
// pruned it, a mirror that never carried it, or an outage. All three reach
// placement the same way -- with nothing in hand.
async fn without_metadata() -> MockServer {
    let server = MockServer::start().await;
    serve(&server, "lib", "pom", pom("lib", "1.0.0", true, &["lib-jvm"])).await;
    serve(&server, "lib-jvm", "pom", pom("lib-jvm", "1.0.0", true, &[])).await;
    serve(&server, "lib-ios", "pom", pom("lib-ios", "1.0.0", true, &[])).await;
    serve(&server, "a", "pom", pom("a", "1.0.0", true, &[])).await;
    serve(&server, "a2", "pom", pom("a2", "1.0.0", true, &[])).await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    server
}

fn two_targets() -> String {
    format!(
        "
[targets.jvm]

[targets.ios-arm64]
{DECLARES_LIB}"
    )
}

fn recorded(name: &str, from: &str) -> kargo_core::lockfile::LockedPackage {
    kargo_core::lockfile::LockedPackage {
        pom_fallback: false,
        name: name.to_string(),
        group: "com.example".to_string(),
        version: "1.0.0".to_string(),
        checksum: None,
        source: None,
        scope: kargo_core::lockfile::Scopes::Every(vec!["compile".to_string()]),
        targets: vec![],
        packaging: None,
        selection: vec![kargo_core::lockfile::Selection {
            from: Some(from.to_string()),
            variants: std::iter::once(("jvm".to_string(), "jvmApiElements".to_string())).collect(),
        }],
        dependencies: vec![],
    }
}

#[tokio::test]
async fn unreachable_metadata_replays_the_placement_the_lockfile_recorded() {
    let served = repository().await;
    let lock = as_lockfile(&resolve(&served, DECLARES_LIB).await.expect("every file is served"));

    let outage = without_metadata().await;
    let again = resolve_with(&outage, DECLARES_LIB, Some(&lock))
        .await
        .expect("the POMs are still served");

    assert_eq!(
        artifact(&again, "lib-jvm")
            .selection
            .first()
            .and_then(|s| s.from.as_deref()),
        Some("com.example:lib:1.0.0"),
        "a lockfile exists to make resolution reproducible, so metadata that cannot be reached          must not quietly rewrite the coordinate a declaration resolved to"
    );
    assert!(
        !names(&again).contains(&"lib"),
        "and the root must not come back as a dependency of its own platform artifact: {:?}",
        names(&again)
    );
}

#[tokio::test]
async fn unreachable_metadata_with_no_record_still_falls_back_to_the_pom() {
    let outage = without_metadata().await;

    let result = resolve_with(&outage, DECLARES_LIB, None)
        .await
        .expect("a POM-only graph is what a first resolution without metadata can answer");

    assert!(
        names(&result).contains(&"lib"),
        "with nothing recorded there is nothing to replay, and the POM is the only answer: {:?}",
        names(&result)
    );
}

#[tokio::test]
async fn a_bumped_declaration_is_not_replayed_from_the_old_placement() {
    let served = repository().await;
    let lock = as_lockfile(&resolve(&served, DECLARES_LIB).await.expect("every file is served"));

    let outage = without_metadata().await;
    let bumped = "
[dependencies]
lib = \"com.example:lib:2.0.0\"
";
    let result = resolve_with(&outage, bumped, Some(&lock)).await;

    let names = result.map(|r| names(&r).iter().map(ToString::to_string).collect::<Vec<_>>());
    assert!(
        !names.unwrap_or_default().contains(&"lib-jvm".to_string()),
        "the record is keyed on the coordinate it answered for, version included, so a bump          resolves rather than replaying a placement made for a different release"
    );
}

#[tokio::test]
async fn rebuilding_the_lockfile_keeps_a_selection_it_cannot_re_derive() {
    let served = repository().await;
    let lock = as_lockfile(&resolve(&served, DECLARES_LIB).await.expect("every file is served"));

    let outage = without_metadata().await;
    let again = resolve_reusing(&outage, DECLARES_LIB, Some(&lock), false)
        .await
        .expect("the POMs are still served");

    assert_eq!(
        artifact(&again, "lib-jvm")
            .selection
            .first()
            .and_then(|s| s.from.as_deref()),
        Some("com.example:lib:1.0.0"),
        "`kargo lock` re-settles every version, which is its job, but rewriting which platform          artifact a declaration resolved to is not -- least of all because a `.module` could          not be read"
    );
}

#[tokio::test]
async fn unreachable_metadata_replays_every_platform_the_lockfile_recorded() {
    let served = repository().await;
    let split = two_targets();
    let lock = as_lockfile(&resolve(&served, &split).await.expect("every file is served"));

    let outage = without_metadata().await;
    let again = resolve_with(&outage, &split, Some(&lock))
        .await
        .expect("the POMs are still served");

    assert_eq!(
        artifact(&again, "lib-jvm").targets,
        vec!["jvm"],
        "one declaration placed one artifact per platform, so replaying only the first of them \
         would drop the other platform's: {:?}",
        names(&again)
    );
    assert_eq!(
        artifact(&again, "lib-ios").targets,
        vec!["ios-arm64"],
        "and the iOS klib is the half an outage must not quietly swap for the JVM jar"
    );
    assert!(
        !names(&again).contains(&"lib"),
        "with every target answered there is nothing left for the POM to resolve: {:?}",
        names(&again)
    );
}

#[tokio::test]
async fn a_target_with_nothing_recorded_falls_back_to_the_pom_on_its_own() {
    let served = repository().await;
    let lock = as_lockfile(&resolve(&served, DECLARES_LIB).await.expect("every file is served"));

    let outage = without_metadata().await;
    let again = resolve_with(&outage, &two_targets(), Some(&lock))
        .await
        .expect("the POMs are still served");

    assert_eq!(
        artifact(&again, "lib").targets,
        vec!["ios-arm64"],
        "a target added since the lockfile was written has nothing to replay, and the POM \
         answers for that target rather than for the whole declaration"
    );
    assert_eq!(
        artifact(&again, "lib-jvm")
            .selection
            .first()
            .and_then(|s| s.from.as_deref()),
        Some("com.example:lib:1.0.0"),
        "while the target that was recorded keeps the placement the file holds"
    );
}

/// A variant chosen at the coordinate it was asked for is recorded now, so an
/// outage has something to lose: the replay used to skip any record at the
/// entry's own coordinate, which resolved it from its POM and dropped the
/// choice the file held.
#[tokio::test]
async fn unreachable_metadata_keeps_a_variant_chosen_at_the_coordinate_itself() {
    let outage = without_metadata().await;
    let lock = kargo_core::lockfile::Lockfile {
        targets: Vec::new(),
        package: vec![kargo_core::lockfile::LockedPackage {
            selection: vec![kargo_core::lockfile::Selection {
                from: None,
                variants: std::iter::once(("jvm".to_string(), "jvmApiElements".to_string())).collect(),
            }],
            ..recorded("lib-jvm", "com.example:lib-jvm:1.0.0")
        }],
    };
    let declares = "
[dependencies]
lib-jvm = \"com.example:lib-jvm:1.0.0\"
";

    let again = resolve_with(&outage, declares, Some(&lock))
        .await
        .expect("the POM is still served");

    assert_eq!(
        artifact(&again, "lib-jvm")
            .selection
            .first()
            .and_then(|s| s.variants.get("jvm"))
            .map(String::as_str),
        Some("jvmApiElements"),
        "metadata that cannot be reached is not a reason to forget which variant the last          resolution chose here"
    );
}

/// Two declarations answered by one coordinate share its variant map, so a
/// replay of the second can be handed a target the first placed here.
#[tokio::test]
async fn a_shared_coordinate_does_not_lend_one_declaration_the_others_target() {
    let outage = without_metadata().await;
    // One selection per declaration: `a` placed the JVM here, `lib` placed
    // iOS. Sharing a variant map between them is what handed `lib` a JVM
    // placement it never made.
    let shared = kargo_core::lockfile::LockedPackage {
        selection: vec![
            kargo_core::lockfile::Selection {
                from: Some("com.example:a:1.0.0".to_string()),
                variants: std::iter::once(("jvm".to_string(), "jvmApiElements".to_string())).collect(),
            },
            kargo_core::lockfile::Selection {
                from: Some("com.example:lib:1.0.0".to_string()),
                variants: std::iter::once(("ios-arm64".to_string(), "iosArm64ApiElements".to_string())).collect(),
            },
        ],
        ..recorded("a2", "com.example:a:1.0.0")
    };
    let own = recorded("lib-jvm", "com.example:lib:1.0.0");
    let lock = kargo_core::lockfile::Lockfile {
        targets: vec!["jvm".to_string()],
        package: vec![shared, own],
    };
    let declares = "
[dependencies]
lib = \"com.example:lib:1.0.0\"
";

    let outcome = resolve_with(&outage, declares, Some(&lock)).await;

    assert!(
        outcome.is_ok(),
        "a coordinate another declaration also answers must not hand this one a target it          placed elsewhere: {:?}",
        outcome.err().map(|e| format!("{e:?}"))
    );
}

/// A POM that promises a `.module` beside it and a resolution that could not
/// read one: the POM named the artifact, and the file has to say so, or the
/// next build cannot tell this from a coordinate that never had a variant to
/// choose and the fallback becomes permanent.
#[tokio::test]
async fn metadata_that_could_not_be_read_is_recorded_as_a_fallback() {
    let outage = without_metadata().await;

    let result = resolve_with(&outage, DECLARES_LIB, None)
        .await
        .expect("the POM is still served");

    assert!(
        artifact(&result, "lib").pom_fallback,
        "the POM promised module metadata this resolution never got, which is not the same as a          coordinate that publishes none"
    );
    assert!(
        as_lockfile(&result).has_pom_fallback(),
        "so the lock it wrote is not current, and the next build asks again"
    );
}

#[tokio::test]
async fn recorded_placements_that_pass_a_target_between_them_fail_rather_than_spinning() {
    let outage = without_metadata().await;
    let circular = kargo_core::lockfile::Lockfile {
        targets: Vec::new(),
        package: vec![
            recorded("a2", "com.example:a:1.0.0"),
            recorded("a3", "com.example:a:1.0.0"),
        ],
    };
    let declares_a = "
[dependencies]
a = \"com.example:a:1.0.0\"
";

    let outcome = resolve_with(&outage, declares_a, Some(&circular)).await;

    let Err(err) = outcome else {
        panic!("two records claiming the same target hand it back and forth forever");
    };
    let report = format!("{err:?}");
    assert!(
        report.contains("redirect"),
        "a hand-edited lockfile must not be able to keep resolution requeueing forever: {report}"
    );
}

// `relay`'s own metadata is there and the hop it points at has none, which is
// what a partial outage or a pruned mirror looks like.
async fn without_mid_metadata() -> MockServer {
    let server = MockServer::start().await;
    serve(&server, "relay", "pom", pom("relay", "1.0.0", true, &[])).await;
    serve(
        &server,
        "relay",
        "module",
        module(
            "relay",
            &[redirecting_variant("jvmApiElements", "jvm", None, "relay-mid")],
        ),
    )
    .await;
    serve(&server, "relay-mid", "pom", pom("relay-mid", "1.0.0", true, &[])).await;
    serve(&server, "relay-jvm", "pom", pom("relay-jvm", "1.0.0", true, &[])).await;
    // Names the hop outright, which is the second reach: it chooses no variant
    // and the metadata that would have chosen one is what is missing.
    serve(
        &server,
        "mid-holder",
        "pom",
        pom("mid-holder", "1.0.0", false, &["relay-mid"]),
    )
    .await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    server
}

/// A redirect arriving from another declaration says nothing about the
/// metadata this coordinate's own POM promised, so it must not clear the mark
/// that says the promise was not kept.
#[tokio::test]
async fn a_redirect_from_elsewhere_does_not_clear_a_fallback_mark() {
    let partial = without_mid_metadata().await;
    // The keys place the declaration of the coordinate itself first, so the
    // redirect reaches a node already marked.
    let both = "
[dependencies]
a-mid = \"com.example:relay-mid:1.0.0\"
z-relay = \"com.example:relay:1.0.0\"
";

    let result = resolve_with(&partial, both, None)
        .await
        .expect("the POMs are still served");

    assert!(
        artifact(&result, "relay-mid").pom_fallback,
        "this coordinate's own metadata is what could not be read, and another declaration          pointing here does not make that false"
    );
}

/// The redirect reaches the coordinate first and chose a variant at the module
/// that redirected, so it is no evidence about this coordinate's own metadata.
/// A later path that took the POM instead is, and a reach carrying no selection
/// used to say nothing at all.
#[tokio::test]
async fn a_pom_reach_after_a_redirect_still_marks_the_fallback() {
    let partial = without_mid_metadata().await;
    // The keys place the redirect first, so the POM reach arrives at a node
    // already created without the mark.
    let both = "
[dependencies]
a-relay = \"com.example:relay:1.0.0\"
z-holder = \"com.example:mid-holder:1.0.0\"
";

    let result = resolve_with(&partial, both, None)
        .await
        .expect("the POMs are still served");

    assert!(
        artifact(&result, "relay-mid").pom_fallback,
        "a path that named this coordinate from a POM got no variant, and the metadata that          would have chosen one is still unread"
    );
}

#[tokio::test]
async fn an_intermediate_hop_with_no_metadata_replays_the_declaration_record() {
    let served = repository().await;
    let declares_relay = "
[dependencies]
relay = \"com.example:relay:1.0.0\"
";
    let lock = as_lockfile(&resolve(&served, declares_relay).await.expect("every file is served"));

    let partial = without_mid_metadata().await;
    let again = resolve_with(&partial, declares_relay, Some(&lock))
        .await
        .expect("the POMs are still served");

    assert!(
        names(&again).contains(&"relay-jvm"),
        "the file recorded this placement for the declaration, and the hop whose metadata is \
         missing is not what it was recorded under: {:?}",
        names(&again)
    );
    assert!(
        !names(&again).contains(&"relay-mid"),
        "so the chain must not be left standing half way: {:?}",
        names(&again)
    );
}

#[tokio::test]
async fn a_repository_that_did_not_serve_the_pom_does_not_place_the_coordinate() {
    let publisher = MockServer::start().await;
    serve(&publisher, "lib", "pom", pom("lib", "1.0.0", true, &[])).await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&publisher)
        .await;

    let other = MockServer::start().await;
    serve(
        &other,
        "lib",
        "module",
        module(
            "lib",
            &[redirecting_variant("jvmApiElements-published", "jvm", None, "lib-jvm")],
        ),
    )
    .await;
    serve(&other, "lib-jvm", "pom", pom("lib-jvm", "1.0.0", false, &[])).await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&other)
        .await;

    let result = resolve_from(&[&publisher, &other], DECLARES_LIB)
        .await
        .expect("a marked POM with no `.module` beside it resolves from the POM");

    assert_eq!(
        names(&result),
        vec!["lib"],
        "the marker says a `.module` exists, not which repository may answer with one, and \
         whichever one does decides what the coordinate resolves to: {:?}",
        names(&result)
    );
}

#[tokio::test]
async fn a_chain_of_redirects_records_the_declaration_it_started_from() {
    let server = repository().await;
    let declares_relay = "
[dependencies]
relay = \"com.example:relay:1.0.0\"
";

    let result = resolve(&server, declares_relay)
        .await
        .expect("a module pointing at a module that points on again still lands");

    assert_eq!(
        artifact(&result, "relay-jvm")
            .selection
            .first()
            .and_then(|s| s.from.as_deref()),
        Some("com.example:relay:1.0.0"),
        "the intermediate coordinate is not what the manifest named, so recording it leaves \
         nothing able to recognise the declaration this artifact answers"
    );
}

#[tokio::test]
async fn a_processor_is_recorded_for_the_jvm_it_runs_on() {
    let server = repository().await;
    let js_only = "
[targets.js]

[ksp]
proc = \"com.example:plain:1.0.0\"
";

    let result = resolve(&server, js_only)
        .await
        .expect("a processor runs on the JVM whatever the project compiles for");

    assert_eq!(
        artifact(&result, "plain").targets,
        vec!["jvm"],
        "counting targets rather than naming them records the processor as the project's own \
         target, which is not where it runs"
    );
}
