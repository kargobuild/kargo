//! Landing a file in the store: where a coordinate is allowed to put it, and
//! arriving whole.

use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::repository;

/// Whether a coordinate from a POM or a `.module` file stays inside the store.
///
/// The same question [`repository::escapes_layout`] asks of a request, with
/// the filename the response is landing under.
///
/// # Errors
///
/// `KargoError::Fs`, naming the segment that would have escaped.
pub(super) fn contained(group: &str, artifact: &str, version: &str, filename: &str) -> miette::Result<()> {
    let escaping = repository::escapes_layout(group, artifact, version)
        .or_else(|| (!repository::is_one_plain_name(filename)).then_some(filename));

    match escaping {
        None => Ok(()),
        Some(segment) => Err(kargo_util::errors::KargoError::Fs {
            message: format!(
                "refusing to cache {group}:{artifact}:{version}: `{segment}` would place the \
                 file outside the store"
            ),
        }
        .into()),
    }
}

// The rename is the point: a reader of a machine-wide store sees either the
// file that was there or the whole of the new one, so the temporary carries a
// process id and a counter and lands in the same directory.
pub(super) fn whole_or_not_at_all(path: &Path, data: &[u8]) -> Result<(), kargo_util::errors::KargoError> {
    static NEXT: AtomicU64 = AtomicU64::new(0);

    let tmp = path.with_extension(format!(
        "tmp-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::write(&tmp, data).map_err(kargo_util::errors::KargoError::Io)?;

    match fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            // Windows refuses to rename over an open file, and a coordinate
            // names one immutable artifact, so a destination of this length is
            // a race another process won rather than a failure.
            let already_there = fs::metadata(path).is_ok_and(|m| m.len() == data.len() as u64);
            if already_there {
                tracing::debug!("{} was written by another process", path.display());
                return Ok(());
            }
            Err(kargo_util::errors::KargoError::Io(e))
        }
    }
}
