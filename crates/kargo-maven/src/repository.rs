//! Maven repository abstraction: URL layout, source types, configuration.

use kargo_core::manifest::RepositoryEntry;

/// Maven Central base URL.
pub const MAVEN_CENTRAL_URL: &str = "https://repo.maven.apache.org/maven2";

/// Google's Maven repository.
pub const GOOGLE_MAVEN_URL: &str = "https://maven.google.com";

pub use kargo_core::dependency::JAR_PACKAGING;

/// The filename for a coordinate under a given extension.
pub fn filename(artifact: &str, version: &str, classifier: Option<&str>, extension: &str) -> String {
    match classifier {
        Some(c) => format!("{artifact}-{version}-{c}.{extension}"),
        None => format!("{artifact}-{version}.{extension}"),
    }
}

/// The first part of a coordinate that addresses something outside the Maven
/// layout, if there is one.
///
/// A group's dots become path separators, so a part carrying a separator, a
/// `.`, a `..`, a path prefix or a colon addresses a path of its own: above a
/// repository's base URL, or above the cache store. A URL is resolved before
/// the request leaves, with that repository's credentials on it, so a
/// coordinate from a POM or a `.module` file is checked before a request is
/// built as well as before a response is stored.
pub fn escapes_layout<'a>(group: &'a str, artifact: &'a str, version: &'a str) -> Option<&'a str> {
    group
        .split('.')
        .chain([artifact, version])
        .find(|part| !is_one_plain_name(part))
}

/// Whether `name` is one ordinary path component and nothing else.
///
/// A colon is refused with the separators so the answer does not depend on the
/// host: `C:lib` is an ordinary name on Linux, and on Windows it is
/// drive-relative, which `Path::join` resolves by discarding the root it was
/// joined onto. A percent is refused because the URL parser reads `%2e%2e` and
/// `.%2e` as dot segments and removes them, so they leave the base path as
/// surely as `..` does -- and nothing in a Maven coordinate is written
/// percent-encoded.
///
/// A control character is refused for the same reason one hop later: the URL
/// parser deletes tab, newline and carriage return before it reads the path, so
/// `.<tab>.` is one ordinary name to the filesystem and a dot segment to the
/// request that is actually sent.
pub fn is_one_plain_name(name: &str) -> bool {
    if name.contains(['/', '\\', ':', '%']) || name.contains(char::is_control) {
        return false;
    }
    let mut components = std::path::Path::new(name).components();
    matches!(components.next(), Some(std::path::Component::Normal(_))) && components.next().is_none()
}

/// A configured Maven repository with optional credentials.
#[derive(Debug, Clone)]
pub struct Repository {
    /// The name the manifest knows it by, which is also how a lockfile
    /// records where a package came from.
    pub name: String,
    /// The repository's base URL, without a trailing slash.
    pub url: String,
    /// The user to authenticate as, for a repository that needs it.
    pub username: Option<String>,
    /// The password or token to send.
    pub password: Option<String>,
}

impl Repository {
    /// Build a `Repository` from a name and a manifest `RepositoryEntry`.
    pub fn from_entry(name: &str, entry: &RepositoryEntry) -> Self {
        match entry {
            RepositoryEntry::Url(url) => Self {
                name: name.to_string(),
                url: url.trim_end_matches('/').to_string(),
                username: None,
                password: None,
            },
            RepositoryEntry::Detailed {
                url,
                username,
                password,
                ..
            } => Self {
                name: name.to_string(),
                url: url.trim_end_matches('/').to_string(),
                username: username.clone(),
                password: password.clone(),
            },
        }
    }

    /// Construct the default Maven Central repository.
    pub fn maven_central() -> Self {
        Self {
            name: "maven-central".to_string(),
            url: MAVEN_CENTRAL_URL.to_string(),
            username: None,
            password: None,
        }
    }

    /// Construct the Google Maven repository.
    pub fn google() -> Self {
        Self {
            name: "google".to_string(),
            url: GOOGLE_MAVEN_URL.to_string(),
            username: None,
            password: None,
        }
    }

    /// Standard Maven layout path for a given coordinate.
    ///
    /// `org.jetbrains.kotlinx:kotlinx-coroutines-core:1.8.0` becomes
    /// `org/jetbrains/kotlinx/kotlinx-coroutines-core/1.8.0`
    pub fn coordinate_path(group: &str, artifact: &str, version: &str) -> String {
        format!("{}/{}/{}", group.replace('.', "/"), artifact, version)
    }

    /// Full URL to a specific file within the Maven repository.
    pub fn file_url(&self, group: &str, artifact: &str, version: &str, filename: &str) -> String {
        format!(
            "{}/{}/{}",
            self.url,
            Self::coordinate_path(group, artifact, version),
            filename
        )
    }

    /// URL to the POM file for a given coordinate.
    pub fn pom_url(&self, group: &str, artifact: &str, version: &str) -> String {
        let filename = format!("{artifact}-{version}.pom");
        self.file_url(group, artifact, version, &filename)
    }

    /// URL to the packaged artifact for a given coordinate.
    pub fn artifact_url(&self, group: &str, artifact: &str, version: &str, extension: &str) -> String {
        self.file_url(group, artifact, version, &filename(artifact, version, None, extension))
    }

    /// URL to the JAR file for a given coordinate.
    pub fn jar_url(&self, group: &str, artifact: &str, version: &str, classifier: Option<&str>) -> String {
        let filename = filename(artifact, version, classifier, JAR_PACKAGING);
        self.file_url(group, artifact, version, &filename)
    }

    /// URL to the `maven-metadata.xml` at the artifact level (version listing).
    pub fn metadata_url(&self, group: &str, artifact: &str) -> String {
        format!(
            "{}/{}/{}/maven-metadata.xml",
            self.url,
            group.replace('.', "/"),
            artifact
        )
    }

    /// URL to the `maven-metadata.xml` at the version level (SNAPSHOT resolution).
    pub fn snapshot_metadata_url(&self, group: &str, artifact: &str, version: &str) -> String {
        format!(
            "{}/{}/maven-metadata.xml",
            self.url,
            Self::coordinate_path(group, artifact, version)
        )
    }

    /// URL to a Gradle Module Metadata `.module` file.
    pub fn module_url(&self, group: &str, artifact: &str, version: &str) -> String {
        let filename = format!("{artifact}-{version}.module");
        self.file_url(group, artifact, version, &filename)
    }

    /// Whether this repository has authentication configured.
    pub fn has_auth(&self) -> bool {
        self.username.is_some() || self.password.is_some()
    }
}
