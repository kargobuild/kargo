//! Parallel job queue for concurrent compilation unit execution.
//!
//! The plan from [`crate::unit_graph`] has already placed each unit after the
//! ones it compiles against. This dispatches the units whose dependencies have
//! finished, up to `[build] jobs` at once, and stops dispatching the moment one
//! of them fails.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::sync::{Condvar, Mutex};

use kargo_util::errors::KargoError;

use crate::unit::CompilationUnit;
use crate::unit_graph::Plan;

/// Compile every unit in `plan`, dependencies first, up to `jobs` at once.
///
/// What `compile` produced comes back in the plan's order, whatever order the
/// units ran in.
///
/// # Errors
///
/// Whatever `compile` reported for the first unit that failed. A failure stops
/// dispatch — units already running are waited for, and nothing that had not
/// started starts — so the error is the first failure rather than whichever
/// unit happened to finish last.
pub fn run<T, F>(plan: &Plan, jobs: usize, compile: F) -> miette::Result<Vec<T>>
where
    T: Send,
    F: Fn(usize, &CompilationUnit) -> miette::Result<T> + Sync,
{
    if plan.is_empty() {
        return Ok(Vec::new());
    }

    let queue = Queue::new(plan);
    let workers = jobs.clamp(1, plan.len());
    // One of them is this thread, so a single-unit plan spawns nothing and
    // compiles where it always did.
    std::thread::scope(|scope| {
        for _ in 1..workers {
            scope.spawn(|| queue.work(plan, &compile));
        }
        queue.work(plan, &compile);
    });

    queue.collect()
}

struct Queue<T> {
    state: Mutex<State<T>>,
    /// Woken when a unit finishes, so a waiting worker can see what that
    /// unlocked — or that the build has failed and there is nothing left to do.
    unlocked: Condvar,
}

struct State<T> {
    /// How many of each unit's dependencies have not finished yet.
    waiting: Vec<usize>,
    /// The units whose dependencies are all done, lowest place first.
    ready: BinaryHeap<Reverse<usize>>,
    /// What each unit produced, in the plan's order.
    produced: Vec<Option<T>>,
    /// Units dispatched and not finished.
    running: usize,
    /// The first failure, which is also what stops anything else starting.
    failed: Option<miette::Report>,
}

impl<T: Send> Queue<T> {
    fn new(plan: &Plan) -> Self {
        let waiting: Vec<usize> = (0..plan.len()).map(|at| plan.after(at).len()).collect();
        let ready = waiting
            .iter()
            .enumerate()
            .filter(|(_, &deps)| deps == 0)
            .map(|(at, _)| Reverse(at))
            .collect();

        Self {
            state: Mutex::new(State {
                waiting,
                ready,
                produced: (0..plan.len()).map(|_| None).collect(),
                running: 0,
                failed: None,
            }),
            unlocked: Condvar::new(),
        }
    }

    fn work<F>(&self, plan: &Plan, compile: &F)
    where
        F: Fn(usize, &CompilationUnit) -> miette::Result<T>,
    {
        while let Some(at) = self.next() {
            // Reported through a guard rather than directly, so that a unit
            // which panics still gives its place back and wakes the others.
            // Without it a panic leaves `running` standing and every other
            // worker waiting on a unit that will never report, which turns a
            // crash into a hang -- including for the thread that panicked,
            // since the scope cannot join what is still waiting.
            let mut dispatched = Dispatched {
                queue: self,
                plan,
                at,
                outcome: None,
            };
            dispatched.outcome = Some(compile(at, &plan.units()[at]));
        }
    }

    // Blocks until a unit is ready, and answers `None` once this worker has
    // nothing more to do: the plan is finished, or a unit failed and what has
    // not started will not start.
    fn next(&self) -> Option<usize> {
        let mut state = self.state.lock().ok()?;
        loop {
            if state.failed.is_some() {
                return None;
            }
            if let Some(Reverse(at)) = state.ready.pop() {
                state.running += 1;
                return Some(at);
            }
            if state.running == 0 {
                return None;
            }
            state = self.unlocked.wait(state).ok()?;
        }
    }

    // `None` is a unit that unwound without an outcome. The panic itself is
    // carried out of `run` by the scope, so nothing has to be reported; what
    // matters is that the queue stops handing out work and the other workers
    // wake up to notice.
    fn finished(&self, plan: &Plan, at: usize, outcome: Option<miette::Result<T>>) {
        let Ok(mut state) = self.state.lock() else { return };

        state.running -= 1;
        match outcome {
            Some(Ok(produced)) => {
                state.produced[at] = Some(produced);
                state.release(plan, at);
            }
            // Kept rather than overwritten: the build reports the first unit
            // that failed, not the last one to drain.
            Some(Err(report)) => {
                state.failed.get_or_insert(report);
            }
            None => {
                state.failed.get_or_insert_with(|| panicked().into());
            }
        }
        self.unlocked.notify_all();
    }

    fn collect(self) -> miette::Result<Vec<T>> {
        let Ok(state) = self.state.into_inner() else {
            return Err(abandoned().into());
        };
        if let Some(report) = state.failed {
            return Err(report);
        }

        state
            .produced
            .into_iter()
            .collect::<Option<Vec<T>>>()
            .ok_or_else(|| abandoned().into())
    }
}

/// A unit this worker has taken and not yet reported.
///
/// Its `Drop` is what reports it, so the queue hears about the unit whichever
/// way the worker leaves the compile.
struct Dispatched<'a, T: Send> {
    queue: &'a Queue<T>,
    plan: &'a Plan,
    at: usize,
    outcome: Option<miette::Result<T>>,
}

impl<T: Send> Drop for Dispatched<'_, T> {
    fn drop(&mut self) {
        self.queue.finished(self.plan, self.at, self.outcome.take());
    }
}

impl<T> State<T> {
    // Unlock whatever was waiting on this unit. A plan holds a handful of
    // units, so scanning them costs less than carrying the reverse edges.
    fn release(&mut self, plan: &Plan, finished: usize) {
        for at in 0..plan.len() {
            if !plan.after(at).contains(&finished) {
                continue;
            }
            self.waiting[at] -= 1;
            if self.waiting[at] == 0 {
                self.ready.push(Reverse(at));
            }
        }
    }
}

// Only reachable through a poisoned lock, which means a worker died without
// reporting why. Named rather than silently dropped: a plan that came back
// short would otherwise read as a build that compiled everything.
fn abandoned() -> KargoError {
    KargoError::Compilation {
        message: "a compilation unit was abandoned before it reported an outcome".to_string(),
    }
}

// Recorded so the queue stops dispatching; the panic is what the caller
// actually sees, raised again when the scope joins the worker that took it.
fn panicked() -> KargoError {
    KargoError::Compilation {
        message: "a compilation unit panicked".to_string(),
    }
}
