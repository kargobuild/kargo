//! POM files: the shapes they parse into, plus parent inheritance, property
//! interpolation and BOM imports.
//!
//! [`parse`] reads the XML; everything here operates on the result.
//! [`effective`] is the layer above: the POM as resolution needs it, with the
//! parent chain applied and BOM imports merged.

pub mod effective;
mod xml;

use std::collections::BTreeMap;

pub use xml::parse;

/// A parsed POM (Project Object Model) file.
///
/// Every coordinate field is optional because a POM may inherit it from its
/// parent; [`Pom::effective_group_id`] and [`Pom::effective_version`] are what
/// resolve that.
#[derive(Debug, Clone, Default)]
pub struct Pom {
    /// `<groupId>`, absent when inherited from the parent.
    pub group_id: Option<String>,
    /// `<artifactId>`, which a POM always declares itself.
    pub artifact_id: Option<String>,
    /// `<version>`, absent when inherited from the parent.
    pub version: Option<String>,
    /// `<packaging>`: `jar` when absent, or `pom` for a BOM.
    pub packaging: Option<String>,
    /// `<name>`, a human-readable project name.
    pub name: Option<String>,
    /// `<description>`.
    pub description: Option<String>,

    /// `<parent>`, whose coordinates and managed versions this POM inherits.
    pub parent: Option<ParentRef>,
    /// `<properties>`, which `${...}` references in this POM interpolate from.
    pub properties: BTreeMap<String, String>,
    /// `<dependencies>`: what this artifact actually depends on.
    pub dependencies: Vec<Dependency>,
    /// `<dependencyManagement>`: versions this POM constrains without
    /// depending on. A BOM is a POM whose content is only this.
    pub dependency_management: Vec<Dependency>,
    /// `<modules>` of an aggregator POM.
    pub modules: Vec<String>,
    /// `<licenses>`, which `kargo audit` reports.
    pub licenses: Vec<License>,

    /// Whether the publisher left the marker saying a `.module` file sits
    /// beside this POM.
    ///
    /// Gradle writes it so that a consumer knows to look for the richer
    /// metadata without a speculative request for every coordinate, and
    /// resolution reads it for the same reason: most of Central is POM-only,
    /// and asking each of them for a file that is not there would double the
    /// metadata requests a build makes.
    pub gradle_metadata: bool,
}

/// Reference to a parent POM.
#[derive(Debug, Clone, Default)]
pub struct ParentRef {
    /// The parent's group id.
    pub group_id: String,
    /// The parent's artifact id.
    pub artifact_id: String,
    /// The parent's version. Unlike a dependency's, never inherited.
    pub version: String,
    /// `<relativePath>`, a filesystem hint used by Maven for local builds and
    /// ignored here: the parent is always resolved from a repository.
    pub relative_path: Option<String>,
}

/// A dependency declared in a POM file.
#[derive(Debug, Clone, Default)]
pub struct Dependency {
    /// Maven group id.
    pub group_id: String,
    /// Maven artifact id.
    pub artifact_id: String,
    /// The declared version, absent when `<dependencyManagement>` supplies it.
    pub version: Option<String>,
    /// `compile` when absent. `test`, `provided` and `system` are not
    /// inherited by consumers and so are dropped during resolution.
    pub scope: Option<String>,
    /// `<optional>`: declared but not propagated to consumers.
    pub optional: bool,
    /// `<classifier>`, which selects a variant artifact such as `sources`.
    pub classifier: Option<String>,
    /// `<type>`: `jar` when absent. `pom` with `scope` `import` is a BOM
    /// import.
    pub type_: Option<String>,
    /// `<exclusions>`, which apply to this dependency's whole subtree.
    pub exclusions: Vec<Exclusion>,
}

/// An exclusion within a dependency declaration.
#[derive(Debug, Clone, Default)]
pub struct Exclusion {
    /// The group to exclude.
    pub group_id: String,
    /// The artifact to exclude. Absent excludes the whole group, which Maven
    /// also spells as the wildcard `*`.
    pub artifact_id: Option<String>,
}

/// A license declared in a POM file.
#[derive(Debug, Clone, Default)]
pub struct License {
    /// `<name>`, conventionally an SPDX identifier but not required to be.
    pub name: Option<String>,
    /// `<url>` of the license text.
    pub url: Option<String>,
}

impl Dependency {
    /// Whether this `dependencyManagement` entry imports a BOM rather than
    /// constraining one artifact: `<scope>import</scope>` on a
    /// `<type>pom</type>`.
    pub fn is_bom_import(&self) -> bool {
        self.scope.as_deref() == Some("import") && self.type_.as_deref().unwrap_or("jar") == "pom"
    }
}

impl Pom {
    /// Effective group ID (falls back to parent).
    pub fn effective_group_id(&self) -> Option<&str> {
        self.group_id
            .as_deref()
            .or(self.parent.as_ref().map(|p| p.group_id.as_str()))
    }

    /// What this artifact publishes: for example `jar`, `aar` or `pom`.
    ///
    /// The declared word, not the file extension: put it through
    /// [`artifact_packaging`](kargo_core::dependency::artifact_packaging) to
    /// decide which file to fetch. Not inherited from the parent, as in Maven.
    pub fn packaging(&self) -> &str {
        self.packaging
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .unwrap_or(crate::repository::JAR_PACKAGING)
    }

    /// Effective version (falls back to parent).
    pub fn effective_version(&self) -> Option<&str> {
        self.version
            .as_deref()
            .or(self.parent.as_ref().map(|p| p.version.as_str()))
    }

    /// Resolve `${property}` references in a string using POM properties
    /// and built-in project variables.
    pub fn interpolate(&self, input: &str) -> String {
        // The cap counts every substitution, not every pass over the string.
        // A cyclic property (`a = ${b}`, `b = ${a}`) produces a new reference
        // with each substitution, so a pass that ran until no `${` remained
        // would never finish and never reach an outer per-pass limit. The
        // bound is far above any real POM, where a handful of references in one
        // string is already unusual.
        const MAX_SUBSTITUTIONS: u32 = 1000;

        let mut result = input.to_string();
        let mut substitutions = 0;

        while result.contains("${") && substitutions < MAX_SUBSTITUTIONS {
            let mut new = result.clone();
            while let Some(start) = new.find("${") {
                let Some(end) = new[start..].find('}') else {
                    break;
                };
                let key = &new[start + 2..start + end];
                let Some(val) = self.resolve_property(key) else {
                    break;
                };
                new = format!("{}{}{}", &new[..start], val, &new[start + end + 1..]);
                substitutions += 1;
                if substitutions >= MAX_SUBSTITUTIONS {
                    break;
                }
            }
            if new == result {
                break;
            }
            result = new;
        }

        if substitutions >= MAX_SUBSTITUTIONS && result.contains("${") {
            tracing::warn!(
                "POM property interpolation hit the {MAX_SUBSTITUTIONS}-substitution limit; \
                 possible cycle in properties"
            );
        }
        result
    }

    fn resolve_property(&self, key: &str) -> Option<String> {
        match key {
            "project.groupId" | "pom.groupId" => self.effective_group_id().map(|s| s.to_string()),
            "project.artifactId" | "pom.artifactId" => self.artifact_id.clone(),
            "project.version" | "pom.version" => self.effective_version().map(|s| s.to_string()),
            "project.packaging" | "pom.packaging" => self.packaging.clone(),
            "project.parent.groupId" => self.parent.as_ref().map(|p| p.group_id.clone()),
            "project.parent.version" => self.parent.as_ref().map(|p| p.version.clone()),
            _ => self.properties.get(key).cloned(),
        }
    }

    /// Interpolate all property references in dependencies and dependency management.
    pub fn resolve_properties(&mut self) {
        let pom_snapshot = self.clone();
        for dep in &mut self.dependencies {
            dep.group_id = pom_snapshot.interpolate(&dep.group_id);
            dep.artifact_id = pom_snapshot.interpolate(&dep.artifact_id);
            if let Some(ref v) = dep.version {
                dep.version = Some(pom_snapshot.interpolate(v));
            }
        }
        for dep in &mut self.dependency_management {
            dep.group_id = pom_snapshot.interpolate(&dep.group_id);
            dep.artifact_id = pom_snapshot.interpolate(&dep.artifact_id);
            if let Some(ref v) = dep.version {
                dep.version = Some(pom_snapshot.interpolate(v));
            }
        }
    }

    /// Merge a parent POM's properties, coordinates, licenses and dependency
    /// management into this POM.
    ///
    /// Everything fills a gap rather than overwriting, so applying a chain
    /// nearest-first leaves the nearest declaration in place.
    pub fn apply_parent(&mut self, parent: &Pom) {
        for (k, v) in &parent.properties {
            self.properties.entry(k.clone()).or_insert_with(|| v.clone());
        }
        if self.group_id.is_none() {
            self.group_id = parent.effective_group_id().map(|s| s.to_string());
        }
        if self.version.is_none() {
            self.version = parent.effective_version().map(|s| s.to_string());
        }
        if self.licenses.is_empty() {
            self.licenses = parent.licenses.clone();
        }
        self.absorb_management(&parent.dependency_management);
    }

    /// Adopt `dependencyManagement` entries this POM does not already
    /// constrain. The nearer declaration wins, so an existing entry is kept
    /// rather than replaced -- which is the rule for both of the places
    /// entries arrive from, an inherited parent and an imported BOM.
    pub fn absorb_management<'d>(&mut self, entries: impl IntoIterator<Item = &'d Dependency>) {
        for entry in entries {
            if self.managed(&entry.group_id, &entry.artifact_id).is_none() {
                self.dependency_management.push(entry.clone());
            }
        }
    }

    /// The `dependencyManagement` entry constraining a `group:artifact`.
    ///
    /// An entry can supply a scope as well as a version, and a caller reading
    /// only the version puts test-scoped artifacts on the compile classpath.
    pub fn managed(&self, group_id: &str, artifact_id: &str) -> Option<&Dependency> {
        self.dependency_management
            .iter()
            .find(|d| d.group_id == group_id && d.artifact_id == artifact_id)
    }

    /// Look up a version from dependency management for a given group:artifact.
    pub fn managed_version(&self, group_id: &str, artifact_id: &str) -> Option<&str> {
        self.managed(group_id, artifact_id)?.version.as_deref()
    }

    /// Return BOM imports from dependency management
    /// (entries with `scope = "import"` and `type = "pom"`).
    pub fn bom_imports(&self) -> Vec<&Dependency> {
        self.dependency_management
            .iter()
            .filter(|d| d.is_bom_import())
            .collect()
    }
}
