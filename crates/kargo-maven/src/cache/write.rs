//! Landing a file in the store: where a coordinate is allowed to put it, and
//! arriving whole.

use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

/// Whether a coordinate from a POM or a `.module` file stays inside the store.
///
/// Split as `coordinate_dir` splits it, not read as written: a group's dots
/// become separators, so `.evil` is `["", "evil"]` and joining that reaches the
/// filesystem root.
///
/// # Errors
///
/// `KargoError::Fs`, naming the segment that would have escaped.
pub(super) fn contained(group: &str, artifact: &str, version: &str, filename: &str) -> miette::Result<()> {
    for segment in group.split('.').chain([artifact, version, filename]) {
        let escapes = segment.is_empty()
            || segment == "."
            || segment == ".."
            || segment.contains('/')
            || segment.contains('\\')
            || Path::new(segment).is_absolute();
        if escapes {
            return Err(kargo_util::errors::KargoError::Fs {
                message: format!(
                    "refusing to cache {group}:{artifact}:{version}: `{segment}` would place the \
                     file outside the store"
                ),
            }
            .into());
        }
    }
    Ok(())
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
