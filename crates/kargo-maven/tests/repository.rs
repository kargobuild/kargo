//! Repository URL construction, and parsing a repository entry out of a manifest.

use kargo_core::dependency::{AAR_PACKAGING, JAR_PACKAGING};
use kargo_core::manifest::RepositoryEntry;
use kargo_maven::repository::{self, Repository, MAVEN_CENTRAL_URL};

#[test]
fn coordinate_path_replaces_dots() {
    let path = Repository::coordinate_path("org.jetbrains.kotlinx", "kotlinx-coroutines-core", "1.8.0");
    assert_eq!(path, "org/jetbrains/kotlinx/kotlinx-coroutines-core/1.8.0");
}

#[test]
fn pom_url_format() {
    let repo = Repository::maven_central();
    let url = repo.pom_url("org.jetbrains.kotlinx", "kotlinx-coroutines-core", "1.8.0");
    assert_eq!(
        url,
        "https://repo.maven.apache.org/maven2/org/jetbrains/kotlinx/kotlinx-coroutines-core/1.8.0/kotlinx-coroutines-core-1.8.0.pom"
    );
}

#[test]
fn jar_url_with_classifier() {
    let repo = Repository::maven_central();
    let url = repo.jar_url("com.example", "my-lib", "1.0", Some("sources"));
    assert!(url.ends_with("my-lib-1.0-sources.jar"));
}

#[test]
fn jar_url_without_classifier() {
    let repo = Repository::maven_central();
    let url = repo.jar_url("com.example", "my-lib", "1.0", None);
    assert!(url.ends_with("my-lib-1.0.jar"));
}

#[test]
fn metadata_url_format() {
    let repo = Repository::maven_central();
    let url = repo.metadata_url("org.jetbrains.kotlinx", "kotlinx-coroutines-core");
    assert_eq!(
        url,
        "https://repo.maven.apache.org/maven2/org/jetbrains/kotlinx/kotlinx-coroutines-core/maven-metadata.xml"
    );
}

#[test]
fn from_entry_url() {
    let entry = RepositoryEntry::Url("https://repo.example.com/maven/".to_string());
    let repo = Repository::from_entry("test", &entry);
    assert_eq!(repo.url, "https://repo.example.com/maven");
    assert!(!repo.has_auth());
}

#[test]
fn from_entry_detailed_with_auth() {
    let entry = RepositoryEntry::Detailed {
        url: "https://nexus.co/maven".to_string(),
        auth: None,
        username: Some("user".to_string()),
        password: Some("pass".to_string()),
    };
    let repo = Repository::from_entry("nexus", &entry);
    assert!(repo.has_auth());
    assert_eq!(repo.username.as_deref(), Some("user"));
}

#[test]
fn an_android_library_is_fetched_as_an_aar() {
    let repo = Repository::maven_central();

    assert_eq!(
        repo.artifact_url("androidx.appcompat", "appcompat", "1.7.0", AAR_PACKAGING),
        format!("{MAVEN_CENTRAL_URL}/androidx/appcompat/appcompat/1.7.0/appcompat-1.7.0.aar"),
        "asking for a jar would 404 on every Android library"
    );
}

#[test]
fn the_jar_url_is_the_artifact_url_under_jar_packaging() {
    let repo = Repository::google();

    assert_eq!(
        repo.jar_url("com.google.guava", "guava", "33.0.0", None),
        repo.artifact_url("com.google.guava", "guava", "33.0.0", JAR_PACKAGING),
        "one naming rule serves both, so a cache lookup cannot spell a filename \
         differently from the download that stored it"
    );
}

#[test]
fn a_filename_carries_the_classifier_before_the_extension() {
    assert_eq!(
        repository::filename("guava", "33.0.0", Some("sources"), JAR_PACKAGING),
        "guava-33.0.0-sources.jar"
    );
    assert_eq!(
        repository::filename("appcompat", "1.7.0", None, AAR_PACKAGING),
        "appcompat-1.7.0.aar"
    );
}

#[test]
fn a_coordinate_that_addresses_a_path_of_its_own_is_named() {
    for (group, artifact, version) in [
        ("..", "lib", "1.0.0"),
        (".evil", "lib", "1.0.0"),
        ("com.example", "a/b", "1.0.0"),
        ("com.example", "lib", "../../../escaped"),
        ("com.example", "C:lib", "1.0.0"),
        ("com.example", "%2e%2e", "1.0.0"),
        ("com.example", "lib", "%2E%2E"),
        ("com.example", ".%2e", "1.0.0"),
        ("com.example", ".\t.", "1.0.0"),
        ("com.example", ".\n.", "1.0.0"),
        ("com.example", "lib", ".\r."),
    ] {
        assert!(
            repository::escapes_layout(group, artifact, version).is_some(),
            "a URL is resolved before the request leaves, so {group}:{artifact}:{version} must \
             not be able to address a path above the base URL"
        );
    }
}

#[test]
fn an_ordinary_coordinate_addresses_its_own_path() {
    assert_eq!(
        repository::escapes_layout("org.jetbrains.kotlinx", "kotlinx-coroutines-core", "1.8.0"),
        None
    );
}
