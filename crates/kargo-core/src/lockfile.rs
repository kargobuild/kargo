//! `Kargo.lock`: the resolved package list, its ordering, and the staleness check against a
//! manifest.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// Deterministic lockfile recording exact resolved dependency versions.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Lockfile {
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
    /// The scope it was resolved in. Absent means `compile`.
    ///
    /// `ksp` and `kapt` matter most here: a processor JAR is fetched by the
    /// pass that needs it, so its absence from the cache says nothing about
    /// whether the lockfile is current. [`TOOL_SCOPE`] is the one value that
    /// is not a resolution scope at all.
    #[serde(default)]
    pub scope: Option<String>,
    /// The targets that need this package. Empty means all of them, which is
    /// why it is omitted from the file rather than written as `[]`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub targets: Vec<String>,
    /// What it publishes. Omitted for a jar.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub packaging: Option<String>,
    /// What variant selection decided, where it is what named this
    /// coordinate.
    ///
    /// Absent for everything a POM named by itself, which is almost
    /// everything.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<Selection>,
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
    /// The `group:artifact:version` whose declaration this coordinate answers.
    pub from: String,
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
        self.scope.as_deref() == Some(TOOL_SCOPE)
    }

    /// `group:artifact:version`, the coordinate this entry locks.
    pub fn coordinate(&self) -> String {
        format!("{}:{}:{}", self.group, self.name, self.version)
    }

    /// What the package publishes. Absent in the file means
    /// [`JAR_PACKAGING`](crate::dependency::JAR_PACKAGING)
    pub fn packaging(&self) -> &str {
        self.packaging.as_deref().unwrap_or(crate::dependency::JAR_PACKAGING)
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
    /// `KargoError::Lockfile` if the file cannot be read, or does not parse as
    /// a lockfile.
    pub fn from_path(path: &Path) -> miette::Result<Self> {
        let content = std::fs::read_to_string(path).map_err(|e| kargo_util::errors::KargoError::Lockfile {
            message: format!("failed to read: {e}"),
        })?;
        toml::from_str(&content).map_err(|e| {
            kargo_util::errors::KargoError::Lockfile {
                message: format!("failed to parse: {e}"),
            }
            .into()
        })
    }

    /// Serialize the lockfile to a pretty-printed TOML string.
    ///
    /// # Errors
    ///
    /// `KargoError::Lockfile` if the lockfile cannot be serialized as TOML.
    pub fn to_string_pretty(&self) -> miette::Result<String> {
        toml::to_string_pretty(self).map_err(|e| {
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
        let content = self.to_string_pretty()?;
        let header = "# This file is auto-generated by Kargo. Do not edit.\n\n";
        let dir = path.parent().unwrap_or(Path::new("."));
        let mut tmp = tempfile::NamedTempFile::new_in(dir).map_err(kargo_util::errors::KargoError::Io)?;
        tmp.write_all(format!("{header}{content}").as_bytes())
            .map_err(kargo_util::errors::KargoError::Io)?;
        tmp.persist(path)
            .map_err(|e| kargo_util::errors::KargoError::Io(e.error))?;
        Ok(())
    }

    /// Build a lockfile from a list of resolved package descriptors.
    ///
    /// Accepts `ResolvedPackageInfo` so kargo-core stays independent of kargo-resolver.
    pub fn generate(packages: Vec<ResolvedPackageInfo>) -> Self {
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

        Self { package: pkgs }
    }

    /// Check whether the lockfile is up-to-date with respect to the declared dependencies.
    ///
    /// `declared` is a list of `(group, artifact, version)` from the manifest.
    pub fn is_up_to_date(&self, declared: &[(String, String, String)]) -> bool {
        declared.iter().all(|coordinate| self.answers(coordinate))
    }

    /// Whether anything in the file answers a declared coordinate, as itself
    /// or as the artifact variant selection resolved it to.
    ///
    /// The second case is not a nicety: a multiplatform declaration resolves
    /// to a per-platform coordinate, so looking only for the declared one
    /// finds nothing and every build resolves the graph again.
    fn answers(&self, (group, artifact, version): &(String, String, String)) -> bool {
        let coordinate = format!("{group}:{artifact}:{version}");
        self.package
            .iter()
            .any(|p| p.coordinate() == coordinate || p.selection.as_ref().is_some_and(|s| s.from == coordinate))
    }

    /// Whether each declaration's placements cover the targets it resolves
    /// for, as `declared` pairs its `group:artifact:version` with them.
    ///
    /// [`covers_targets`](Self::covers_targets) asks this of one package at a
    /// time, which a split declaration passes without answering it: the
    /// package that holds the JVM jar records no iOS variant because another
    /// package does, and a target neither of them records is one no package
    /// claims to be missing.
    pub fn covers_declarations(&self, declared: &[(String, Vec<String>)]) -> bool {
        declared
            .iter()
            .all(|(coordinate, targets)| self.covers_declaration(coordinate, targets))
    }

    fn covers_declaration(&self, coordinate: &str, targets: &[String]) -> bool {
        let mut covered: BTreeSet<&str> = BTreeSet::new();
        for pkg in self.dependencies() {
            if let Some(selection) = pkg.selection.as_ref().filter(|s| s.from == coordinate) {
                covered.extend(selection.variants.keys().map(String::as_str));
                continue;
            }
            if pkg.coordinate() != coordinate {
                continue;
            }
            // Narrowed to none of them means every one of them, so there is
            // nothing a platform artifact was needed for.
            if pkg.targets.is_empty() {
                return true;
            }
            covered.extend(pkg.targets.iter().map(String::as_str));
        }
        targets.iter().all(|target| covered.contains(target.as_str()))
    }

    /// Whether every selection in the file covers each of `targets`.
    ///
    /// Adding a target changes what resolution produces, because a
    /// multiplatform dependency selects one artifact per platform. A file
    /// resolved before the target was declared records no variant for it, and
    /// the coordinates it would have selected are simply absent -- so the lock
    /// is stale however well its declared versions still match.
    ///
    /// `declared` is what [`covers_declarations`](Self::covers_declarations)
    /// reads, and a package whose declaration is answered in full there is not
    /// asked again: a target reaches a platform artifact through another
    /// dependency's POM as readily as through a variant, and that path chose
    /// no variant and needs none.
    pub fn covers_targets(&self, targets: &[String], declared: &[(String, Vec<String>)]) -> bool {
        self.dependencies()
            .all(|pkg| self.covers_package(pkg, targets, declared))
    }

    fn covers_package(&self, pkg: &LockedPackage, targets: &[String], declared: &[(String, Vec<String>)]) -> bool {
        let Some(selection) = pkg.selection.as_ref() else {
            return true;
        };
        if self.covers_declaration(&selection.from, resolves_for(&selection.from, targets, declared)) {
            return true;
        }
        targets
            .iter()
            .filter(|target| pkg.serves(target))
            .all(|target| selection.variants.contains_key(target))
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

// The targets a coordinate's own declaration resolves for, or the project's
// own where nothing declared it and a POM reached it.
fn resolves_for<'a>(coordinate: &str, targets: &'a [String], declared: &'a [(String, Vec<String>)]) -> &'a [String] {
    declared
        .iter()
        .find(|(name, _)| name == coordinate)
        .map_or(targets, |(_, resolved_for)| resolved_for.as_slice())
}

/// A transport struct for lockfile generation, independent of resolver types.
pub struct ResolvedPackageInfo {
    /// Maven group id.
    pub group: String,
    /// Maven artifact id.
    pub artifact: String,
    /// The version resolution settled on.
    pub version: String,
    /// The scope it was resolved in, `None` for `compile`.
    pub scope: Option<String>,
    /// The repository it came from.
    pub source: Option<String>,
    /// The JAR's SHA-256, where the repository published one.
    pub checksum: Option<String>,
    /// The targets that need it. Empty means all of them.
    pub targets: Vec<String>,
    /// What it publishes.
    pub packaging: Option<String>,
    /// What variant selection decided, where it named the coordinate.
    pub selection: Option<Selection>,
    /// Dependencies as `(group, artifact, version)` tuples.
    pub dependencies: Vec<(String, String, String)>,
}
