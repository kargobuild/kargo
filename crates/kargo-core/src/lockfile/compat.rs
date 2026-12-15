//! Whether this build may read a `Kargo.lock` at all.
//!
//! The file records which Kargo wrote it, and an older Kargo refuses what a
//! newer one wrote. Everything else in the parent module assumes the answer is
//! yes.

use std::path::Path;

use semver::Version;
use serde::Deserialize;

/// The Kargo that writes a `Kargo.lock`, recorded in it as `kargo-version`.
///
/// Its own version rather than a format number: a number has to be remembered
/// and bumped by whoever next changes the file's shape, and the change that
/// needs it is the change that forgets it.
pub const WRITTEN_BY: &str = env!("CARGO_PKG_VERSION");

/// Refuse a `Kargo.lock` written by a newer Kargo than this one.
///
/// Reading it anyway drops whatever the newer one records -- an unknown key is
/// ignored, which is how `targets` could be added at all -- and builds against
/// a graph nobody resolved. Resolving the manifest again instead overwrites a
/// file this build cannot represent, and the next run of the newer Kargo writes
/// it back. Neither is a thing to do silently, so a command that reads the
/// lockfile stops and says which versions disagree; `kargo lock` and the rest
/// that exist to rewrite it still do.
///
/// By release line rather than by patch: the file's shape changes with a
/// feature, so `0.8.1` reads what `0.8.0` wrote and a team is not stopped by
/// one developer taking a fix release early.
///
/// A file with no `kargo-version`, or one that cannot be read or parsed,
/// answers `Ok`: the first predates the key, and the rest are the following
/// reader's to report.
///
/// # Errors
///
/// `KargoError::Lockfile` when the file names a newer release line than
/// [`WRITTEN_BY`].
pub fn supported(path: &Path) -> miette::Result<()> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Ok(());
    };
    supported_text(&text, path)
}

/// [`supported`], asked of bytes already read.
///
/// What the decision is made about has to be what is then parsed: a writer can
/// replace the file atomically between two reads, and a check that passed on
/// one snapshot says nothing about the other.
///
/// # Errors
///
/// As [`supported`].
pub(super) fn supported_text(text: &str, path: &Path) -> miette::Result<()> {
    let (Some(wrote), Ok(running)) = (written_by(text), Version::parse(WRITTEN_BY)) else {
        return Ok(());
    };
    if (wrote.major, wrote.minor) <= (running.major, running.minor) {
        return Ok(());
    }

    Err(kargo_util::errors::KargoError::Lockfile {
        message: format!(
            "{} was written by Kargo {wrote}, and this is Kargo {running}.\n  \
             Run `kargo self update` to read it, or `kargo lock` to resolve the manifest again",
            path.display()
        ),
    }
    .into())
}

// Read on its own, because the question is whether this build can be trusted
// with the rest of the file at all. `None` covers both a file from before the
// key and a hand-edited one whose value is not a version; neither is evidence
// that a newer Kargo wrote it.
fn written_by(text: &str) -> Option<Version> {
    #[derive(Deserialize)]
    struct Written {
        #[serde(rename = "kargo-version")]
        kargo_version: Option<String>,
    }

    let written: Written = toml::from_str(text).ok()?;
    Version::parse(&written.kargo_version?).ok()
}
