//! Artifact checksum verification (SHA-1, SHA-256, MD5).

use md5::Md5;
use reqwest::Client;
use sha1::Sha1;
use sha2::Sha256;

use crate::download;
use crate::repository::Repository;

/// Verify the checksum of downloaded data against sidecar files from the repo.
///
/// Tries SHA-256 first, falls back to SHA-1, then MD5.
/// Logs a warning if no checksum sidecar is available.
///
/// # Errors
///
/// `KargoError::Network` if a sidecar was found and the digest does not match,
/// or if fetching one fails. No sidecar at all is a warning, not an error.
pub async fn verify(client: &Client, repo: &Repository, file_url: &str, data: &[u8]) -> miette::Result<()> {
    let sha256_url = format!("{file_url}.sha256");
    if let Some(expected) = download::text(client, repo, &sha256_url).await? {
        let expected = extract_hash(&expected);
        let actual = hex_sha256(data);
        return check(&actual, &expected, "SHA-256", file_url);
    }

    let sha1_url = format!("{file_url}.sha1");
    if let Some(expected) = download::text(client, repo, &sha1_url).await? {
        let expected = extract_hash(&expected);
        let actual = hex_sha1(data);
        return check(&actual, &expected, "SHA-1", file_url);
    }

    let md5_url = format!("{file_url}.md5");
    if let Some(expected) = download::text(client, repo, &md5_url).await? {
        let expected = extract_hash(&expected);
        let actual = hex_md5(data);
        return check(&actual, &expected, "MD5", file_url);
    }

    tracing::warn!("No checksum sidecar found for {file_url}");
    Ok(())
}

fn check(actual: &str, expected: &str, algo: &str, url: &str) -> miette::Result<()> {
    if actual.eq_ignore_ascii_case(expected) {
        tracing::debug!("{algo} ok for {url}");
        Ok(())
    } else {
        Err(kargo_util::errors::KargoError::Network {
            message: format!("{algo} mismatch for {url}: expected {expected}, got {actual}"),
        }
        .into())
    }
}

// Maven checksum files may hold just the hash, or `hash  filename`.
fn extract_hash(content: &str) -> String {
    content.split_whitespace().next().unwrap_or("").to_string()
}

// These three crates upgrade to a new `digest` on their own schedules, so the
// trait is imported beside the hasher that needs it: hoisting one shared import
// breaks whenever they straddle two generations, and goes unused once they agree.
fn hex_sha256(data: &[u8]) -> String {
    use sha2::Digest as _;
    let mut hasher = Sha256::new();
    hasher.update(data);
    kargo_util::hash::hex(&hasher.finalize())
}

fn hex_sha1(data: &[u8]) -> String {
    use sha1::Digest as _;
    let mut hasher = Sha1::new();
    hasher.update(data);
    kargo_util::hash::hex(&hasher.finalize())
}

fn hex_md5(data: &[u8]) -> String {
    use md5::Digest as _;
    let mut hasher = Md5::new();
    hasher.update(data);
    kargo_util::hash::hex(&hasher.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_hash_simple() {
        assert_eq!(extract_hash("abc123\n"), "abc123");
    }

    #[test]
    fn extract_hash_with_filename() {
        assert_eq!(extract_hash("abc123  my-lib-1.0.jar\n"), "abc123");
    }

    #[test]
    fn sha256_computation() {
        let hash = hex_sha256(b"hello world");
        assert_eq!(hash, "b94d27b9934d3e08a52e52d7da7dabfac484efe37a5380ee9088f7ace2efcde9");
    }

    #[test]
    fn md5_computation() {
        let hash = hex_md5(b"hello world");
        assert_eq!(hash, "5eb63bbbe01eeed093cb22bb8f5acdc3");
    }
}
