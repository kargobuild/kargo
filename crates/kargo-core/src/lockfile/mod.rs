//! `Kargo.lock`: the resolved package list, its ordering, and the staleness check against a
//! manifest.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;

use serde::{Deserialize, Serialize};

mod compat;
mod fresh;
mod scope;

pub use compat::{checksums, supported, WRITTEN_BY};
pub use scope::{answers, settled};

/// Deterministic lockfile recording exact resolved dependency versions.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Lockfile {
    /// The project targets this resolution covered. Empty in a file written
    /// before the field existed, which is why it reads as "not recorded"
    /// rather than "none".
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub targets: Vec<String>,
    /// Every resolved package, in a stable order so the file does not churn
    /// between runs that resolved the same thing.
    #[serde(default)]
    pub package: Vec<LockedPackage>,
}

/// The scope of a jar Kargo provisions for itself rather than resolves.
///
/// No POM ever says `tool`: the entry is there so that a jar nothing declared
/// — the JUnit console launcher `kargo test` runs tests with — still gets the
/// checksum and the provenance every other jar in the file has.
///
/// Everything that reads the file has to tell it apart from a dependency,
/// which is what [`LockedPackage::is_tool`] is for: it belongs on no
/// classpath, and the predicate that decides whether a project uses JUnit
/// must not read its own launcher as the answer.
pub const TOOL_SCOPE: &str = "tool";

/// A single locked dependency with its resolved coordinates and checksum.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LockedPackage {
    /// Maven artifact id.
    pub name: String,
    /// Maven group id.
    pub group: String,
    /// The version resolution settled on, which is what a build uses.
    pub version: String,
    /// The JAR's SHA-256, verified against the cache before a build trusts
    /// it. Absent for a package whose repository published none.
    #[serde(default)]
    pub checksum: Option<String>,
    /// The repository it came from.
    #[serde(default)]
    pub source: Option<String>,
    /// The scopes it was resolved in, written as one string where there is
    /// one. Empty means `compile`.
    ///
    /// More than one where a coordinate is needed more than one way: an
    /// annotation processor the code also compiles against is `ksp` and
    /// `compile` both, and putting it on only the first of those classpaths
    /// fails the build. `ksp` and `kapt` matter most here for a second reason:
    /// a processor JAR is fetched by the pass that needs it, so its absence
    /// from the cache says nothing about whether the lockfile is current.
    /// [`TOOL_SCOPE`] is the one value that is not a resolution scope at all.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "scope::read",
        serialize_with = "scope::write"
    )]
    pub scope: Vec<String>,
    /// The targets that need this package. Empty means all of them, which is
    /// why it is omitted from the file rather than written as `[]`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub targets: Vec<String>,
    /// What it publishes. Omitted for a jar.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub packaging: Option<String>,
    /// What variant selection decided, one entry per declaration this
    /// coordinate answers.
    ///
    /// Empty for everything a POM named by itself, which is almost everything.
    /// More than one entry when two declarations' variants name this same
    /// artifact: each keeps its own targets, because the variant one
    /// declaration chose for a target says nothing about where another
    /// declaration sent it.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "compat::selections",
        serialize_with = "compat::selection_list"
    )]
    pub selection: Vec<Selection>,
    /// Set when this coordinate's POM promised Gradle module metadata that the
    /// resolution could not read, so the POM named the artifact instead.
    ///
    /// Written only when that happens: a repository that was unreachable, not
    /// one that publishes no metadata. The two look the same in a file that
    /// records neither, and only one of them should be asked again. Absent
    /// reads as "not a fallback", which is what every file written before this
    /// field says.
    #[serde(default, rename = "pom-fallback", skip_serializing_if = "std::ops::Not::not")]
    pub pom_fallback: bool,
    /// What this package pulled in, recorded so the graph can be rebuilt
    /// from the lockfile without reaching a repository.
    #[serde(default)]
    pub dependencies: Vec<LockedDependencyRef>,
}

/// How a multiplatform dependency became this coordinate.
///
/// A multiplatform library publishes a variant per platform pointing at a
/// per-platform artifact. Neither half of that is re-derivable from a POM: the
/// coordinate a declaration resolved to, so a freshness check can still
/// recognise what the manifest asked for, and the variant each target took.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Selection {
    /// The `group:artifact:version` whose declaration this answers, when a
    /// variant pointed here. Absent means this package's own coordinate, which
    /// is the common case: a module that publishes a usable variant without an
    /// `available-at` is selected where it stands, and repeating its coordinate
    /// here would say nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// The variant each target chose, by target name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub variants: BTreeMap<String, String>,
}

/// A reference to a transitive dependency within the lockfile.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LockedDependencyRef {
    /// Maven artifact id of the package depended on.
    pub name: String,
    /// Maven group id of the package depended on.
    pub group: String,
    /// The version it resolved to, which matches that package's own entry.
    pub version: String,
}

impl LockedPackage {
    /// Whether this entry carries the [`TOOL_SCOPE`].
    pub fn is_tool(&self) -> bool {
        self.scope.iter().any(|scope| scope == TOOL_SCOPE)
    }

    /// `group:artifact:version`, the coordinate this entry locks.
    pub fn coordinate(&self) -> String {
        format!("{}:{}:{}", self.group, self.name, self.version)
    }

    /// Every declaration this entry answers: its own coordinate, and any a
    /// variant pointed here from.
    pub fn declarations(&self) -> Vec<String> {
        let mut answered = vec![self.coordinate()];
        answered.extend(self.selection.iter().filter_map(|s| s.from.clone()));
        answered.dedup();
        answered
    }

    /// What variant selection recorded here for `coordinate`'s declaration, if
    /// this package is what answered it.
    ///
    /// A package with an empty `from` answers its own coordinate, which is why
    /// that is not the same question as [`answers`](LockedPackage::answers): a
    /// coordinate can also be reached by a path that chose no variant at all.
    pub fn selection_for(&self, coordinate: &str) -> Option<&Selection> {
        self.selection.iter().find(|selection| match selection.from.as_deref() {
            Some(from) => from == coordinate,
            None => self.coordinate() == coordinate,
        })
    }

    /// Whether this entry answers `coordinate`, as itself or as what a variant
    /// pointed at.
    pub fn answers(&self, coordinate: &str) -> bool {
        self.declarations().iter().any(|answered| answered == coordinate)
    }

    /// What the package publishes. Absent in the file means
    /// [`JAR_PACKAGING`](crate::dependency::JAR_PACKAGING)
    pub fn packaging(&self) -> &str {
        self.packaging.as_deref().unwrap_or(crate::dependency::JAR_PACKAGING)
    }

    /// The scopes it was resolved in. An empty field means `compile`, which
    /// is what almost every package records.
    pub fn scopes(&self) -> Vec<&str> {
        if self.scope.is_empty() {
            return vec!["compile"];
        }
        self.scope.iter().map(String::as_str).collect()
    }

    /// Whether this package is one `target` needs. An empty list is every
    /// target, which is what almost every package records.
    pub fn serves(&self, target: &str) -> bool {
        self.targets.is_empty() || self.targets.iter().any(|name| name == target)
    }
}

impl Lockfile {
    /// Every locked package the project actually depends on.
    ///
    /// The tool jars are recorded in the same list because they are cached
    /// artifacts with checksums like any other, but they are not dependencies:
    /// nothing resolved them, nothing compiles against them, and a reader that
    /// treats them as dependencies gets a wrong answer. Anything asking about
    /// the dependency graph asks here.
    pub fn dependencies(&self) -> impl Iterator<Item = &LockedPackage> {
        self.package.iter().filter(|pkg| !pkg.is_tool())
    }

    /// Load and parse a `Kargo.lock` file from the given path.
    ///
    /// # Errors
    ///
    /// `KargoError::Lockfile` if the file cannot be read, does not parse as a
    /// lockfile, or was written by a newer Kargo than [`WRITTEN_BY`].
    pub fn from_path(path: &Path) -> miette::Result<Self> {
        let content = std::fs::read_to_string(path).map_err(|e| kargo_util::errors::KargoError::Lockfile {
            message: format!("failed to read: {e}"),
        })?;
        compat::supported_text(&content, path)?;
        toml::from_str(&content).map_err(|e| {
            kargo_util::errors::KargoError::Lockfile {
                message: format!("failed to parse: {e}"),
            }
            .into()
        })
    }

    /// Serialize the lockfile to the TOML text that gets written.
    ///
    /// # Errors
    ///
    /// `KargoError::Lockfile` if the lockfile cannot be serialized as TOML.
    pub fn to_toml(&self) -> miette::Result<String> {
        // Not `to_string_pretty`, which breaks every list over several lines:
        // a scope list reads as one line or not at all.
        toml::to_string(self).map_err(|e| {
            kargo_util::errors::KargoError::Lockfile {
                message: format!("failed to serialize: {e}"),
            }
            .into()
        })
    }

    /// Write the lockfile atomically to disk at the given path.
    ///
    /// Writes to a temporary file in the same directory, then renames it
    /// to the target path. This prevents corruption on crash or power loss.
    ///
    /// # Errors
    ///
    /// `KargoError::Lockfile` if serialization fails, or `KargoError::Io` if
    /// the temporary file cannot be written or renamed into place.
    pub fn write_to(&self, path: &Path) -> miette::Result<()> {
        let content = self.to_toml()?;
        // The format key is written here rather than serialized with the
        // packages: it is a fact about the file, not about the resolution, and
        // every write of a lockfile goes through this function.
        let header =
            format!("# This file is auto-generated by Kargo. Do not edit.\n\nkargo-version = \"{WRITTEN_BY}\"\n\n");
        let dir = path.parent().unwrap_or(Path::new("."));
        let mut tmp = tempfile::NamedTempFile::new_in(dir).map_err(kargo_util::errors::KargoError::Io)?;
        tmp.write_all(format!("{header}{content}").as_bytes())
            .map_err(kargo_util::errors::KargoError::Io)?;
        tmp.persist(path)
            .map_err(|e| kargo_util::errors::KargoError::Io(e.error))?;
        Ok(())
    }

    /// Build a lockfile from a list of resolved package descriptors, for the
    /// project targets the resolution that produced them covered.
    ///
    /// Accepts `ResolvedPackageInfo` so kargo-core stays independent of kargo-resolver.
    pub fn generate(packages: Vec<ResolvedPackageInfo>, targets: Vec<String>) -> Self {
        let mut pkgs: Vec<LockedPackage> = packages
            .into_iter()
            .map(|p| LockedPackage {
                name: p.artifact,
                group: p.group,
                version: p.version,
                checksum: p.checksum,
                source: p.source,
                scope: p.scope,
                targets: p.targets,
                packaging: p.packaging,
                selection: p.selection,
                pom_fallback: p.pom_fallback,
                dependencies: p
                    .dependencies
                    .into_iter()
                    .map(|(g, a, v)| LockedDependencyRef {
                        name: a,
                        group: g,
                        version: v,
                    })
                    .collect(),
            })
            .collect();

        pkgs.sort_by(|a, b| (&a.group, &a.name, &a.version).cmp(&(&b.group, &b.name, &b.version)));

        Self { targets, package: pkgs }
    }

    /// Look up a locked version for a given `group:artifact`.
    pub fn locked_version(&self, group: &str, artifact: &str) -> Option<&str> {
        self.package
            .iter()
            .find(|p| p.group == group && p.name == artifact)
            .map(|p| p.version.as_str())
    }

    /// Number of locked packages.
    /// How many packages are locked.
    pub fn len(&self) -> usize {
        self.package.len()
    }

    /// Whether anything is locked. A project with no dependencies has no
    /// lockfile to be out of date.
    pub fn is_empty(&self) -> bool {
        self.package.is_empty()
    }
}

/// A transport struct for lockfile generation, independent of resolver types.
pub struct ResolvedPackageInfo {
    /// Maven group id.
    pub group: String,
    /// Maven artifact id.
    pub artifact: String,
    /// The version resolution settled on.
    pub version: String,
    /// The scopes it was resolved in. Empty for `compile`.
    pub scope: Vec<String>,
    /// The repository it came from.
    pub source: Option<String>,
    /// The JAR's SHA-256, where the repository published one.
    pub checksum: Option<String>,
    /// The targets that need it. Empty means all of them.
    pub targets: Vec<String>,
    /// What it publishes.
    pub packaging: Option<String>,
    /// What variant selection decided, one entry per declaration answered.
    pub selection: Vec<Selection>,
    /// Whether the module metadata this coordinate's POM promised could not be
    /// read, leaving the POM to name the artifact.
    pub pom_fallback: bool,
    /// Dependencies as `(group, artifact, version)` tuples.
    pub dependencies: Vec<(String, String, String)>,
}
