//! Cryptographic hashing: SHA-256 over bytes and files, and checksum lookup in a sums file.

use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::Path;

/// Compute the SHA-256 hash of a file, returning a lowercase hex string.
///
/// # Errors
///
/// `KargoError::Io` if the file cannot be opened or read.
pub fn sha256_file(path: &Path) -> miette::Result<String> {
    use crate::errors::KargoError;

    let mut file = std::fs::File::open(path).map_err(KargoError::Io)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 8192];
    loop {
        let n = file.read(&mut buffer).map_err(KargoError::Io)?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
    }
    Ok(hex(&hasher.finalize()))
}

/// Compute the SHA-256 hash of a file using streaming (BufReader), returning
/// a lowercase hex string. Does not load the entire file into memory.
///
/// # Errors
///
/// If the file cannot be opened or read.
pub fn sha256_file_streaming(path: &std::path::Path) -> std::io::Result<String> {
    Ok(hex(&sha256_file_digest(path)?))
}

/// Compute the SHA-256 hash of a file, returning the 32 raw digest bytes.
///
/// For a caller that feeds the result straight into another hasher, which is
/// what the build fingerprint does: the hex form is twice the bytes and costs
/// a `String` per file.
///
/// # Errors
///
/// If the file cannot be opened or read.
pub fn sha256_file_digest(path: &std::path::Path) -> std::io::Result<[u8; 32]> {
    let file = std::fs::File::open(path)?;
    let mut reader = std::io::BufReader::with_capacity(64 * 1024, file);
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().into())
}

/// Render digest bytes as a lowercase hex string.
pub fn hex(digest: &[u8]) -> String {
    use std::fmt::Write;
    digest
        .iter()
        .fold(String::with_capacity(digest.len() * 2), |mut out, byte| {
            let _ = write!(out, "{byte:02x}");
            out
        })
}

/// Compute the SHA-256 hash of a byte slice, returning a lowercase hex string.
pub fn sha256_bytes(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hex(&hasher.finalize())
}

/// Look up one file's expected hash in the contents of a `sha256sum` output
/// file, as returned lowercased. `None` if the file has no row for that name.
///
/// The format is one row per file, `<hash>  <name>`, with the name prefixed by
/// `*` in binary mode. A row whose hash is not 64 hex digits is treated as no
/// row at all: a caller comparing against it would otherwise report a mismatch
/// and point the blame at the download rather than at the checksum file.
pub fn checksum_in_sums(sums: &str, file_name: &str) -> Option<String> {
    sums.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .filter_map(|line| line.split_once(char::is_whitespace))
        .find(|(_, name)| name.trim_start().trim_start_matches('*') == file_name)
        .map(|(hash, _)| hash.to_ascii_lowercase())
        .filter(|hash| hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit()))
}
