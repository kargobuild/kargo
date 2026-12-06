//! Content-addressable build cache: local LRU cache.
//!
//! Stores compiled output keyed by the build fingerprint hash.
//! On a cache hit, compiled artifacts are restored from the cache
//! instead of recompiling.
//!
//! Size is tracked incrementally in a `.kargo-cache-size` metadata
//! file to avoid repeated full-tree walks during eviction.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use kargo_util::errors::KargoError;
use kargo_util::fs::dir_size as util_dir_size;

use crate::fingerprint::Fingerprint;

const SIZE_FILE: &str = ".kargo-cache-size";

// Written last by `BuildCache::put`, so its presence is what tells a finished
// entry from one an interrupted build left half-copied. Its contents are the
// timestamp eviction orders by.
const MARKER_FILE: &str = ".kargo-cache-marker";

// The limit when `[cache] max-size` names none: 10GB, as
// `docs/src/reference/config.md` states.
const DEFAULT_MAX_BYTES: u64 = 10 * 1024 * 1024 * 1024;

// One lock for the process, not a field: a build compiles several units at
// once and each one makes its own `BuildCache` over the same root, so a field
// would guard one unit against itself.
//
// `put` publishes an entry in two steps -- copy the tree, then write the
// marker -- and `evict_if_needed` takes the oldest entries first, which an
// entry still being copied is: it has no marker, so it dates to zero. Unlocked,
// one unit could evict another's half-copied entry while the copy recreates the
// directories it walks into, and the copy would then mark a short entry
// complete for every later build to restore as a hit. It is also what keeps two
// units' size deltas from landing on top of each other.
static EXCLUSIVE: Mutex<()> = Mutex::new(());

// A poisoned lock means a unit panicked inside a cache operation. The entry it
// was writing has no marker and so is not a hit, and a cache is not worth
// failing a build over, so the next caller takes it as it is.
fn exclusive() -> MutexGuard<'static, ()> {
    EXCLUSIVE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Local build cache backed by the filesystem.
pub struct BuildCache {
    root: PathBuf,
    max_bytes: u64,
    writes: bool,
}

impl BuildCache {
    /// Create a build cache at the configured location.
    ///
    /// `root` is `[cache] dir`, which `config::Cache::dir_path` resolves, and
    /// `max_size_str` is `[cache] max-size`. A size that does not parse is
    /// reported and ignored rather than taken literally: read as bytes, a
    /// typo'd limit would evict the whole cache on the next build.
    pub fn new(root: PathBuf, max_size_str: Option<&str>) -> Self {
        let max_bytes = match max_size_str {
            Some(text) => parse_size(text).unwrap_or_else(|| {
                tracing::warn!("[cache] max-size = {text:?} is not a size like \"500MB\"; using the default limit");
                DEFAULT_MAX_BYTES
            }),
            None => DEFAULT_MAX_BYTES,
        };
        Self {
            root,
            max_bytes,
            writes: true,
        }
    }

    /// Whether a build stores its output here, from `[cache] write`.
    ///
    /// Off, `put` does nothing and the cache is read-only. The write side is
    /// the expensive half -- a full copy of the output tree per compile, and a
    /// second copy of it on disk -- and its only reader is a build that
    /// returns to a state the tree has already been in. A machine that does
    /// not do that, a single-shot CI job being the clear case, pays for every
    /// entry and reads none of them.
    pub fn writing(mut self, writes: bool) -> Self {
        self.writes = writes;
        self
    }

    /// Check if a cached build exists for the given fingerprint.
    ///
    /// Only a finished entry is a hit. A directory with no marker is what an
    /// interrupted `put` leaves behind, and restoring one would hand the build
    /// a half-copied output tree as though it were a complete one.
    pub fn get(&self, fp: &Fingerprint) -> Option<PathBuf> {
        let entry_dir = self.entry_dir(fp);
        if !is_complete(&entry_dir) {
            return None;
        }
        touch(&entry_dir);
        Some(entry_dir)
    }

    /// Store build output in the cache under the fingerprint key.
    ///
    /// A key that is already there is left alone. The key is a digest of every
    /// input the output is a function of, so a finished entry under it already
    /// holds what this would write; all it needs is its eviction timestamp
    /// moved. That is the whole of the cache's purpose -- returning to a state
    /// the tree has been in before -- and it used to be the case that deleted
    /// the entry and copied the identical bytes back over it.
    ///
    /// Otherwise the contents of `classes_dir` are copied in, and the entry's
    /// size is tracked from what the copy reported rather than by walking back
    /// over the tree it just wrote.
    ///
    /// Does nothing at all when [`writing`](Self::writing) is off.
    ///
    /// Holds [`EXCLUSIVE`] for the copy and the eviction that follows it, so
    /// the compile it belongs to is already over by the time another unit
    /// waits on this.
    ///
    /// # Errors
    ///
    /// `KargoError::Io` if the entry directory cannot be created or the classes
    /// cannot be copied into it.
    pub fn put(&self, fp: &Fingerprint, classes_dir: &Path) -> miette::Result<()> {
        if !self.writes {
            return Ok(());
        }

        let _exclusive = exclusive();
        let entry_dir = self.entry_dir(fp);

        if is_complete(&entry_dir) {
            touch(&entry_dir);
            return Ok(());
        }

        if entry_dir.exists() {
            let old_size = dir_size(&entry_dir);
            if let Err(e) = fs::remove_dir_all(&entry_dir) {
                tracing::warn!("Failed to remove cache entry {}: {e}", entry_dir.display());
            }
            self.adjust_tracked_size(-(old_size as i64));
        }

        let copied = copy_dir_recursive(classes_dir, &entry_dir)?;
        let marker_bytes = touch(&entry_dir);
        self.adjust_tracked_size(copied.saturating_add(marker_bytes) as i64);

        self.evict_if_needed();
        Ok(())
    }

    /// Restore cached artifacts to the target output directory.
    ///
    /// The target is emptied first. Copying only creates and overwrites, so a
    /// class the cached entry does not have -- one compiled from a source the
    /// restored-to state does not contain -- would otherwise survive the
    /// restore and go on reaching the classpath and the jar, which is a
    /// cache-restored build differing from a clean one.
    ///
    /// # Errors
    ///
    /// `KargoError::Io` if the target cannot be emptied or the entry cannot be
    /// copied back. A cache miss is `Ok(false)`, not an error.
    pub fn restore(&self, fp: &Fingerprint, target_dir: &Path) -> miette::Result<bool> {
        // Held across the read as well as the write: another unit's eviction
        // deleting this entry mid-copy fails a build that would otherwise have
        // succeeded, and says nothing about the cache when it does.
        let _exclusive = exclusive();
        let entry_dir = match self.get(fp) {
            Some(d) => d,
            None => return Ok(false),
        };
        if let Err(e) = fs::remove_dir_all(target_dir) {
            if e.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!("Failed to clear {} before restoring: {e}", target_dir.display());
            }
        }
        copy_dir_recursive(&entry_dir, target_dir)?;
        if let Err(e) = fs::remove_file(target_dir.join(MARKER_FILE)) {
            tracing::warn!("Failed to remove cache marker from {}: {e}", target_dir.display());
        }
        Ok(true)
    }

    /// Total size of the cache in bytes (read from tracked metadata,
    /// with a full-walk fallback if the metadata is missing or corrupted).
    pub fn size(&self) -> u64 {
        self.read_tracked_size().unwrap_or_else(|| {
            let actual = dir_size(&self.root);
            self.write_tracked_size(actual);
            actual
        })
    }

    /// Number of cached entries.
    pub fn entry_count(&self) -> u32 {
        if !self.root.is_dir() {
            return 0;
        }
        fs::read_dir(&self.root)
            .map(|rd| rd.flatten().filter(|e| e.path().is_dir()).count() as u32)
            .unwrap_or(0)
    }

    /// Remove all cached entries.
    ///
    /// Returns the number of bytes that were in the cache.
    ///
    /// # Errors
    ///
    /// `KargoError::Io` if the cache directory cannot be removed.
    pub fn clean(&self) -> miette::Result<u64> {
        let size = self.size();
        if self.root.is_dir() {
            fs::remove_dir_all(&self.root).map_err(KargoError::Io)?;
        }
        Ok(size)
    }

    /// Rebuild the tracked size by walking the full cache tree.
    /// Use for recovery if the size file is suspected to be inaccurate.
    pub fn rebuild_size(&self) -> u64 {
        let actual = dir_size(&self.root);
        self.write_tracked_size(actual);
        actual
    }

    fn entry_dir(&self, fp: &Fingerprint) -> PathBuf {
        self.root.join(&fp.hash)
    }

    fn size_file_path(&self) -> PathBuf {
        self.root.join(SIZE_FILE)
    }

    fn read_tracked_size(&self) -> Option<u64> {
        let path = self.size_file_path();
        fs::read_to_string(path).ok().and_then(|s| s.trim().parse::<u64>().ok())
    }

    fn write_tracked_size(&self, size: u64) {
        if let Err(e) = fs::create_dir_all(&self.root) {
            tracing::warn!("Failed to create build cache root {}: {e}", self.root.display());
        }
        if let Err(e) = fs::write(self.size_file_path(), size.to_string()) {
            tracing::warn!(
                "Failed to write cache size file {}: {e}",
                self.size_file_path().display()
            );
        }
    }

    fn adjust_tracked_size(&self, delta: i64) {
        let current = self.read_tracked_size().unwrap_or(0);
        let new_size = if delta >= 0 {
            current.saturating_add(delta as u64)
        } else {
            current.saturating_sub((-delta) as u64)
        };
        self.write_tracked_size(new_size);
    }

    fn evict_if_needed(&self) {
        let mut current_size = self.size();
        if current_size <= self.max_bytes {
            return;
        }

        let Ok(entries) = fs::read_dir(&self.root) else {
            return;
        };

        let mut dirs: Vec<(PathBuf, u64)> = entries
            .flatten()
            .filter(|e| e.path().is_dir())
            .map(|e| {
                let marker = e.path().join(MARKER_FILE);
                let ts = fs::read_to_string(&marker)
                    .ok()
                    .and_then(|s| s.trim().parse::<u64>().ok())
                    .unwrap_or(0);
                (e.path(), ts)
            })
            .collect();

        // Eviction is LRU, and the timestamp marker is what orders it.
        dirs.sort_by_key(|(_, ts)| *ts);

        for (dir, _) in &dirs {
            if current_size <= self.max_bytes {
                break;
            }
            let entry_size = dir_size(dir);
            if let Err(e) = fs::remove_dir_all(dir) {
                tracing::warn!("Failed to evict cache entry {}: {e}", dir.display());
            }
            current_size = current_size.saturating_sub(entry_size);
        }

        self.write_tracked_size(current_size);
    }
}

fn is_complete(entry_dir: &Path) -> bool {
    entry_dir.is_dir() && entry_dir.join(MARKER_FILE).is_file()
}

// Stamps the entry as used, for eviction order, and reports what the marker
// costs so a caller tracking the cache's size can account for it.
fn touch(entry_dir: &Path) -> u64 {
    let marker = entry_dir.join(MARKER_FILE);
    let stamp = chrono_now();
    match fs::write(&marker, &stamp) {
        Ok(()) => stamp.len() as u64,
        Err(e) => {
            tracing::warn!("Failed to write cache marker {}: {e}", marker.display());
            0
        }
    }
}

fn chrono_now() -> String {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs().to_string())
        .unwrap_or_else(|_| "0".into())
}

fn parse_size(s: &str) -> Option<u64> {
    let s = s.trim();
    let (num, unit) = if let Some(num) = s.strip_suffix("GB") {
        (num, 1024u64 * 1024 * 1024)
    } else if let Some(num) = s.strip_suffix("MB") {
        (num, 1024u64 * 1024)
    } else if let Some(num) = s.strip_suffix("KB") {
        (num, 1024u64)
    } else {
        (s, 1u64)
    };
    num.trim().parse::<u64>().ok()?.checked_mul(unit)
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> miette::Result<u64> {
    fs::create_dir_all(dst).map_err(KargoError::Io)?;
    let entries = fs::read_dir(src).map_err(KargoError::Io)?;
    let mut copied = 0u64;
    for entry in entries.flatten() {
        let path = entry.path();
        let dest = dst.join(entry.file_name());
        copied = copied.saturating_add(if path.is_dir() {
            copy_dir_recursive(&path, &dest)?
        } else {
            fs::copy(&path, &dest).map_err(KargoError::Io)?
        });
    }
    Ok(copied)
}

fn dir_size(path: &Path) -> u64 {
    let total = util_dir_size(path);
    let size_file = path.join(SIZE_FILE);
    if size_file.is_file() {
        total.saturating_sub(fs::metadata(&size_file).map(|m| m.len()).unwrap_or(0))
    } else {
        total
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_size_values() {
        assert_eq!(parse_size("10GB"), Some(10 * 1024 * 1024 * 1024));
        assert_eq!(parse_size("500MB"), Some(500 * 1024 * 1024));
        assert_eq!(parse_size("1024"), Some(1024));
    }

    #[test]
    fn parse_size_rejects_what_is_not_a_size() {
        for text in ["", "lots", "10 gigs", "-1", "1.5GB", "GB"] {
            assert_eq!(parse_size(text), None, "{text:?} is not a size");
        }
    }

    #[test]
    fn a_max_size_too_large_to_represent_is_not_a_size() {
        assert_eq!(
            parse_size("18446744073709551615GB"),
            None,
            "the multiplication has to reject rather than wrap into a tiny limit"
        );
    }

    #[test]
    fn incremental_size_tracking() {
        let tmp = tempfile::tempdir().unwrap();
        let cache = BuildCache::new(tmp.path().join("cache"), None);

        let src_dir = tmp.path().join("classes");
        fs::create_dir_all(&src_dir).unwrap();
        fs::write(src_dir.join("Main.class"), b"bytecode").unwrap();

        let fp = Fingerprint {
            hash: "size_test".into(),
        };
        cache.put(&fp, &src_dir).unwrap();

        let tracked = cache.read_tracked_size().unwrap();
        assert!(tracked > 0);

        let actual = dir_size(&cache.root);
        assert_eq!(tracked, actual);
    }

    #[test]
    fn rebuild_size_recovers() {
        let tmp = tempfile::tempdir().unwrap();
        let cache = BuildCache::new(tmp.path().join("cache"), None);

        let src_dir = tmp.path().join("classes");
        fs::create_dir_all(&src_dir).unwrap();
        fs::write(src_dir.join("A.class"), b"aaaa").unwrap();

        let fp = Fingerprint { hash: "rebuild".into() };
        cache.put(&fp, &src_dir).unwrap();

        /// Far larger than the one small entry above, which is what makes a
        /// recovered total recognisable from the stale one.
        const STALE_TOTAL: u64 = 999_999;

        cache.write_tracked_size(STALE_TOTAL);
        assert_eq!(cache.read_tracked_size(), Some(STALE_TOTAL));

        let recovered = cache.rebuild_size();

        assert!(
            recovered < STALE_TOTAL,
            "the total is recomputed from the entries on disk, not trusted: {recovered}"
        );
        assert_eq!(
            cache.read_tracked_size(),
            Some(recovered),
            "the recomputed total has to be written back, or the next build reads the stale one"
        );
    }

    #[test]
    fn units_putting_at_once_do_not_lose_each_others_size() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let root = tmp.path().join("cache");
        let classes = tmp.path().join("classes");
        fs::create_dir_all(classes.join("nested")).expect("the temp dir is writable");
        fs::write(classes.join("Main.class"), [0u8; 4096]).expect("the temp file is writable");
        fs::write(classes.join("nested").join("Inner.class"), [0u8; 4096]).expect("writable");

        // A build makes one of these per unit over the same root, which is why
        // the lock cannot be a field: eight here stands in for eight units.
        std::thread::scope(|scope| {
            for unit in 0..8 {
                let root = root.clone();
                let classes = classes.clone();
                scope.spawn(move || {
                    let fp = Fingerprint {
                        hash: format!("unit-{unit}"),
                    };
                    BuildCache::new(root, None)
                        .put(&fp, &classes)
                        .expect("the root is writable");
                });
            }
        });

        let cache = BuildCache::new(root, None);
        let tracked = cache.read_tracked_size().expect("eight puts wrote a total");
        assert_eq!(
            tracked,
            dir_size(&cache.root),
            "each put reads the total, adds its own entry and writes it back, so two of them \
             overlapping drop one of the two deltas and the cache then grows past its limit \
             unnoticed"
        );
        assert_eq!(cache.entry_count(), 8, "every unit's entry has to be there");
    }
}
