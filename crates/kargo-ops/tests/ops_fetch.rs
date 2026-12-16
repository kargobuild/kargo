//! Collecting declared dependencies, and turning a resolution into lockfile packages.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use kargo_core::lockfile::{LockedPackage, Lockfile};
use kargo_core::manifest::Manifest;
use kargo_ops::ops_fetch::{collect_declared_deps, resolution_to_lockfile_packages, verify_checksums};
use kargo_resolver::conflict;
use kargo_resolver::graph::Graph;
use kargo_resolver::resolver::{ArtifactRef, ResolutionResult, ResolvedArtifact};

fn manifest(body: &str) -> Manifest {
    Manifest::parse_toml(&format!(
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nkotlin = \"2.3.0\"\n{body}"
    ))
    .expect("the test manifest is valid TOML")
}

fn resolution(artifacts: Vec<ResolvedArtifact>) -> ResolutionResult {
    ResolutionResult {
        graph: Graph::new(),
        conflicts: conflict::Report::default(),
        artifacts,
        version_requests: HashMap::new(),
    }
}

fn artifact(group: &str, name: &str, version: &str) -> ResolvedArtifact {
    ResolvedArtifact {
        pom_fallback: false,
        group: group.into(),
        artifact: name.into(),
        version: version.into(),
        scope: kargo_core::lockfile::Scopes::Every(vec!["compile".into()]),
        packaging: kargo_core::dependency::JAR_PACKAGING.to_string(),
        source: "central".into(),
        checksum: None,
        dependencies: vec![],
        targets: vec![],
        selection: Vec::new(),
    }
}

/// Write `content` into the cache at the layout `LocalCache` expects.
fn cache_jar(project: &Path, group: &str, name: &str, version: &str, content: &[u8]) {
    let dir = project
        .join(".kargo")
        .join("dependencies")
        .join(group.replace('.', "/"))
        .join(name)
        .join(version);
    std::fs::create_dir_all(&dir).expect("the temp dir is writable");
    std::fs::write(dir.join(format!("{name}-{version}.jar")), content).expect("the temp file is writable");
}

fn locked(group: &str, name: &str, version: &str, checksum: Option<&str>) -> LockedPackage {
    LockedPackage {
        pom_fallback: false,
        name: name.into(),
        group: group.into(),
        version: version.into(),
        checksum: checksum.map(str::to_string),
        source: None,
        scope: kargo_core::lockfile::Scopes::default(),
        targets: vec![],
        packaging: None,
        dependencies: vec![],
        selection: Vec::new(),
    }
}

fn write_lockfile(project: &Path, packages: Vec<LockedPackage>) {
    Lockfile {
        targets: Vec::new(),
        package: packages,
    }
    .write_to(&project.join("Kargo.lock"))
    .expect("the temp lockfile is writable");
}

#[test]
fn collect_declared_deps_covers_every_dependency_section() {
    let manifest = manifest(
        r#"
[dependencies]
coroutines = "org.jetbrains.kotlinx:kotlinx-coroutines-core:1.8.0"

[dev-dependencies]
junit = "junit:junit:4.13.2"

[target.jvm.dependencies]
jvm-only = "com.example:jvm-lib:1.0"

[ksp]
room = "androidx.room:room-compiler:2.6.1"

[kapt]
dagger = "com.google.dagger:dagger-compiler:2.51"
"#,
    );

    let mut names: Vec<String> = collect_declared_deps(&manifest)
        .into_iter()
        .map(|(_, artifact, _)| artifact)
        .collect();
    names.sort();

    assert_eq!(
        names,
        vec![
            "dagger-compiler".to_string(),
            "junit".to_string(),
            "jvm-lib".to_string(),
            "kotlinx-coroutines-core".to_string(),
            "room-compiler".to_string(),
        ],
        "a dependency missed here is a dependency `kargo fetch` never downloads"
    );
}

#[test]
fn collect_declared_deps_reads_the_detailed_form() {
    let manifest = manifest(
        r#"
[dependencies]
lib = { group = "com.example", artifact = "lib", version = "3.1.4" }
"#,
    );

    assert_eq!(
        collect_declared_deps(&manifest),
        vec![("com.example".to_string(), "lib".to_string(), "3.1.4".to_string())]
    );
}

#[test]
fn collect_declared_deps_skips_what_it_cannot_resolve_to_a_coordinate() {
    let manifest = manifest(
        r#"
[dependencies]
from-catalog = { catalog = "coroutines" }
broken = "not-a-coordinate"
"#,
    );

    assert!(
        collect_declared_deps(&manifest).is_empty(),
        "a catalog reference carries no version here, and a malformed short form \
         must not abort the fetch"
    );
}

#[test]
fn collect_declared_deps_on_a_manifest_with_no_dependencies_is_empty() {
    assert!(collect_declared_deps(&manifest("")).is_empty());
}

#[test]
fn resolution_to_lockfile_packages_attaches_the_matching_checksum() {
    let result = resolution(vec![
        artifact("com.example", "hashed", "1.0.0"),
        artifact("com.example", "unhashed", "2.0.0"),
    ]);
    let mut checksums = HashMap::new();
    checksums.insert("com.example:hashed:1.0.0".to_string(), "abc123".to_string());

    let mut sources = HashMap::new();
    sources.insert(
        "com.example:hashed:1.0.0".to_string(),
        "https://mirror.example".to_string(),
    );

    let packages = resolution_to_lockfile_packages(&result, &checksums, &sources);

    assert_eq!(packages.len(), 2);
    assert_eq!(
        packages[0].checksum.as_deref(),
        Some("abc123"),
        "the checksum is keyed on `group:artifact:version`"
    );
    assert_eq!(
        packages[1].checksum, None,
        "an artifact with no cached JAR locks without a checksum rather than a wrong one"
    );
    assert_eq!(packages[0].scope.all(), vec!["compile"]);
    assert_eq!(
        packages[0].source.as_deref(),
        Some("https://mirror.example"),
        "the repository that served the jar, not the first one configured"
    );
    assert_eq!(
        packages[1].source, None,
        "nothing served the other one, so nothing is claimed about it"
    );
}

#[test]
fn resolution_to_lockfile_packages_flattens_transitive_references() {
    let mut parent = artifact("com.example", "parent", "1.0.0");
    parent.dependencies = vec![ArtifactRef {
        group: "com.example".into(),
        artifact: "child".into(),
        version: "0.9.0".into(),
    }];

    let packages = resolution_to_lockfile_packages(&resolution(vec![parent]), &HashMap::new(), &HashMap::new());

    assert_eq!(
        packages[0].dependencies,
        vec![("com.example".to_string(), "child".to_string(), "0.9.0".to_string())],
        "the lockfile records each artifact's own dependencies so the graph can be \
         rebuilt without re-resolving"
    );
}

#[test]
fn resolution_to_lockfile_packages_on_an_empty_resolution_is_empty() {
    assert!(resolution_to_lockfile_packages(&resolution(vec![]), &HashMap::new(), &HashMap::new()).is_empty());
}

#[test]
fn resolution_to_lockfile_packages_ignores_an_unrelated_checksum() {
    let mut checksums = HashMap::new();
    checksums.insert("org.other:thing:1.0.0".to_string(), "deadbeef".to_string());

    let packages = resolution_to_lockfile_packages(
        &resolution(vec![artifact("com.example", "lib", "1.0.0")]),
        &checksums,
        &HashMap::new(),
    );

    assert_eq!(
        packages[0].checksum, None,
        "a checksum for a different coordinate must never be attached"
    );
}

const JAR_BYTES: &[u8] = b"jar!";
/// A well-formed digest that is deliberately not the one of `JAR_BYTES`, so it
/// stands in for a lockfile that disagrees with the cache.
const WRONG_SHA256: &str = "8c25c1bf85d4c0d9c0ea0b1a1c60fcca0b7cdbd9ea4f2b0bf1e7eb0ee2d4b40a";

#[test]
fn verify_checksums_accepts_a_cached_jar_that_matches() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let project = tmp.path();
    cache_jar(project, "com.example", "lib", "1.0.0", JAR_BYTES);
    let digest = kargo_util::hash::sha256_file_streaming(
        &project
            .join(".kargo")
            .join("dependencies")
            .join("com/example")
            .join("lib")
            .join("1.0.0")
            .join("lib-1.0.0.jar"),
    )
    .expect("the cached JAR is readable");
    write_lockfile(project, vec![locked("com.example", "lib", "1.0.0", Some(&digest))]);

    verify_checksums(project).expect("a JAR whose digest matches the lockfile verifies");
}

#[test]
fn verify_checksums_reports_a_mismatch_with_both_digests() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let project = tmp.path();
    cache_jar(project, "com.example", "lib", "1.0.0", JAR_BYTES);
    write_lockfile(project, vec![locked("com.example", "lib", "1.0.0", Some(WRONG_SHA256))]);

    let err = verify_checksums(project).expect_err("a JAR that does not match its locked checksum must not verify");
    let msg = err.to_string();

    assert!(
        msg.contains("com.example:lib:1.0.0") && msg.contains(WRONG_SHA256),
        "the message has to name the artifact and the expected digest so a \
         tampered cache can be told from a stale lockfile: {msg}"
    );
}

#[test]
fn verify_checksums_skips_packages_with_nothing_to_compare() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let project = tmp.path();
    // Cached but unlocked-checksum, and locked-checksum but uncached: neither
    // is a mismatch, because there is nothing to compare.
    cache_jar(project, "com.example", "no-checksum", "1.0.0", JAR_BYTES);
    write_lockfile(
        project,
        vec![
            locked("com.example", "no-checksum", "1.0.0", None),
            locked("com.example", "not-cached", "1.0.0", Some(WRONG_SHA256)),
            locked("com.example", "blank-checksum", "1.0.0", Some("")),
        ],
    );

    verify_checksums(project).expect("packages with nothing to verify are skipped, not failed");
}

#[test]
fn verify_checksums_without_a_lockfile_is_an_error() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");

    assert!(
        verify_checksums(tmp.path()).is_err(),
        "there is nothing to verify against, and reporting success would be a lie"
    );
}

#[test]
fn resolution_version_requests_are_not_needed_to_build_lock_packages() {
    // `version_requests` drives the conflict report, not the lockfile, so a
    // resolution carrying one still locks the same packages.
    let mut result = resolution(vec![artifact("com.example", "lib", "2.0.0")]);
    result.version_requests.insert(
        "com.example:lib".to_string(),
        HashSet::from(["1.0.0".to_string(), "2.0.0".to_string()]),
    );

    let packages = resolution_to_lockfile_packages(&result, &HashMap::new(), &HashMap::new());

    assert_eq!(
        packages[0].version, "2.0.0",
        "only the resolved version reaches the lockfile"
    );
}

#[test]
fn resolution_to_lockfile_packages_records_only_a_non_jar_packaging() {
    let mut appcompat = artifact("androidx.appcompat", "appcompat", "1.7.0");
    appcompat.packaging = kargo_core::dependency::AAR_PACKAGING.to_string();
    let result = resolution(vec![appcompat, artifact("com.google.guava", "guava", "33.0.0")]);

    let packages = resolution_to_lockfile_packages(&result, &HashMap::new(), &HashMap::new());
    let packaging = |name: &str| {
        packages
            .iter()
            .find(|p| p.artifact == name)
            .and_then(|p| p.packaging.clone())
    };

    assert_eq!(
        packaging("appcompat").as_deref(),
        Some("aar"),
        "without it a build would ask the repository for a jar that does not exist"
    );
    assert_eq!(
        packaging("guava"),
        None,
        "a jar entry stays the line it has always been"
    );
}
