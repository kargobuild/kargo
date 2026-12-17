//! High-level operations wiring the CLI to the subsystems beneath it: one module per `kargo`
//! command.

#![warn(clippy::unwrap_used, clippy::expect_used, clippy::panic_in_result_fn)]

mod context;
pub mod install_channel;
pub mod ops_add;
pub mod ops_audit;
pub mod ops_build;
pub mod ops_cache;
pub mod ops_check;
pub mod ops_clean;
pub mod ops_completions;
pub mod ops_fetch;
pub mod ops_init;
pub mod ops_lock;
pub mod ops_new;
pub mod ops_outdated;
pub mod ops_remove;
pub mod ops_run;
pub mod ops_self;
pub mod ops_self_update;
pub mod ops_setup;
pub mod ops_test;
pub mod ops_toolchain;
pub mod ops_tree;
pub mod ops_update;
pub mod ops_watch;

use std::path::{Path, PathBuf};

use kargo_compiler::build_cache::BuildCache;
use kargo_compiler::source_set_discovery::{self, DiscoveredSources};
use kargo_core::config;
use kargo_core::lockfile::Lockfile;
use kargo_core::manifest::Manifest;

pub use context::{declared_targets, BuildContext, Shared};

/// The project's existing lockfile, if it has one that parses.
///
/// A missing or unreadable lockfile is not an error: it means resolution runs
/// from scratch rather than reusing locked versions. That includes one a newer
/// Kargo wrote, which is right only for the commands that exist to replace the
/// file; a command that reads it wants [`read_lockfile`].
pub fn load_lockfile(project_root: &Path) -> Option<Lockfile> {
    let path = project_root.join("Kargo.lock");
    path.is_file().then(|| Lockfile::from_path(&path).ok()).flatten()
}

/// The project's existing lockfile, refusing one a newer Kargo wrote.
///
/// For the commands that report on the file rather than replace it. Taking the
/// refusal as "no lockfile" would have them resolve a fresh graph and present
/// it as the project's: an audit would clear versions nobody has shipped, and a
/// tree would trace paths through artifacts the build does not use -- both
/// while the file they were asked about sits there unread.
///
/// # Errors
///
/// `KargoError::Lockfile` when `Kargo.lock` was written by a newer Kargo than
/// this one.
pub fn read_lockfile(project_root: &Path) -> miette::Result<Option<Lockfile>> {
    let path = project_root.join("Kargo.lock");
    kargo_core::lockfile::supported(&path)?;
    Ok(load_lockfile(project_root))
}

/// `kargo_compiler::classpath::string_with_stdlib`, re-exported for convenience.
pub fn classpath_string_with_stdlib(jars: &[PathBuf], kotlin_home: &Path) -> String {
    kargo_compiler::classpath::string_with_stdlib(jars, kotlin_home)
}

/// The build cache the global config asks for.
///
/// Every construction goes through here, because `[cache] dir` and `max-size`
/// once reached none of them, and three call sites re-deriving them is how
/// that comes back.
pub fn build_cache(config: &config::Global) -> BuildCache {
    BuildCache::new(config.cache.dir_path(), config.cache.max_size.as_deref())
        .writing(config.cache.write.unwrap_or(true))
}

/// Discover a project's source sets.
///
/// Re-exported so `kargo watch` can find the directories to watch without
/// `kargo-cli` depending on `kargo-compiler`, which the crate dependency
/// direction in CLAUDE.md forbids.
pub fn discover_sources(project_dir: &Path, manifest: &Manifest) -> DiscoveredSources {
    source_set_discovery::discover(project_dir, manifest)
}
