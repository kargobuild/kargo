//! What the previous lockfile can still answer.
//!
//! A resolution reuses the versions `Kargo.lock` already settled, except
//! below a direct dependency whose declaration moved -- bumping one can change
//! what it pulls in, so its whole subtree has to come from POMs again.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use kargo_core::lockfile::Lockfile;
use kargo_core::target::KotlinTarget;

use super::Declared;

/// What the previous lockfile answers for this resolution.
pub(super) struct Recorded {
    /// `group:artifact` -> the version it settled on, minus what a changed
    /// declaration invalidated.
    pub(super) versions: HashMap<String, String>,
    /// The placements it recorded, by the coordinate whose declaration each
    /// answered. Every one of them: a multiplatform declaration places one
    /// artifact per platform, so keeping a single placement per coordinate
    /// would leave the other platforms with nothing to replay.
    pub(super) placements: HashMap<String, Vec<Placed>>,
}

/// A placement `Kargo.lock` already recorded.
pub(super) struct Placed {
    /// Maven group id of the coordinate the declaration resolved to.
    pub(super) group: String,
    /// Maven artifact id of it.
    pub(super) artifact: String,
    /// Its version.
    pub(super) version: String,
    /// The variant each target took, by target name.
    pub(super) variants: BTreeMap<String, String>,
}

impl Placed {
    /// Whether this placement is the coordinate `Kargo.lock` recorded it for,
    /// which is the file saying the declaration stayed where it was asked for.
    pub(super) fn is_at(&self, coordinate: &str) -> bool {
        format!("{}:{}:{}", self.group, self.artifact, self.version) == coordinate
    }

    /// The variant `target` took here, where this placement recorded one.
    ///
    /// A target added since the lockfile was written took none, and guessing
    /// would record a variant nothing chose.
    pub(super) fn chose(&self, target: KotlinTarget) -> Option<&str> {
        self.variants.get(&target.to_string()).map(String::as_str)
    }
}

/// Everything the previous lockfile can still answer.
///
/// The placements are read whether or not the versions are: a resolution that
/// re-settles every version still must not change a platform selection whose
/// metadata it could not read.
pub(super) fn recorded(direct: &[Declared], lockfile: Option<&Lockfile>, pin_versions: bool) -> Recorded {
    Recorded {
        versions: match pin_versions {
            true => locked_versions(direct, lockfile),
            false => HashMap::new(),
        },
        placements: recorded_placements(lockfile),
    }
}

// Keyed on the full coordinate the declaration had, version included, so a
// bumped declaration matches nothing and is resolved rather than replayed.
fn recorded_placements(lockfile: Option<&Lockfile>) -> HashMap<String, Vec<Placed>> {
    let Some(lockfile) = lockfile else {
        return HashMap::new();
    };
    let mut found: HashMap<String, Vec<Placed>> = HashMap::new();
    for pkg in lockfile.dependencies() {
        // One entry per declaration, each with the targets that declaration
        // placed here: a replay looks a placement up by the declaration it is
        // resolving, and handing it another declaration's targets sends them to
        // a coordinate nothing placed them at.
        for selection in &pkg.selection {
            let declaration = selection.from.clone().unwrap_or_else(|| pkg.coordinate());
            found.entry(declaration).or_default().push(Placed {
                group: pkg.group.clone(),
                artifact: pkg.name.clone(),
                version: pkg.version.clone(),
                variants: selection.variants.clone(),
            });
        }
    }
    found
}

// A direct dependency whose manifest version moved invalidates its whole
// subtree, so those keys are dropped from the index rather than reused.
fn locked_versions(direct: &[Declared], lockfile: Option<&Lockfile>) -> HashMap<String, String> {
    let stale = compute_stale_keys(direct, lockfile);
    build_lock_index(lockfile)
        .into_iter()
        .filter(|(key, _)| !stale.contains(key))
        .collect()
}

// Over the dependencies only: a tool jar is in the file but in no dependency
// graph, so pinning a resolution against one would answer a question nothing
// asked.
fn build_lock_index(lockfile: Option<&Lockfile>) -> HashMap<String, String> {
    let mut index = HashMap::new();
    if let Some(lf) = lockfile {
        for pkg in lf.dependencies() {
            index.insert(format!("{}:{}", pkg.group, pkg.name), pkg.version.clone());
        }
    }
    index
}

// Where variant selection placed a declaration: `group:artifact` of what the
// manifest named, to the full coordinate it had when the selection was made
// and every coordinate it answered with.
//
// Every one of them: a multiplatform declaration places one artifact per
// platform, so keeping only the last would leave the other platforms' subtrees
// pinned to the version that moved.
fn placements(lockfile: &Lockfile) -> HashMap<String, (String, Vec<String>)> {
    let mut found: HashMap<String, (String, Vec<String>)> = HashMap::new();
    for pkg in lockfile.dependencies() {
        // Under every declaration, not the last read: a version that moved
        // invalidates the subtree of whichever declaration placed this
        // coordinate, and a coordinate two of them named is reachable through
        // either.
        for selection in &pkg.selection {
            let Some(from) = selection.from.clone() else {
                continue;
            };
            let Some((declared, _)) = from.rsplit_once(':') else {
                continue;
            };
            found
                .entry(declared.to_string())
                .or_insert_with(|| (from.clone(), Vec::new()))
                .1
                .push(format!("{}:{}", pkg.group, pkg.name));
        }
    }
    found
}

// A changed direct dependency invalidates its entire transitive subtree, so the
// walk starts from the changed keys and collects everything below them. Those
// entries have to be re-resolved from POMs rather than pinned from the
// lockfile.
fn compute_stale_keys(direct_deps: &[Declared], lockfile: Option<&Lockfile>) -> HashSet<String> {
    let mut stale = HashSet::new();
    let lf = match lockfile {
        Some(lf) => lf,
        None => return stale,
    };

    let mut children: HashMap<String, Vec<String>> = HashMap::new();
    for pkg in lf.dependencies() {
        let key = format!("{}:{}", pkg.group, pkg.name);
        let deps: Vec<String> = pkg
            .dependencies
            .iter()
            .map(|d| format!("{}:{}", d.group, d.name))
            .collect();
        children.insert(key, deps);
    }

    let placements = placements(lf);
    let mut changed_direct_deps: Vec<String> = Vec::new();
    for Declared { coord, .. } in direct_deps {
        let key = format!("{}:{}", coord.group_id, coord.artifact_id);
        let placement = placements.get(&key);
        let unchanged = lf.locked_version(&coord.group_id, &coord.artifact_id) == Some(coord.version.as_str())
            || placement.is_some_and(|(from, _)| *from == format!("{key}:{}", coord.version));
        if unchanged {
            continue;
        }

        changed_direct_deps.push(key);
        // The subtree hangs off the coordinates the lockfile recorded rather
        // than the one the manifest named, so each of them has to be
        // invalidated or its transitives keep the old version's pins.
        if let Some((_, placed)) = placement {
            changed_direct_deps.extend(placed.iter().cloned());
        }
    }

    let mut visit_queue: VecDeque<String> = changed_direct_deps.into_iter().collect();
    while let Some(key) = visit_queue.pop_front() {
        if !stale.insert(key.clone()) {
            continue;
        }
        if let Some(deps) = children.get(&key) {
            for dep in deps {
                if !stale.contains(dep) {
                    visit_queue.push_back(dep.clone());
                }
            }
        }
    }

    stale
}

#[cfg(test)]
mod tests {
    use super::*;

    use kargo_core::dependency::MavenCoordinate;

    fn locked(
        group: &str,
        name: &str,
        version: &str,
        deps: &[(&str, &str, &str)],
    ) -> kargo_core::lockfile::LockedPackage {
        kargo_core::lockfile::LockedPackage {
            pom_fallback: false,
            name: name.to_string(),
            group: group.to_string(),
            version: version.to_string(),
            checksum: None,
            source: None,
            scope: kargo_core::lockfile::Scopes::default(),
            targets: vec![],
            packaging: None,
            dependencies: deps
                .iter()
                .map(|(g, a, v)| kargo_core::lockfile::LockedDependencyRef {
                    group: g.to_string(),
                    name: a.to_string(),
                    version: v.to_string(),
                })
                .collect(),
            selection: Vec::new(),
        }
    }

    fn coord(group: &str, artifact: &str, version: &str) -> MavenCoordinate {
        MavenCoordinate {
            group_id: group.to_string(),
            artifact_id: artifact.to_string(),
            version: version.to_string(),
        }
    }

    fn declared(group: &str, artifact: &str, version: &str) -> Declared {
        Declared {
            coord: coord(group, artifact, version),
            scope: "compile".to_string(),
            only: None,
        }
    }

    #[test]
    fn lock_index_lookup() {
        let lockfile = Lockfile {
            targets: Vec::new(),
            package: vec![kargo_core::lockfile::LockedPackage {
                pom_fallback: false,
                name: "kotlinx-coroutines-core".to_string(),
                group: "org.jetbrains.kotlinx".to_string(),
                version: "1.8.0".to_string(),
                checksum: None,
                source: None,
                scope: kargo_core::lockfile::Scopes::default(),
                targets: vec![],
                packaging: None,
                dependencies: vec![],
                selection: Vec::new(),
            }],
        };
        let idx = build_lock_index(Some(&lockfile));
        assert_eq!(
            idx.get("org.jetbrains.kotlinx:kotlinx-coroutines-core"),
            Some(&"1.8.0".to_string())
        );
    }

    #[test]
    fn nothing_is_stale_without_a_lockfile() {
        let stale = compute_stale_keys(&[declared("com.example", "lib", "2.0.0")], None);

        assert!(stale.is_empty(), "with nothing pinned there is nothing to invalidate");
    }

    #[test]
    fn a_direct_dependency_at_its_locked_version_is_not_stale() {
        let lockfile = Lockfile {
            targets: Vec::new(),
            package: vec![locked("com.example", "lib", "1.0.0", &[])],
        };

        let stale = compute_stale_keys(&[declared("com.example", "lib", "1.0.0")], Some(&lockfile));

        assert!(
            stale.is_empty(),
            "an unchanged dependency can be pinned straight from the lockfile"
        );
    }

    #[test]
    fn a_changed_direct_dependency_invalidates_its_whole_subtree() {
        let lockfile = Lockfile {
            targets: Vec::new(),
            package: vec![
                locked("com.example", "lib", "1.0.0", &[("com.example", "mid", "1.0.0")]),
                locked("com.example", "mid", "1.0.0", &[("com.example", "leaf", "1.0.0")]),
                locked("com.example", "leaf", "1.0.0", &[]),
                locked("com.example", "unrelated", "1.0.0", &[]),
            ],
        };

        let stale = compute_stale_keys(&[declared("com.example", "lib", "2.0.0")], Some(&lockfile));

        assert!(stale.contains("com.example:lib"), "{stale:?}");
        assert!(
            stale.contains("com.example:mid") && stale.contains("com.example:leaf"),
            "bumping a dependency can change what it pulls in, so the subtree \
             has to be re-resolved from POMs: {stale:?}"
        );
        assert!(
            !stale.contains("com.example:unrelated"),
            "re-resolving the whole graph would throw away the lockfile's value: {stale:?}"
        );
    }

    #[test]
    fn a_dependency_absent_from_the_lockfile_is_stale() {
        let lockfile = Lockfile {
            targets: Vec::new(),
            package: vec![locked("com.example", "other", "1.0.0", &[])],
        };

        let stale = compute_stale_keys(&[declared("com.example", "new", "1.0.0")], Some(&lockfile));

        assert!(
            stale.contains("com.example:new"),
            "a newly declared dependency has nothing pinned to trust: {stale:?}"
        );
    }

    #[test]
    fn a_cycle_in_the_locked_graph_does_not_hang_the_walk() {
        let lockfile = Lockfile {
            targets: Vec::new(),
            package: vec![
                locked("com.example", "a", "1.0.0", &[("com.example", "b", "1.0.0")]),
                locked("com.example", "b", "1.0.0", &[("com.example", "a", "1.0.0")]),
            ],
        };

        let stale = compute_stale_keys(&[declared("com.example", "a", "2.0.0")], Some(&lockfile));

        assert!(stale.contains("com.example:a") && stale.contains("com.example:b"));
    }
}
