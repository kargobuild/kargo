//! The resolved dependency graph: node identity, edges and the queries over
//! them. Rendering it as a tree lives in `render`.
mod render;

use std::collections::btree_map::Entry;

use kargo_core::lockfile::Selection;
use std::collections::{HashMap, HashSet};
use std::fmt;

use petgraph::graph::{DiGraph, NodeIndex};
use petgraph::visit::EdgeRef;
use petgraph::Direction;

/// A node in the resolved dependency graph.
#[derive(Debug, Clone, Eq, PartialEq, Hash)]
pub struct ResolvedNode {
    /// Maven group id.
    pub group: String,
    /// Maven artifact id.
    pub artifact: String,
    /// The one version resolution settled on.
    pub version: String,
    /// What every path that reached the node needed it for. One need for
    /// almost everything; more when a coordinate is needed more than one way,
    /// such as a processor the code also compiles against, or a library one
    /// target compiles against and another only tests with.
    pub needs: Vec<kargo_core::lockfile::Need>,
    /// What the coordinate publishes.
    pub packaging: String,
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

impl ResolvedNode {
    /// `group:artifact` identifier (without version).
    pub fn key(&self) -> String {
        format!("{}:{}", self.group, self.artifact)
    }
}

impl fmt::Display for ResolvedNode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}:{}", self.group, self.artifact, self.version)
    }
}

/// What one path to a node needs it for.
pub struct Reach {
    /// Target names. Empty means every target the project has.
    pub targets: Vec<String>,
    /// What variant selection decided on this path, if it decided anything.
    pub selection: Option<kargo_core::lockfile::Selection>,
    /// What this path needs the node for.
    pub need: kargo_core::lockfile::Need,
    /// Whether this path took the coordinate from a POM because the module
    /// metadata that POM promised could not be read.
    pub pom_fallback: bool,
}

/// Edge label in the dependency graph.
#[derive(Debug, Clone)]
pub struct DepEdge {
    /// The scope the dependency was declared in, which is what groups the
    /// sections of a rendered tree.
    pub scope: String,
    /// Declared optional by the POM, so it is not pulled in transitively.
    pub optional: bool,
}

/// A resolved dependency graph backed by petgraph.
pub struct Graph {
    graph: DiGraph<ResolvedNode, DepEdge>,
    /// Lookup from `group:artifact` to node index (only the resolved version).
    index: HashMap<String, NodeIndex>,
    /// The project's own node. `None` until [`Graph::set_root`] is
    /// called, and a graph without one has no tree to render.
    pub root: Option<NodeIndex>,
}

// Folds what one path chose into what the node has recorded, and says whether
// the node now answers something it did not -- which is growth, since the path
// that brought it comes from another parent under its own exclusions.
//
// Each declaration keeps its own targets. The variant one declaration chose for
// a target says nothing about where another sent that target, and a map shared
// between them is how a replay came to be handed a coordinate its declaration
// never placed. Sorted by declaration, because the order two paths arrive in is
// the walk's and not the file's to inherit.
fn answer(recorded: &mut Vec<Selection>, reached_as: Selection) -> bool {
    let Some(same) = recorded.iter_mut().find(|s| s.from == reached_as.from) else {
        recorded.push(reached_as);
        recorded.sort_by(|a, b| a.from.cmp(&b.from));
        return true;
    };

    let mut grew = false;
    for (target, variant) in reached_as.variants {
        if let Entry::Vacant(slot) = same.variants.entry(target) {
            slot.insert(variant);
            grew = true;
        }
    }
    grew
}

impl Graph {
    /// An empty graph with no root.
    pub fn new() -> Self {
        Self {
            graph: DiGraph::new(),
            index: HashMap::new(),
            root: None,
        }
    }

    /// Add or retrieve a node. If the key already exists, returns the existing index.
    pub fn add_node(&mut self, node: ResolvedNode) -> NodeIndex {
        let key = node.key();
        if let Some(&idx) = self.index.get(&key) {
            return idx;
        }
        let idx = self.graph.add_node(node);
        self.index.insert(key, idx);
        idx
    }

    /// Set the root node of the graph (the project itself).
    pub fn set_root(&mut self, idx: NodeIndex) {
        self.root = Some(idx);
    }

    /// Add a dependency edge from `from` to `to`.
    pub fn add_edge(&mut self, from: NodeIndex, to: NodeIndex, edge: DepEdge) {
        if !self.graph.edges(from).any(|e| e.target() == to) {
            self.graph.add_edge(from, to, edge);
        }
    }

    /// Look up a node by `group:artifact`.
    pub fn find(&self, key: &str) -> Option<NodeIndex> {
        self.index.get(key).copied()
    }

    /// Get the node data for an index.
    pub fn node(&self, idx: NodeIndex) -> &ResolvedNode {
        &self.graph[idx]
    }

    /// Add what another path to a placed node needs it for: its targets, and
    /// the variants they chose.
    ///
    /// Nearest-wins keeps one node per coordinate, so a dependency two
    /// platforms share is reached twice and the second path would otherwise be
    /// dropped along with what it brought. An empty target list means every
    /// target, and absorbs whatever was recorded before it.
    ///
    /// Returns whether the node now covers more than it did, which is what
    /// tells a caller its subtree has to be resolved again.
    pub fn merge_reach(&mut self, idx: NodeIndex, reach: Reach) -> bool {
        let node = &mut self.graph[idx];
        let mut grew = false;
        // Whether anything has answered for this coordinate's own metadata, as
        // opposed to pointing here from another declaration's: a redirect says
        // nothing about the `.module` this coordinate's POM promised and nobody
        // could read, and a path that took the POM instead is evidence the
        // question went unasked. An answer outranks that however they arrive.
        let own = node.to_string();
        let answers_here =
            |selection: &kargo_core::lockfile::Selection| selection.from.as_ref().is_none_or(|from| from == &own);
        if reach.pom_fallback && !node.selection.iter().any(answers_here) {
            node.pom_fallback = true;
        }
        // A need this node did not have before is growth: the path that brought
        // it reaches the subtree that way, and a processor the code also
        // compiles against needs both recorded rather than whichever arrived
        // first.
        if !node.needs.contains(&reach.need) {
            node.needs.push(reach.need);
            node.needs
                .sort_by(|a, b| (&a.scope, &a.targets).cmp(&(&b.scope, &b.targets)));
            grew = true;
        }

        if let Some(reached_as) = reach.selection {
            if answers_here(&reached_as) {
                node.pom_fallback = false;
            }
            grew |= answer(&mut node.selection, reached_as);
        }

        if node.targets.is_empty() {
            return grew;
        }
        if reach.targets.is_empty() {
            node.targets.clear();
            return true;
        }
        let before = node.targets.len();
        node.targets.extend(reach.targets);
        node.targets.sort();
        node.targets.dedup();
        grew || node.targets.len() != before
    }

    /// All resolved nodes (excluding root).
    pub fn all_nodes(&self) -> Vec<&ResolvedNode> {
        self.graph
            .node_indices()
            .filter(|&idx| Some(idx) != self.root)
            .map(|idx| &self.graph[idx])
            .collect()
    }

    /// Direct dependencies of a node.
    pub fn dependencies_of(&self, idx: NodeIndex) -> Vec<(NodeIndex, &DepEdge)> {
        self.graph
            .edges_directed(idx, Direction::Outgoing)
            .map(|e| (e.target(), e.weight()))
            .collect()
    }

    /// Reverse dependencies (who depends on this node).
    pub fn dependents_of(&self, idx: NodeIndex) -> Vec<(NodeIndex, &DepEdge)> {
        self.graph
            .edges_directed(idx, Direction::Incoming)
            .map(|e| (e.source(), e.weight()))
            .collect()
    }

    /// Find the path from root to a specific dependency.
    ///
    /// Accepts either `group:artifact` or just `artifact` (partial match).
    pub fn find_path(&self, target_key: &str) -> Option<Vec<&ResolvedNode>> {
        let root = self.root?;
        let target = self.resolve_key(target_key)?;
        let mut path = Vec::new();
        let mut visited = HashSet::new();
        if self.dfs_path(root, target, &mut path, &mut visited) {
            Some(path.iter().map(|&idx| &self.graph[idx]).collect())
        } else {
            None
        }
    }

    fn resolve_key(&self, key: &str) -> Option<NodeIndex> {
        if let Some(&idx) = self.index.get(key) {
            return Some(idx);
        }
        for (full_key, &idx) in &self.index {
            let artifact = full_key.split(':').nth(1).unwrap_or("");
            if artifact == key {
                return Some(idx);
            }
        }
        None
    }

    fn dfs_path(
        &self,
        current: NodeIndex,
        target: NodeIndex,
        path: &mut Vec<NodeIndex>,
        visited: &mut HashSet<NodeIndex>,
    ) -> bool {
        path.push(current);
        if current == target {
            return true;
        }
        if !visited.insert(current) {
            path.pop();
            return false;
        }
        for edge in self.graph.edges(current) {
            if self.dfs_path(edge.target(), target, path, visited) {
                return true;
            }
        }
        path.pop();
        visited.remove(&current);
        false
    }

    /// Number of nodes (excluding root).
    pub fn len(&self) -> usize {
        let total = self.graph.node_count();
        if self.root.is_some() {
            total.saturating_sub(1)
        } else {
            total
        }
    }

    /// Whether the graph holds anything but its root.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl Default for Graph {
    fn default() -> Self {
        Self::new()
    }
}
