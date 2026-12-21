//! The job queue: what it dispatches at once, what it waits for, and what it does when a unit
//! fails.

mod support;

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use kargo_compiler::job_queue;
use kargo_compiler::unit::CompilationUnit;
use kargo_compiler::unit_graph::{Plan, UnitGraph};
use kargo_util::errors::KargoError;
use support::unit;

/// How long a handshake between two units may take before the test gives up
/// and reports what it saw. Reached only when the queue failed to overlap them.
const HANDSHAKE: Duration = Duration::from_secs(5);

/// What a unit that does not compile hands back, in the shape the build's own
/// failure takes.
fn fails(unit: &CompilationUnit) -> miette::Result<()> {
    Err(KargoError::Compilation {
        message: format!("in {}, see the diagnostics above", unit.name),
    }
    .into())
}

/// Every unit here is a JVM unit, which is what names it in a graph.
fn named(set: &str) -> String {
    kargo_compiler::unit_graph::key_of(kargo_core::target::KotlinTarget::Jvm, set)
}

fn plan_of(names: &[&str], edges: &[(&str, &str)]) -> Plan {
    let mut graph = UnitGraph::new();
    for name in names {
        graph.add_unit(unit(name, PathBuf::from("/out").join(name)));
    }
    for (dependency, dependent) in edges {
        graph.add_dependency(&named(dependency), &named(dependent));
    }
    graph.plan().expect("the graph is acyclic")
}

/// Block until `counter` reaches `wanted`, or until the handshake runs out.
///
/// The counters it is waited on only ever climb, so once enough units have
/// started every later one passes straight through: a plan with an odd unit
/// left over does not stall on a handshake nothing can answer.
fn wait_for(counter: &AtomicUsize, wanted: usize) {
    let deadline = Instant::now() + HANDSHAKE;
    while counter.load(Ordering::SeqCst) < wanted && Instant::now() < deadline {
        std::thread::yield_now();
    }
}

#[test]
fn an_empty_plan_runs_nothing() {
    let plan = UnitGraph::new().plan().expect("nothing cannot be cyclic");

    let produced = job_queue::run(&plan, 4, |_, _| Ok(())).expect("there was nothing to fail");

    assert!(
        produced.is_empty(),
        "a build with no units must not be reported as having compiled one"
    );
}

#[test]
fn every_unit_runs_exactly_once() {
    let plan = plan_of(&["commonMain", "jvmMain", "jsMain"], &[("commonMain", "jvmMain")]);
    let ran = Mutex::new(Vec::new());

    let produced = job_queue::run(&plan, 4, |_, unit| {
        if let Ok(mut ran) = ran.lock() {
            ran.push(unit.name.clone());
        }
        Ok(unit.name.clone())
    })
    .expect("nothing failed");

    let mut ran = ran.into_inner().expect("the lock is not poisoned");
    ran.sort();
    assert_eq!(
        ran,
        vec!["commonMain".to_string(), "jsMain".to_string(), "jvmMain".to_string()],
        "a unit dispatched twice compiles twice, and one never dispatched leaves no classes"
    );
    assert_eq!(produced.len(), 3);
}

#[test]
fn results_come_back_in_the_plans_order_whatever_order_they_ran_in() {
    let plan = plan_of(&["first", "second", "third"], &[]);
    let finished = AtomicUsize::new(0);

    let produced = job_queue::run(&plan, 3, |_, unit| {
        // `first` cannot return until `third` has, so the completion order is
        // the reverse of the plan's.
        if unit.name == "first" {
            wait_for(&finished, 1);
        } else if unit.name == "third" {
            finished.fetch_add(1, Ordering::SeqCst);
        }
        Ok(unit.name.clone())
    })
    .expect("nothing failed");

    assert_eq!(
        produced,
        vec!["first".to_string(), "second".to_string(), "third".to_string()],
        "the caller pairs these with the plan's units -- one unit's outcome read against \
         another's would report the wrong source set as up-to-date"
    );
}

#[test]
fn units_that_nothing_orders_compile_at_the_same_time() {
    let plan = plan_of(&["jvmMain", "jsMain", "nativeMain"], &[]);
    let started = AtomicUsize::new(0);
    let live = AtomicUsize::new(0);
    let peak = AtomicUsize::new(0);

    job_queue::run(&plan, 3, |_, _| {
        let now = live.fetch_add(1, Ordering::SeqCst) + 1;
        peak.fetch_max(now, Ordering::SeqCst);
        // Published last, so a unit that is counted as started has already
        // been counted as live: the other units stop waiting on this number,
        // and one of them finishing before this one was measured would read as
        // a queue that never overlapped them.
        started.fetch_add(1, Ordering::SeqCst);
        wait_for(&started, 3);
        live.fetch_sub(1, Ordering::SeqCst);
        Ok(())
    })
    .expect("nothing failed");

    assert_eq!(
        peak.load(Ordering::SeqCst),
        3,
        "three units with no edges between them are the whole point of the queue; compiling \
         them one after another is what `[build] jobs` was supposed to stop"
    );
}

#[test]
fn no_more_than_jobs_units_compile_at_once() {
    let plan = plan_of(&["a", "b", "c", "d", "e"], &[]);
    let started = AtomicUsize::new(0);
    let live = AtomicUsize::new(0);
    let peak = AtomicUsize::new(0);

    job_queue::run(&plan, 2, |_, _| {
        let now = live.fetch_add(1, Ordering::SeqCst) + 1;
        peak.fetch_max(now, Ordering::SeqCst);
        // Published last, so a unit that is counted as started has already
        // been counted as live: the other units stop waiting on this number,
        // and one of them finishing before this one was measured would read as
        // a queue that never overlapped them.
        started.fetch_add(1, Ordering::SeqCst);
        wait_for(&started, 2);
        live.fetch_sub(1, Ordering::SeqCst);
        Ok(())
    })
    .expect("nothing failed");

    assert!(
        peak.load(Ordering::SeqCst) <= 2,
        "`[build] jobs` is a promise about how much of the machine a build takes, and it was \
         exceeded: {} compilers ran at once",
        peak.load(Ordering::SeqCst)
    );
    assert_eq!(
        started.load(Ordering::SeqCst),
        5,
        "bounding the queue must not drop the units it could not start immediately"
    );
}

#[test]
fn a_dependency_finishes_before_its_dependent_starts() {
    let plan = plan_of(
        &["commonMain", "jvmMain", "jvmApiMain"],
        &[
            ("commonMain", "jvmMain"),
            ("jvmMain", "jvmApiMain"),
            ("commonMain", "jvmApiMain"),
        ],
    );
    let log = Mutex::new(Vec::new());

    job_queue::run(&plan, 4, |_, unit| {
        if let Ok(mut log) = log.lock() {
            log.push(format!("start {}", unit.name));
        }
        std::thread::yield_now();
        if let Ok(mut log) = log.lock() {
            log.push(format!("end {}", unit.name));
        }
        Ok(())
    })
    .expect("nothing failed");

    let log = log.into_inner().expect("the lock is not poisoned");
    let at = |entry: &str| {
        log.iter()
            .position(|seen| seen == entry)
            .unwrap_or_else(|| panic!("{entry} is in the log: {log:?}"))
    };
    assert!(
        at("end commonMain") < at("start jvmMain"),
        "jvmMain compiles against commonMain's classes, so starting it early reads a directory \
         that is still being written: {log:?}"
    );
    assert!(at("end jvmMain") < at("start jvmApiMain"), "{log:?}");
}

#[test]
fn a_failed_unit_stops_the_units_behind_it() {
    let plan = plan_of(
        &["commonMain", "jvmMain", "jvmApiMain"],
        &[("commonMain", "jvmMain"), ("jvmMain", "jvmApiMain")],
    );
    let ran = Mutex::new(Vec::new());

    let err = job_queue::run(&plan, 4, |_, unit| {
        if let Ok(mut ran) = ran.lock() {
            ran.push(unit.name.clone());
        }
        fails(unit)
    })
    .expect_err("the root unit failed");

    assert_eq!(
        ran.into_inner().expect("the lock is not poisoned"),
        vec!["commonMain".to_string()],
        "compiling against the output of a unit that failed reports errors about code that is \
         not broken"
    );
    assert!(
        format!("{err:?}").contains("commonMain"),
        "the unit that failed is the one to open: {err:?}"
    );
}

#[test]
fn a_failure_stops_independent_units_that_had_not_started() {
    let plan = plan_of(&["first", "second"], &[]);
    let ran = Mutex::new(Vec::new());

    let err = job_queue::run(&plan, 1, |_, unit| {
        if let Ok(mut ran) = ran.lock() {
            ran.push(unit.name.clone());
        }
        fails(unit)
    })
    .expect_err("the first unit failed");

    assert_eq!(
        ran.into_inner().expect("the lock is not poisoned"),
        vec!["first".to_string()],
        "nothing orders the two, so only the queue stopping keeps the second from compiling \
         after the build has already failed"
    );
    let report = format!("{err:?}");
    assert!(
        report.contains("first"),
        "one report has to be the build's answer, and it is the first failure: {report}"
    );
}

/// A unit that panics has to reach the caller as a panic rather than as a hang.
///
/// The worker that took `root` unwinds without reporting it, and the one
/// waiting for what `root` would have unlocked is inside a `Condvar`: nothing
/// wakes it, the scope cannot join it, and the build stops for good. The guard
/// in `work` is what gives the unit back on the way out.
///
/// Run in a thread of its own so the harness is not the one catching it, and
/// joined with a deadline so a regression fails the test instead of hanging the
/// whole target.
#[test]
fn a_unit_that_panics_does_not_leave_the_queue_waiting() {
    let (done, finished) = std::sync::mpsc::channel();
    let panics = std::thread::spawn(move || {
        let outcome = std::panic::catch_unwind(|| {
            // `child` waits for `root`, so the second worker has nothing to
            // take once `aside` is done and goes to sleep on the condvar.
            let plan = plan_of(&["root", "child", "aside"], &[("root", "child")]);
            job_queue::run(&plan, 2, |_, unit| match unit.name.as_str() {
                "root" => panic!("the fingerprint could not be taken"),
                _ => Ok(()),
            })
        });
        let _ = done.send(outcome.is_err());
    });

    let panicked = finished
        .recv_timeout(HANDSHAKE)
        .expect("the queue has to come back, as a panic or at all");
    let _ = panics.join();

    assert!(
        panicked,
        "a unit that panics must still reach the caller as a panic; it was swallowed"
    );
}

#[test]
fn a_job_count_of_zero_still_compiles() {
    let plan = plan_of(&["main"], &[]);
    let ran = AtomicUsize::new(0);

    job_queue::run(&plan, 0, |_, _| {
        ran.fetch_add(1, Ordering::SeqCst);
        Ok(())
    })
    .expect("nothing failed");

    assert_eq!(
        ran.load(Ordering::SeqCst),
        1,
        "`jobs = 0` in a config file is a mistake, not an instruction to compile nothing"
    );
}
