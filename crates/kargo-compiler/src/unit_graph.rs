//! Compilation unit dependency graph for build planning.
//!
//! An edge means "must finish first": a unit comes after every unit whose
//! output it compiles against. [`UnitGraph::plan`] turns the graph into the
//! order to compile in, and [`crate::job_queue`] runs that order several units
//! at a time.
//!
//! Code generation is a prerequisite rather than a node. KSP, KAPT and
//! `BuildConfig` write sources a unit is assembled *from*, so a graph cannot be
//! described until they are on disk, and a node for them would be one with no
//! work left to schedule. What enforces the ordering is the caller's own types:
//! `ops_build` can only reach this with what its preparation step returned.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};

use petgraph::graph::{DiGraph, NodeIndex};
use petgraph::Direction;

use kargo_util::errors::KargoError;

use crate::unit::CompilationUnit;

/// A build graph that orders compilation units.
pub struct UnitGraph {
    graph: DiGraph<String, ()>,
    indices: HashMap<String, NodeIndex>,
    // Parallel to the graph's nodes: `add_unit` adds one node and pushes one
    // unit, so a node's index is its unit's place here.
    units: Vec<CompilationUnit>,
}

/// The order to compile a graph's units in, and what each one waits for.
#[derive(Debug)]
pub struct Plan {
    units: Vec<CompilationUnit>,
    after: Vec<Vec<usize>>,
}

impl Plan {
    /// The units, each placed after the ones it compiles against.
    pub fn units(&self) -> &[CompilationUnit] {
        &self.units
    }

    /// The places in the plan of the units the one at `at` must wait for.
    pub fn after(&self, at: usize) -> &[usize] {
        self.after.get(at).map_or(&[], Vec::as_slice)
    }

    /// How many units the plan holds.
    pub fn len(&self) -> usize {
        self.units.len()
    }

    /// Whether the plan holds no units at all.
    pub fn is_empty(&self) -> bool {
        self.units.is_empty()
    }

    /// Take the units, in the order the plan put them in.
    pub fn into_units(self) -> Vec<CompilationUnit> {
        self.units
    }
}

impl UnitGraph {
    /// Create an empty graph.
    pub fn new() -> Self {
        Self {
            graph: DiGraph::new(),
            indices: HashMap::new(),
            units: Vec::new(),
        }
    }

    /// A graph of `units`, with an edge to each unit from every unit
    /// `ancestors_of` names for it.
    ///
    /// The units go in first, so an edge is never declared before the unit it
    /// reaches: a source set's ancestors are not always assembled ahead of it.
    pub fn of(units: Vec<CompilationUnit>, ancestors_of: impl Fn(&str) -> Vec<String>) -> Self {
        let names: Vec<String> = units.iter().map(|unit| unit.name.clone()).collect();
        let mut graph = Self::new();
        for unit in units {
            graph.add_unit(unit);
        }
        for name in &names {
            for ancestor in ancestors_of(name) {
                graph.add_dependency(&ancestor, name);
            }
        }
        graph
    }

    /// Add a compilation unit to the graph.
    pub fn add_unit(&mut self, unit: CompilationUnit) {
        let idx = self.graph.add_node(unit.name.clone());
        self.indices.insert(unit.name.clone(), idx);
        self.units.push(unit);
    }

    /// Declare that `dependent` compiles against `dependency`'s output.
    ///
    /// An edge naming a unit that was never added is dropped: a source set can
    /// sit above one that holds no sources, and that is no unit to wait for.
    pub fn add_dependency(&mut self, dependency: &str, dependent: &str) {
        if let (Some(&from), Some(&to)) = (self.indices.get(dependency), self.indices.get(dependent)) {
            self.graph.add_edge(from, to, ());
        }
    }

    /// The order to compile these units in.
    ///
    /// Units that nothing orders keep the order they were added, so the
    /// classpath and the jar built from the plan do not depend on how the
    /// graph was walked.
    ///
    /// # Errors
    ///
    /// `KargoError::Manifest` naming the units in a cycle, before any of them
    /// has been compiled.
    pub fn plan(self) -> miette::Result<Plan> {
        let order = self.ordered()?;
        let after = self.waits_for(&order);

        let mut taken: Vec<Option<CompilationUnit>> = self.units.into_iter().map(Some).collect();
        Ok(Plan {
            units: order
                .iter()
                .filter_map(|&at| taken.get_mut(at).and_then(Option::take))
                .collect(),
            after,
        })
    }

    // Kahn's algorithm, taking the lowest-numbered ready unit each round so
    // that two units with nothing between them come out in the order they were
    // added rather than the order the edges happened to be stored in.
    fn ordered(&self) -> miette::Result<Vec<usize>> {
        if let Some(cycle) = self.cycle() {
            return Err(cyclic(&cycle).into());
        }

        let mut waiting: Vec<usize> = self
            .graph
            .node_indices()
            .map(|node| self.graph.neighbors_directed(node, Direction::Incoming).count())
            .collect();
        let mut ready: BinaryHeap<Reverse<usize>> =
            (0..waiting.len()).filter(|&at| waiting[at] == 0).map(Reverse).collect();
        let mut order = Vec::with_capacity(waiting.len());

        while let Some(Reverse(at)) = ready.pop() {
            order.push(at);
            for next in self.graph.neighbors_directed(NodeIndex::new(at), Direction::Outgoing) {
                waiting[next.index()] -= 1;
                if waiting[next.index()] == 0 {
                    ready.push(Reverse(next.index()));
                }
            }
        }
        Ok(order)
    }

    // The units in one cycle, or `None` when there is an order. More than one
    // unit in a strongly connected component cannot be ordered, and nor can a
    // unit that depends on itself.
    fn cycle(&self) -> Option<Vec<&str>> {
        let component = petgraph::algo::tarjan_scc(&self.graph)
            .into_iter()
            .find(|scc| scc.len() > 1 || scc.iter().any(|&node| self.graph.find_edge(node, node).is_some()))?;

        let mut names: Vec<&str> = component.iter().map(|&node| self.graph[node].as_str()).collect();
        names.sort_unstable();
        Some(names)
    }

    // For each place in the order, the places of the units that have to finish
    // before it starts. Deduplicated: the same dependency declared twice is
    // still one wait.
    fn waits_for(&self, order: &[usize]) -> Vec<Vec<usize>> {
        let mut place = vec![0; order.len()];
        for (at, &node) in order.iter().enumerate() {
            if let Some(slot) = place.get_mut(node) {
                *slot = at;
            }
        }

        order
            .iter()
            .map(|&node| {
                let mut after: Vec<usize> = self
                    .graph
                    .neighbors_directed(NodeIndex::new(node), Direction::Incoming)
                    .filter_map(|from| place.get(from.index()).copied())
                    .collect();
                after.sort_unstable();
                after.dedup();
                after
            })
            .collect()
    }
}

// The only way to declare one source set above another is `depends-on`, so the
// cycle is reported as the manifest problem it is.
fn cyclic(units: &[&str]) -> KargoError {
    KargoError::Manifest {
        message: format!(
            "these source sets depend on each other, so there is no order to compile them in: {}",
            units.join(", ")
        ),
    }
}

impl Default for UnitGraph {
    fn default() -> Self {
        Self::new()
    }
}
