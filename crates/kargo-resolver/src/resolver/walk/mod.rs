//! The breadth-first walk that resolves a dependency graph.
//!
//! Breadth-first because Maven resolves "nearest wins": the shallowest
//! declaration of a coordinate decides its version, so the whole of one depth
//! must be settled before any of the next is considered. Each level's POMs are
//! fetched together, which is the only reason the walk is async.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

use kargo_core::target::KotlinTarget;
use kargo_maven::cache::LocalCache;
use kargo_maven::module::{self, Module};
use kargo_maven::pom::effective::Source;
use kargo_maven::pom::Pom;
use kargo_maven::repository::{self, Repository};
use reqwest::Client;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use crate::conflict::{Conflict, Report};
use crate::graph::{DepEdge, Graph, ResolvedNode};

use super::propagate_scope;
use super::request::{excluded, inherited_exclusions, scope_for, warn_dropped, Contribution, QueueEntry, Request};
use super::Declared;

mod mediate;
mod variant;

const MAX_CONCURRENT_FETCHES: usize = 8;

/// Where POMs come from, and the limit on asking for them at once.
pub(super) struct Repos<'a> {
    pub(super) client: &'a Client,
    pub(super) repos: &'a [Repository],
    pub(super) cache: &'a LocalCache,
}

/// What the manifest settles before the walk starts: the Kotlin release every
/// `org.jetbrains.kotlin` artifact aligns to, and the targets variant
/// selection matches against.
pub(super) struct Settings<'a> {
    /// `package.kotlin`.
    pub(super) kotlin: &'a str,
    /// `[targets.*]`, or the lone JVM target a bare manifest builds for.
    pub(super) targets: &'a [KotlinTarget],
}

/// The walk's state: the graph being built and everything decided so far.
pub(super) struct Walk<'a> {
    graph: Graph,
    conflicts: Report,
    root: petgraph::graph::NodeIndex,
    queue: VecDeque<QueueEntry>,
    /// `group:artifact` -> the version chosen and the depth that chose it.
    resolved: HashMap<String, (String, usize)>,
    /// Every version asked for, which the caller reports as a conflict set.
    version_requests: HashMap<String, HashSet<String>>,
    poms: HashMap<String, Pom>,
    /// The Gradle Module Metadata fetched beside those POMs, for the
    /// coordinates that publish any.
    modules: HashMap<String, Module>,
    /// The targets the project builds for, which is what every variant
    /// selection is matched against.
    targets: Vec<KotlinTarget>,
    /// The first variant selection that found nothing a target could consume.
    /// Resolution cannot answer past it, so the walk stops and `resolve`
    /// returns it.
    failure: Option<miette::Report>,
    /// Coordinates declared by the manifest, whose version the lockfile
    /// must not override.
    direct_keys: HashSet<String>,
    locked: HashMap<String, String>,
    /// The placements the previous lockfile recorded, which stand in for
    /// metadata this run cannot reach.
    placements: HashMap<String, Vec<super::reuse::Placed>>,
    /// `package.kotlin`: the version every [`KOTLIN_RELEASE_GROUP`] artifact
    /// is aligned to. Already the authority for the stdlib the toolchain puts
    /// on the classpath, so letting Maven choose a second one is the
    /// inconsistency.
    kotlin: String,
    repos: Repos<'a>,
    semaphore: Arc<Semaphore>,
}

/// What a finished walk produced.
pub(super) struct Resolved {
    pub(super) graph: Graph,
    pub(super) conflicts: Report,
    pub(super) version_requests: HashMap<String, HashSet<String>>,
    pub(super) failure: Option<miette::Report>,
}

impl<'a> Walk<'a> {
    pub(super) fn new(
        root: ResolvedNode,
        recorded: super::reuse::Recorded,
        repos: Repos<'a>,
        settings: &Settings<'_>,
    ) -> Self {
        let mut graph = Graph::new();
        let root = graph.add_node(root);
        graph.set_root(root);

        Self {
            graph,
            conflicts: Report::new(),
            root,
            queue: VecDeque::new(),
            resolved: HashMap::new(),
            version_requests: HashMap::new(),
            poms: HashMap::new(),
            modules: HashMap::new(),
            targets: settings.targets.to_vec(),
            failure: None,
            direct_keys: HashSet::new(),
            locked: recorded.versions,
            placements: recorded.placements,
            kotlin: settings.kotlin.to_string(),
            repos,
            semaphore: Arc::new(Semaphore::new(MAX_CONCURRENT_FETCHES)),
        }
    }

    /// Seed the walk with the manifest's own declarations, at depth 1.
    pub(super) fn seed(&mut self, direct: &[Declared]) {
        for declared in direct {
            let coord = declared.coordinate();
            self.direct_keys
                .insert(format!("{}:{}", coord.group_id, coord.artifact_id));
            self.queue.push_back(QueueEntry {
                group: coord.group_id.clone(),
                artifact: coord.artifact_id.clone(),
                version: coord.version.clone(),
                targets: declared.targets(&self.targets),
                scope: declared.scope().to_string(),
                depth: 1,
                parent_key: None,
                exclusions: HashSet::new(),
                selection: None,
                hops: 0,
            });
        }
    }

    /// Resolve until the queue empties.
    pub(super) async fn run(mut self) -> Resolved {
        while !self.queue.is_empty() && self.failure.is_none() {
            let level = self.drain_level();
            self.prefetch(&level).await;
            for entry in level {
                self.visit(entry);
            }
        }

        Resolved {
            graph: self.graph,
            conflicts: self.conflicts,
            version_requests: self.version_requests,
            failure: self.failure,
        }
    }

    fn drain_level(&mut self) -> Vec<QueueEntry> {
        let depth = self.queue.front().map_or(0, |e| e.depth);
        let mut level = Vec::new();
        while let Some(entry) = self.queue.pop_front() {
            if entry.depth != depth {
                self.queue.push_front(entry);
                break;
            }
            level.push(entry);
        }
        level
    }

    // The level's POMs are fetched together, since each is an independent
    // request.
    async fn prefetch(&mut self, level: &[QueueEntry]) {
        let wanted: HashSet<(String, String, String)> = level
            .iter()
            .filter(|e| !self.poms.contains_key(&e.coord_key()))
            .map(|e| (e.group.clone(), e.artifact.clone(), e.version.clone()))
            .collect();

        if wanted.is_empty() {
            return;
        }

        let mut tasks = JoinSet::new();
        for (group, artifact, version) in wanted {
            let client = self.repos.client.clone();
            let repos = self.repos.repos.to_vec();
            let cache = self.repos.cache.clone();
            let sem = self.semaphore.clone();
            tasks.spawn(async move {
                let _permit = sem.acquire().await;
                let source = Source::new(&client, &repos, &cache);
                let served = source.served(&group, &artifact, &version).await;
                // Not every configured repository: the `.module` decides which
                // artifact the coordinate resolves to, and a repository that
                // did not publish the POM is not entitled to answer that.
                let module = match &served {
                    Ok(Some(served)) if served.pom.gradle_metadata => {
                        let from = served.repository.map_or(repos.as_slice(), std::slice::from_ref);
                        module::resolve(&client, from, &cache, &group, &artifact, &version).await
                    }
                    _ => None,
                };
                let pom = served.map(|found| found.map(|served| served.pom));
                (format!("{group}:{artifact}:{version}"), pom, module)
            });
        }

        while let Some(finished) = tasks.join_next().await {
            let Ok((coord_key, pom, module)) = finished else {
                continue;
            };
            if let Some(module) = module {
                self.modules.insert(coord_key.clone(), module);
            }
            if let Ok(Some(pom)) = pom {
                self.poms.insert(coord_key, pom);
            }
        }
    }

    // A POM carries the publisher's promise that a `.module` sits beside it, so
    // a promise this run could not read is metadata that was unreachable rather
    // than metadata that was never published -- which is the difference between
    // a coordinate that had no variant to choose and one whose choice was lost.
    fn fell_back_to_the_pom(&self, entry: &QueueEntry) -> bool {
        let coordinate = entry.coord_key();
        entry.selection.is_none()
            && !self.modules.contains_key(&coordinate)
            && self.poms.get(&coordinate).is_some_and(|pom| pom.gradle_metadata)
    }

    fn visit(&mut self, entry: QueueEntry) {
        self.version_requests
            .entry(entry.key())
            .or_default()
            .insert(entry.version.clone());

        let entry = self.at_settled_version(entry);
        let Some(entry) = self.placed(entry) else {
            return;
        };
        let key = entry.key();
        if self.already_nearer(&entry, &key) {
            self.widen(&entry, &key);
            return;
        }

        self.resolved.insert(key.clone(), (entry.version.clone(), entry.depth));
        let node = self.graph.add_node(ResolvedNode {
            needs: vec![kargo_core::lockfile::Need {
                scope: entry.scope.clone(),
                targets: entry.targets.iter().map(ToString::to_string).collect(),
            }],
            group: entry.group.clone(),
            artifact: entry.artifact.clone(),
            version: entry.version.clone(),
            packaging: self.packaging_of(&entry),
            targets: self.narrowed_targets(&entry),
            pom_fallback: self.fell_back_to_the_pom(&entry),
            selection: Vec::from_iter(entry.selection.clone()),
        });
        self.link(&entry, node);

        // Computed while the POM borrow is alive, recorded after it ends.
        let contribution = self
            .poms
            .get(&entry.coord_key())
            .map(|pom| self.children(&entry, pom, &key));

        if let Some(contribution) = contribution {
            for overridden in contribution.overridden {
                self.record_override(&overridden);
            }
            for child in contribution.entries {
                self.queue.push_back(child);
            }
        }
    }

    // Nearest-wins decides the version before any metadata is read, so a
    // release about to be discarded is never asked whether its variants suit
    // the target. The version that wins is asked, on a repeat visit as much as
    // a first one: a target only the second path carries still has to reach its
    // own platform artifact.
    fn at_settled_version(&mut self, entry: QueueEntry) -> QueueEntry {
        let Some((chosen, depth)) = self.resolved.get(&entry.key()) else {
            return entry;
        };
        if *depth > entry.depth || *chosen == entry.version {
            return entry;
        }

        let conflict = Conflict {
            group: entry.group.clone(),
            artifact: entry.artifact.clone(),
            requested: entry.version.clone(),
            resolved: chosen.clone(),
            reason: format!("nearest wins (depth {depth} vs {})", entry.depth),
        };
        let settled = chosen.clone();
        self.conflicts.add(conflict);
        entry.at_version(settled)
    }

    fn packaging_of(&self, entry: &QueueEntry) -> String {
        let declared = self
            .poms
            .get(&entry.coord_key())
            .map_or(repository::JAR_PACKAGING, Pom::packaging);
        kargo_core::dependency::artifact_packaging(declared).to_string()
    }

    // The override is what `kargo tree --conflicts` exists to print, and it
    // erases itself otherwise: every request for an overridden coordinate
    // reaches `visit` already rewritten, so there is nothing left to compare by
    // then.
    pub(super) fn record_override(&mut self, request: &Request) {
        // Several POMs can ask for the same version of the same coordinate,
        // and the report should say so once.
        if !self
            .version_requests
            .entry(request.key())
            .or_default()
            .insert(request.declared.clone())
        {
            return;
        }

        self.conflicts.add(Conflict {
            group: request.group.clone(),
            artifact: request.artifact.clone(),
            requested: request.declared.clone(),
            resolved: request.resolved.clone(),
            reason: request.overridden.reason().to_string(),
        });
    }

    // Maven's nearest-wins rule: a shallower or equal declaration keeps its
    // version, and a disagreement is reported rather than applied.
    fn link(&mut self, entry: &QueueEntry, node: petgraph::graph::NodeIndex) {
        let edge = DepEdge {
            scope: entry.scope.clone(),
            optional: false,
        };
        let parent = match entry.parent_key.as_ref() {
            Some(parent_key) => match self.graph.find(parent_key) {
                Some(idx) => idx,
                None => return,
            },
            None => self.root,
        };
        self.graph.add_edge(parent, node, edge);
    }

    fn children(&self, entry: &QueueEntry, pom: &Pom, key: &str) -> Contribution {
        let mut contribution = Contribution::default();

        for dep in &pom.dependencies {
            let scope = scope_for(dep, pom);
            if dep.optional || matches!(scope.as_str(), "test" | "provided" | "system") || excluded(entry, dep) {
                continue;
            }

            let Some(request) = self.version_for(dep, pom) else {
                warn_dropped(entry, dep);
                continue;
            };

            if request.was_overridden() {
                contribution.overridden.push(request.clone());
            }

            contribution.entries.push(QueueEntry {
                group: dep.group_id.clone(),
                artifact: dep.artifact_id.clone(),
                version: request.resolved,
                scope: propagate_scope(&entry.scope, &scope),
                depth: entry.depth + 1,
                parent_key: Some(key.to_string()),
                exclusions: inherited_exclusions(entry, dep),
                targets: entry.targets.clone(),
                selection: None,
                hops: 0,
            });
        }

        contribution
    }
}
