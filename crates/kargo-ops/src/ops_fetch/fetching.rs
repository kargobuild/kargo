//! Downloading the jars a resolution needs but the cache does not have.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use kargo_maven::cache::LocalCache;
use kargo_maven::download;
use kargo_maven::repository::Repository;
use kargo_resolver::resolver::ResolvedArtifact;
use kargo_util::hash::sha256_bytes;
use kargo_util::ui;
use reqwest::Client;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use super::cached::coord_key;

const MAX_CONCURRENT_DOWNLOADS: usize = 8;

/// What to fetch, and where from.
pub(super) struct Request<'a> {
    pub(super) artifacts: Vec<&'a ResolvedArtifact>,
    pub(super) repos: &'a [Repository],
    pub(super) cache: &'a LocalCache,
    pub(super) client: &'a Client,
    /// What the file being replaced recorded, where it recorded anything. A
    /// repair is what this exists for: the jar it deleted disagreed with this
    /// digest, and its replacement has to agree with it.
    pub(super) expected: &'a BTreeMap<String, String>,
}

/// What a download learned about one artifact.
pub(super) struct Fetched {
    /// The jar's SHA-256.
    pub(super) checksum: String,
    /// The repository that actually served it, which is the only place the
    /// lockfile's provenance can honestly come from.
    pub(super) source: String,
}

/// Download every missing jar, returning what each that arrived told us.
///
/// Downloads are network-bound and independent, so they run concurrently
/// under a semaphore rather than one at a time.
pub(super) async fn download_all(request: &Request<'_>, verbose: bool) -> miette::Result<HashMap<String, Fetched>> {
    if request.artifacts.is_empty() {
        return Ok(HashMap::new());
    }

    let semaphore = Arc::new(Semaphore::new(MAX_CONCURRENT_DOWNLOADS));
    let mut tasks = JoinSet::new();

    for artifact in &request.artifacts {
        let key = coord_key(artifact);
        let coord = Coord {
            group: artifact.group.clone(),
            artifact: artifact.artifact.clone(),
            version: artifact.version.clone(),
            packaging: artifact.packaging.clone(),
        };
        let repos = request.repos.to_vec();
        let client = request.client.clone();
        let cache = request.cache.clone();
        let permit = semaphore.clone();
        let expected = super::cached::recorded_digest(request.expected, &key).map(str::to_owned);

        tasks.spawn(async move {
            let _permit = permit.acquire().await;
            fetch_one(&client, &repos, &cache, &coord, expected.as_deref())
                .await
                .map(|fetched| fetched.map(|fetched| (key, fetched)))
        });
    }

    let mut checksums = HashMap::new();
    while let Some(finished) = tasks.join_next().await {
        match finished {
            Ok(Ok(Some((key, fetched)))) => {
                checksums.insert(key, fetched);
            }
            // Found in no repository. Reported below rather than failed on:
            // a resolution can name an artifact that publishes no jar.
            Ok(Ok(None)) => {}
            Ok(Err(e)) => return Err(e),
            Err(e) => {
                return Err(kargo_util::errors::KargoError::Network {
                    message: format!("download task failed: {e}"),
                }
                .into())
            }
        }
    }

    if verbose {
        warn_about_missing(&request.artifacts, &checksums);
    }
    Ok(checksums)
}

struct Coord {
    group: String,
    artifact: String,
    version: String,
    packaging: String,
}

async fn fetch_one(
    client: &Client,
    repos: &[Repository],
    cache: &LocalCache,
    coord: &Coord,
    expected: Option<&str>,
) -> miette::Result<Option<Fetched>> {
    let Coord {
        group,
        artifact: name,
        version,
        packaging,
    } = coord;

    refuse_before_requesting(cache, coord)?;

    let mut failures = Vec::new();
    let mut served_other_bytes = false;

    for repo in repos {
        let url = repo.artifact_url(group, name, version, packaging);
        match download::artifact(client, repo, &url, &format!("{name}:{version}")).await {
            Ok(Some(data)) => {
                kargo_maven::checksum::verify(client, repo, &url, &data).await?;

                // The sidecar above is the repository's own: it says these are
                // the bytes it meant to serve, not that they are the ones locked.
                let digest = sha256_bytes(&data);
                if expected.is_some_and(|locked| locked != digest) {
                    served_other_bytes = true;
                    failures.push(format!("{}: served {digest}", repo.name));
                    continue;
                }

                cache.put_artifact(group, name, version, packaging, &data)?;
                unpack_if_android(cache, coord)?;
                return Ok(Some(Fetched {
                    checksum: digest,
                    source: repo.url.clone(),
                }));
            }
            // Not here, or here but unreachable: either way the next
            // repository gets a turn, and only a clean sweep is a failure.
            Ok(None) => {}
            Err(e) => failures.push(format!("{}: {e}", repo.name)),
        }
    }

    if served_other_bytes {
        return Err(kargo_util::errors::KargoError::Checksum {
            message: format!(
                "No repository served the {group}:{name}:{version} that Kargo.lock records.\n  \
                 expected: {}\n  \
                 served:   {}\n  \
                 Nothing was cached. Either the artifact was republished under a fixed version or \
                 a repository is answering for one it does not hold; `kargo update` moves to what \
                 is published now, and deleting Kargo.lock accepts it at this version.",
                expected.unwrap_or_default(),
                failures.join("; ")
            ),
        }
        .into());
    }

    if !failures.is_empty() {
        return Err(kargo_util::errors::KargoError::Network {
            message: format!(
                "no repository served {group}:{name}:{version} ({})",
                failures.join("; ")
            ),
        }
        .into());
    }

    Ok(None)
}

// Said here rather than at the download, because this is the layer that knows
// which coordinate is missing and which cache it is missing from.
fn refuse_before_requesting(cache: &LocalCache, coord: &Coord) -> miette::Result<()> {
    let Coord {
        group,
        artifact: name,
        version,
        ..
    } = coord;

    if kargo_util::net::offline() && !cache.has_artifact(group, name, version) {
        // Every directory, not just the store: since the cache became
        // machine-wide a lookup consults the shared store *and* the project's
        // own `.kargo/dependencies`, and naming one of two would send the
        // reader to populate a directory that was already searched.
        return Err(kargo_util::net::refuse(&format!("{group}:{name}:{version}"), &cache.searched()).into());
    }

    // Before the first request, not after the response: the coordinate came
    // from a lockfile, which a `.module` file's redirect wrote.
    if let Some(part) = kargo_maven::repository::escapes_layout(group, name, version) {
        return Err(kargo_util::errors::KargoError::MavenMetadata {
            message: format!("refusing to fetch {group}:{name}:{version}: `{part}` addresses a path of its own"),
        }
        .into());
    }

    Ok(())
}

fn unpack_if_android(cache: &LocalCache, coord: &Coord) -> miette::Result<()> {
    if coord.packaging != kargo_maven::aar::PACKAGING {
        return Ok(());
    }
    cache
        .unpack_aar(&coord.group, &coord.artifact, &coord.version)
        .map(|_| ())
}

fn warn_about_missing(artifacts: &[&ResolvedArtifact], downloaded: &HashMap<String, Fetched>) {
    for artifact in artifacts {
        if downloaded.contains_key(&coord_key(artifact)) {
            continue;
        }
        ui::status_warn(
            "Warning",
            &format!(
                "JAR not found for {}:{}:{}",
                artifact.group, artifact.artifact, artifact.version
            ),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::io::Write;

    use kargo_core::dependency::{AAR_PACKAGING, JAR_PACKAGING};
    use kargo_core::manifest::RepositoryEntry;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const GROUP: &str = "androidx.appcompat";
    const ARTIFACT: &str = "appcompat";
    const VERSION: &str = "1.7.0";

    fn coord(packaging: &str) -> Coord {
        Coord {
            group: GROUP.to_string(),
            artifact: ARTIFACT.to_string(),
            version: VERSION.to_string(),
            packaging: packaging.to_string(),
        }
    }

    fn archive_bytes() -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default();
        for (name, bytes) in [
            ("AndroidManifest.xml", &b"<manifest/>"[..]),
            ("classes.jar", &b"not really a jar"[..]),
        ] {
            writer.start_file(name, options).expect("an entry");
            writer.write_all(bytes).expect("the entry is writable");
        }
        writer.finish().expect("the archive closes").into_inner()
    }

    /// A repository serving the archive at its Maven layout, and 404 for
    /// everything else — the checksum sidecars included, which is the "no
    /// checksum published" case the protocol allows.
    async fn serving(body: Vec<u8>, filename: &str) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/androidx/appcompat/appcompat/1.7.0/{filename}")))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(body))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        server
    }

    fn repos(server: &MockServer) -> Vec<Repository> {
        vec![Repository::from_entry("mock", &RepositoryEntry::Url(server.uri()))]
    }

    #[tokio::test]
    async fn a_jar_that_is_not_the_locked_one_is_neither_cached_nor_recorded() {
        let server = serving(b"not really a jar".to_vec(), "appcompat-1.7.0.jar").await;
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let cache = LocalCache::from_root(tmp.path().to_path_buf());
        let client = download::build_client().expect("the client builder is given no invalid option");

        let outcome = fetch_one(
            &client,
            &repos(&server),
            &cache,
            &coord(JAR_PACKAGING),
            Some("8c25c1bf85d4c0d9c0ea0b1a1c60fcca0b7cdbd9ea4f2b0bf1e7eb0ee2d4b40a"),
        )
        .await;

        let Err(err) = outcome else {
            panic!("a repository answering with other bytes under a fixed version is the case");
        };
        let rendered = format!("{err:?}");
        assert!(
            rendered.contains("8c25c1bf") && rendered.contains(ARTIFACT),
            "the message names what was expected and of what: {rendered}"
        );
        assert!(
            cache.get_jar(GROUP, ARTIFACT, VERSION, None).is_none(),
            "and the cache is as it was: publishing first and checking afterwards is how a \
             rejected download becomes the next command's input"
        );
    }

    #[tokio::test]
    async fn a_jar_matching_the_lockfile_is_cached() {
        let body = b"not really a jar".to_vec();
        let server = serving(body.clone(), "appcompat-1.7.0.jar").await;
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let cache = LocalCache::from_root(tmp.path().to_path_buf());
        let client = download::build_client().expect("the client builder is given no invalid option");

        let fetched = fetch_one(
            &client,
            &repos(&server),
            &cache,
            &coord(JAR_PACKAGING),
            Some(&sha256_bytes(&body)),
        )
        .await
        .expect("the bytes are the ones recorded")
        .expect("and they arrived");

        assert_eq!(
            fetched.checksum,
            sha256_bytes(&body),
            "a repair that satisfies the pin records the same digest it was checked against"
        );
        assert!(cache.get_jar(GROUP, ARTIFACT, VERSION, None).is_some());
    }

    #[tokio::test]
    async fn an_aar_is_downloaded_under_its_own_extension_and_unpacked() {
        let server = serving(archive_bytes(), "appcompat-1.7.0.aar").await;
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let cache = LocalCache::from_root(tmp.path().to_path_buf());
        let client = download::build_client().expect("the client builder is given no invalid option");

        let fetched = fetch_one(&client, &repos(&server), &cache, &coord(AAR_PACKAGING), None)
            .await
            .expect("the repository serves the archive")
            .expect("and it arrived");

        assert_eq!(fetched.source, server.uri(), "the lockfile records who served it");
        assert!(
            !fetched.checksum.is_empty(),
            "the archive is hashed exactly as a jar is, so `Kargo.lock` can lock it"
        );
        assert!(
            cache
                .get_artifact(GROUP, ARTIFACT, VERSION, AAR_PACKAGING)
                .is_some_and(|p| p.extension().is_some_and(|e| e == "aar")),
            "asking for a jar would have 404ed, and storing it as one would hide it \
             from every later lookup"
        );
        assert!(
            cache
                .get_aar(GROUP, ARTIFACT, VERSION)
                .is_some_and(|unpacked| unpacked.classes.is_some()),
            "unpacking happens as the archive arrives, so a build finds classes.jar \
             on disk whether the fetch was its own command or the one a build runs"
        );
    }

    #[tokio::test]
    async fn a_jar_is_still_downloaded_as_a_jar() {
        let server = serving(b"not really a jar".to_vec(), "appcompat-1.7.0.jar").await;
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let cache = LocalCache::from_root(tmp.path().to_path_buf());
        let client = download::build_client().expect("the client builder is given no invalid option");

        fetch_one(&client, &repos(&server), &cache, &coord(JAR_PACKAGING), None)
            .await
            .expect("the repository serves the jar")
            .expect("and it arrived");

        assert!(
            cache.get_jar(GROUP, ARTIFACT, VERSION, None).is_some(),
            "the ordinary case has to keep working unchanged"
        );
        assert!(
            cache.get_aar(GROUP, ARTIFACT, VERSION).is_none(),
            "and nothing was unpacked, since there is no archive"
        );
    }

    /// A repository that has neither is not a failure: the resolution can name
    /// an artifact that publishes no file at all, and the caller reports it.
    #[tokio::test]
    async fn a_coordinate_no_repository_serves_is_not_an_error() {
        let server = serving(Vec::new(), "nothing-at-all").await;
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let cache = LocalCache::from_root(tmp.path().to_path_buf());
        let client = download::build_client().expect("the client builder is given no invalid option");

        let fetched = fetch_one(&client, &repos(&server), &cache, &coord(AAR_PACKAGING), None)
            .await
            .expect("a 404 sends the caller to the next repository, not to an error");

        assert!(fetched.is_none());
    }
}
