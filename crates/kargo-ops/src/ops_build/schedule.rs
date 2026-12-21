//! Ordering one build's units when it covers more than one target.
//!
//! One plan over every target rather than one per target: a second target's
//! `commonMain` can start while the first is still on its platform units, and
//! nothing in the graph orders the two chains against each other.

use kargo_compiler::job_queue;
use kargo_compiler::unit::CompilationUnit;
use kargo_compiler::unit_graph;

use super::Phase;

/// Compile every target's units from one plan, running whatever nothing orders
/// against each other at the same time.
///
/// # Errors
///
/// Whatever compiling reports, and `KargoError::Manifest` for a dependency
/// cycle among source sets, which is refused before any unit is dispatched.
pub(super) fn run_every_target(phases: &[Phase<'_>]) -> miette::Result<Vec<super::compile::CompilationOutput>> {
    let mut graph = unit_graph::UnitGraph::new();
    // Read back through `Plan::added_at`, since planning reorders the units.
    let mut belongs_to: Vec<usize> = Vec::new();
    for (at, phase) in phases.iter().enumerate() {
        for unit in super::units::assemble_units(*phase)? {
            graph.add_unit(unit);
            belongs_to.push(at);
        }
    }
    for phase in phases {
        declare_ancestors(&mut graph, *phase);
    }
    let plan = graph.plan()?;

    let jobs = phases.first().map_or(1, |phase| phase.ctx.config.build.jobs as usize);
    let concurrent = plan.len() > 1;
    let compiling: Vec<Phase<'_>> = phases.iter().map(|phase| Phase { concurrent, ..*phase }).collect();
    // Total: one plan unit and one `belongs_to` entry per unit added.
    let outcomes = job_queue::run(&plan, jobs, |at, unit| {
        super::compile::compile_if_stale(compiling[belongs_to[plan.added_at(at)]], unit)
    })?;

    Ok(split_by_target(phases, plan.into_units(), outcomes))
}

// A target's own chain only: `commonMain` compiled for one target is not what
// another target's platform unit waits for.
fn declare_ancestors(graph: &mut unit_graph::UnitGraph, phase: Phase<'_>) {
    let ctx = phase.ctx;
    for set in phase.main_sources {
        for ancestor in ctx.discovered.main_ancestors_of(&set.set, ctx.target) {
            graph.add_dependency(
                &unit_graph::key_of(ctx.target, &ancestor.name),
                &unit_graph::key_of(ctx.target, &set.set),
            );
        }
    }
}

// The plan interleaves targets and packaging is per target.
fn split_by_target(
    phases: &[Phase<'_>],
    units: Vec<CompilationUnit>,
    outcomes: Vec<super::compile::Done>,
) -> Vec<super::compile::CompilationOutput> {
    let mut compiled: Vec<(CompilationUnit, super::compile::Done)> = units.into_iter().zip(outcomes).collect();
    phases
        .iter()
        .map(|phase| {
            let target = phase.ctx.target;
            let taken: Vec<(CompilationUnit, super::compile::Done)> =
                extract(&mut compiled, |(unit, _)| unit.target == target);
            let (units, outcomes) = taken.into_iter().unzip();
            super::compile::CompilationOutput { units, outcomes }
        })
        .collect()
}

// `Vec::extract_if` is unstable, and what is taken has to keep the plan's order:
// it is the compile order packaging reads a classpath off.
fn extract<T>(from: &mut Vec<T>, wanted: impl Fn(&T) -> bool) -> Vec<T> {
    let mut taken = Vec::new();
    let mut kept = Vec::with_capacity(from.len());
    for item in from.drain(..) {
        match wanted(&item) {
            true => taken.push(item),
            false => kept.push(item),
        }
    }
    *from = kept;
    taken
}
