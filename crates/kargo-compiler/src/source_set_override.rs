//! Apply a manifest's `[source-sets.*]` declarations to the sets discovered
//! from the project layout.
//!
//! Directories and parents replace what was discovered; a grouping of targets
//! adds a set and hangs the sets it covers off it.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use kargo_core::manifest::Manifest;
use kargo_core::source_set::{Override, SourceSet};
use kargo_core::target::KotlinTarget;

use crate::source_set_discovery::DiscoveredSources;

/// Replace the conventional layout with what `manifest` declares, and record
/// the groupings a target would not otherwise reach.
pub(crate) fn apply(discovered: &mut DiscoveredSources, manifest: &Manifest, project_root: &Path) {
    let declared = &manifest.source_sets;
    if declared.is_empty() {
        return;
    }

    for (name, over) in declared {
        match group_of(discovered, name).iter_mut().find(|set| set.name == *name) {
            Some(existing) => existing.apply(over, project_root),
            None => insert(discovered, name, over, project_root),
        }
    }

    for (name, targets) in groupings(discovered, declared) {
        for target in targets {
            cover(discovered, &name, target, declared);
        }
    }
}

fn is_test(name: &str) -> bool {
    name == "test" || name.ends_with("Test")
}

fn group_of<'a>(discovered: &'a mut DiscoveredSources, name: &str) -> &'a mut Vec<SourceSet> {
    if is_test(name) {
        &mut discovered.test_sources
    } else {
        &mut discovered.main_sources
    }
}

// Starts from the conventional directories, so a declaration naming only
// `depends-on` has somewhere to read from, and from `common` so it is reachable.
fn insert(discovered: &mut DiscoveredSources, name: &str, over: &Override, project_root: &Path) {
    let mut set = SourceSet::new(name, project_root.join("src"));
    set.apply(over, project_root);
    if set.depends_on.is_empty() {
        set.depends_on.insert(root(name).to_string());
    }
    group_of(discovered, name).push(set);
    mirror(discovered, name, project_root);
}

fn root(name: &str) -> &'static str {
    if is_test(name) {
        "commonTest"
    } else {
        "commonMain"
    }
}

// Only the conventional directory: a declaration is how a test set says more.
fn mirror(discovered: &mut DiscoveredSources, name: &str, project_root: &Path) {
    let Some(test) = test_name(name) else { return };
    let src = project_root.join("src");
    if !src.join(&test).is_dir() || discovered.test_sources.iter().any(|set| set.name == test) {
        return;
    }

    let set = SourceSet::new(test, src)
        .with_depends_on("commonTest")
        .with_depends_on(name);
    discovered.test_sources.push(set);
}

fn test_name(name: &str) -> Option<String> {
    name.strip_suffix("Main").map(|stem| format!("{stem}Test"))
}

// `targets` on a `*Main` declaration carries to the matching `*Test` set.
fn groupings(
    discovered: &DiscoveredSources,
    declared: &BTreeMap<String, Override>,
) -> Vec<(String, Vec<KotlinTarget>)> {
    let mut groupings = Vec::new();
    for (name, over) in declared {
        let targets: Vec<KotlinTarget> = over.targets.iter().filter_map(|t| KotlinTarget::parse(t)).collect();
        if targets.is_empty() {
            continue;
        }

        let test = test_name(name).filter(|test| {
            discovered.test_sources.iter().any(|set| set.name == *test)
                && declared.get(test).is_none_or(|over| over.targets.is_empty())
        });
        groupings.extend(test.map(|test| (test, targets.clone())));
        groupings.push((name.clone(), targets));
    }
    groupings
}

// Only the target's own set moves. An intermediate like `iosMain` is shared with
// the targets under it, so hanging it off the grouping would compile the
// grouping into targets the declaration never named.
fn cover(discovered: &mut DiscoveredSources, name: &str, target: KotlinTarget, declared: &BTreeMap<String, Override>) {
    discovered
        .grouped
        .entry(target.kebab_name().to_string())
        .or_default()
        .push(name.to_string());

    let suffix = if is_test(name) { "Test" } else { "Main" };
    let covered = format!("{}{suffix}", target.source_set_name());
    let sources = group_of(discovered, name);
    let wired = declared.get(&covered).is_some_and(|over| !over.depends_on.is_empty());
    if wired || reaches(sources, name, &covered) {
        return;
    }

    if let Some(set) = sources.iter_mut().find(|set| set.name == covered) {
        set.depends_on.retain(|parent| is_test(parent) != is_test(&covered));
        set.depends_on.insert(name.to_string());
    }
}

// The declared edges alone cannot answer this: the edge that closes a loop is
// often one discovery inferred.
fn reaches(sources: &[SourceSet], from: &str, to: &str) -> bool {
    let mut queue = vec![from.to_string()];
    let mut seen = HashSet::new();

    while let Some(name) = queue.pop() {
        if name == to {
            return true;
        }
        if !seen.insert(name.clone()) {
            continue;
        }
        if let Some(set) = sources.iter().find(|set| set.name == name) {
            queue.extend(set.depends_on.iter().cloned());
        }
    }
    false
}
