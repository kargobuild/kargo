//! Compiler download URLs, mirrors, and checksum verification.

use std::str::FromStr;

use kargo_toolchain::download;
use kargo_toolchain::version::KotlinVersion;

fn version(v: &str) -> KotlinVersion {
    KotlinVersion::from_str(v).expect("a literal version parses")
}

#[test]
fn the_default_url_points_at_the_jetbrains_release() {
    let url = download::compiler_zip_url(&version("2.3.0"), None);

    assert_eq!(
        url, "https://github.com/JetBrains/kotlin/releases/download/v2.3.0/kotlin-compiler-2.3.0.zip",
        "the tag is `v`-prefixed but the artifact is not, so both spellings have \
         to appear in the same URL"
    );
}

#[test]
fn a_mirror_replaces_the_base_and_keeps_the_layout() {
    let url = download::compiler_zip_url(&version("2.3.0"), Some("https://mirror.test/kotlin"));

    assert_eq!(
        url, "https://mirror.test/kotlin/v2.3.0/kotlin-compiler-2.3.0.zip",
        "a mirror is expected to lay its files out the same way"
    );
}

#[test]
fn a_mirror_with_a_trailing_slash_does_not_double_it() {
    let url = download::compiler_zip_url(&version("2.3.0"), Some("https://mirror.test/kotlin/"));

    assert!(
        !url.contains("//v2.3.0"),
        "a configured mirror may be written either way: {url}"
    );
}

#[test]
fn the_url_carries_the_version_it_was_asked_for() {
    for v in ["2.3.0", "2.2.21", "1.9.24"] {
        let url = download::compiler_zip_url(&version(v), None);
        assert!(
            url.contains(&format!("/v{v}/")) && url.ends_with(&format!("-{v}.zip")),
            "got: {url}"
        );
    }
}

#[test]
fn the_checksum_url_is_the_archive_url_plus_a_suffix() {
    let archive = download::compiler_zip_url(&version("2.3.0"), None);
    let checksum = download::checksum_url(&version("2.3.0"), None);

    assert_eq!(
        checksum,
        format!("{archive}.sha256"),
        "the two have to stay in lockstep, or a mirror's checksum is fetched \
         from the wrong place"
    );
}

#[test]
fn the_checksum_url_follows_the_mirror_too() {
    let checksum = download::checksum_url(&version("2.3.0"), Some("https://mirror.test/k"));

    assert_eq!(
        checksum,
        "https://mirror.test/k/v2.3.0/kotlin-compiler-2.3.0.zip.sha256"
    );
}

/// `sha256` of the bytes written below, computed by the same crate the
/// implementation uses — so this asserts agreement, not a transcribed constant.
fn digest_of(bytes: &[u8]) -> String {
    use sha2::{Digest as _, Sha256};
    kargo_util::hash::hex(&Sha256::digest(bytes))
}

#[test]
fn a_file_matching_its_digest_verifies() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let file = tmp.path().join("kotlin-compiler.zip");
    let bytes = b"pretend this is a compiler archive";
    std::fs::write(&file, bytes).expect("the temp file is writable");

    download::verify_checksum(&file, &digest_of(bytes))
        .expect("a file whose digest matches the published one is intact");
}

#[test]
fn a_file_that_does_not_match_is_rejected_with_both_digests() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let file = tmp.path().join("kotlin-compiler.zip");
    std::fs::write(&file, b"truncated download").expect("the temp file is writable");
    let expected = digest_of(b"the whole archive");

    let err = download::verify_checksum(&file, &expected)
        .expect_err("a download that does not match its checksum must not install");
    let message = err.to_string();

    assert!(
        message.contains(&expected),
        "the published digest has to appear, so a stale checksum file can be \
         told from a corrupt download: {message}"
    );
    assert!(
        message.contains(&digest_of(b"truncated download")),
        "and so does what was actually downloaded: {message}"
    );
}

#[test]
fn an_empty_file_is_still_checked_rather_than_passed() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let file = tmp.path().join("empty.zip");
    std::fs::write(&file, b"").expect("the temp file is writable");

    assert!(
        download::verify_checksum(&file, &digest_of(b"not empty")).is_err(),
        "a zero-byte download is the most likely failure, so it cannot be a pass"
    );
    download::verify_checksum(&file, &digest_of(b"")).expect("an empty file does hash to the empty digest");
}

#[test]
fn a_missing_file_is_an_error() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");

    assert!(
        download::verify_checksum(&tmp.path().join("never-downloaded.zip"), "abc").is_err(),
        "there is nothing to hash"
    );
}

#[test]
fn verification_reads_the_file_in_chunks_without_truncating() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let file = tmp.path().join("big.zip");
    // Larger than the 8 KiB read buffer, so a bug in the loop would show up as
    // a digest over only the first chunk.
    let bytes: Vec<u8> = (0..30_000u32).map(|i| (i % 251) as u8).collect();
    std::fs::write(&file, &bytes).expect("the temp file is writable");

    download::verify_checksum(&file, &digest_of(&bytes))
        .expect("a multi-chunk file has to hash to the digest of all of it");
}
