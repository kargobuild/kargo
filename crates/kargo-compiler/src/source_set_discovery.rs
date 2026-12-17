//! Discover Kotlin source sets from the project layout on disk.
//!
//! Supports two layout conventions:
//! - **JVM-only**: `src/main/kotlin/`, `src/test/kotlin/`
//! - **KMP (multiplatform)**: `src/commonMain/kotlin/`, `src/jvmMain/kotlin/`, etc.
//!
//! The KMP layout includes the intermediate sets the target list implies —
//! `appleMain` for two Apple targets, `iosMain` for two iOS ones — so shared
//! code is written once, and a `[source-sets.*]` declaration then replaces
//! whatever of that a project cannot follow. [`DiscoveredSources::main_chain`]
//! narrows the result to the one target being built.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use kargo_core::manifest::Manifest;
use kargo_core::source_set::{Override, SourceSet};
use kargo_core::target::KotlinTarget;

use crate::source_set_hierarchy::SourceSetHierarchy;
use crate::source_set_override;

/// Collected source sets for a project, split into main and test groups.
#[derive(Debug, Default, Clone)]
pub struct DiscoveredSources {
    /// The source sets that compile into the main output.
    pub main_sources: Vec<SourceSet>,
    /// The source sets that compile into the test output.
    pub test_sources: Vec<SourceSet>,
    /// Sets a declaration puts in a target's chain that the standard
    /// hierarchy has no place for, by target name.
    pub(crate) grouped: BTreeMap<String, Vec<String>>,
}

/// One source set's contents: what a compiler is handed for it, and the
/// resource roots it owns.
#[derive(Debug, Clone)]
pub struct Files {
    /// The set's name, which the unit compiled from it is named for.
    pub set: String,
    /// Its Kotlin and Java files.
    pub kotlin: Vec<PathBuf>,
    /// Its resource roots.
    pub resources: Vec<PathBuf>,
}

fn files_of(chain: &[&SourceSet]) -> Vec<Files> {
    chain
        .iter()
        .map(|set| Files {
            set: set.name.clone(),
            kotlin: collect_kotlin_files(&set.kotlin_dirs),
            resources: set.resource_dirs.clone(),
        })
        .collect()
}

impl DiscoveredSources {
    /// The main source sets `target` compiles, from `commonMain` down to the
    /// target's own set.
    ///
    /// Two things ride on the order and on what it leaves out: a build for one
    /// target must not compile another's code, and resources are staged in
    /// this order, so the most specific set is copied last and wins a name
    /// collision.
    pub fn main_chain(&self, target: KotlinTarget) -> Vec<&SourceSet> {
        self.chain(&self.main_sources, target, "Main")
    }

    /// The test source sets `target` compiles, in the same order.
    pub fn test_chain(&self, target: KotlinTarget) -> Vec<&SourceSet> {
        self.chain(&self.test_sources, target, "Test")
    }

    /// Each main source set `target` compiles, with what it holds.
    pub fn main_files(&self, target: KotlinTarget) -> Vec<Files> {
        files_of(&self.main_chain(target))
    }

    /// Each test source set `target` compiles, with what it holds.
    pub fn test_files(&self, target: KotlinTarget) -> Vec<Files> {
        files_of(&self.test_chain(target))
    }

    /// The main source sets `set` compiles against, in chain order.
    ///
    /// `set` may be a main set or a test one: a test set's `depends_on` names
    /// its parent test set and its own main set, so the same walk answers
    /// both. Being in a target's chain is not the same as being above a
    /// particular set in it — two groupings can both name one target, leaving
    /// them siblings — and a unit whose classpath named its siblings would
    /// resolve declarations it cannot see and carry their output in its
    /// fingerprint.
    pub fn main_ancestors_of(&self, set: &str, target: KotlinTarget) -> Vec<&SourceSet> {
        self.ancestors(self.main_chain(target), set)
    }

    /// The test source sets `set` compiles against, in chain order.
    pub fn test_ancestors_of(&self, set: &str, target: KotlinTarget) -> Vec<&SourceSet> {
        self.ancestors(self.test_chain(target), set)
    }

    fn ancestors<'a>(&self, chain: Vec<&'a SourceSet>, set: &str) -> Vec<&'a SourceSet> {
        let reached = self.reachable_from(set);
        chain
            .into_iter()
            .filter(|candidate| candidate.name != set && reached.contains(&candidate.name))
            .collect()
    }

    // Both lists, because a test set's chain alternates between them.
    fn reachable_from(&self, start: &str) -> HashSet<String> {
        let mut queue = vec![start.to_string()];
        let mut seen = HashSet::new();

        while let Some(name) = queue.pop() {
            if !seen.insert(name.clone()) {
                continue;
            }
            if let Some(set) = self
                .main_sources
                .iter()
                .chain(&self.test_sources)
                .find(|s| s.name == name)
            {
                queue.extend(set.depends_on.iter().cloned());
            }
        }
        seen
    }

    // The Maven layout's one set is named `main` or `test` and serves whichever
    // target is built, so the lowercased suffix seeds every chain.
    fn chain<'a>(&self, sources: &'a [SourceSet], target: KotlinTarget, suffix: &str) -> Vec<&'a SourceSet> {
        let mut seeds = vec![suffix.to_lowercase()];
        seeds.extend(deepest(sources, target, suffix));
        seeds.extend(self.grouped.get(target.kebab_name()).into_iter().flatten().cloned());
        ordered(sources, reachable(sources, seeds))
    }
}

// The most specific set in `target`'s standard chain that the project has,
// which is where its chain is walked up from.
fn deepest(sources: &[SourceSet], target: KotlinTarget, suffix: &str) -> Option<String> {
    SourceSetHierarchy::standard()
        .chain_of(target.source_set_name())
        .into_iter()
        .rev()
        .map(|name| format!("{name}{suffix}"))
        .find(|name| sources.iter().any(|set| set.name == *name))
}

// Every set the chain contains: the ones it is walked up from, and everything
// those depend on. A name `depends_on` carries that the project does not have
// is simply not there, which is what lets a gap in the hierarchy be skipped.
fn reachable(sources: &[SourceSet], seeds: Vec<String>) -> Vec<&SourceSet> {
    let mut queue = seeds;
    let mut seen = HashSet::new();
    let mut found = Vec::new();

    while let Some(name) = queue.pop() {
        if !seen.insert(name.clone()) {
            continue;
        }
        if let Some(set) = sources.iter().find(|set| set.name == name) {
            queue.extend(set.depends_on.iter().cloned());
            found.push(set);
        }
    }
    found
}

fn ordered<'a>(sources: &[SourceSet], mut sets: Vec<&'a SourceSet>) -> Vec<&'a SourceSet> {
    let depths = depths(sources);
    sets.sort_by_cached_key(|set| (depths.get(&set.name).copied().unwrap_or(0), set.name.clone()));
    sets
}

// How far below the root each set sits, which orders a set after every set it
// depends on. Relaxed once per set rather than recursed per parent: a wide
// enough graph makes the recursion re-walk shared ancestors exponentially, and
// the pass count also bounds a cycle that slipped past validation.
fn depths(sources: &[SourceSet]) -> BTreeMap<String, usize> {
    let mut depths: BTreeMap<String, usize> = sources.iter().map(|set| (set.name.clone(), 0)).collect();

    for _ in 0..sources.len() {
        let mut settled = true;
        for set in sources {
            let below = set
                .depends_on
                .iter()
                .filter_map(|parent| depths.get(parent))
                .map(|parent| parent + 1)
                .max()
                .unwrap_or(0);
            if below > depths[&set.name] {
                depths.insert(set.name.clone(), below);
                settled = false;
            }
        }
        if settled {
            break;
        }
    }
    depths
}

/// Discover source sets based on the project manifest and directory structure.
///
/// When only a single JVM target is defined and no `commonMain` exists,
/// the simpler `src/main/kotlin` layout is used. Otherwise, the KMP
/// multiplatform layout (`src/commonMain/kotlin`, `src/<target>Main/kotlin`)
/// is assumed.
pub fn discover(project_root: &Path, manifest: &Manifest) -> DiscoveredSources {
    let src = project_root.join("src");
    let is_multiplatform = manifest.targets.len() > 1
        || src.join("commonMain").is_dir()
        || manifest.source_sets.keys().any(|name| name != "main" && name != "test");

    let mut discovered = if is_multiplatform {
        discover_kmp(&src, manifest)
    } else {
        discover_single_target(&src)
    };
    source_set_override::apply(&mut discovered, manifest, project_root);
    discovered
}

fn discover_single_target(src: &Path) -> DiscoveredSources {
    let main = SourceSet::new("main", src.to_path_buf());
    let test = SourceSet::new("test", src.to_path_buf()).with_depends_on("main");

    DiscoveredSources {
        main_sources: vec![main],
        test_sources: vec![test],
        grouped: BTreeMap::new(),
    }
}

// Every name is added at most once: an intermediate like `apple` is shared by
// several leaf targets, and each leaf asks for the ones it sits under.
struct Kmp<'a> {
    src: &'a Path,
    declared: &'a BTreeMap<String, Override>,
    hierarchy: SourceSetHierarchy,
    main: Vec<SourceSet>,
    test: Vec<SourceSet>,
    added_main: HashSet<String>,
    added_test: HashSet<String>,
}

impl<'a> Kmp<'a> {
    // `commonMain` and `commonTest` come whether or not their directories
    // exist: they are the root every other set's chain ends at.
    fn new(src: &'a Path, declared: &'a BTreeMap<String, Override>) -> Self {
        Self {
            src,
            declared,
            hierarchy: SourceSetHierarchy::standard(),
            main: vec![SourceSet::new("commonMain", src.to_path_buf())],
            test: vec![SourceSet::new("commonTest", src.to_path_buf()).with_depends_on("commonMain")],
            added_main: HashSet::from(["common".to_string()]),
            added_test: HashSet::from(["common".to_string()]),
        }
    }

    // Adds `<name>Main` and `<name>Test` if the project created them. A test
    // set depends on its parent's test set and on its own main set, which is
    // what lets a test see the target's declarations as well as the shared ones.
    fn add(&mut self, name: &str) {
        if self.exists(name, "Main") && self.added_main.insert(name.to_string()) {
            let parent = nearest(self.hierarchy.ancestors_of(name), &self.added_main);
            self.main.push(
                SourceSet::new(format!("{name}Main"), self.src.to_path_buf()).with_depends_on(format!("{parent}Main")),
            );
        }

        if self.exists(name, "Test") && self.added_test.insert(name.to_string()) {
            let parent = nearest(self.hierarchy.ancestors_of(name), &self.added_test);
            let own_main = nearest(self.hierarchy.chain_of(name).into_iter().rev(), &self.added_main);
            self.test.push(
                SourceSet::new(format!("{name}Test"), self.src.to_path_buf())
                    .with_depends_on(format!("{parent}Test"))
                    .with_depends_on(format!("{own_main}Main")),
            );
        }
    }

    // One `iosMain` is enough for two iOS targets, so a set neither the
    // project nor the manifest created is not a set: naming it would point
    // `depends_on` at nothing.
    fn exists(&self, name: &str, suffix: &str) -> bool {
        let set = format!("{name}{suffix}");
        self.declared.contains_key(&set) || self.src.join(set).is_dir()
    }

    fn finish(self) -> DiscoveredSources {
        DiscoveredSources {
            main_sources: self.main,
            test_sources: self.test,
            grouped: BTreeMap::new(),
        }
    }
}

// The first of `candidates` the project created, so a gap in the middle of the
// chain is skipped rather than depended on.
fn nearest<'a>(candidates: impl IntoIterator<Item = &'a str>, added: &HashSet<String>) -> String {
    candidates
        .into_iter()
        .find(|candidate| added.contains(*candidate))
        .unwrap_or("common")
        .to_string()
}

fn discover_kmp(src: &Path, manifest: &Manifest) -> DiscoveredSources {
    let mut kmp = Kmp::new(src, &manifest.source_sets);

    let leaves: Vec<&str> = manifest
        .targets
        .keys()
        .filter_map(|key| KotlinTarget::parse(key).map(|target| target.source_set_name()))
        .collect();

    // Intermediates first, parent before child: a set declares a dependency on
    // the nearest one above it that exists, so everything above it has to have
    // been considered by the time it is added.
    let intermediates = kmp.hierarchy.intermediates_for(&leaves);
    for intermediate in intermediates {
        if intermediate != "common" {
            kmp.add(intermediate);
        }
    }

    for leaf in leaves {
        kmp.add(leaf);
    }

    kmp.finish()
}

/// Recursively collect all `.kt` files from the given directories.
pub fn collect_kotlin_files(dirs: &[PathBuf]) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for dir in dirs {
        if dir.is_dir() {
            collect_files_recursive(dir, &mut files);
        }
    }
    files.sort();
    files
}

/// Public recursive file collector used by other modules.
pub fn collect_files_recursive_pub(dir: &Path, out: &mut Vec<PathBuf>) {
    collect_files_recursive(dir, out);
}

fn collect_files_recursive(dir: &Path, out: &mut Vec<PathBuf>) {
    kargo_util::fs::walk_files(dir, &mut |entry| {
        let name = entry.file_name();
        if Path::new(&name)
            .extension()
            .is_some_and(|ext| ext == "kt" || ext == "java")
        {
            out.push(entry.path());
        }
    });
}
