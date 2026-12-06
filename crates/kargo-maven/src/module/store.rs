//! Where `.module` files come from: the local cache, then the repositories.
//!
//! Nothing here fails. A coordinate with no Gradle Module Metadata, a
//! repository that cannot be reached, a file that does not parse -- all three
//! are the POM-only path, which is what a library with no variants to choose
//! between resolves by anyway. Turning any of them into an error would fail
//! builds that the POM alone resolves correctly.

use reqwest::Client;

use crate::cache::LocalCache;
use crate::repository::{self, Repository};

use super::{Module, EXTENSION};

/// The Gradle Module Metadata already in the cache, if any.
pub fn cached(cache: &LocalCache, group: &str, artifact: &str, version: &str) -> Option<Module> {
    let path = cache.file(group, artifact, version, &filename(artifact, version))?;
    let json = std::fs::read_to_string(&path).ok()?;
    read(&json, &path.display().to_string())
}

/// The Gradle Module Metadata for a coordinate, from the cache or the first
/// repository that serves it.
///
/// `None` is the POM-only path; see the module documentation for why that is
/// never an error.
pub async fn resolve(
    client: &Client,
    repos: &[Repository],
    cache: &LocalCache,
    group: &str,
    artifact: &str,
    version: &str,
) -> Option<Module> {
    if let Some(module) = cached(cache, group, artifact, version) {
        return Some(module);
    }

    for repo in repos {
        let url = repo.file_url(group, artifact, version, &filename(artifact, version));
        match crate::download::text(client, repo, &url).await {
            Ok(Some(json)) => {
                store(cache, group, artifact, version, &json);
                return read(&json, &url);
            }
            Ok(None) => {}
            Err(e) => tracing::debug!("{url}: {e}"),
        }
    }
    None
}

fn filename(artifact: &str, version: &str) -> String {
    repository::filename(artifact, version, None, EXTENSION)
}

fn read(json: &str, source: &str) -> Option<Module> {
    match super::parse(json) {
        Ok(module) => Some(module),
        Err(e) => {
            tracing::warn!("{source}: {e}; resolving from the POM instead");
            None
        }
    }
}

fn store(cache: &LocalCache, group: &str, artifact: &str, version: &str, json: &str) {
    if let Err(e) = cache.put(group, artifact, version, &filename(artifact, version), json.as_bytes()) {
        tracing::debug!("could not cache {group}:{artifact}:{version} module metadata: {e}");
    }
}
