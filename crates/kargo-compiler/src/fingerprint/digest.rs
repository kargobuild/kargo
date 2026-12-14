use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

pub(super) fn all(sources: &[&PathBuf]) -> Vec<Option<[u8; 32]>> {
    if sources.len() < 2 {
        return sources.iter().map(|src| of(src)).collect();
    }

    let threads = std::thread::available_parallelism()
        .map_or(4, std::num::NonZeroUsize::get)
        .min(sources.len());
    let per_thread = sources.len().div_ceil(threads).max(1);

    // In the caller's order, not the order the threads finish in.
    std::thread::scope(|scope| {
        let handles: Vec<_> = sources
            .chunks(per_thread)
            .map(|chunk| scope.spawn(move || chunk.iter().map(|src| of(src)).collect::<Vec<_>>()))
            .collect();
        handles
            .into_iter()
            .flat_map(|handle| handle.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic)))
            .collect()
    })
}

pub(super) fn of(path: &Path) -> Option<[u8; 32]> {
    kargo_util::hash::sha256_file_digest(path).ok()
}

pub(super) fn tree(dir: &Path) -> String {
    let mut files = Vec::new();
    collect(dir, dir, &mut files);
    files.sort();

    let mut hasher = Sha256::new();
    for file in &files {
        hasher.update(file.as_bytes());
        hasher.update(b"\n");
    }
    kargo_util::hash::hex(&hasher.finalize())
}

fn collect(root: &Path, dir: &Path, out: &mut Vec<String>) {
    kargo_util::fs::walk_files(dir, &mut |entry| {
        let path = entry.path();
        if let Ok(digest) = kargo_util::hash::sha256_file_streaming(&path) {
            // Relative and `/`-separated: one tree hashes the same wherever
            // it sits and whichever platform wrote it.
            let name = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            out.push(format!("{name}:{digest}"));
        }
    });
}
