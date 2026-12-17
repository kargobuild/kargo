//! Whether a `Kargo.lock` still answers the manifest beside it: the targets it
//! covered, the coordinates it names, and whether variant selection answered
//! for each. Too strict re-resolves the graph on every build; too lenient
//! compiles against artifacts the manifest no longer asks for.

use std::collections::BTreeSet;

use super::Lockfile;

impl Lockfile {
    /// Whether the resolution this file records covered every target now
    /// asked for.
    ///
    /// A package names its targets only where variant selection narrowed it
    /// to some of them, so an absent list means every target the project had
    /// when the file was written -- and only [`Lockfile::targets`] says which
    /// those were. A target declared since reached no variant selection of
    /// its own, neither on a declaration nor on anything under it, so the
    /// per-platform artifacts it needs were never resolved.
    ///
    /// A file written before the field existed records nothing and is taken
    /// at its word, which leaves the declaration-level check to answer for it
    /// rather than re-resolving every build.
    pub fn covers_targets(&self, requested: &[String]) -> bool {
        self.targets.is_empty() || requested.iter().all(|target| self.targets.contains(target))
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
        self.package.iter().any(|p| p.answers(&coordinate))
    }

    /// Whether the file records each declaration in the scope it is declared
    /// in.
    ///
    /// A coordinate already locked for one scope answers [`is_up_to_date`] in
    /// every other, since that asks about versions. A processor newly declared
    /// as a dependency as well would keep the file it is already named in, and
    /// a resolution that never ran is one that never put it on the compile
    /// classpath.
    ///
    /// [`is_up_to_date`]: Lockfile::is_up_to_date
    pub fn covers_scopes(&self, declared: &[(String, super::Need)]) -> bool {
        declared.iter().all(|(coordinate, need)| self.records(coordinate, need))
    }

    /// Per target, since a package can be recorded in one scope for one target
    /// and another for the next: a declaration under `[target.jvm.dependencies]`
    /// is answered by what the file records for the JVM, whatever it records
    /// beside it.
    ///
    /// Per target rather than per package, because one package need not answer
    /// for all of them: a multiplatform declaration resolves to one artifact
    /// per platform, each recording only its own targets, and asking any single
    /// one to cover every target calls a current lockfile stale on every build.
    fn records(&self, coordinate: &str, need: &super::Need) -> bool {
        need.targets
            .iter()
            .all(|target| self.records_for(coordinate, target, &need.scope))
    }

    fn records_for(&self, coordinate: &str, target: &str, scope: &str) -> bool {
        self.package
            .iter()
            .any(|pkg| pkg.answers(coordinate) && super::answers(&pkg.scopes_for(target), scope))
    }

    /// Whether each declaration's placements cover the targets it resolves
    /// for, as `declared` pairs its `group:artifact:version` with them.
    ///
    /// Adding a target changes what resolution produces, because a
    /// multiplatform dependency selects one artifact per platform. A file
    /// resolved before the target was declared records no variant for it, and
    /// the coordinates it would have selected are simply absent -- so the lock
    /// is stale however well its declared versions still match.
    ///
    /// Per declaration, and not per package: a package records a variant for
    /// the targets that reached it through variant selection, and carries the
    /// targets that reached it through another dependency's POM alongside
    /// them. Which of the two a target took is not re-derivable from a package
    /// alone, so asking one to show a variant for every target it serves calls
    /// a current lockfile stale and re-resolves the graph on every build.
    pub fn covers_declarations(&self, declared: &[(String, Vec<String>)]) -> bool {
        declared
            .iter()
            .all(|(coordinate, targets)| self.covers_declaration(coordinate, targets))
    }

    /// Whether anything here resolved from its POM because the module metadata
    /// that POM promised could not be read.
    ///
    /// Asked of the whole file rather than per declaration: a transitive
    /// package falls back the same way, and nothing asks about a coordinate the
    /// manifest never named. Variant selection never happened for it however
    /// current its version looks, and treating that as covered is what made an
    /// outage permanent.
    pub fn has_pom_fallback(&self) -> bool {
        self.dependencies().any(|pkg| pkg.pom_fallback)
    }

    fn covers_declaration(&self, coordinate: &str, targets: &[String]) -> bool {
        let mut covered: BTreeSet<&str> = BTreeSet::new();
        for pkg in self.dependencies() {
            if let Some(selection) = pkg.selection_for(coordinate) {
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
}
