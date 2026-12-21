//! Unit-graph planning: dependencies before dependents, what an edge to an unknown unit does,
//! and what a cycle reports.

mod support;

use std::path::PathBuf;

use kargo_compiler::unit_graph::{key_of, Plan, UnitGraph};
use support::unit;

/// The unit names in the order the plan put them in.
fn order(plan: &Plan) -> Vec<String> {
    plan.units().iter().map(|u| u.name.clone()).collect()
}

fn graph_of(names: &[&str]) -> UnitGraph {
    let mut graph = UnitGraph::new();
    for name in names {
        graph.add_unit(unit(name, PathBuf::from("/out").join(name)));
    }
    graph
}

/// Every unit here is a JVM unit, which is what names it in a graph.
fn named(set: &str) -> String {
    key_of(kargo_core::target::KotlinTarget::Jvm, set)
}

fn planned(names: &[&str], edges: &[(&str, &str)]) -> Plan {
    let mut graph = graph_of(names);
    for (dependency, dependent) in edges {
        graph.add_dependency(&named(dependency), &named(dependent));
    }
    graph.plan().expect("the graph is acyclic")
}

#[test]
fn an_empty_graph_plans_nothing() {
    let plan = UnitGraph::new().plan().expect("nothing cannot be cyclic");

    assert!(plan.is_empty(), "a build with no units has nothing to dispatch");
    assert_eq!(plan.len(), 0);
    assert!(UnitGraph::default().plan().expect("the same").units().is_empty());
}

#[test]
fn a_single_unit_is_its_own_plan_and_waits_for_nothing() {
    let plan = planned(&["main"], &[]);

    assert_eq!(order(&plan), vec!["main".to_string()]);
    assert!(
        plan.after(0).is_empty(),
        "the queue dispatches a unit as soon as nothing is ahead of it"
    );
}

#[test]
fn a_dependency_is_ordered_before_its_dependent_and_recorded_as_a_wait() {
    let plan = planned(&["main", "ksp"], &[("ksp", "main")]);

    assert_eq!(
        order(&plan),
        vec!["ksp".to_string(), "main".to_string()],
        "code generation has to run before the compilation that consumes it"
    );
    assert_eq!(
        plan.after(1),
        [0],
        "the order alone would let the queue start both at once: {:?}",
        plan.after(1)
    );
}

#[test]
fn the_real_build_pipeline_orders_generation_then_main_then_test() {
    let plan = planned(
        &["test", "main", "kapt", "ksp"],
        &[("ksp", "main"), ("kapt", "main"), ("main", "test")],
    );

    let ordered = order(&plan);
    let at = |name: &str| {
        ordered
            .iter()
            .position(|n| n == name)
            .unwrap_or_else(|| panic!("{name} is in the order: {ordered:?}"))
    };
    assert!(at("ksp") < at("main"), "{ordered:?}");
    assert!(at("kapt") < at("main"), "{ordered:?}");
    assert!(
        at("main") < at("test"),
        "tests compile against main's output: {ordered:?}"
    );
}

#[test]
fn independent_units_keep_the_order_they_were_added() {
    let plan = planned(&["jvm", "js", "native"], &[]);

    assert_eq!(
        order(&plan),
        vec!["jvm".to_string(), "js".to_string(), "native".to_string()],
        "units with no edges between them all have to be built, and the jar is packaged from \
         the order they come out in"
    );
    assert!(
        (0..plan.len()).all(|at| plan.after(at).is_empty()),
        "nothing orders them, so the queue may run all three at once"
    );
}

#[test]
fn a_unit_waits_for_every_set_above_it_and_not_for_its_siblings() {
    // One grouping can name two source sets that sit beside each other, each
    // under the same root.
    let plan = planned(
        &["commonMain", "asideMain", "jvmMain"],
        &[("commonMain", "asideMain"), ("commonMain", "jvmMain")],
    );

    assert!(plan.after(0).is_empty(), "the root compiles against nothing of its own");
    assert_eq!(plan.after(1), [0]);
    assert_eq!(
        plan.after(2),
        [0],
        "jvmMain does not depend on asideMain, so waiting for it would serialise a build that \
         could overlap the two: {:?}",
        plan.after(2)
    );
}

#[test]
fn the_same_dependency_declared_twice_is_one_wait() {
    let plan = planned(
        &["commonMain", "jvmMain"],
        &[("commonMain", "jvmMain"), ("commonMain", "jvmMain")],
    );

    assert_eq!(
        plan.after(1),
        [0],
        "a transitive ancestor is reported twice by the source-set chain, and counting it twice \
         would leave the unit waiting for a dependency that already finished: {:?}",
        plan.after(1)
    );
}

#[test]
fn a_dependency_on_an_unknown_unit_is_ignored() {
    // A source set can sit above one that holds no sources, which is no unit to
    // wait for; declaring the edge must not panic or drop the unit that exists.
    let plan = planned(&["main"], &[("never-added", "main"), ("main", "also-never-added")]);

    assert_eq!(order(&plan), vec!["main".to_string()]);
    assert!(plan.after(0).is_empty());
}

#[test]
fn the_planned_units_carry_their_own_configuration() {
    let mut graph = UnitGraph::new();
    let mut ksp = unit("ksp", PathBuf::from("/out/ksp"));
    ksp.compiler_args = vec!["-Xallow-no-source-files".into()];
    graph.add_unit(ksp);

    let plan = graph.plan().expect("one unit cannot be cyclic");

    assert_eq!(
        plan.units().first().map(|u| u.compiler_args.as_slice()),
        Some(["-Xallow-no-source-files".to_string()].as_slice()),
        "the plan hands back the units themselves, not just their names"
    );
}

/// A build covering two targets compiles `commonMain` for each of them, to
/// that target's own output. One node per source set would fold the two into
/// one and wire every platform unit behind whichever was added first, so a
/// JVM unit would wait for an iOS compile it cannot read the output of.
/// Planning reorders the units, so a caller that paired each one with something
/// as it added them reads the pairing back by place rather than by looking the
/// unit up again -- which for a build covering several targets is what decides
/// the tree a unit is compiled into.
#[test]
fn a_planned_unit_remembers_where_it_was_added() {
    let plan = planned(&["jvmMain", "commonMain"], &[("commonMain", "jvmMain")]);

    assert_eq!(
        order(&plan),
        vec!["commonMain".to_string(), "jvmMain".to_string()],
        "the edge reversed the order they were added in"
    );
    assert_eq!(plan.added_at(0), 1, "commonMain was added second");
    assert_eq!(plan.added_at(1), 0, "and jvmMain first");
}

#[test]
fn each_target_gets_its_own_common_unit_and_waits_only_for_that_one() {
    let for_target = |target: kargo_core::target::KotlinTarget, set: &str| {
        let mut built = unit(set, PathBuf::from("/out").join(target.kebab_name()).join(set));
        built.target = target;
        built
    };
    let jvm = kargo_core::target::KotlinTarget::Jvm;
    let android = kargo_core::target::KotlinTarget::Android;

    let mut graph = UnitGraph::new();
    for (target, set) in [
        (jvm, "commonMain"),
        (jvm, "jvmMain"),
        (android, "commonMain"),
        (android, "androidMain"),
    ] {
        graph.add_unit(for_target(target, set));
    }
    graph.add_dependency(&key_of(jvm, "commonMain"), &key_of(jvm, "jvmMain"));
    graph.add_dependency(&key_of(android, "commonMain"), &key_of(android, "androidMain"));

    let plan = graph.plan().expect("two chains side by side are acyclic");

    assert_eq!(plan.len(), 4, "neither target's commonMain stands in for the other's");
    let waits_of = |set: &str, target: kargo_core::target::KotlinTarget| {
        let at = plan
            .units()
            .iter()
            .position(|unit| unit.name == set && unit.target == target)
            .unwrap_or_else(|| panic!("{set} is in the plan for {target}"));
        plan.after(at)
            .iter()
            .map(|&waited| {
                let unit = &plan.units()[waited];
                format!("{}:{}", unit.target.kebab_name(), unit.name)
            })
            .collect::<Vec<_>>()
    };

    assert_eq!(
        waits_of("jvmMain", jvm),
        vec!["jvm:commonMain".to_string()],
        "the JVM platform unit compiles against the JVM classes commonMain produced, and has          nothing to read from an Android compile"
    );
    assert_eq!(
        waits_of("androidMain", android),
        vec!["android:commonMain".to_string()],
        "and the same the other way round, which is what lets the two chains run at once"
    );
}

#[test]
fn two_units_that_depend_on_each_other_are_named_rather_than_dropped() {
    let mut graph = graph_of(&["commonMain", "jvmMain"]);
    graph.add_dependency(&named("commonMain"), &named("jvmMain"));
    graph.add_dependency(&named("jvmMain"), &named("commonMain"));

    let err = graph.plan().expect_err("there is no order to compile the two in");

    let report = format!("{err:?}");
    assert!(
        report.contains("commonMain") && report.contains("jvmMain"),
        "a topological walk silently drops a cycle's units, so the build compiled neither and \
         said nothing about why: {report}"
    );
}

#[test]
fn a_unit_that_depends_on_itself_is_reported_too() {
    let mut graph = graph_of(&["main"]);
    graph.add_dependency(&named("main"), &named("main"));

    let err = graph.plan().expect_err("a unit cannot wait for itself");

    assert!(
        format!("{err:?}").contains("main"),
        "the one unit in the cycle is the only clue to the `depends-on` that caused it: {err:?}"
    );
}

#[test]
fn a_cycle_is_reported_even_when_other_units_could_have_been_compiled() {
    let mut graph = graph_of(&["standalone", "alphaMain", "betaMain"]);
    graph.add_dependency(&named("alphaMain"), &named("betaMain"));
    graph.add_dependency(&named("betaMain"), &named("alphaMain"));

    let err = graph
        .plan()
        .expect_err("the plan is refused whole, before anything is dispatched");

    let report = format!("{err:?}");
    assert!(
        report.contains("alphaMain") && report.contains("betaMain"),
        "compiling what happens to be orderable and failing later would waste the compile: \
         {report}"
    );
    assert!(
        !report.contains("standalone"),
        "naming a unit outside the cycle sends the reader to the wrong source set: {report}"
    );
}

#[test]
fn a_graph_assembled_from_ancestors_orders_the_chain() {
    let units: Vec<_> = ["commonMain", "jvmMain", "jvmApiMain"]
        .iter()
        .map(|name| unit(name, PathBuf::from("/out").join(name)))
        .collect();
    let above = |unit: &kargo_compiler::unit::CompilationUnit| match unit.name.as_str() {
        "jvmMain" => vec![named("commonMain")],
        "jvmApiMain" => vec![named("commonMain"), named("jvmMain")],
        _ => vec![],
    };

    let plan = UnitGraph::of(units, above).plan().expect("the chain is acyclic");

    assert_eq!(
        order(&plan),
        vec![
            "commonMain".to_string(),
            "jvmMain".to_string(),
            "jvmApiMain".to_string()
        ],
        "a unit compiles against its ancestors' output, so it cannot start before they are \
         written"
    );
    assert_eq!(
        plan.after(2),
        [0, 1],
        "the transitive ancestor is a wait too: {:?}",
        plan.after(2)
    );
}
