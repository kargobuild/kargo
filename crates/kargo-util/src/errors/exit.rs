//! Exit statuses, and which failure earns which.
//!
//! A documented interface of its own: the command reference lists these codes,
//! and a CI script branching on them relies on this table rather than on the
//! wording of a message.

use super::{Integrity, KargoError};

/// Exit status for a failure with no more specific code.
pub const EXIT_FAILURE: i32 = 1;
/// Exit status for a command invoked incorrectly. Matches clap's own usage exit.
pub const EXIT_USAGE: i32 = 2;
/// Exit status for a malformed manifest, lockfile, or config.
pub const EXIT_MANIFEST: i32 = 3;
/// Exit status for a dependency that could not be resolved.
pub const EXIT_RESOLUTION: i32 = 4;
/// Exit status for a network or repository failure.
pub const EXIT_NETWORK: i32 = 5;
/// Exit status for a missing or unusable toolchain.
pub const EXIT_TOOLCHAIN: i32 = 6;
/// Exit status for code that failed to compile or tests that failed.
///
/// 101 follows Cargo, so a CI script that already special-cases a Rust build
/// failure needs no second rule for a Kotlin one.
pub const EXIT_BUILD: i32 = 101;

impl KargoError {
    /// The process exit status for this failure.
    ///
    /// Lets a script branch on the kind of failure without parsing output. The
    /// codes are documented in the command reference.
    pub fn exit_code(&self) -> i32 {
        match self {
            Self::Usage { .. } | Self::ManagedInstall { .. } => EXIT_USAGE,

            Self::Manifest { .. }
            | Self::Lockfile { .. }
            | Self::Config { .. }
            | Self::UnknownTemplate { .. }
            | Self::AlreadyExists { .. }
            | Self::MainClassNotFound => EXIT_MANIFEST,

            Self::Resolution { .. }
            | Self::DependencyNotFound { .. }
            | Self::NoVariant { .. }
            | Self::VariantRedirects { .. } => EXIT_RESOLUTION,

            Self::Network { .. } | Self::MavenMetadata { .. } | Self::Offline { .. } | Self::RateLimited { .. } => {
                EXIT_NETWORK
            }

            Self::Integrity(integrity) => integrity.exit_code(),

            Self::Toolchain { .. } | Self::MissingTool { .. } | Self::ProcessSpawn { .. } => EXIT_TOOLCHAIN,

            Self::Compilation { .. } | Self::AnnotationProcessing { .. } | Self::TestFailure { .. } => EXIT_BUILD,

            // The program's own status, so `kargo run` is transparent to a
            // caller that checks `$?`. Zero would read as success, so a child
            // that reported failure without a code still fails.
            Self::ProgramFailed { code } => {
                if *code == 0 {
                    EXIT_FAILURE
                } else {
                    *code
                }
            }

            Self::Io(_)
            | Self::Fs { .. }
            | Self::Template { .. }
            | Self::NoTestsFound { .. }
            | Self::Version { .. }
            | Self::NotImplemented { .. }
            | Self::Generic { .. } => EXIT_FAILURE,
        }
    }
}

/// The exit status for a failure, however it reached the caller.
///
/// A family lifted out of [`KargoError`] converts into a `miette::Report` as
/// readily as into the enum, so a call site writing `Integrity::Served { .. }
/// .into()` in a function returning `miette::Result` produces a report that
/// carries no `KargoError` to classify. Reading the status from whichever of
/// the two the report holds is what keeps that from silently becoming a 1.
pub fn status_of(report: &miette::Report) -> i32 {
    report
        .downcast_ref::<KargoError>()
        .map(KargoError::exit_code)
        .or_else(|| report.downcast_ref::<Integrity>().map(Integrity::exit_code))
        .unwrap_or(EXIT_FAILURE)
}
