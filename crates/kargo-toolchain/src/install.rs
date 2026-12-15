//! Toolchain installation: extract, verify, and register compiler versions.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use kargo_util::errors::KargoError;

use crate::download;
use crate::version::KotlinVersion;
use kargo_util::ui;

/// Root directory for managed toolchains: `~/.kargo/toolchains/`.
pub fn toolchains_dir() -> PathBuf {
    kargo_util::dirs_path().join("toolchains")
}

/// Directory for a specific Kotlin version.
pub fn toolchain_dir(version: &KotlinVersion) -> PathBuf {
    toolchains_dir().join(format!("kotlin-{version}"))
}

fn default_marker_path() -> PathBuf {
    kargo_util::dirs_path().join("default-kotlin")
}

/// Check whether a specific Kotlin version is installed.
pub fn is_installed(version: &KotlinVersion) -> bool {
    toolchain_dir(version).is_dir()
}

/// Download, verify, extract, and register a Kotlin compiler version.
///
/// A version already installed is returned as it stands, without a download.
///
/// # Errors
///
/// `KargoError::Network` if the archive or its checksum cannot be fetched,
/// `Integrity::Cached` if the two disagree, and `KargoError::Toolchain` or
/// `KargoError::Io` if the archive cannot be extracted into place.
pub async fn kotlin(version: &KotlinVersion, mirror: Option<&str>) -> miette::Result<PathBuf> {
    let dest = toolchain_dir(version);
    if dest.is_dir() {
        ui::note(&format!("Kotlin {version} is already installed"));
        return Ok(dest);
    }

    ui::status("Downloading", &format!("Kotlin {version}"));

    let tmp_dir = tempfile::tempdir().map_err(KargoError::Io)?;
    let zip_path = tmp_dir.path().join(format!("kotlin-compiler-{version}.zip"));

    let url = download::compiler_zip_url(version, mirror);
    download::file(&url, &zip_path).await?;

    match download::fetch_checksum(version, mirror).await {
        Ok(expected) if !expected.is_empty() => {
            ui::status("Verifying", "checksum");
            download::verify_checksum(&zip_path, &expected)?;
        }
        _ => {
            tracing::warn!("Checksum not available for Kotlin {version}, skipping verification");
        }
    }

    ui::status("Extracting", "archive");
    kargo_util::fs::ensure_dir(&toolchains_dir()).map_err(KargoError::Io)?;
    extract_zip(&zip_path, &dest)?;

    flatten_single_child(&dest)?;

    ui::status("Installed", &format!("Kotlin {version} to {}", dest.display()));
    Ok(dest)
}

/// Remove an installed Kotlin toolchain.
///
/// # Errors
///
/// `KargoError::Toolchain` if that version is not installed, or
/// `KargoError::Io` if its directory cannot be removed.
pub fn uninstall_kotlin(version: &KotlinVersion) -> miette::Result<()> {
    let dir = toolchain_dir(version);
    if !dir.is_dir() {
        return Err(KargoError::Toolchain {
            message: format!("Kotlin {version} is not installed"),
        }
        .into());
    }
    fs::remove_dir_all(&dir).map_err(KargoError::Io)?;

    if get_default().as_ref() == Some(version) {
        if let Err(e) = fs::remove_file(default_marker_path()) {
            tracing::warn!("Failed to remove default Kotlin marker file: {e}");
        }
    }
    Ok(())
}

/// Set the default Kotlin version.
///
/// # Errors
///
/// `KargoError::Io` if the marker file cannot be written.
pub fn set_default(version: &KotlinVersion) -> miette::Result<()> {
    kargo_util::fs::ensure_dir(&kargo_util::dirs_path()).map_err(KargoError::Io)?;
    fs::write(default_marker_path(), version.to_string()).map_err(KargoError::Io)?;
    Ok(())
}

/// Read the default Kotlin version, if one is set.
pub fn get_default() -> Option<KotlinVersion> {
    fs::read_to_string(default_marker_path())
        .ok()
        .and_then(|s| s.trim().parse().ok())
}

/// List all installed Kotlin versions, sorted ascending.
pub fn list_installed() -> Vec<KotlinVersion> {
    let dir = toolchains_dir();
    let mut versions: Vec<KotlinVersion> = fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let name = entry.ok()?.file_name().to_string_lossy().to_string();
            name.strip_prefix("kotlin-")?.parse().ok()
        })
        .collect();
    versions.sort();
    versions
}

fn extract_zip(zip_path: &Path, dest: &Path) -> miette::Result<()> {
    let file = fs::File::open(zip_path).map_err(KargoError::Io)?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| KargoError::Toolchain {
        message: format!("Failed to open zip: {e}"),
    })?;

    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(|e| KargoError::Toolchain {
            message: format!("Zip entry error: {e}"),
        })?;

        // `enclosed_name` rejects an entry whose path would escape the archive
        // root instead of silently rewriting it the way `mangled_name` does, so
        // a crafted toolchain archive fails the install rather than writing
        // outside `dest`.
        let Some(rel_path) = entry.enclosed_name() else {
            return Err(KargoError::Toolchain {
                message: format!(
                    "{} contains an entry whose path escapes the archive root",
                    zip_path.display()
                ),
            }
            .into());
        };

        let out_path = dest.join(rel_path);

        if entry.is_dir() {
            fs::create_dir_all(&out_path).map_err(KargoError::Io)?;
        } else {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent).map_err(KargoError::Io)?;
            }
            let mut out = fs::File::create(&out_path).map_err(KargoError::Io)?;
            let mut buf = Vec::new();
            entry.read_to_end(&mut buf).map_err(|e| KargoError::Toolchain {
                message: format!("Failed to read zip entry: {e}"),
            })?;
            std::io::Write::write_all(&mut out, &buf).map_err(KargoError::Io)?;

            // Without this the unpacked `kotlinc` launcher is not executable,
            // and the install succeeds into a toolchain that cannot run.
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if let Some(mode) = entry.unix_mode() {
                    fs::set_permissions(&out_path, fs::Permissions::from_mode(mode)).map_err(KargoError::Io)?;
                }
            }
        }
    }
    Ok(())
}

// A Kotlin archive usually wraps everything in one `kotlinc/` directory; when
// that is the only entry, its contents are promoted to `dir`.
fn flatten_single_child(dir: &Path) -> miette::Result<()> {
    let entries: Vec<_> = fs::read_dir(dir)
        .map_err(KargoError::Io)?
        .filter_map(|e| e.ok())
        .collect();

    if entries.len() == 1 && entries[0].path().is_dir() {
        let child = entries[0].path();
        let dir_name = dir
            .file_name()
            .unwrap_or(std::ffi::OsStr::new("archive"))
            .to_string_lossy();
        let tmp_name = dir.with_file_name(format!(".kargo-flatten-{dir_name}"));
        fs::rename(dir, &tmp_name).map_err(KargoError::Io)?;
        let child_name = match child.file_name() {
            Some(n) => n.to_os_string(),
            None => return Ok(()),
        };
        fs::rename(tmp_name.join(child_name), dir).map_err(KargoError::Io)?;
        fs::remove_dir_all(&tmp_name).map_err(KargoError::Io)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    /// Build a zip at `path` from `(entry name, contents)` pairs.
    fn write_zip(path: &Path, entries: &[(&str, &[u8])]) {
        let file = fs::File::create(path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        for (name, contents) in entries {
            writer.start_file(*name, SimpleFileOptions::default()).unwrap();
            writer.write_all(contents).unwrap();
        }
        writer.finish().unwrap();
    }

    #[test]
    fn extract_zip_writes_nested_entries() {
        let tmp = tempfile::tempdir().unwrap();
        let archive = tmp.path().join("kotlin.zip");
        write_zip(
            &archive,
            &[
                ("kotlinc/bin/kotlinc", b"#!/bin/sh\n"),
                ("kotlinc/lib/kotlin-stdlib.jar", b"jar bytes"),
            ],
        );

        let dest = tmp.path().join("out");
        extract_zip(&archive, &dest).unwrap();

        assert_eq!(
            fs::read_to_string(dest.join("kotlinc/bin/kotlinc")).unwrap(),
            "#!/bin/sh\n",
            "the extracted script should match what went into the archive"
        );
        assert!(
            dest.join("kotlinc/lib/kotlin-stdlib.jar").is_file(),
            "nested directories should be created on the way out"
        );
    }

    #[test]
    fn extract_zip_rejects_entry_escaping_the_root() {
        let tmp = tempfile::tempdir().unwrap();
        let archive = tmp.path().join("evil.zip");
        write_zip(&archive, &[("../escaped.txt", b"owned")]);

        let dest = tmp.path().join("out");
        let result = extract_zip(&archive, &dest);

        assert!(
            result.is_err(),
            "an entry pointing outside the destination must not extract"
        );
        // `Display` on a miette Report is the plain message. `Debug` runs it
        // through the graphical handler, which hard-wraps to the terminal width
        // and would split this substring on a narrow one.
        let message = result.unwrap_err().to_string();
        assert!(
            message.contains("escapes the archive root"),
            "the error should name the reason, got: {message}"
        );
        assert!(
            !tmp.path().join("escaped.txt").exists(),
            "nothing should be written beside the destination directory"
        );
    }

    #[test]
    fn extract_zip_on_something_that_is_not_a_zip_fails() {
        let tmp = tempfile::tempdir().unwrap();
        let archive = tmp.path().join("truncated.zip");
        fs::write(&archive, b"not a zip").unwrap();

        let err = extract_zip(&archive, &tmp.path().join("out")).expect_err("a truncated download is not installable");

        assert!(err.to_string().contains("zip"), "got: {err}");
    }

    #[test]
    fn flatten_promotes_the_wrapper_directory_an_archive_unpacked_into() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("kotlin-2.3.0");
        let wrapper = dest.join("kotlinc");
        fs::create_dir_all(wrapper.join("bin")).unwrap();
        fs::write(wrapper.join("bin").join("kotlinc"), b"#!/bin/sh\n").unwrap();
        fs::create_dir_all(wrapper.join("lib")).unwrap();

        flatten_single_child(&dest).unwrap();

        assert!(
            dest.join("bin").join("kotlinc").is_file(),
            "the launcher has to end up at <toolchain>/bin/kotlinc, which is \
             where discovery looks for it"
        );
        assert!(dest.join("lib").is_dir());
        assert!(
            !dest.join("kotlinc").exists(),
            "the wrapper directory is gone, not duplicated"
        );
    }

    #[test]
    fn flatten_leaves_an_already_flat_archive_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("kotlin-2.3.0");
        fs::create_dir_all(dest.join("bin")).unwrap();
        fs::write(dest.join("bin").join("kotlinc"), b"#!/bin/sh\n").unwrap();
        fs::create_dir_all(dest.join("lib")).unwrap();

        flatten_single_child(&dest).unwrap();

        assert!(
            dest.join("bin").join("kotlinc").is_file(),
            "two children is not a wrapper, so nothing moves"
        );
    }

    #[test]
    fn flatten_leaves_a_single_file_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("kotlin-2.3.0");
        fs::create_dir_all(&dest).unwrap();
        fs::write(dest.join("README.md"), b"docs").unwrap();

        flatten_single_child(&dest).unwrap();

        assert!(
            dest.join("README.md").is_file(),
            "a lone file is not a wrapper directory"
        );
    }

    #[test]
    fn flatten_on_an_empty_directory_is_a_no_op() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("kotlin-2.3.0");
        fs::create_dir_all(&dest).unwrap();

        flatten_single_child(&dest).unwrap();

        assert!(dest.is_dir(), "an empty archive leaves an empty directory");
    }

    #[test]
    fn flatten_on_a_missing_directory_is_an_error() {
        let tmp = tempfile::tempdir().unwrap();

        assert!(
            flatten_single_child(&tmp.path().join("never-extracted")).is_err(),
            "there is nothing to read, which means the extraction before it failed"
        );
    }
}
