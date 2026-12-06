//! Maven artifact cache management, mirroring repository layout.
//!
//! One store per machine, with directories that can be searched but not
//! written to layered over it. A jar fetched for one checkout is then on hand
//! for the next, which is what `kargo fetch` is worth having for, while a
//! project that ships its own `.kargo/dependencies` -- the sample projects, a
//! CI cache restored into the workspace -- is still read from.

mod prune;

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use kargo_util::fs::dir_size;

use crate::aar;
use crate::pom::{self, Pom};
use crate::repository::{self, Repository};

/// `(group, artifact, version)`: what identifies one cached artifact.
pub type Coordinate = (String, String, String);

/// Project-local Maven artifact cache at `<project>/.kargo/dependencies/`.
#[derive(Debug, Clone)]
#[expect(
    clippy::module_name_repetitions,
    reason = "`Local` is the word that distinguishes this from the remote shared cache \
              `config::Cache` also describes. The only clippy-legal rename, `cache::Cache`, would \
              both drop that distinction and collide with `config::Cache` where a caller holds both."
)]
pub struct LocalCache {
    /// Where artifacts are written, and the first place they are looked for.
    store: PathBuf,
    /// Searched after the store, never written to.
    overlays: Vec<PathBuf>,
    /// Whether the store is the one every checkout on the machine shares.
    machine_wide: bool,
}

impl LocalCache {
    /// The machine-wide store, with a project's own `.kargo/dependencies` laid
    /// over it for reading.
    ///
    /// This is what every command that resolves or builds uses. The project
    /// directory is an overlay rather than the store so that one download
    /// serves every checkout on the machine, while a project that already
    /// carries artifacts keeps working without re-fetching them.
    pub fn shared(project_root: &Path) -> Self {
        Self {
            store: shared_store(),
            overlays: vec![project_dependencies(project_root)],
            machine_wide: true,
        }
    }

    /// Create a cache rooted at `project_root/.kargo/dependencies/`, with no
    /// overlay and nothing machine-wide behind it.
    pub fn new(project_root: &Path) -> Self {
        Self::from_root(project_dependencies(project_root))
    }

    /// Create a cache from an already-resolved root path.
    pub fn from_root(root: PathBuf) -> Self {
        Self {
            store: root,
            overlays: Vec::new(),
            machine_wide: false,
        }
    }

    /// Whether this cache writes to the store every checkout on the machine
    /// shares.
    ///
    /// The one thing a caller has to know before deleting from it: what this
    /// project no longer needs is still another project's dependency, so a
    /// machine-wide store is never thinned out on one project's say-so.
    pub fn is_machine_wide(&self) -> bool {
        self.machine_wide
    }

    /// The directory this cache writes to.
    ///
    /// Not where a given artifact necessarily is: an overlay may hold it. Ask
    /// [`get_jar`](Self::get_jar) for that.
    pub fn root(&self) -> &Path {
        &self.store
    }

    /// Every directory a lookup consults, store first.
    ///
    /// What `--offline` has to report. "Not in the cache" is only actionable
    /// if the reader knows which directories were consulted, and that is
    /// more than one -- naming only [`root`](Self::root) would omit the
    /// project's own `.kargo/dependencies`.
    pub fn search_roots(&self) -> Vec<&Path> {
        std::iter::once(self.store.as_path())
            .chain(self.overlays.iter().map(PathBuf::as_path))
            .collect()
    }

    /// The directories a lookup consults, for a message to a user.
    pub fn searched(&self) -> String {
        self.search_roots()
            .iter()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// Path within the store for a given Maven coordinate.
    pub fn artifact_dir(&self, group: &str, artifact: &str, version: &str) -> PathBuf {
        coordinate_dir(&self.store, group, artifact, version)
    }

    /// The first search root holding `filename` for this coordinate.
    ///
    /// For a file the cache has no accessor of its own for; the typed ones
    /// ([`get_jar`](Self::get_jar), [`get_pom`](Self::get_pom)) say what they
    /// return.
    pub fn file(&self, group: &str, artifact: &str, version: &str, filename: &str) -> Option<PathBuf> {
        self.find(group, artifact, version, filename)
    }

    fn find(&self, group: &str, artifact: &str, version: &str, filename: &str) -> Option<PathBuf> {
        std::iter::once(&self.store)
            .chain(&self.overlays)
            .map(|root| coordinate_dir(root, group, artifact, version).join(filename))
            .find(|path| path.is_file())
    }

    /// Check if a packaged artifact is cached and return its path.
    pub fn get_artifact(&self, group: &str, artifact: &str, version: &str, extension: &str) -> Option<PathBuf> {
        let filename = repository::filename(artifact, version, None, extension);
        self.find(group, artifact, version, &filename)
    }

    /// Check if a JAR is cached and return its path.
    pub fn get_jar(&self, group: &str, artifact: &str, version: &str, classifier: Option<&str>) -> Option<PathBuf> {
        let filename = repository::filename(artifact, version, classifier, repository::JAR_PACKAGING);
        self.find(group, artifact, version, &filename)
    }

    /// The cached file for a locked package.
    pub fn get_locked(&self, pkg: &kargo_core::lockfile::LockedPackage) -> Option<PathBuf> {
        self.get_artifact(&pkg.group, &pkg.name, &pkg.version, pkg.packaging())
    }

    /// The expanded `.aar` for a coordinate, from wherever it was unpacked.
    pub fn get_aar(&self, group: &str, artifact: &str, version: &str) -> Option<aar::Unpacked> {
        let archive = self.get_artifact(group, artifact, version, aar::PACKAGING)?;
        aar::Unpacked::read(&aar::dir_beside(&archive))
            .or_else(|| aar::Unpacked::read(&aar::dir_beside(&self.unpack_target(group, artifact, version))))
    }

    /// Expand a cached `.aar` so its `classes.jar` is a path on disk.
    ///
    /// # Errors
    ///
    /// Whatever [`aar::unpack`] reports. A coordinate with no cached `.aar` is
    /// `Ok(None)`.
    pub fn unpack_aar(&self, group: &str, artifact: &str, version: &str) -> miette::Result<Option<aar::Unpacked>> {
        let Some(archive) = self.get_artifact(group, artifact, version, aar::PACKAGING) else {
            return Ok(None);
        };
        let dest = match archive.starts_with(&self.store) {
            true => aar::dir_beside(&archive),
            false => aar::dir_beside(&self.unpack_target(group, artifact, version)),
        };
        aar::unpack(&archive, &dest).map(Some)
    }

    // The path the archive would have had in the store, whether or not it is there
    fn unpack_target(&self, group: &str, artifact: &str, version: &str) -> PathBuf {
        self.artifact_dir(group, artifact, version)
            .join(repository::filename(artifact, version, None, aar::PACKAGING))
    }

    /// Check if a POM is cached and parse it.
    pub fn get_pom(&self, group: &str, artifact: &str, version: &str) -> Option<Pom> {
        let path = self.find(group, artifact, version, &format!("{artifact}-{version}.pom"))?;
        let content = fs::read_to_string(&path).ok()?;
        pom::parse(&content).ok()
    }

    /// Store artifact data in the cache, creating directories as needed.
    ///
    /// Lands through a temporary file and a rename. The store is machine-wide,
    /// so two checkouts can be building at the same moment and a reader of
    /// this path must never see a prefix of a jar.
    ///
    /// # Errors
    ///
    /// `KargoError::Fs` if any part of the coordinate would place the file
    /// outside the store, `KargoError::Io` if the coordinate's directory
    /// cannot be created, or if the temporary file cannot be written or
    /// renamed into place.
    pub fn put(
        &self,
        group: &str,
        artifact: &str,
        version: &str,
        filename: &str,
        data: &[u8],
    ) -> miette::Result<PathBuf> {
        contained(&[group, artifact, version, filename])?;
        let dir = self.artifact_dir(group, artifact, version);
        fs::create_dir_all(&dir).map_err(kargo_util::errors::KargoError::Io)?;
        let path = dir.join(filename);
        write_whole_or_not_at_all(&path, data)?;
        Ok(path)
    }

    /// Store a POM file in the cache.
    ///
    /// # Errors
    ///
    /// As [`put`](Self::put).
    pub fn put_pom(&self, group: &str, artifact: &str, version: &str, pom_xml: &str) -> miette::Result<PathBuf> {
        let filename = format!("{artifact}-{version}.pom");
        self.put(group, artifact, version, &filename, pom_xml.as_bytes())
    }

    /// Store a packaged artifact in the cache, named by its `<packaging>`.
    ///
    /// # Errors
    ///
    /// As [`put`](Self::put).
    pub fn put_artifact(
        &self,
        group: &str,
        artifact: &str,
        version: &str,
        extension: &str,
        data: &[u8],
    ) -> miette::Result<PathBuf> {
        let filename = repository::filename(artifact, version, None, extension);
        self.put(group, artifact, version, &filename, data)
    }

    /// Store a JAR file in the cache.
    ///
    /// # Errors
    ///
    /// As [`put`](Self::put).
    pub fn put_jar(
        &self,
        group: &str,
        artifact: &str,
        version: &str,
        classifier: Option<&str>,
        data: &[u8],
    ) -> miette::Result<PathBuf> {
        let filename = repository::filename(artifact, version, classifier, repository::JAR_PACKAGING);
        self.put(group, artifact, version, &filename, data)
    }

    /// Whether a jar or an `.aar` for this coordinate is cached.
    pub fn has_artifact(&self, group: &str, artifact: &str, version: &str) -> bool {
        self.get_jar(group, artifact, version, None).is_some()
            || self.get_artifact(group, artifact, version, aar::PACKAGING).is_some()
    }

    /// Fetch or download a POM, using cache when available.
    ///
    /// # Errors
    ///
    /// If the download fails, or if the POM arrived but cannot be stored.
    /// A repository that does not have it is `Ok(None)`, not an error.
    pub async fn fetch_pom(
        &self,
        client: &reqwest::Client,
        repo: &Repository,
        group: &str,
        artifact: &str,
        version: &str,
    ) -> miette::Result<Option<Pom>> {
        if let Some(pom) = self.get_pom(group, artifact, version) {
            return Ok(Some(pom));
        }

        let url = repo.pom_url(group, artifact, version);
        let xml = crate::download::text(client, repo, &url).await?;
        match xml {
            Some(content) => {
                self.put_pom(group, artifact, version, &content)?;
                let pom = pom::parse(&content)?;
                Ok(Some(pom))
            }
            None => Ok(None),
        }
    }

    /// Remove cached artifacts not present in the resolved set.
    ///
    /// `keep` contains `(group, artifact, version)` tuples of artifacts
    /// that should be retained. Everything else gets deleted.
    /// Returns the number of version directories removed.
    ///
    /// A machine-wide store is left alone and `0` returned: `keep` comes from
    /// one project's resolution, and everything outside it is some other
    /// checkout's dependency graph. Reclaiming that store is the job of
    /// `kargo self clean`, which empties it whole and because the user asked.
    /// Pruning to a keep set stays available for a cache that owns its store
    /// -- [`new`](Self::new) or [`from_root`](Self::from_root).
    pub fn prune(&self, keep: &HashSet<Coordinate>) -> u32 {
        if self.machine_wide {
            tracing::debug!("not pruning the machine-wide store at {}", self.store.display());
            return 0;
        }
        if !self.store.is_dir() {
            return 0;
        }
        prune::to_keep_set(&self.store, keep)
    }

    /// Total size of the cache directory in bytes.
    pub fn size(&self) -> u64 {
        dir_size(&self.store)
    }
}

// A coordinate is a path here, and none of it is the user's: a group, an
// artifact and a version all arrive from a POM or a `.module` file that a
// repository served. `Path::join` is happy to walk out of the store on `..` or
// a separator, so a write whose coordinate carries either is refused rather
// than landing wherever it points.
fn contained(components: &[&str]) -> miette::Result<()> {
    for component in components {
        let escapes = component.is_empty()
            || *component == "."
            || *component == ".."
            || component.contains('/')
            || component.contains('\\')
            || Path::new(component).is_absolute();
        if escapes {
            return Err(kargo_util::errors::KargoError::Fs {
                message: format!("refusing to cache an artifact whose coordinate carries `{component}`"),
            }
            .into());
        }
    }
    Ok(())
}

// The rename is the point: a concurrent reader sees either the file that was
// already there or the whole of the new one. Same directory, so the rename stays
// within one filesystem; a name carrying the process id and a counter, so two
// processes storing the same artifact cannot share a temporary.
//
// Windows refuses to rename over a file another process holds open. The
// destination already being a file of this length is that case rather than a
// failure: a coordinate names one immutable artifact, so whoever won the race
// wrote these same bytes.
fn write_whole_or_not_at_all(path: &Path, data: &[u8]) -> Result<(), kargo_util::errors::KargoError> {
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
            let already_there = fs::metadata(path).is_ok_and(|m| m.len() == data.len() as u64);
            if already_there {
                tracing::debug!("{} was written by another process", path.display());
                return Ok(());
            }
            Err(kargo_util::errors::KargoError::Io(e))
        }
    }
}

/// The machine-wide artifact store, `~/.kargo/cache`.
///
/// Goes through `dirs_path`, so `KARGO_HOME` relocates it along with
/// everything else Kargo keeps.
pub fn shared_store() -> PathBuf {
    kargo_util::dirs_path().join("cache")
}

fn project_dependencies(project_root: &Path) -> PathBuf {
    kargo_core::project::Metadata::Dependencies.path(project_root)
}

fn coordinate_dir(root: &Path, group: &str, artifact: &str, version: &str) -> PathBuf {
    root.join(group.replace('.', "/")).join(artifact).join(version)
}
