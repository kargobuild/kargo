//! Fetching the KSP jars a version calls for.
//!
//! KSP1 publishes to Maven Central. KSP2 from 2.3 on publishes its standalone
//! jars only as a GitHub release archive, so that is tried when Central has
//! nothing -- see [`from_github`].

use std::io::Read;
use std::path::PathBuf;

use kargo_maven::cache::LocalCache;
use kargo_util::errors::{Integrity, KargoError};
use kargo_util::ui;

use kargo_maven::repository::Repository;

use super::super::ensure_maven_jar;
use super::{
    is_ksp2, KspToolchain, INTELLIJ_COROUTINES_ARTIFACT, INTELLIJ_COROUTINES_DEFAULT_VERSION,
    INTELLIJ_COROUTINES_GROUP, KSP_AA_ARTIFACT, KSP_API_ARTIFACT, KSP_CMDLINE_ARTIFACT, KSP_COMMON_DEPS_ARTIFACT,
    KSP_GROUP,
};

/// Ensure KSP toolchain JARs are available in the local cache.
///
/// `Ok(None)` means no toolchain could be assembled for that version, which a
/// caller takes as "no KSP" rather than as a failure.
///
/// # Errors
///
/// `KargoError::Network` if a jar is missing from the cache and cannot be
/// downloaded, `Integrity::Release` if the KSP2 archive is not the one its
/// release publishes, and `KargoError::Io` if the release archive cannot be
/// unpacked into the cache.
pub async fn ensure_ksp_toolchain(
    cache: &LocalCache,
    repos: &[Repository],
    ksp_version: &str,
) -> miette::Result<Option<KspToolchain>> {
    if is_ksp2(ksp_version) {
        ensure_ksp2_toolchain(cache, repos, ksp_version).await
    } else {
        ensure_ksp1_toolchain(cache, repos, ksp_version).await
    }
}

async fn ensure_ksp1_toolchain(
    cache: &LocalCache,
    repos: &[Repository],
    ksp_version: &str,
) -> miette::Result<Option<KspToolchain>> {
    let cmdline = ensure_maven_jar(cache, repos, (KSP_GROUP, KSP_CMDLINE_ARTIFACT, ksp_version)).await?;
    let api = ensure_maven_jar(cache, repos, (KSP_GROUP, KSP_API_ARTIFACT, ksp_version)).await?;
    match (cmdline, api) {
        (Some(c), Some(a)) => Ok(Some(KspToolchain::Ksp1 {
            cmdline_jar: c,
            api_jar: a,
        })),
        _ => Ok(None),
    }
}

async fn ensure_ksp2_toolchain(
    cache: &LocalCache,
    repos: &[Repository],
    ksp_version: &str,
) -> miette::Result<Option<KspToolchain>> {
    let Some(jars) = from_github(cache, ksp_version).await? else {
        return Ok(None);
    };

    let coroutines_version = resolve_ksp2_coroutines_version(cache, ksp_version).await;
    let coroutines_jar = ensure_maven_jar(
        cache,
        repos,
        (
            INTELLIJ_COROUTINES_GROUP,
            INTELLIJ_COROUTINES_ARTIFACT,
            &coroutines_version,
        ),
    )
    .await?;

    match coroutines_jar {
        Some(cj) => Ok(Some(KspToolchain::Ksp2 {
            aa_jar: jars.aa,
            api_jar: jars.api,
            common_deps_jar: jars.common_deps,
            coroutines_jar: cj,
        })),
        None => {
            ui::status_warn(
                "Warning",
                &format!(
                    "IntelliJ coroutines {coroutines_version} not found; \
                     KSP2 may not work correctly"
                ),
            );
            Ok(None)
        }
    }
}

// Read from the POM of the cached `symbol-processing-aa` artifact when there is
// one, and otherwise from a known-good default.
async fn resolve_ksp2_coroutines_version(cache: &LocalCache, ksp_version: &str) -> String {
    let pom_path = cache.artifact_dir(KSP_GROUP, KSP_AA_ARTIFACT, ksp_version);
    let pom_file = pom_path.join(format!("{KSP_AA_ARTIFACT}-{ksp_version}.pom"));

    if let Ok(content) = std::fs::read_to_string(&pom_file) {
        if let Some(ver) = extract_pom_dep_version(&content, INTELLIJ_COROUTINES_GROUP, INTELLIJ_COROUTINES_ARTIFACT) {
            return ver;
        }
    }

    INTELLIJ_COROUTINES_DEFAULT_VERSION.to_string()
}

pub(super) fn extract_pom_dep_version(pom_xml: &str, group: &str, artifact: &str) -> Option<String> {
    let group_tag = format!("<groupId>{group}</groupId>");
    let artifact_tag = format!("<artifactId>{artifact}</artifactId>");

    for chunk in pom_xml.split("<dependency>") {
        if chunk.contains(&group_tag) && chunk.contains(&artifact_tag) {
            if let Some(start) = chunk.find("<version>") {
                let rest = &chunk[start + 9..];
                if let Some(end) = rest.find("</version>") {
                    return Some(rest[..end].to_string());
                }
            }
        }
    }
    None
}

/// The three JARs a standalone KSP2 release ships, in the cache.
pub(super) struct Jars {
    pub(super) aa: PathBuf,
    pub(super) api: PathBuf,
    pub(super) common_deps: PathBuf,
}

struct Release {
    aa: Vec<u8>,
    api: Vec<u8>,
    common_deps: Vec<u8>,
    /// The `aa` POM, which names the coroutines version. Absent on a release
    /// that ships none, which costs only that version its default.
    pom: Option<Vec<u8>>,
}

// `Ok(None)` means the release does not exist or does not carry them, which is
// not an error: a version read from a manifest need not be published.
async fn from_github(cache: &LocalCache, ksp_version: &str) -> miette::Result<Option<Jars>> {
    if let Some(jars) = cached(cache, ksp_version) {
        return Ok(Some(jars));
    }

    ui::status("Downloading", &format!("KSP {ksp_version} from GitHub"));
    let Some(archive) = download(&GITHUB, ksp_version).await? else {
        return Ok(None);
    };

    let Some(release) = Release::extract(&archive, ksp_version)? else {
        ui::status_warn("Warning", "required KSP JARs not found in the release archive");
        return Ok(None);
    };

    let jars = release.install(cache, ksp_version)?;
    ui::status("Installed", &format!("KSP {ksp_version}"));
    Ok(Some(jars))
}

// Answers only when a previous run cached all three JARs.
fn cached(cache: &LocalCache, ksp_version: &str) -> Option<Jars> {
    Some(Jars {
        aa: cache.get_jar(KSP_GROUP, KSP_AA_ARTIFACT, ksp_version, None)?,
        api: cache.get_jar(KSP_GROUP, KSP_API_ARTIFACT, ksp_version, None)?,
        common_deps: cache.get_jar(KSP_GROUP, KSP_COMMON_DEPS_ARTIFACT, ksp_version, None)?,
    })
}

/// Where a KSP release is read from. GitHub serves the metadata and the asset
/// from different hosts, which is what gives the digest below its worth: the
/// two answers have to agree, and only one of them carries the bytes.
struct Hosts<'a> {
    api: &'a str,
    assets: &'a str,
}

const GITHUB: Hosts<'static> = Hosts {
    api: "https://api.github.com",
    assets: "https://github.com",
};

const ARCHIVE: &str = "artifacts.zip";

// GitHub is no Maven repository, but the fetch wants everything the Maven path
// already has -- retries, `Retry-After`, a rate limit reported as one, and a
// progress bar for 170-odd megabytes -- and asking anonymously is a repository
// with no credentials.
fn anonymously(url: &str) -> Repository {
    Repository::from_entry("github", &kargo_core::manifest::RepositoryEntry::Url(url.to_string()))
}

async fn download(hosts: &Hosts<'_>, ksp_version: &str) -> miette::Result<Option<Vec<u8>>> {
    if kargo_util::net::offline() {
        return Err(kargo_util::net::refuse(&format!("KSP {ksp_version}"), "the KSP jar cache").into());
    }

    let client = kargo_maven::download::build_client()?;
    let github = anonymously(hosts.assets);
    let url = format!("{}/google/ksp/releases/download/{ksp_version}/{ARCHIVE}", hosts.assets);
    let label = format!("KSP {ksp_version}");

    // A 404 is a version nobody published, which a manifest is free to name.
    let Some(bytes) = kargo_maven::download::artifact(&client, &github, &url, &label).await? else {
        ui::status_warn("Warning", &format!("KSP {ksp_version} is not published on GitHub"));
        return Ok(None);
    };

    let Some(expected) = published_digest(&client, &github, hosts, ksp_version).await? else {
        ui::status_warn(
            "Warning",
            &format!("KSP {ksp_version}: GitHub published no digest to check the archive against"),
        );
        return Ok(Some(bytes));
    };

    let actual = kargo_util::hash::sha256_bytes(&bytes);
    if actual != expected {
        return Err(Integrity::Release {
            message: format!(
                "The KSP {ksp_version} archive is not the one the release publishes.\n  \
                 expected: {expected}\n  \
                 received: {actual}\n  \
                 from:     {url}"
            ),
        }
        .into());
    }

    Ok(Some(bytes))
}

// What the release says its own asset hashes to, which is the only record of
// these bytes there is: the version comes from the manifest, so Kargo cannot
// carry a digest for it, and a GitHub release has no sidecar beside the file
// the way a Maven repository does.
//
// `Ok(None)` is metadata that was read and carries no digest for the archive,
// which leaves it unchecked -- the same call `checksum::verify` makes for a
// repository that publishes no sidecar. Metadata that is absent, unreachable or
// unparseable is an error instead: a check that disappears when the request
// behind it fails is one nobody can rely on, and these jars go into a store
// that is read by path afterwards and never hashed again.
async fn published_digest(
    client: &reqwest::Client,
    repo: &Repository,
    hosts: &Hosts<'_>,
    ksp_version: &str,
) -> miette::Result<Option<String>> {
    let url = format!("{}/repos/google/ksp/releases/tags/{ksp_version}", hosts.api);
    let Some(body) = kargo_maven::download::text(client, repo, &url).await? else {
        return Err(KargoError::Network {
            message: format!("The KSP {ksp_version} archive downloaded, but its release metadata is not at {url}"),
        }
        .into());
    };
    let release: serde_json::Value = serde_json::from_str(&body).map_err(|e| KargoError::Network {
        message: format!("The KSP release metadata at {url} did not parse: {e}"),
    })?;

    Ok(archive_digest(&release))
}

fn archive_digest(release: &serde_json::Value) -> Option<String> {
    release
        .get("assets")?
        .as_array()?
        .iter()
        .find(|asset| asset.get("name").and_then(serde_json::Value::as_str) == Some(ARCHIVE))?
        .get("digest")?
        .as_str()?
        .strip_prefix("sha256:")
        .map(str::to_owned)
}

impl Release {
    // Entries are matched by their full path in the archive's Maven layout: the
    // release also carries sources and javadoc JARs, whose file names differ
    // from the ones wanted here only by a classifier.
    fn extract(zip_bytes: &[u8], ksp_version: &str) -> miette::Result<Option<Self>> {
        let mut archive = zip::ZipArchive::new(std::io::Cursor::new(zip_bytes)).map_err(|e| KargoError::Fs {
            message: format!("Failed to open the KSP zip: {e}"),
        })?;

        let aa_jar = entry_path(KSP_AA_ARTIFACT, ksp_version, "jar");
        let api_jar = entry_path(KSP_API_ARTIFACT, ksp_version, "jar");
        let deps_jar = entry_path(KSP_COMMON_DEPS_ARTIFACT, ksp_version, "jar");
        let aa_pom = entry_path(KSP_AA_ARTIFACT, ksp_version, "pom");
        let (mut aa, mut api, mut common_deps, mut pom) = (None, None, None, None);

        for i in 0..archive.len() {
            let mut file = archive.by_index(i).map_err(|e| KargoError::Fs {
                message: format!("Failed to read a KSP zip entry: {e}"),
            })?;
            // The loop matches four exact paths, so an entry whose name will
            // not decode can never be one of them.
            let Ok(name) = file.name().map(|n| n.to_string()) else {
                continue;
            };

            if name == aa_jar {
                aa = Some(read_entry(&mut file, &name)?);
            } else if name == api_jar {
                api = Some(read_entry(&mut file, &name)?);
            } else if name == deps_jar {
                common_deps = Some(read_entry(&mut file, &name)?);
            } else if name == aa_pom {
                // A POM that will not read costs the coroutines version its
                // default, which is not worth failing the download over.
                pom = read_entry(&mut file, &name).ok();
            } else {
                continue;
            }

            // The archive lists one directory per artifact, so the `aa` POM
            // is reached before the last JAR is. A release that ordered its
            // entries otherwise would lose the POM here, and with it the
            // coroutines version -- which falls back to a default.
            if aa.is_some() && api.is_some() && common_deps.is_some() {
                break;
            }
        }

        Ok(match (aa, api, common_deps) {
            (Some(aa), Some(api), Some(common_deps)) => Some(Self {
                aa,
                api,
                common_deps,
                pom,
            }),
            _ => None,
        })
    }

    // The POM goes beside the `aa` JAR.
    fn install(self, cache: &LocalCache, ksp_version: &str) -> miette::Result<Jars> {
        let jars = Jars {
            aa: cache.put_jar(KSP_GROUP, KSP_AA_ARTIFACT, ksp_version, None, &self.aa)?,
            api: cache.put_jar(KSP_GROUP, KSP_API_ARTIFACT, ksp_version, None, &self.api)?,
            common_deps: cache.put_jar(
                KSP_GROUP,
                KSP_COMMON_DEPS_ARTIFACT,
                ksp_version,
                None,
                &self.common_deps,
            )?,
        };

        if let Some(pom) = self.pom {
            write_pom(cache, ksp_version, &pom);
        }
        Ok(jars)
    }
}

fn entry_path(artifact: &str, version: &str, extension: &str) -> String {
    let group_path = KSP_GROUP.replace('.', "/");
    format!("{group_path}/{artifact}/{version}/{artifact}-{version}.{extension}")
}

fn read_entry(file: &mut impl Read, name: &str) -> miette::Result<Vec<u8>> {
    let mut buf = Vec::new();
    file.read_to_end(&mut buf).map_err(|e| KargoError::Fs {
        message: format!("Failed to extract {name} from the KSP archive: {e}"),
    })?;
    Ok(buf)
}

// `resolve_ksp2_coroutines_version` reads the POM back from the cache rather
// than from the archive. A failure costs the coroutines version its default, so
// it is logged rather than propagated.
fn write_pom(cache: &LocalCache, ksp_version: &str, pom: &[u8]) {
    let dir = cache.artifact_dir(KSP_GROUP, KSP_AA_ARTIFACT, ksp_version);
    if let Err(e) = std::fs::create_dir_all(&dir) {
        tracing::warn!("Failed to create KSP POM directory {}: {e}", dir.display());
        return;
    }
    if let Err(e) = std::fs::write(dir.join(format!("{KSP_AA_ARTIFACT}-{ksp_version}.pom")), pom) {
        tracing::warn!("Failed to write KSP POM file: {e}");
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::path::Path;

    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    /// A standalone version, which is what sends provisioning to GitHub.
    const VERSION: &str = "2.3.0";

    /// A release archive carrying the given entries, in the Maven layout.
    fn archive(entries: &[(String, &str)]) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for (name, body) in entries {
            writer
                .start_file(name.as_str(), zip::write::SimpleFileOptions::default())
                .expect("the in-memory archive accepts an entry");
            writer
                .write_all(body.as_bytes())
                .expect("the in-memory archive is writable");
        }
        writer.finish().expect("the archive is complete").into_inner()
    }

    /// The three JAR entries a usable release carries.
    fn jar_entries() -> Vec<(String, &'static str)> {
        vec![
            (entry_path(KSP_AA_ARTIFACT, VERSION, "jar"), "aa"),
            (entry_path(KSP_API_ARTIFACT, VERSION, "jar"), "api"),
            (entry_path(KSP_COMMON_DEPS_ARTIFACT, VERSION, "jar"), "common-deps"),
        ]
    }

    fn seed_standalone_jars(cache: &LocalCache) {
        for artifact in [KSP_AA_ARTIFACT, KSP_API_ARTIFACT, KSP_COMMON_DEPS_ARTIFACT] {
            cache
                .put_jar(KSP_GROUP, artifact, VERSION, None, b"jar")
                .expect("the temp cache is writable");
        }
    }

    #[test]
    fn an_entry_path_follows_the_archive_maven_layout() {
        assert_eq!(
            entry_path(KSP_AA_ARTIFACT, "2.3.0", "jar"),
            "com/google/devtools/ksp/symbol-processing-aa/2.3.0/symbol-processing-aa-2.3.0.jar",
            "entries are matched by their full path, so a wrong layout silently finds nothing"
        );
    }

    #[test]
    fn a_release_is_cached_only_once_all_three_jars_are_there() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let cache = LocalCache::new(tmp.path());
        cache
            .put_jar(KSP_GROUP, KSP_AA_ARTIFACT, VERSION, None, b"jar")
            .expect("the temp cache is writable");

        assert!(
            cached(&cache, VERSION).is_none(),
            "two thirds of a release cannot run, so it has to be fetched again"
        );

        seed_standalone_jars(&cache);
        assert!(
            cached(&cache, VERSION).is_some(),
            "a complete release in the cache is what makes a second build skip the download"
        );
    }

    #[test]
    fn a_release_is_extracted_with_the_pom_that_names_its_coroutines_version() {
        let mut entries = jar_entries();
        // Beside its own JAR, which is where the archive's Maven layout puts
        // it: extraction stops at the last JAR, so a POM after that is lost.
        entries.insert(1, (entry_path(KSP_AA_ARTIFACT, VERSION, "pom"), "<project/>"));

        let release = Release::extract(&archive(&entries), VERSION)
            .expect("a well-formed archive is not a failure")
            .expect("all three JARs are present");

        assert_eq!(release.aa, b"aa", "each JAR is read from its own entry");
        assert_eq!(
            release.common_deps, b"common-deps",
            "each JAR is read from its own entry"
        );
        assert_eq!(
            release.pom.as_deref(),
            Some(b"<project/>".as_slice()),
            "the POM is what names the coroutines version a later build needs"
        );
    }

    #[test]
    fn a_release_without_a_pom_is_still_a_release() {
        let release = Release::extract(&archive(&jar_entries()), VERSION)
            .expect("a well-formed archive is not a failure")
            .expect("all three JARs are present");

        assert!(
            release.pom.is_none(),
            "a release that ships no POM costs the coroutines version its default, nothing more"
        );
    }

    #[test]
    fn a_classifier_jar_is_not_mistaken_for_the_artifact() {
        let mut entries = jar_entries();
        entries[0].0 = entries[0].0.replace(".jar", "-sources.jar");

        let release = Release::extract(&archive(&entries), VERSION).expect("a partial archive is not a failure");

        assert!(
            release.is_none(),
            "the sources JAR holds no classes, so taking it for the real one would fail at class load"
        );
    }

    #[test]
    fn an_archive_missing_a_jar_yields_no_release() {
        let entries = jar_entries()[..2].to_vec();

        let release = Release::extract(&archive(&entries), VERSION).expect("a partial archive is not a failure");

        assert!(
            release.is_none(),
            "KSP2 needs all three JARs, so two of them is the same as none"
        );
    }

    #[test]
    fn an_archive_that_is_not_a_zip_is_an_error() {
        let err = Release::extract(b"404: Not Found", VERSION)
            .map(|release| release.is_some())
            .expect_err("a response that is not an archive is a failure");

        assert!(
            format!("{err:?}").contains("KSP zip"),
            "the message has to say what failed to open: {err:?}"
        );
    }

    #[tokio::test]
    async fn installing_a_release_caches_the_jars_and_the_coroutines_version() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let cache = LocalCache::new(tmp.path());
        let pom = format!(
            "<project><dependencies><dependency>\
             <groupId>{INTELLIJ_COROUTINES_GROUP}</groupId>\
             <artifactId>{INTELLIJ_COROUTINES_ARTIFACT}</artifactId>\
             <version>1.9.0-intellij-2</version>\
             </dependency></dependencies></project>"
        );
        let release = Release {
            aa: b"aa".to_vec(),
            api: b"api".to_vec(),
            common_deps: b"common-deps".to_vec(),
            pom: Some(pom.into_bytes()),
        };

        let jars = release.install(&cache, VERSION).expect("the temp cache is writable");

        for jar in [&jars.aa, &jars.api, &jars.common_deps] {
            assert!(
                jar.is_file(),
                "{} has to be in the cache to be put on a classpath",
                jar.display()
            );
        }
        assert_eq!(
            resolve_ksp2_coroutines_version(&cache, VERSION).await,
            "1.9.0-intellij-2",
            "the POM is cached so the version comes from the release rather than the default"
        );
    }

    #[tokio::test]
    async fn the_coroutines_version_falls_back_when_no_pom_was_cached() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let cache = LocalCache::new(tmp.path());

        assert_eq!(
            resolve_ksp2_coroutines_version(&cache, VERSION).await,
            INTELLIJ_COROUTINES_DEFAULT_VERSION,
            "a release that shipped no POM still has to resolve to something that works"
        );
    }

    /// Both hosts on one mock: GitHub answers for the metadata and the asset
    /// from two of them, and a test only needs the paths to differ.
    async fn serving(archive: &[u8], assets_json: &str) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/google/ksp/releases/download/{VERSION}/artifacts.zip")))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(archive.to_vec()))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/repos/google/ksp/releases/tags/{VERSION}")))
            .respond_with(ResponseTemplate::new(200).set_body_string(assets_json.to_string()))
            .mount(&server)
            .await;
        server
    }

    fn published(digest: &str) -> String {
        format!(r#"{{"assets":[{{"name":"artifacts.zip","digest":"sha256:{digest}"}}]}}"#)
    }

    #[tokio::test]
    async fn an_archive_that_is_not_the_published_one_is_refused() {
        let archive = archive(&[("whatever".to_string(), "bytes")]);
        let server = serving(&archive, &published(&"0".repeat(64))).await;
        let uri = server.uri();

        let err = download(
            &Hosts {
                api: &uri,
                assets: &uri,
            },
            VERSION,
        )
        .await
        .expect_err("bytes the release does not vouch for are not bytes to unzip into the store");

        let rendered = format!("{err:?}");
        assert!(
            rendered.contains("kargo::release_asset"),
            "a release that served something else is not a connection to diagnose: {rendered}"
        );
        assert!(
            rendered.contains(&kargo_util::hash::sha256_bytes(&archive)),
            "and the message names what arrived as well as what was expected: {rendered}"
        );
    }

    #[tokio::test]
    async fn an_archive_matching_the_published_digest_is_taken() {
        let archive = archive(&[("whatever".to_string(), "bytes")]);
        let digest = kargo_util::hash::sha256_bytes(&archive);
        let server = serving(&archive, &published(&digest)).await;
        let uri = server.uri();

        let got = download(
            &Hosts {
                api: &uri,
                assets: &uri,
            },
            VERSION,
        )
        .await
        .expect("the archive is the published one")
        .expect("so it is returned");

        assert_eq!(got, archive, "the checked bytes are the ones installed");
    }

    #[tokio::test]
    async fn metadata_that_cannot_be_read_is_not_an_absent_digest() {
        let archive = archive(&[("whatever".to_string(), "bytes")]);
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/google/ksp/releases/download/{VERSION}/artifacts.zip")))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(archive.clone()))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/repos/google/ksp/releases/tags/{VERSION}")))
            .respond_with(ResponseTemplate::new(503).insert_header("retry-after", "0"))
            .mount(&server)
            .await;
        let uri = server.uri();

        download(
            &Hosts {
                api: &uri,
                assets: &uri,
            },
            VERSION,
        )
        .await
        .expect_err("a check that disappears when its own request fails is one nobody can rely on");
    }

    #[tokio::test]
    async fn metadata_that_is_not_json_is_not_an_absent_digest() {
        let archive = archive(&[("whatever".to_string(), "bytes")]);
        let server = serving(&archive, "<html>not the API you were looking for</html>").await;
        let uri = server.uri();

        let err = download(
            &Hosts {
                api: &uri,
                assets: &uri,
            },
            VERSION,
        )
        .await
        .expect_err("metadata this cannot read is not metadata saying there is nothing to check");

        assert!(
            format!("{err:?}").contains("did not parse"),
            "and it has to say that is what happened: {err:?}"
        );
    }

    /// GitHub computes these itself, so metadata without one is unexpected
    /// rather than impossible -- and the call it is reached through is rate
    /// limited per address. Unchecked beats refusing to build.
    #[tokio::test]
    async fn a_release_that_publishes_no_digest_leaves_the_archive_unchecked() {
        let archive = archive(&[("whatever".to_string(), "bytes")]);

        for metadata in [
            r#"{"assets":[{"name":"artifacts.zip"}]}"#,
            r#"{"assets":[]}"#,
            r#"{"assets":[{"name":"artifacts.zip","digest":"md5:900150983cd24fb0d6963f7d28e17f72"}]}"#,
        ] {
            let server = serving(&archive, metadata).await;
            let uri = server.uri();

            let got = download(
                &Hosts {
                    api: &uri,
                    assets: &uri,
                },
                VERSION,
            )
            .await
            .unwrap_or_else(|e| panic!("nothing to check against is not a failure, for {metadata}: {e}"))
            .expect("and the archive still arrives");

            assert_eq!(got, archive, "unchanged by a check that could not run: {metadata}");
        }
    }

    #[tokio::test]
    async fn an_archive_whose_release_has_no_metadata_is_refused() {
        let archive = archive(&[("whatever".to_string(), "bytes")]);
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/google/ksp/releases/download/{VERSION}/artifacts.zip")))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(archive))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/repos/google/ksp/releases/tags/{VERSION}")))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        let uri = server.uri();

        let err = download(
            &Hosts {
                api: &uri,
                assets: &uri,
            },
            VERSION,
        )
        .await
        .expect_err("an archive whose release says nothing about it is not one to install");

        assert!(
            format!("{err:?}").contains("not at"),
            "a release serving the asset but no metadata is a broken assumption, not a release              that published no digest: {err:?}"
        );
    }

    #[tokio::test]
    async fn a_version_nobody_published_is_no_toolchain_rather_than_a_failure() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        let uri = server.uri();

        let got = download(
            &Hosts {
                api: &uri,
                assets: &uri,
            },
            VERSION,
        )
        .await
        .expect("a manifest is free to name a version that does not exist");

        assert!(
            got.is_none(),
            "which leaves the caller without a KSP toolchain rather than with a failed build"
        );
    }

    #[tokio::test]
    async fn a_cached_release_is_returned_without_reaching_github() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let cache = LocalCache::new(tmp.path());
        seed_standalone_jars(&cache);

        let jars = from_github(&cache, VERSION)
            .await
            .expect("a cached release needs no network")
            .expect("all three JARs are cached");

        assert!(jars.aa.is_file(), "the cached JAR is the one returned");
    }

    #[tokio::test]
    async fn a_fully_cached_ksp2_toolchain_resolves_offline() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let cache = LocalCache::new(tmp.path());
        seed_standalone_jars(&cache);
        cache
            .put_jar(
                INTELLIJ_COROUTINES_GROUP,
                INTELLIJ_COROUTINES_ARTIFACT,
                INTELLIJ_COROUTINES_DEFAULT_VERSION,
                None,
                b"jar",
            )
            .expect("the temp cache is writable");

        // No repositories at all: every jar is cached, so none is wanted, and
        // an empty list proves nothing reached for one.
        let toolchain = ensure_ksp_toolchain(&cache, &[], VERSION)
            .await
            .expect("every JAR is cached, so nothing is downloaded")
            .expect("a complete toolchain");

        match toolchain {
            KspToolchain::Ksp2 { coroutines_jar, .. } => assert!(
                coroutines_jar.is_file(),
                "KSP2 loads the IntelliJ coroutines build at run time, so its JAR has to be real"
            ),
            KspToolchain::Ksp1 { .. } => panic!("{VERSION} has no `-`, so it is a standalone release"),
        }
    }

    #[test]
    fn a_pom_naming_no_coroutines_dependency_has_no_version_to_give() {
        let pom = "<project><dependencies><dependency>\
                   <groupId>org.jetbrains.kotlin</groupId>\
                   <artifactId>kotlin-stdlib</artifactId><version>2.3.0</version>\
                   </dependency></dependencies></project>";

        let version = extract_pom_dep_version(pom, INTELLIJ_COROUTINES_GROUP, INTELLIJ_COROUTINES_ARTIFACT);

        assert!(
            version.is_none(),
            "a POM without the dependency names no version: {version:?}"
        );
    }

    #[test]
    fn the_pom_version_is_read_from_the_matching_dependency() {
        let pom = format!(
            "<project><dependencies>\
             <dependency><groupId>org.jetbrains.kotlin</groupId>\
             <artifactId>kotlin-stdlib</artifactId><version>2.3.0</version></dependency>\
             <dependency><groupId>{INTELLIJ_COROUTINES_GROUP}</groupId>\
             <artifactId>{INTELLIJ_COROUTINES_ARTIFACT}</artifactId>\
             <version>1.8.0-intellij-14</version></dependency>\
             </dependencies></project>"
        );

        let version = extract_pom_dep_version(&pom, INTELLIJ_COROUTINES_GROUP, INTELLIJ_COROUTINES_ARTIFACT);

        assert_eq!(
            version.as_deref(),
            Some("1.8.0-intellij-14"),
            "the version has to come from the dependency that matches both coordinates"
        );
    }

    #[test]
    fn writing_the_pom_into_an_unwritable_place_is_not_fatal() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let blocked = tmp.path().join("blocked");
        std::fs::write(&blocked, "a file where the cache root should be").expect("the temp dir is writable");
        let cache = LocalCache::from_root(blocked.join("dependencies"));

        write_pom(&cache, VERSION, b"<project/>");

        assert!(
            !Path::new(&cache.artifact_dir(KSP_GROUP, KSP_AA_ARTIFACT, VERSION)).exists(),
            "a POM that cannot be written costs the coroutines version its default, not the build"
        );
    }
}
