//! Self-update via GitHub Releases.
//!
//! Checks the latest release tag, compares with the running version, and
//! downloads the binary if a newer version is available. [`replace`] is what
//! then puts it where the running one is.

mod replace;

use std::fs;
use std::path::{Path, PathBuf};

use semver::Version;
use serde::Deserialize;

use kargo_util::errors::{Integrity, KargoError};
use kargo_util::ui;

const GITHUB_REPO: &str = "kargobuild/kargo";
const GITHUB_API_BASE: &str = "https://api.github.com";

// The one checksum file a release publishes, covering every platform asset.
// Written by the `Generate checksums` step in `.github/workflows/release.yml`;
// the names in it are bare filenames, because `sha256sum` is run from inside the
// directory holding the archives.
const CHECKSUMS_ASSET: &str = "sha256sums.txt";

#[derive(Debug, Deserialize)]
struct GhRelease {
    tag_name: String,
    assets: Vec<GhAsset>,
}

#[derive(Debug, Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
}

/// Information about an available update.
#[derive(Debug)]
pub struct UpdateInfo {
    /// The version running now.
    pub current: Version,
    /// The newest release found, which is newer than `current` or there
    /// would be no `UpdateInfo`.
    pub latest: Version,
    /// Where to download the binary for this platform.
    pub asset_url: String,
    /// The asset's filename, which is also the name its checksum is
    /// recorded under.
    pub asset_name: String,
    /// `None` when the release publishes no `sha256sums.txt`, which
    /// `apply_update` refuses to install over.
    pub checksums_url: Option<String>,
}

/// Result of a version check.
#[derive(Debug)]
pub enum UpdateCheck {
    /// A newer version is available.
    Available(UpdateInfo),
    /// Already on the latest (or newer) version.
    UpToDate(Version),
}

/// Query GitHub Releases for the latest version and compare with `current`.
///
/// # Errors
///
/// As [`check_for_update_from`].
pub async fn check_for_update(current_version: &str) -> miette::Result<UpdateCheck> {
    check_for_update_from(GITHUB_API_BASE, current_version).await
}

/// [`check_for_update`] against a given API base.
///
/// The base is a parameter rather than the constant so the release lookup, the
/// asset selection and the version comparison can be driven against a local
/// server instead of GitHub.
///
/// # Errors
///
/// `KargoError::Version` if either version is not semver,
/// `KargoError::Network` if the release cannot be fetched or parsed, and
/// `KargoError::Toolchain` if the release carries no asset for this platform.
pub async fn check_for_update_from(api_base: &str, current_version: &str) -> miette::Result<UpdateCheck> {
    let current: Version = current_version
        .trim_start_matches('v')
        .parse()
        .map_err(|e| KargoError::Version {
            message: format!("cannot parse the running version `{current_version}`: {e}"),
        })?;

    let release = fetch_latest_release(api_base).await?;
    let latest: Version = release
        .tag_name
        .trim_start_matches('v')
        .parse()
        .map_err(|e| KargoError::Version {
            message: format!("cannot parse release tag `{}`: {e}", release.tag_name),
        })?;

    if current >= latest {
        return Ok(UpdateCheck::UpToDate(current));
    }

    let expected = platform_asset_name().ok_or_else(|| KargoError::Toolchain {
        message: "Unsupported OS/architecture for self-update".to_string(),
    })?;

    let asset = release
        .assets
        .iter()
        .find(|a| a.name == expected)
        .ok_or_else(|| KargoError::Toolchain {
            message: format!(
                "Release {} has no asset for this platform (expected '{expected}').\n  \
                 Available assets: {}",
                release.tag_name,
                release
                    .assets
                    .iter()
                    .map(|a| a.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        })?;

    let checksums_url = release
        .assets
        .iter()
        .find(|a| a.name == CHECKSUMS_ASSET)
        .map(|a| a.browser_download_url.clone());

    Ok(UpdateCheck::Available(UpdateInfo {
        current,
        latest,
        asset_url: asset.browser_download_url.clone(),
        asset_name: asset.name.clone(),
        checksums_url,
    }))
}

/// Download and install the update, replacing the currently running binary.
///
/// # Errors
///
/// `KargoError::Network` if the archive cannot be downloaded,
/// `Integrity::SelfUpdate` if it does not match the release's
/// checksums, `KargoError::Io` if the archive cannot be unpacked, and
/// `KargoError::Toolchain` if the running binary cannot be replaced.
pub async fn apply_update(info: &UpdateInfo) -> miette::Result<()> {
    let current_exe = std::env::current_exe().map_err(KargoError::Io)?;

    let tmp_dir = tempfile::tempdir().map_err(KargoError::Io)?;
    let archive_path = tmp_dir.path().join(&info.asset_name);

    ui::status("Downloading", &format!("Kargo {}", info.latest));
    kargo_toolchain::download::file(&info.asset_url, &archive_path).await?;

    ui::status("Verifying", &info.asset_name);
    verify_download(info, &archive_path).await?;

    let new_binary = extract_binary(&archive_path, tmp_dir.path())?;

    replace::binary(&new_binary, &current_exe)?;

    // The caller reports the new version; saying it twice reads like two updates.
    Ok(())
}

// Every failure here is an error, never a warning. This runs between the
// download and the replacement, so it is the only thing standing between a file
// fetched over the network and the executable that is running; a warning nobody
// reads would leave the update unverified in practice.
async fn verify_download(info: &UpdateInfo, archive: &Path) -> miette::Result<()> {
    let Some(url) = info.checksums_url.as_deref() else {
        return Err(Integrity::SelfUpdate {
            message: format!(
                "Release v{} publishes no {CHECKSUMS_ASSET}, so {} cannot be verified.",
                info.latest, info.asset_name
            ),
        }
        .into());
    };

    let sums = fetch_checksums(url).await?;
    let actual = kargo_util::hash::sha256_file(archive)?;

    verify_against_sums(&sums, &info.asset_name, &actual, &info.latest)
}

// `verify_download`'s decision, with the two network calls and the file read
// lifted out, so the rules that decide whether a binary gets installed are
// reachable from a test without an HTTP server.
fn verify_against_sums(sums: &str, asset_name: &str, archive_hash: &str, version: &Version) -> miette::Result<()> {
    let expected = kargo_util::hash::checksum_in_sums(sums, asset_name).ok_or_else(|| Integrity::SelfUpdate {
        message: format!("{CHECKSUMS_ASSET} for v{version} has no usable row for {asset_name}."),
    })?;

    if archive_hash != expected {
        return Err(Integrity::SelfUpdate {
            message: format!(
                "{asset_name} does not match the checksum published for v{version}.\n  \
                 expected: {expected}\n  \
                 actual:   {archive_hash}"
            ),
        }
        .into());
    }

    Ok(())
}

async fn fetch_checksums(url: &str) -> miette::Result<String> {
    let client = reqwest::Client::builder()
        .user_agent("kargo-self-update")
        .build()
        .map_err(|e| KargoError::Network {
            message: format!("HTTP client error: {e}"),
        })?;

    let resp = client.get(url).send().await.map_err(|e| Integrity::SelfUpdate {
        message: format!("Cannot fetch {CHECKSUMS_ASSET} from {url}: {e}"),
    })?;

    if !resp.status().is_success() {
        return Err(Integrity::SelfUpdate {
            message: format!("Cannot fetch {CHECKSUMS_ASSET}: {url} returned HTTP {}", resp.status()),
        }
        .into());
    }

    resp.text().await.map_err(|e| {
        Integrity::SelfUpdate {
            message: format!("Cannot read {CHECKSUMS_ASSET} from {url}: {e}"),
        }
        .into()
    })
}

async fn fetch_latest_release(api_base: &str) -> miette::Result<GhRelease> {
    let url = format!("{}/repos/{}/releases/latest", api_base, GITHUB_REPO);

    let client = reqwest::Client::builder()
        .user_agent("kargo-self-update")
        .build()
        .map_err(|e| KargoError::Network {
            message: format!("HTTP client error: {e}"),
        })?;

    let resp = client.get(&url).send().await.map_err(|e| KargoError::Network {
        message: format!("Failed to reach GitHub: {e}"),
    })?;

    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        return Err(KargoError::Network {
            message: format!(
                "No releases found for {GITHUB_REPO}.\n  \
                 Create a release at https://github.com/{GITHUB_REPO}/releases"
            ),
        }
        .into());
    }

    if !resp.status().is_success() {
        return Err(KargoError::Network {
            message: format!("GitHub API returned HTTP {} for {url}", resp.status()),
        }
        .into());
    }

    resp.json::<GhRelease>().await.map_err(|e| {
        KargoError::Network {
            message: format!("Failed to parse GitHub release JSON: {e}"),
        }
        .into()
    })
}

// `kargo-<arch>-<target triple suffix>.<ext>`, as `release.yml` names the
// assets: `kargo-aarch64-apple-darwin.tar.gz`,
// `kargo-x86_64-unknown-linux-gnu.tar.gz`, `kargo-x86_64-pc-windows-msvc.zip`.
fn platform_asset_name() -> Option<String> {
    let os = if cfg!(target_os = "macos") {
        "apple-darwin"
    } else if cfg!(target_os = "linux") {
        "unknown-linux-gnu"
    } else if cfg!(target_os = "windows") {
        "pc-windows-msvc"
    } else {
        return None;
    };

    let arch = if cfg!(target_arch = "aarch64") {
        "aarch64"
    } else if cfg!(target_arch = "x86_64") {
        "x86_64"
    } else {
        return None;
    };

    let ext = if cfg!(target_os = "windows") { "zip" } else { "tar.gz" };

    Some(format!("kargo-{arch}-{os}.{ext}"))
}

fn extract_binary(archive: &Path, dest_dir: &Path) -> miette::Result<PathBuf> {
    let name = archive.file_name().unwrap_or_default().to_string_lossy();

    if name.ends_with(".zip") {
        extract_binary_from_zip(archive, dest_dir)
    } else {
        extract_binary_from_tarball(archive, dest_dir)
    }
}

fn extract_binary_from_tarball(archive: &Path, dest_dir: &Path) -> miette::Result<PathBuf> {
    let status = std::process::Command::new("tar")
        .args(["xzf", &archive.to_string_lossy(), "-C"])
        .arg(dest_dir)
        .status()
        .map_err(|e| KargoError::Toolchain {
            message: format!("Failed to run tar: {e}"),
        })?;

    if !status.success() {
        return Err(KargoError::Toolchain {
            message: format!("tar extraction failed for {}", archive.display()),
        }
        .into());
    }

    find_kargo_binary(dest_dir)
}

fn extract_binary_from_zip(archive: &Path, dest_dir: &Path) -> miette::Result<PathBuf> {
    let file = fs::File::open(archive).map_err(KargoError::Io)?;
    let mut zip = zip::ZipArchive::new(file).map_err(|e| KargoError::Toolchain {
        message: format!("Failed to open zip: {e}"),
    })?;

    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).map_err(|e| KargoError::Toolchain {
            message: format!("Zip entry error: {e}"),
        })?;
        // See the note in `kargo_toolchain::install::extract_zip`: reject
        // escaping paths rather than rewriting them.
        let Some(rel_path) = entry.enclosed_name() else {
            return Err(KargoError::Toolchain {
                message: format!(
                    "{} contains an entry whose path escapes the archive root",
                    archive.display()
                ),
            }
            .into());
        };
        let out_path = dest_dir.join(rel_path);
        if entry.is_dir() {
            fs::create_dir_all(&out_path).map_err(KargoError::Io)?;
        } else {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent).map_err(KargoError::Io)?;
            }
            let mut out = fs::File::create(&out_path).map_err(KargoError::Io)?;
            std::io::copy(&mut entry, &mut out).map_err(|e| KargoError::Toolchain {
                message: format!("Extract error: {e}"),
            })?;
        }
    }

    find_kargo_binary(dest_dir)
}

fn find_kargo_binary(dir: &Path) -> miette::Result<PathBuf> {
    let bin_name = if cfg!(target_os = "windows") {
        "kargo.exe"
    } else {
        "kargo"
    };

    let direct = dir.join(bin_name);
    if direct.is_file() {
        return Ok(direct);
    }

    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.filter_map(|e| e.ok()) {
            let candidate = entry.path().join(bin_name);
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }

    Err(KargoError::Toolchain {
        message: format!(
            "Could not find '{bin_name}' in the downloaded archive.\n  \
             Contents of {}:\n  {}",
            dir.display(),
            ls_dir(dir),
        ),
    }
    .into())
}

fn ls_dir(dir: &Path) -> String {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().to_string()))
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {

    use super::*;

    const HASH: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const ASSET: &str = "kargo-x86_64-unknown-linux-gnu.tar.gz";

    fn version() -> Version {
        Version::parse("0.3.0").expect("literal version parses")
    }

    fn sums() -> String {
        format!(
            "{HASH}  {ASSET}\n{}  kargo-x86_64-pc-windows-msvc.zip\n",
            "b".repeat(64)
        )
    }

    #[test]
    fn verify_against_sums_accepts_a_matching_hash() {
        assert!(verify_against_sums(&sums(), ASSET, HASH, &version()).is_ok());
    }

    #[test]
    fn verify_against_sums_rejects_a_mismatch_naming_both_hashes() {
        let actual = "c".repeat(64);
        let err = verify_against_sums(&sums(), ASSET, &actual, &version())
            .expect_err("a hash that is not the published one must not verify");
        let msg = err.to_string();
        assert!(
            msg.contains(HASH) && msg.contains(&actual) && msg.contains(ASSET),
            "the message has to name the asset and both hashes, so a corrupt download \
             reads differently from the wrong row: {msg}"
        );
    }

    #[test]
    fn verify_against_sums_rejects_an_asset_with_no_row() {
        let err = verify_against_sums(&sums(), "kargo-aarch64-apple-darwin.tar.gz", HASH, &version())
            .expect_err("an asset absent from sha256sums.txt cannot be verified");
        assert!(err.to_string().contains(CHECKSUMS_ASSET), "got: {err}");
    }

    #[test]
    fn verify_against_sums_rejects_a_malformed_row_rather_than_comparing_it() {
        // `checksum_in_sums` discards a hash that is not 64 hex digits, so this
        // reads as a missing row. The point is that it is never a silent pass.
        let err = verify_against_sums(&format!("notahash  {ASSET}\n"), ASSET, HASH, &version())
            .expect_err("a malformed row must not verify anything");
        assert!(err.to_string().contains(CHECKSUMS_ASSET), "got: {err}");
    }

    #[tokio::test]
    async fn verify_download_refuses_a_release_with_no_checksums_asset() {
        let info = UpdateInfo {
            current: Version::parse("0.2.0").expect("literal version parses"),
            latest: version(),
            asset_url: "https://example.invalid/kargo.tar.gz".to_string(),
            asset_name: ASSET.to_string(),
            checksums_url: None,
        };
        // Refused before the archive is read, so the path need not exist: a
        // release with nothing to verify against fails on that alone.
        let err = verify_download(&info, Path::new("does-not-exist"))
            .await
            .expect_err("no checksums asset means the update is unverifiable");
        assert!(err.to_string().contains(CHECKSUMS_ASSET), "got: {err}");
    }

    #[test]
    fn platform_asset_name_matches_what_the_release_workflow_publishes() {
        let Some(name) = platform_asset_name() else {
            // An unsupported platform is a legitimate `None`; there is nothing
            // to assert about a name that does not exist.
            return;
        };

        assert!(
            name.starts_with("kargo-"),
            "the asset names in release.yml are all `kargo-<triple>`: {name}"
        );
        assert_eq!(
            name.ends_with(".zip"),
            cfg!(target_os = "windows"),
            "only the Windows asset is a zip, and `extract_binary` dispatches on \
             that suffix: {name}"
        );
        assert!(
            name.contains(std::env::consts::ARCH),
            "the running architecture has to appear in the asset name, or \
             self-update installs the wrong binary: {name}"
        );
    }

    fn binary_name() -> &'static str {
        if cfg!(target_os = "windows") {
            "kargo.exe"
        } else {
            "kargo"
        }
    }

    #[test]
    fn find_kargo_binary_finds_it_at_the_archive_root() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let expected = tmp.path().join(binary_name());
        fs::write(&expected, b"binary").expect("the temp file is writable");

        let found = find_kargo_binary(tmp.path()).expect("the binary is right there");

        assert_eq!(found, expected);
    }

    #[test]
    fn find_kargo_binary_looks_one_level_down() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        // A tarball built with a top-level directory unpacks to
        // `kargo-<triple>/kargo`, which is the common shape.
        let nested = tmp.path().join("kargo-x86_64-unknown-linux-gnu");
        fs::create_dir_all(&nested).expect("the temp dir is writable");
        let expected = nested.join(binary_name());
        fs::write(&expected, b"binary").expect("the temp file is writable");

        let found = find_kargo_binary(tmp.path()).expect("a one-level-deep binary is found");

        assert_eq!(found, expected);
    }

    #[test]
    fn find_kargo_binary_lists_what_it_did_find() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        fs::write(tmp.path().join("README.md"), b"docs").expect("the temp file is writable");

        let err = find_kargo_binary(tmp.path()).expect_err("an archive with no binary cannot be installed");

        assert!(
            err.to_string().contains("README.md"),
            "the error lists the contents so a renamed asset is diagnosable: {err}"
        );
    }

    #[test]
    fn ls_dir_on_an_unreadable_path_is_empty() {
        assert_eq!(
            ls_dir(Path::new("no-such-directory-for-self-update")),
            "",
            "the listing is only for an error message, so it must not itself fail"
        );
    }

    /// Build a zip at `path` from `(name, contents)` entries.
    fn write_zip(path: &Path, entries: &[(&str, &[u8])]) {
        use std::io::Write;
        let file = fs::File::create(path).expect("the temp file is writable");
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default();
        for (name, contents) in entries {
            zip.start_file(*name, options).expect("a zip entry can be started");
            zip.write_all(contents).expect("a zip entry can be written");
        }
        zip.finish().expect("the zip can be finalised");
    }

    #[test]
    fn extract_binary_unpacks_a_zip_and_returns_the_binary() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let archive = tmp.path().join("kargo-x86_64-pc-windows-msvc.zip");
        write_zip(
            &archive,
            &[
                ("README.md", b"docs"),
                (binary_name(), b"the new kargo"),
                ("nested/extra.txt", b"extra"),
            ],
        );
        let dest = tmp.path().join("unpacked");
        fs::create_dir_all(&dest).expect("the temp dir is writable");

        let binary = extract_binary(&archive, &dest).expect("the zip contains the binary");

        assert_eq!(binary, dest.join(binary_name()));
        assert_eq!(
            fs::read(&binary).ok().as_deref(),
            Some(b"the new kargo".as_slice()),
            "the extracted bytes are the ones from the archive"
        );
        assert!(
            dest.join("nested").join("extra.txt").is_file(),
            "entries in subdirectories are written to their own paths"
        );
    }

    #[test]
    fn extract_binary_from_a_zip_without_the_binary_fails() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let archive = tmp.path().join("kargo-x86_64-pc-windows-msvc.zip");
        write_zip(&archive, &[("CHANGELOG.md", b"notes")]);
        let dest = tmp.path().join("unpacked");
        fs::create_dir_all(&dest).expect("the temp dir is writable");

        assert!(
            extract_binary(&archive, &dest).is_err(),
            "an archive with no kargo binary must not report success"
        );
    }

    #[test]
    fn extract_binary_from_a_zip_that_is_not_one_fails() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let archive = tmp.path().join("kargo-x86_64-pc-windows-msvc.zip");
        fs::write(&archive, b"not a zip at all").expect("the temp file is writable");

        let err = extract_binary(&archive, tmp.path()).expect_err("a truncated download is not installable");

        assert!(
            err.to_string().contains("zip"),
            "the message names the archive format that failed to open: {err}"
        );
    }

    #[test]
    fn extract_binary_from_a_missing_archive_fails() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");

        assert!(
            extract_binary(&tmp.path().join("absent.zip"), tmp.path()).is_err(),
            "there is nothing to extract"
        );
    }

    /// Build a gzipped tarball with `tar`, which is what `extract_binary`
    /// shells out to. Returns false when `tar` is unavailable, so the test
    /// skips rather than failing in an environment the production path could
    /// not have worked in either.
    fn write_tarball(archive: &Path, work_dir: &Path, entries: &[(&str, &[u8])]) -> bool {
        if std::process::Command::new("tar")
            .arg("--version")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| !s.success())
            .unwrap_or(true)
        {
            return false;
        }

        for (name, contents) in entries {
            let path = work_dir.join(name);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).expect("the temp dir is writable");
            }
            fs::write(&path, contents).expect("the temp file is writable");
        }

        let names: Vec<&str> = entries.iter().map(|(name, _)| *name).collect();
        let status = std::process::Command::new("tar")
            .arg("czf")
            .arg(archive)
            .arg("-C")
            .arg(work_dir)
            .args(&names)
            .status()
            .expect("tar reported a version, so it runs");
        assert!(status.success(), "tar should have built the fixture archive");
        true
    }

    // This test skips itself when its prerequisite is missing, and says so on
    // the harness's stderr: `ui` is for program output, a different stream of
    // meaning.
    #[allow(clippy::print_stderr)]
    #[test]
    fn extract_binary_unpacks_a_tarball_and_returns_the_binary() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let archive = tmp.path().join("kargo-x86_64-unknown-linux-gnu.tar.gz");
        let staging = tmp.path().join("staging");
        fs::create_dir_all(&staging).expect("the temp dir is writable");
        if !write_tarball(
            &archive,
            &staging,
            &[(binary_name(), b"the new kargo"), ("README.md", b"docs")],
        ) {
            eprintln!("skipping: `tar` is not on PATH");
            return;
        }

        let dest = tmp.path().join("unpacked");
        fs::create_dir_all(&dest).expect("the temp dir is writable");

        let binary = extract_binary(&archive, &dest).expect("the tarball contains the binary");

        assert_eq!(
            binary,
            dest.join(binary_name()),
            "an archive without a .zip extension goes down the tar path"
        );
        assert_eq!(fs::read(&binary).ok().as_deref(), Some(b"the new kargo".as_slice()));
    }

    // This test skips itself when its prerequisite is missing, and says so on
    // the harness's stderr: `ui` is for program output, a different stream of
    // meaning.
    #[allow(clippy::print_stderr)]
    #[test]
    fn extract_binary_from_a_tarball_without_the_binary_fails() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let archive = tmp.path().join("kargo-x86_64-unknown-linux-gnu.tar.gz");
        let staging = tmp.path().join("staging");
        fs::create_dir_all(&staging).expect("the temp dir is writable");
        if !write_tarball(&archive, &staging, &[("README.md", b"docs")]) {
            eprintln!("skipping: `tar` is not on PATH");
            return;
        }

        let dest = tmp.path().join("unpacked");
        fs::create_dir_all(&dest).expect("the temp dir is writable");

        let err = extract_binary(&archive, &dest).expect_err("an archive with no kargo binary cannot be installed");
        assert!(
            err.to_string().contains(binary_name()),
            "the message names what it looked for: {err}"
        );
    }

    #[test]
    fn extract_binary_from_a_tarball_that_is_not_one_fails() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let archive = tmp.path().join("kargo-x86_64-unknown-linux-gnu.tar.gz");
        fs::write(&archive, b"not a tarball").expect("the temp file is writable");
        let dest = tmp.path().join("unpacked");
        fs::create_dir_all(&dest).expect("the temp dir is writable");

        let err = extract_binary(&archive, &dest).expect_err("tar cannot extract arbitrary bytes");
        let msg = err.to_string();
        assert!(
            msg.contains("tar"),
            "a failed extraction should say tar was involved: {msg}"
        );
    }

    #[test]
    fn extract_binary_from_a_zip_writes_explicit_directory_entries() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let archive = tmp.path().join("kargo-x86_64-pc-windows-msvc.zip");
        {
            use std::io::Write;
            let file = fs::File::create(&archive).expect("the temp file is writable");
            let mut zip = zip::ZipWriter::new(file);
            let options = zip::write::SimpleFileOptions::default();
            zip.add_directory("docs/", options)
                .expect("a directory entry can be added");
            zip.start_file(binary_name(), options)
                .expect("a zip entry can be started");
            zip.write_all(b"the new kargo").expect("a zip entry can be written");
            zip.finish().expect("the zip can be finalised");
        }
        let dest = tmp.path().join("unpacked");
        fs::create_dir_all(&dest).expect("the temp dir is writable");

        extract_binary(&archive, &dest).expect("the zip contains the binary");

        assert!(
            dest.join("docs").is_dir(),
            "a directory entry is created as a directory, not as an empty file"
        );
    }

    // `fetch_checksums` is private and is the last thing between a downloaded
    // archive and the running executable, so a failure here has to stay a
    // failure rather than degrade to an unverified install.
    #[tokio::test]
    async fn fetch_checksums_returns_the_published_sums() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path("/sha256sums.txt"))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_string(sums()))
            .mount(&server)
            .await;

        let body = fetch_checksums(&format!("{}/sha256sums.txt", server.uri()))
            .await
            .expect("a 200 is a successful fetch");

        assert_eq!(body, sums());
    }

    #[tokio::test]
    async fn fetch_checksums_refuses_an_error_status() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .respond_with(wiremock::ResponseTemplate::new(404))
            .mount(&server)
            .await;

        let url = format!("{}/sha256sums.txt", server.uri());
        let err = fetch_checksums(&url)
            .await
            .expect_err("a missing checksum file cannot be treated as an empty one");

        let msg = err.to_string();
        assert!(
            msg.contains("404") && msg.contains(CHECKSUMS_ASSET),
            "the message names the status and the file: {msg}"
        );
    }

    #[tokio::test]
    async fn fetch_checksums_refuses_an_unreachable_host() {
        let port = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("an ephemeral port");
            listener.local_addr().expect("the bound address").port()
        };

        let err = fetch_checksums(&format!("http://127.0.0.1:{port}/sha256sums.txt"))
            .await
            .expect_err("there is nothing listening");

        assert!(
            err.to_string().contains("Cannot fetch"),
            "an unverifiable download is an integrity failure: {err}"
        );
    }
}
