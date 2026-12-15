//! Bytes that did not match the digest they were expected to.
//!
//! One type for the three, because they differ only in what the operator does
//! next -- and that difference is the whole reason they are not one variant.
//! They share an exit status, which is why [`KargoError::exit_code`] can
//! classify the family without looking inside.
//!
//! [`KargoError::exit_code`]: super::KargoError::exit_code

use miette::Diagnostic;
use thiserror::Error;

use super::exit::EXIT_NETWORK;

/// A digest mismatch, named by where the bytes came from.
#[derive(Debug, Error, Diagnostic)]
pub enum Integrity {
    /// A cached artifact no longer hashes to what was recorded for it.
    #[error("{message}")]
    #[diagnostic(
        code(kargo::checksum),
        help("The cached artifact may be corrupt; `kargo fetch` replaces it, and `kargo self clean` empties the artifact cache if that is not enough")
    )]
    Cached {
        /// The coordinate, the expected digest and the actual one.
        message: String,
    },

    /// Every repository that has the artifact served something other than the
    /// digest the project records. Distinct from [`Cached`](Integrity::Cached):
    /// the bytes were refused before they reached the cache, so there is
    /// nothing local to replace and nothing local to empty.
    #[error("{message}")]
    #[diagnostic(
        code(kargo::served_other_bytes),
        help("Nothing was cached, and nothing local fixes it. Deleting Kargo.lock accepts what is published now, whatever the artifact is; `kargo update <dependency>` moves a declared one to another version instead")
    )]
    Served {
        /// The coordinate, the recorded digest and what each repository served
        /// instead.
        message: String,
    },

    /// A release archive did not match the digest the release itself publishes
    /// for it. Distinct from [`Served`](Integrity::Served): nothing local
    /// recorded these bytes, so the question is whether the host served what it
    /// says it holds, and there is no lockfile entry to move or accept.
    #[error("{message}")]
    #[diagnostic(
        code(kargo::release_asset),
        help("Nothing was installed. Retry first -- a transfer that ended early fails this check too -- and if it keeps failing, the release was replaced under its own tag: name a version that was not")
    )]
    Release {
        /// What was fetched, what it hashed to, and what the release says.
        message: String,
    },

    /// A self-update download could not be verified against the checksums the
    /// release publishes. The file is a binary about to replace the running
    /// one, so the only safe move is not to install it.
    #[error("{message}")]
    #[diagnostic(
        code(kargo::self_update_integrity),
        help("The update was not installed. Download it yourself from https://github.com/kargobuild/kargo/releases/latest and check it against sha256sums.txt before replacing the binary")
    )]
    SelfUpdate {
        /// Which asset failed, and what was expected of it.
        message: String,
    },
}

impl Integrity {
    /// The process exit status for this failure.
    ///
    /// A repository failure for all three: the bytes a repository published
    /// are what disagree, whether they arrived now or were cached by an
    /// earlier run.
    pub fn exit_code(&self) -> i32 {
        EXIT_NETWORK
    }
}
