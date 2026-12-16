//! The resolved dependency graph: node identity, edges and the queries over
//! them. Rendering it as a tree lives in `render`.
mod render;

use std::collections::btree_map::Entry;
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
    /// The scope the node was resolved in: `compile`, `test`, `ksp` or `kapt`.
    pub scope: String,
    /// What the coordinate publishes.
    pub packaging: String,
    /// The targets that need it, when variant selection narrowed it to some
    /// of them. Empty means all of them.
    pub targets: Vec<String>,
    /// What variant selection decided, where it is what named this
    /// coordinate.
    pub selection: Option<kargo_core::lockfile::Selection>,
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

// Adds the declarations this path answers to the ones already recorded, and
// says whether any was new -- which is growth, since the path that brought it
// comes from another parent under its own exclusions. Sorted, because the order
// two paths arrive in is the walk's and not the file's to inherit.
fn answer(recorded: &mut Vec<String>, reached_as: Vec<String>) -> bool {
    let before = recorded.len();
    for from in reached_as {
        if !recorded.contains(&from) {
            recorded.push(from);
        }
    }
    recorded.sort();
    recorded.len() != before
}

// Records a variant for a target the node had no variant for, which is the only
// merge that widens its reach, and lets a redirect replace one that is there.
fn keep(slot: Entry<'_, String, String>, variant: String, redirected: bool) -> bool {
    match slot {
        Entry::Vacant(slot) => {
            slot.insert(variant);
            true
        }
        Entry::Occupied(mut slot) => {
            if redirected {
                slot.insert(variant);
            }
            false
        }
    }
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

    /// Replace a placed node's scope, for a path that reaches it more broadly.
    pub fn set_scope(&mut self, idx: NodeIndex, scope: String) {
        self.graph[idx].scope = scope;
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
        if let Some(reached_as) = reach.selection {
            match node.selection.as_mut() {
                None => {
                    node.selection = Some(reached_as);
                    grew = true;
                }
                Some(recorded) => {
                    // Two reaches of one coordinate answer two declarations and
                    // disagree about the variant, and the file holds one of
                    // each. Both go to the redirect: this coordinate answers for
                    // itself whether or not anything says so, nothing else in
                    // the file can answer for the declaration that pointed here,
                    // and the variant that chose this coordinate is the one that
                    // redirected -- the other only confirms where it ended.
                    let redirected = !reached_as.from.is_empty();
                    // Every declaration, not the first to arrive: two whose
                    // variants name the same artifact both answer here, and
                    // dropping one leaves it unanswered. Learning of one is
                    // growth, too -- the path that brought it comes from
                    // another parent, under its own exclusions, and only a
                    // reach that grew something replays a subtree.
                    grew |= answer(&mut recorded.from, reached_as.from);
                    for (target, variant) in reached_as.variants {
                        grew |= keep(recorded.variants.entry(target), variant, redirected);
                    }
                }
            }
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
