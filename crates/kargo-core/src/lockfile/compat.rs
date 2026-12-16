//! What this build may believe a `Kargo.lock` about.
//!
//! The file records which Kargo wrote it, and an older Kargo refuses what a
//! newer one wrote -- as a graph. Not as a record of which bytes belong to
//! which coordinate, which means the same thing in every version of the file
//! and is what a fetch has to verify the cache against. Everything else in the
//! parent module assumes the graph answer is yes.

use std::collections::BTreeMap;
use std::path::Path;

use semver::Version;
use serde::{Deserialize, Serialize};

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

/// The digest each coordinate in `path` was recorded with, whatever wrote it.
///
/// Read without [`supported`] and without the rest of the file: a coordinate
/// and a digest mean the same thing in every version of a lockfile, while the
/// graph is the part a newer Kargo can describe in ways this one would misread.
/// So a file refused as a graph is still the baseline a fetch verifies a cached
/// artifact against -- without it, the bytes on disk become their own baseline
/// and a corrupted cache is recorded as correct.
///
/// Keyed `group:artifact:version`. Empty for a file that is absent, unreadable,
/// or too far from a lockfile to name a single coordinate; an entry is dropped
/// rather than guessed at.
pub fn checksums(path: &Path) -> BTreeMap<String, String> {
    #[derive(Deserialize)]
    struct Recorded {
        #[serde(default)]
        package: Vec<Entry>,
    }

    #[derive(Deserialize)]
    struct Entry {
        group: String,
        name: String,
        version: String,
        #[serde(default)]
        checksum: Option<String>,
    }

    let Ok(text) = std::fs::read_to_string(path) else {
        return BTreeMap::new();
    };
    let Ok(recorded) = toml::from_str::<Recorded>(&text) else {
        return BTreeMap::new();
    };

    recorded
        .package
        .into_iter()
        .filter_map(|entry| {
            let digest = entry.checksum.filter(|digest| !digest.is_empty())?;
            Some((format!("{}:{}:{}", entry.group, entry.name, entry.version), digest))
        })
        .collect()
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

/// Reads `[package.selection]` whether it is one table or an array of them.
///
/// A package answers one declaration in all but the rarest graph, and the file
/// has said so with a single table since the field existed. Writing an array
/// for the one case would make every lockfile in the world unreadable to the
/// Kargo that wrote it, for a shape only two declarations naming one artifact
/// ever need.
///
/// # Errors
///
/// Whatever the deserializer reports for a value that is neither.
pub fn selections<'de, D>(deserializer: D) -> Result<Vec<super::Selection>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OneOrMany {
        One(Box<super::Selection>),
        Many(Vec<super::Selection>),
    }

    Ok(match OneOrMany::deserialize(deserializer)? {
        OneOrMany::One(selection) => vec![*selection],
        OneOrMany::Many(selections) => selections,
    })
}

/// Writes one selection as a table and several as an array of them, which is
/// what [`selections`] reads back.
///
/// # Errors
///
/// Whatever the serializer reports.
pub fn selection_list<S>(selections: &[super::Selection], serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    match selections {
        [only] => only.serialize(serializer),
        many => many.serialize(serializer),
    }
}
