//! The manifest rules TOML deserialization cannot express.
//!
//! Every check returns on the first failure, so the order here is the order a
//! user meets the messages in: the package's own fields first, then the
//! sections that reference each other.

use std::collections::{BTreeMap, HashSet};

use kargo_util::errors::KargoError;

use super::{Manifest, PackageMetadata, RepositoryEntry};
use crate::dependency::Dependency;
use crate::source_set::Override;
use crate::target::KotlinTarget;

fn invalid(message: String) -> miette::Report {
    KargoError::Manifest { message }.into()
}

impl Manifest {
    /// Validate semantic constraints that TOML deserialization cannot enforce.
    ///
    /// # Errors
    ///
    /// `KargoError::Manifest` naming the rule that failed: a dependency key
    /// declared in two sections, or a `[package]` name, version, Kotlin
    /// version, group or repository that one of the field rules rejects.
    pub fn validate(&self) -> miette::Result<()> {
        self.package.validate()?;
        self.reject_duplicate_dependencies()?;
        self.validate_source_sets()?;
        self.warn_about_plaintext_passwords();
        Ok(())
    }

    // A key declared in two sections resolves to two versions of the same
    // thing, with nothing to say which one wins.
    fn reject_duplicate_dependencies(&self) -> miette::Result<()> {
        let sections: &[(&str, &BTreeMap<String, Dependency>)] = &[
            ("dependencies", &self.dependencies),
            ("dev-dependencies", &self.dev_dependencies),
            ("ksp", &self.ksp),
            ("kapt", &self.kapt),
        ];

        let mut seen = HashSet::new();
        for (section, deps) in sections {
            for key in deps.keys() {
                if !seen.insert(key.clone()) {
                    return Err(invalid(format!(
                        "duplicate dependency '{key}' found in [{section}] (already declared in another section)"
                    )));
                }
            }
        }
        Ok(())
    }

    fn validate_source_sets(&self) -> miette::Result<()> {
        for (name, declared) in &self.source_sets {
            reject_unplaceable_name(name)?;
            reject_unknown_targets(name, declared)?;
        }
        reject_names_differing_only_in_case(&self.source_sets)?;
        match find_cycle(&self.source_sets) {
            Some(cycle) => Err(invalid(format!(
                "source set cycle in [source-sets]: {}",
                cycle.join(" -> ")
            ))),
            None => Ok(()),
        }
    }

    // A warning rather than an error: the password works, it is just committed
    // to the repository along with the manifest.
    fn warn_about_plaintext_passwords(&self) {
        for (name, entry) in &self.repositories {
            let RepositoryEntry::Detailed { password: Some(pw), .. } = entry else {
                continue;
            };
            if !pw.starts_with("${env:") {
                tracing::warn!(
                    "Repository '{name}' has a plain-text password in Kargo.toml. \
                     Consider using ${{env:VAR}} interpolation for security."
                );
            }
        }
    }
}

// A set is placed by its suffix: `Main` and `Test` in the multiplatform
// layout, `main` and `test` in the Maven one. A name with neither would be
// declared and then compiled into nothing.
fn reject_unplaceable_name(name: &str) -> miette::Result<()> {
    let placeable = matches!(name, "main" | "test")
        || ((name.ends_with("Main") || name.ends_with("Test")) && name.len() > "Main".len());
    if !placeable {
        return Err(invalid(format!(
            "[source-sets.{name}] is not a source set name (expected 'main', 'test', or a name \
             ending in 'Main' or 'Test')"
        )));
    }
    // The name is a directory under `build/` and a marker filename under
    // `.kargo/`, and a build cache hit clears that directory, so a name
    // carrying a separator or a parent component would have Kargo writing to
    // and emptying a path of the manifest's choosing.
    if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
        return Err(invalid(format!(
            "[source-sets.{name}] is not a usable name: it becomes a directory, so only \
             letters, digits, '_' and '-' are allowed"
        )));
    }
    Ok(())
}

// Each name becomes a directory under `build/`, and two that differ only in
// case are one directory on Windows and macOS: the units would share an
// output, and a build cache hit empties it before restoring into it. Rejected
// on every platform, so a manifest cannot build on Linux and destroy output
// elsewhere.
fn reject_names_differing_only_in_case(declared: &BTreeMap<String, Override>) -> miette::Result<()> {
    let mut folded: BTreeMap<String, &str> = BTreeMap::new();
    for name in declared.keys() {
        if let Some(first) = folded.insert(name.to_lowercase(), name) {
            return Err(invalid(format!(
                "[source-sets.{first}] and [source-sets.{name}] differ only in case, and each \
                 becomes a directory under build/"
            )));
        }
    }
    Ok(())
}

fn reject_unknown_targets(name: &str, declared: &Override) -> miette::Result<()> {
    for target in &declared.targets {
        if KotlinTarget::parse(target).is_none() {
            return Err(invalid(format!(
                "[source-sets.{name}] names target '{target}', which Kargo does not know"
            )));
        }
    }
    Ok(())
}

// A set that depends on itself, directly or through others, leaves the
// compiler no order to visit the two in.
fn find_cycle(declared: &BTreeMap<String, Override>) -> Option<Vec<String>> {
    let mut acyclic = HashSet::new();
    declared
        .keys()
        .find_map(|name| walk_depends_on(declared, name, &mut Vec::new(), &mut acyclic))
}

fn walk_depends_on(
    declared: &BTreeMap<String, Override>,
    name: &str,
    path: &mut Vec<String>,
    acyclic: &mut HashSet<String>,
) -> Option<Vec<String>> {
    if acyclic.contains(name) {
        return None;
    }
    if let Some(start) = path.iter().position(|visited| visited == name) {
        return Some(path[start..].iter().cloned().chain([name.to_string()]).collect());
    }

    path.push(name.to_string());
    let parents = declared.get(name).map_or(&[][..], |set| set.depends_on.as_slice());
    let cycle = parents
        .iter()
        .find_map(|parent| walk_depends_on(declared, parent, path, acyclic));
    path.pop();

    if cycle.is_none() {
        acyclic.insert(name.to_string());
    }
    cycle
}

impl PackageMetadata {
    fn validate(&self) -> miette::Result<()> {
        self.validate_name()?;
        self.validate_version()?;
        self.validate_kotlin()?;
        self.validate_group()?;
        self.validate_repository()
    }

    fn validate_name(&self) -> miette::Result<()> {
        match package_name_problem(&self.name) {
            Some(problem) => Err(invalid(format!("package.name {problem}"))),
            None => Ok(()),
        }
    }

    fn validate_version(&self) -> miette::Result<()> {
        if semver::Version::parse(&self.version).is_err() {
            return Err(invalid(format!(
                "package.version '{}' is not valid semver (expected e.g. 1.0.0)",
                self.version
            )));
        }
        Ok(())
    }

    fn validate_kotlin(&self) -> miette::Result<()> {
        if !is_valid_kotlin_version(&self.kotlin) {
            return Err(invalid(format!(
                "package.kotlin '{}' is not a valid version (expected e.g. 2.3.0 or 2.3)",
                self.kotlin
            )));
        }
        Ok(())
    }

    fn validate_group(&self) -> miette::Result<()> {
        let Some(ref group) = self.group else {
            return Ok(());
        };

        let valid = !group.is_empty()
            && group
                .split('.')
                .all(|segment| !segment.is_empty() && segment.chars().all(is_identifier_char));
        if !valid {
            return Err(invalid(format!(
                "package.group '{group}' is not a valid Maven group ID (expected dot-separated identifiers)"
            )));
        }
        Ok(())
    }

    fn validate_repository(&self) -> miette::Result<()> {
        let Some(ref repo) = self.repository else {
            return Ok(());
        };

        if !repo.starts_with("http://") && !repo.starts_with("https://") {
            return Err(invalid(format!(
                "package.repository '{repo}' must start with http:// or https://"
            )));
        }
        Ok(())
    }
}

/// Why `name` cannot be a `package.name`, or `None` if it can.
pub fn package_name_problem(name: &str) -> Option<String> {
    if name.is_empty() {
        return Some("must not be empty".to_string());
    }
    if !name.chars().all(is_identifier_char) {
        return Some(format!(
            "'{name}' contains invalid characters (allowed: alphanumeric, '-', '_')"
        ));
    }
    None
}

fn is_identifier_char(c: char) -> bool {
    c.is_alphanumeric() || c == '-' || c == '_'
}

fn is_valid_kotlin_version(s: &str) -> bool {
    let parts: Vec<&str> = s.split('.').collect();
    matches!(parts.len(), 2 | 3)
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
}
