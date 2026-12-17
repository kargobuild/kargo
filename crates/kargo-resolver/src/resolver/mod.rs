//! Core dependency resolution: Maven's nearest-wins strategy over a
//! breadth-first walk of the dependency graph.
//!
//! This module is the entry point and the shapes it returns; [`walk`] is the
//! algorithm itself.

mod request;
mod reuse;
mod walk;

use std::collections::{BTreeMap, HashMap, HashSet};

use kargo_core::dependency::{Dependency, MavenCoordinate};
use kargo_core::lockfile::Lockfile;
use kargo_core::manifest::Manifest;
use kargo_core::target::KotlinTarget;
use kargo_maven::cache::LocalCache;
use kargo_maven::repository::Repository;
use reqwest::Client;

use crate::conflict::Report;
use crate::graph::{Graph, ResolvedNode};

/// The output of dependency resolution.
pub struct ResolutionResult {
    /// The resolved dependency graph, rooted at the manifest's own package.
    pub graph: Graph,
    /// Coordinates that were requested at more than one version, with the
    /// version nearest-wins settled on.
    pub conflicts: Report,
    /// All resolved artifacts as flat coordinates for lockfile generation.
    pub artifacts: Vec<ResolvedArtifact>,
    /// All versions requested for each `group:artifact` during resolution.
    /// Artifacts with more than one entry were requested at multiple versions.
    pub version_requests: HashMap<String, HashSet<String>>,
}

/// A single resolved artifact with its source repository.
#[derive(Debug, Clone)]
pub struct ResolvedArtifact {
    /// Maven group id.
    pub group: String,
    /// Maven artifact id.
    pub artifact: String,
    /// The version resolution settled on.
    pub version: String,
    /// The scopes it was resolved in, by target where those differ.
    pub scope: kargo_core::lockfile::Scopes,
    /// Packaging to record in the lockfile.
    pub packaging: String,
    /// URL of the repository it was found in, if that is known.
    ///
    /// Resolution does not know: a POM may have come from the cache, and the
    /// jar has not been fetched yet. Whoever downloads it records the
    /// repository that served it, and until then this stays empty rather than
    /// naming a repository that is merely plausible.
    pub source: String,
    /// Hex digest, once the artifact has been downloaded and hashed.
    pub checksum: Option<String>,
    /// Its own dependencies, as the lockfile records them.
    pub dependencies: Vec<ArtifactRef>,
    /// The targets that need it, when variant selection narrowed it to some
    /// of them. Empty means all of them.
    pub targets: Vec<String>,
    /// What variant selection decided, one entry per declaration this
    /// coordinate answers.
    pub selection: Vec<kargo_core::lockfile::Selection>,
    /// Whether the module metadata this coordinate's POM promised could not be
    /// read, so the POM named the artifact instead.
    pub pom_fallback: bool,
}

/// A reference to a dependency within a resolved artifact.
#[derive(Debug, Clone)]
pub struct ArtifactRef {
    /// Maven group id.
    pub group: String,
    /// Maven artifact id.
    pub artifact: String,
    /// The version resolution settled on.
    pub version: String,
}

/// Everything `resolve` needs to reach a repository.
///
/// Grouped because the four always travel together, and a resolution run
/// against a different client or cache than its lockfile came from would
/// produce a result nothing could reproduce.
pub struct Request<'a> {
    /// The manifest whose dependencies are being resolved.
    pub manifest: &'a Manifest,
    /// Repositories to search, in order.
    pub repos: &'a [Repository],
    /// Where downloaded POMs and jars are read from and written to.
    pub cache: &'a LocalCache,
    /// The previous resolution. `None` resolves from scratch.
    pub lockfile: Option<&'a Lockfile>,
    /// Whether the lockfile's versions pin this resolution, which transitive
    /// dependencies keep unless a direct dependency moved.
    ///
    /// `false` re-resolves every version while still honouring the variant
    /// placements the file recorded. That is what rebuilding the lockfile
    /// wants: settling versions again is the point, and changing which
    /// platform artifact a declaration resolved to because its metadata could
    /// not be read is not.
    pub pin_versions: bool,
    /// The HTTP client every fetch shares.
    pub client: &'a Client,
}

/// Resolve all dependencies declared in a manifest.
///
/// Uses a breadth-first walk with Maven's "nearest wins" strategy: the
/// shallowest declaration of a coordinate decides its version.
///
/// # Errors
///
/// If a POM cannot be fetched from any configured repository, which the
/// underlying `kargo-maven` call reports naming every repository it asked.
/// A dependency whose version cannot be settled is a conflict on the result,
/// not an error.
pub async fn resolve(request: &Request<'_>) -> miette::Result<ResolutionResult> {
    let manifest = request.manifest;
    let direct = collect_direct_deps(manifest);

    let root = ResolvedNode {
        pom_fallback: false,
        needs: Vec::new(),
        group: manifest.package.group.clone().unwrap_or_default(),
        artifact: manifest.package.name.clone(),
        version: manifest.package.version.clone(),
        packaging: kargo_maven::repository::JAR_PACKAGING.to_string(),
        targets: Vec::new(),
        selection: Vec::new(),
    };

    let targets = declared_targets(manifest);
    let mut walk = walk::Walk::new(
        root,
        reuse::recorded(&direct, request.lockfile, request.pin_versions),
        walk::Repos {
            client: request.client,
            repos: request.repos,
            cache: request.cache,
        },
        &walk::Settings {
            kotlin: &manifest.package.kotlin,
            targets: &targets,
        },
    );
    walk.seed(&direct);
    let resolved = walk.run().await;
    if let Some(failure) = resolved.failure {
        return Err(failure);
    }

    Ok(ResolutionResult {
        artifacts: build_artifact_list(&resolved.graph),
        graph: resolved.graph,
        conflicts: resolved.conflicts,
        version_requests: resolved.version_requests,
    })
}

/// The targets variant selection matches against: `[targets.*]`, or the lone
/// JVM target a manifest that declares none builds for.
///
/// Public because a freshness check has to ask the same question: a lockfile
/// resolved for a different set of targets is stale.
///
/// A name that is not a target is skipped rather than refused here; the
/// manifest's own validation is what reports it, and resolution is not the
/// place to fail a second time on the same key.
pub fn declared_targets(manifest: &Manifest) -> Vec<KotlinTarget> {
    let declared: Vec<KotlinTarget> = manifest
        .targets
        .keys()
        .filter_map(|name| KotlinTarget::parse(name))
        .collect();
    match declared.is_empty() {
        true => vec![KotlinTarget::Jvm],
        false => declared,
    }
}

/// [`declared_targets`] as `Kargo.lock` names them, which is what the file
/// records a resolution as having covered.
pub fn target_names(manifest: &Manifest) -> Vec<String> {
    declared_targets(manifest).iter().map(ToString::to_string).collect()
}

// `ksp` and `kapt` are build-time only and are kept off the runtime classpath
// downstream, which is why they carry their own scope rather than `compile`.
fn collect_direct_deps(manifest: &Manifest) -> Vec<Declared> {
    let mut direct = Vec::new();
    let mut take = |deps: &BTreeMap<String, Dependency>, scope: &str, only: Option<KotlinTarget>| {
        for (name, dep) in deps {
            if let Some(coord) = resolve_dep_coordinate(dep, name, manifest) {
                direct.push(Declared {
                    coord,
                    scope: scope.to_string(),
                    only,
                });
            }
        }
    };

    take(&manifest.dependencies, "compile", None);
    take(&manifest.dev_dependencies, "test", None);
    // `[target.<name>.dependencies]` is one target's dependency, so resolving
    // it for the others asks a library that never published for them for a
    // variant it does not have.
    for (name, target) in &manifest.target {
        take(&target.dependencies, "compile", KotlinTarget::parse(name));
    }
    take(&manifest.ksp, "ksp", None);
    take(&manifest.kapt, "kapt", None);

    direct
}

/// One of the manifest's own dependency declarations.
pub(crate) struct Declared {
    /// The coordinate it names.
    coord: MavenCoordinate,
    /// The scope it was declared in.
    scope: String,
    /// The one target that declared it, for a `[target.<name>.dependencies]`
    /// entry. `None` means every target the project has.
    only: Option<KotlinTarget>,
}

impl Declared {
    pub(crate) fn coordinate(&self) -> &MavenCoordinate {
        &self.coord
    }

    pub(crate) fn scope(&self) -> &str {
        &self.scope
    }

    // A processor runs on the JVM whatever the project compiles for, and a
    // `[target.<name>.dependencies]` entry is only that target's.
    pub(crate) fn targets(&self, project: &[KotlinTarget]) -> Vec<KotlinTarget> {
        if matches!(self.scope.as_str(), "ksp" | "kapt") {
            return vec![KotlinTarget::Jvm];
        }
        match self.only {
            Some(target) => vec![target],
            None => project.to_vec(),
        }
    }
}

/// Every declaration the manifest makes, as the coordinate it names and the
/// targets resolution answers it for.
///
/// Public because a freshness check has to ask the same question: a
/// declaration that resolved to one artifact per platform records a variant
/// for each on a different package, so only the declaration knows how many
/// platforms the file still has to account for.
pub fn declarations(manifest: &Manifest) -> Vec<(String, Vec<String>)> {
    let project = declared_targets(manifest);
    collect_direct_deps(manifest)
        .iter()
        .map(|declared| {
            let targets = declared.targets(&project).iter().map(ToString::to_string).collect();
            (declared.coord.to_string(), targets)
        })
        .collect()
}

/// Each declaration's coordinate and the scope it is declared in.
pub fn declared_scopes(manifest: &Manifest) -> Vec<(String, kargo_core::lockfile::Need)> {
    let project = declared_targets(manifest);
    collect_direct_deps(manifest)
        .into_iter()
        .map(|declared| {
            let targets = declared.targets(&project).iter().map(ToString::to_string).collect();
            let coordinate = declared.coord.to_string();
            (
                coordinate,
                kargo_core::lockfile::Need {
                    scope: declared.scope,
                    targets,
                },
            )
        })
        .collect()
}

fn resolve_dep_coordinate(dep: &Dependency, _name: &str, manifest: &Manifest) -> Option<MavenCoordinate> {
    match dep {
        Dependency::Short(s) => MavenCoordinate::parse(s),
        Dependency::Detailed(d) => Some(MavenCoordinate {
            group_id: d.group.clone(),
            artifact_id: d.artifact.clone(),
            version: d.version.clone(),
        }),
        Dependency::Catalog(c) => {
            let catalog = manifest.catalog.as_ref()?;
            let lib = catalog.libraries.get(&c.catalog)?;
            let version = if let Some(ref vref) = lib.version_ref {
                catalog.versions.get(vref).cloned().unwrap_or_default()
            } else {
                lib.version.clone().unwrap_or_default()
            };
            Some(MavenCoordinate {
                group_id: lib.group.clone(),
                artifact_id: lib.artifact.clone(),
                version,
            })
        }
    }
}

// Maven's own propagation rules, plus one of Kargo's: the processor scopes
// propagate like `test`, so everything under a `ksp` or `kapt` dependency
// stays off the runtime classpath.
fn propagate_scope(parent_scope: &str, dep_scope: &str) -> String {
    match (parent_scope, dep_scope) {
        ("compile", "compile") => "compile",
        ("compile", "runtime") => "runtime",
        ("runtime", "compile") => "runtime",
        ("runtime", "runtime") => "runtime",
        ("test", _) => "test",
        (_, "test") => "test",
        ("ksp", _) => "ksp",
        ("kapt", _) => "kapt",
        (_, "provided") => "provided",
        _ => "compile",
    }
    .to_string()
}

fn build_artifact_list(graph: &Graph) -> Vec<ResolvedArtifact> {
    let mut artifacts = Vec::new();
    for node in graph.all_nodes() {
        let node_idx = match graph.find(&node.key()) {
            Some(idx) => idx,
            None => continue,
        };
        let deps: Vec<ArtifactRef> = graph
            .dependencies_of(node_idx)
            .iter()
            .map(|(idx, _)| {
                let child = graph.node(*idx);
                ArtifactRef {
                    group: child.group.clone(),
                    artifact: child.artifact.clone(),
                    version: child.version.clone(),
                }
            })
            .collect();

        artifacts.push(ResolvedArtifact {
            scope: kargo_core::lockfile::Scopes::from_needs(&node.needs),
            group: node.group.clone(),
            artifact: node.artifact.clone(),
            version: node.version.clone(),
            packaging: node.packaging.clone(),
            source: String::new(),
            checksum: None,
            dependencies: deps,
            targets: node.targets.clone(),
            selection: node.selection.clone(),
            pom_fallback: node.pom_fallback,
        });
    }

    artifacts.sort_by(|a, b| (&a.group, &a.artifact).cmp(&(&b.group, &b.artifact)));
    artifacts
}

/// Build the list of repositories from a manifest, always including Maven Central.
pub fn build_repos(manifest: &Manifest) -> Vec<Repository> {
    let mut repos = Vec::new();
    for (name, entry) in &manifest.repositories {
        repos.push(Repository::from_entry(name, entry));
    }
    if repos.is_empty() || !repos.iter().any(|r| r.url.contains("repo.maven.apache.org")) {
        repos.push(Repository::maven_central());
    }
    repos
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_propagation() {
        assert_eq!(propagate_scope("compile", "compile"), "compile");
        assert_eq!(propagate_scope("compile", "runtime"), "runtime");
        assert_eq!(propagate_scope("runtime", "compile"), "runtime");
        assert_eq!(propagate_scope("test", "compile"), "test");
        assert_eq!(propagate_scope("compile", "provided"), "provided");
    }

    #[test]
    fn resolve_short_dep() {
        let dep = Dependency::Short("org.jetbrains.kotlinx:kotlinx-coroutines-core:1.8.0".to_string());
        let manifest = Manifest::parse_toml(
            r#"
[package]
name = "test"
version = "0.1.0"
kotlin = "2.3.0"
"#,
        )
        .unwrap();
        let coord = resolve_dep_coordinate(&dep, "coroutines", &manifest).unwrap();
        assert_eq!(coord.group_id, "org.jetbrains.kotlinx");
        assert_eq!(coord.artifact_id, "kotlinx-coroutines-core");
        assert_eq!(coord.version, "1.8.0");
    }

    fn manifest(body: &str) -> Manifest {
        Manifest::parse_toml(&format!(
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nkotlin = \"2.3.0\"\n{body}"
        ))
        .expect("the test manifest is valid TOML")
    }

    #[test]
    fn a_detailed_dependency_resolves_to_its_three_fields() {
        let dep = Dependency::Detailed(kargo_core::dependency::Detailed {
            group: "com.example".to_string(),
            artifact: "lib".to_string(),
            version: "1.2.3".to_string(),
            scope: None,
            optional: false,
            exclusions: vec![],
            classifier: None,
        });

        let resolved = resolve_dep_coordinate(&dep, "lib", &manifest("")).expect("a full coordinate");

        assert_eq!(resolved.group_id, "com.example");
        assert_eq!(resolved.artifact_id, "lib");
        assert_eq!(resolved.version, "1.2.3");
    }

    #[test]
    fn a_malformed_short_dependency_resolves_to_nothing() {
        let dep = Dependency::Short("not-a-coordinate".to_string());

        assert!(
            resolve_dep_coordinate(&dep, "broken", &manifest("")).is_none(),
            "a coordinate that cannot be parsed is skipped, not guessed at"
        );
    }

    #[test]
    fn a_catalog_dependency_takes_its_version_from_the_catalog() {
        let m = manifest(
            "\n[catalog.versions]\ncoroutines = \"1.8.0\"\n\
             \n[catalog.libraries.coroutines]\n\
             group = \"org.jetbrains.kotlinx\"\n\
             artifact = \"kotlinx-coroutines-core\"\n\
             version.ref = \"coroutines\"\n",
        );
        let dep = Dependency::Catalog(kargo_core::dependency::Catalog {
            catalog: "coroutines".to_string(),
            bundle: false,
        });

        let resolved = resolve_dep_coordinate(&dep, "coroutines", &m).expect("the catalog entry");

        assert_eq!(resolved.artifact_id, "kotlinx-coroutines-core");
        assert_eq!(
            resolved.version, "1.8.0",
            "a version-ref is the whole point of a catalog: one place to bump"
        );
    }

    #[test]
    fn a_catalog_dependency_can_carry_its_own_version() {
        let m = manifest(
            "\n[catalog.libraries.lib]\n\
             group = \"com.example\"\nartifact = \"lib\"\nversion = \"2.0.0\"\n",
        );
        let dep = Dependency::Catalog(kargo_core::dependency::Catalog {
            catalog: "lib".to_string(),
            bundle: false,
        });

        let resolved = resolve_dep_coordinate(&dep, "lib", &m).expect("the catalog entry");

        assert_eq!(resolved.version, "2.0.0");
    }

    #[test]
    fn a_catalog_reference_with_no_catalog_resolves_to_nothing() {
        let dep = Dependency::Catalog(kargo_core::dependency::Catalog {
            catalog: "missing".to_string(),
            bundle: false,
        });

        assert!(
            resolve_dep_coordinate(&dep, "missing", &manifest("")).is_none(),
            "there is no version to resolve, and defaulting to one would pin the wrong artifact"
        );
    }

    #[test]
    fn a_catalog_reference_to_an_unknown_library_resolves_to_nothing() {
        let m = manifest(
            "\n[catalog.libraries.known]\n\
             group = \"com.example\"\nartifact = \"known\"\nversion = \"1.0.0\"\n",
        );
        let dep = Dependency::Catalog(kargo_core::dependency::Catalog {
            catalog: "unknown".to_string(),
            bundle: false,
        });

        assert!(resolve_dep_coordinate(&dep, "unknown", &m).is_none());
    }

    #[test]
    fn a_version_ref_pointing_nowhere_resolves_to_an_empty_version() {
        let m = manifest(
            "\n[catalog.libraries.lib]\n\
             group = \"com.example\"\nartifact = \"lib\"\nversion.ref = \"absent\"\n",
        );
        let dep = Dependency::Catalog(kargo_core::dependency::Catalog {
            catalog: "lib".to_string(),
            bundle: false,
        });

        let resolved = resolve_dep_coordinate(&dep, "lib", &m).expect("the library exists");

        assert_eq!(
            resolved.version, "",
            "a dangling version-ref yields no version rather than a wrong one"
        );
    }

    #[test]
    fn the_annotation_processor_scopes_win_over_their_children() {
        assert_eq!(propagate_scope("ksp", "compile"), "ksp");
        assert_eq!(propagate_scope("kapt", "runtime"), "kapt");
    }

    #[test]
    fn a_test_dependency_stays_test_in_either_position() {
        assert_eq!(propagate_scope("test", "runtime"), "test");
        assert_eq!(
            propagate_scope("compile", "test"),
            "test",
            "a test dependency of a compile dependency is not on the main classpath"
        );
    }

    #[test]
    fn an_unrecognised_scope_pair_falls_back_to_compile() {
        assert_eq!(propagate_scope("system", "import"), "compile");
    }
}
