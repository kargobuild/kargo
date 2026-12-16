//! `kargo tree` mode selection and rendering.
//!
//! `render` is the whole decision tree of the command minus resolution, so
//! these build a `ResolutionResult` by hand rather than reaching the network.
//! The licenses it prints are looked up before rendering, and against a real
//! repository, in `ops_tree_licenses`.

use std::collections::{HashMap, HashSet};

use kargo_ops::ops_tree::{render, Licenses, Licensing, TreeOptions, TreeOutput};
use kargo_resolver::conflict;
use kargo_resolver::graph::{DepEdge, Graph, ResolvedNode};
use kargo_resolver::resolver::{ResolutionResult, ResolvedArtifact};

fn node(group: &str, artifact: &str, version: &str) -> ResolvedNode {
    ResolvedNode {
        pom_fallback: false,
        group: group.into(),
        artifact: artifact.into(),
        version: version.into(),
        needs: Vec::new(),
        packaging: kargo_core::dependency::JAR_PACKAGING.to_string(),
        targets: vec![],
        selection: Vec::new(),
    }
}

fn compile_edge() -> DepEdge {
    DepEdge {
        scope: "compile".into(),
        optional: false,
    }
}

/// A root with one direct dependency, which in turn depends on `leaf`.
fn chain_graph() -> Graph {
    let mut graph = Graph::new();
    let root = graph.add_node(node("com.example", "app", "1.0.0"));
    graph.set_root(root);
    let mid = graph.add_node(node("com.example", "mid", "2.0.0"));
    let leaf = graph.add_node(node("com.example", "leaf", "3.0.0"));
    graph.add_edge(root, mid, compile_edge());
    graph.add_edge(mid, leaf, compile_edge());
    graph
}

fn result(graph: Graph) -> ResolutionResult {
    ResolutionResult {
        graph,
        conflicts: conflict::Report::default(),
        artifacts: vec![],
        version_requests: HashMap::new(),
    }
}

fn artifact(group: &str, name: &str, version: &str) -> ResolvedArtifact {
    ResolvedArtifact {
        pom_fallback: false,
        group: group.into(),
        artifact: name.into(),
        version: version.into(),
        scope: kargo_core::lockfile::Scopes::default(),
        packaging: kargo_core::dependency::JAR_PACKAGING.to_string(),
        source: "central".into(),
        checksum: None,
        dependencies: vec![],
        targets: vec![],
        selection: Vec::new(),
    }
}

/// What every mode but `--licenses` is rendered against: nothing was looked
/// up, because nothing asked for it.
fn nothing_found() -> Licenses {
    Licenses::new()
}

/// One artifact's licensing, keyed the way [`render`] looks it up.
fn found(coordinate: &str, licensing: Licensing) -> Licenses {
    Licenses::from([(coordinate.to_string(), licensing)])
}

fn data_lines(output: TreeOutput) -> Vec<String> {
    match output {
        TreeOutput::Data(lines) => lines,
        other => panic!("expected pipeable data, got {other:?}"),
    }
}

#[test]
fn the_default_mode_prints_the_tree_as_one_block() {
    let lines = data_lines(render(
        &result(chain_graph()),
        &nothing_found(),
        &TreeOptions::default(),
    ));

    assert_eq!(
        lines.len(),
        1,
        "the tree is pre-rendered, so it reaches `ui::data` as a single call"
    );
    assert!(
        lines[0].contains("com.example:mid:2.0.0") && lines[0].contains("com.example:leaf:3.0.0"),
        "the whole graph should be in the block, got: {}",
        lines[0]
    );
    assert!(
        !lines[0].ends_with('\n'),
        "the block is trimmed so `ui::data` supplies the only trailing newline"
    );
}

#[test]
fn depth_limits_how_far_the_tree_descends() {
    let shallow = data_lines(render(
        &result(chain_graph()),
        &nothing_found(),
        &TreeOptions {
            depth: Some(1),
            ..TreeOptions::default()
        },
    ));

    assert!(
        shallow[0].contains("com.example:mid:2.0.0"),
        "depth 1 still shows direct dependencies, got: {}",
        shallow[0]
    );
    assert!(
        !shallow[0].contains("leaf"),
        "depth 1 must not reach the transitive leaf, got: {}",
        shallow[0]
    );
}

#[test]
fn why_indents_each_step_of_the_path() {
    let lines = data_lines(render(
        &result(chain_graph()),
        &nothing_found(),
        &TreeOptions {
            why: Some("com.example:leaf".to_string()),
            ..TreeOptions::default()
        },
    ));

    assert_eq!(lines[0], "Path to com.example:leaf:");
    assert_eq!(
        &lines[1..],
        [
            "com.example:app:1.0.0".to_string(),
            "  com.example:mid:2.0.0".to_string(),
            "    com.example:leaf:3.0.0".to_string(),
        ],
        "each step is indented one level deeper so the chain is readable"
    );
}

#[test]
fn why_warns_when_the_target_is_not_in_the_graph() {
    let output = render(
        &result(chain_graph()),
        &nothing_found(),
        &TreeOptions {
            why: Some("com.example:absent".to_string()),
            ..TreeOptions::default()
        },
    );

    match output {
        TreeOutput::Warn { label, message } => {
            assert_eq!(label, "Not found");
            assert!(
                message.contains("com.example:absent"),
                "the warning should name what was asked for, got: {message}"
            );
        }
        other => panic!("a missing target is a warning, not output: {other:?}"),
    }
}

#[test]
fn why_takes_precedence_over_the_other_modes() {
    let lines = data_lines(render(
        &result(chain_graph()),
        &nothing_found(),
        &TreeOptions {
            why: Some("com.example:mid".to_string()),
            conflicts: true,
            duplicates: true,
            inverted: true,
            licenses: true,
            depth: Some(1),
        },
    ));

    assert_eq!(
        lines[0], "Path to com.example:mid:",
        "the modes are exclusive, and --why is checked first"
    );
}

#[test]
fn conflicts_reports_none_as_a_status_line() {
    let output = render(
        &result(chain_graph()),
        &nothing_found(),
        &TreeOptions {
            conflicts: true,
            ..TreeOptions::default()
        },
    );

    assert_eq!(
        output,
        TreeOutput::Info {
            label: "Conflicts",
            message: "none".to_string()
        },
        "an empty report is a status line, not an empty pipeable block"
    );
}

#[test]
fn conflicts_renders_the_report_as_one_block() {
    let mut res = result(chain_graph());
    res.conflicts.add(conflict::Conflict {
        group: "com.example".into(),
        artifact: "mid".into(),
        requested: "1.0.0".into(),
        resolved: "2.0.0".into(),
        reason: "nearest wins".into(),
    });

    let lines = data_lines(render(
        &res,
        &nothing_found(),
        &TreeOptions {
            conflicts: true,
            ..TreeOptions::default()
        },
    ));

    assert_eq!(lines.len(), 1, "the report is already formatted");
    assert!(
        lines[0].contains("mid"),
        "the conflicting artifact should appear, got: {}",
        lines[0]
    );
    assert!(!lines[0].ends_with('\n'), "the block is trimmed");
}

#[test]
fn licenses_prints_the_name_that_was_looked_up() {
    let mut res = result(Graph::new());
    res.artifacts = vec![artifact("com.example", "licensed", "1.0.0")];

    let lines = data_lines(render(
        &res,
        &found(
            "com.example:licensed:1.0.0",
            Licensing::Declared("Apache-2.0".to_string()),
        ),
        &TreeOptions {
            licenses: true,
            ..TreeOptions::default()
        },
    ));

    assert_eq!(lines, ["com.example:licensed:1.0.0 — Apache-2.0".to_string()]);
}

#[test]
fn a_declared_license_and_a_missing_pom_read_differently() {
    let mut res = result(Graph::new());
    res.artifacts = vec![
        artifact("com.example", "undeclared", "1.0.0"),
        artifact("com.example", "unreadable", "1.0.0"),
    ];
    let mut index = found("com.example:undeclared:1.0.0", Licensing::Undeclared);
    index.insert("com.example:unreadable:1.0.0".to_string(), Licensing::Unreadable);

    let lines = data_lines(render(
        &res,
        &index,
        &TreeOptions {
            licenses: true,
            ..TreeOptions::default()
        },
    ));

    assert_eq!(
        lines,
        [
            "com.example:undeclared:1.0.0 — none declared".to_string(),
            "com.example:unreadable:1.0.0 — unknown (no POM)".to_string(),
        ],
        "a compliance review can act on an artifact that declares nothing; a POM          that could not be read is a hole in the data, and one word for both hid          every inherited license behind it"
    );
}

#[test]
fn an_artifact_nothing_was_found_for_is_still_listed() {
    let mut res = result(Graph::new());
    res.artifacts = vec![artifact("com.example", "absent", "1.0.0")];

    let lines = data_lines(render(
        &res,
        &nothing_found(),
        &TreeOptions {
            licenses: true,
            ..TreeOptions::default()
        },
    ));

    assert_eq!(
        lines,
        ["com.example:absent:1.0.0 — unknown (no POM)".to_string()],
        "a missing row looks like a missing dependency"
    );
}

#[test]
fn licenses_on_a_resolution_with_no_artifacts_prints_nothing() {
    let lines = data_lines(render(
        &result(Graph::new()),
        &nothing_found(),
        &TreeOptions {
            licenses: true,
            ..TreeOptions::default()
        },
    ));

    assert!(lines.is_empty());
}

#[test]
fn duplicates_lists_every_requested_version_against_the_resolved_one() {
    let mut res = result(chain_graph());
    res.version_requests.insert(
        "com.example:mid".to_string(),
        HashSet::from(["1.0.0".to_string(), "2.0.0".to_string()]),
    );

    let lines = data_lines(render(
        &res,
        &nothing_found(),
        &TreeOptions {
            duplicates: true,
            ..TreeOptions::default()
        },
    ));

    assert_eq!(
        lines,
        ["com.example:mid (resolved 2.0.0) — requested: 1.0.0, 2.0.0".to_string()],
        "the requested versions are sorted so the line is stable across runs"
    );
}

#[test]
fn duplicates_skips_artifacts_requested_at_a_single_version() {
    let mut res = result(chain_graph());
    res.version_requests
        .insert("com.example:mid".to_string(), HashSet::from(["2.0.0".to_string()]));

    let output = render(
        &res,
        &nothing_found(),
        &TreeOptions {
            duplicates: true,
            ..TreeOptions::default()
        },
    );

    assert_eq!(
        output,
        TreeOutput::Info {
            label: "Duplicates",
            message: "none".to_string()
        },
        "one requested version is not a duplicate"
    );
}

#[test]
fn duplicates_marks_a_version_missing_from_the_graph() {
    let mut res = result(Graph::new());
    res.version_requests.insert(
        "com.example:ghost".to_string(),
        HashSet::from(["1.0.0".to_string(), "2.0.0".to_string()]),
    );

    let lines = data_lines(render(
        &res,
        &nothing_found(),
        &TreeOptions {
            duplicates: true,
            ..TreeOptions::default()
        },
    ));

    assert_eq!(
        lines,
        ["com.example:ghost (resolved ?) — requested: 1.0.0, 2.0.0".to_string()],
        "a request with no resolved node still has to be reported"
    );
}

#[test]
fn duplicates_output_is_ordered_regardless_of_map_iteration() {
    let mut res = result(Graph::new());
    for key in ["com.example:zeta", "com.example:alpha", "com.example:mid"] {
        res.version_requests.insert(
            key.to_string(),
            HashSet::from(["1.0.0".to_string(), "2.0.0".to_string()]),
        );
    }

    let lines = data_lines(render(
        &res,
        &nothing_found(),
        &TreeOptions {
            duplicates: true,
            ..TreeOptions::default()
        },
    ));

    let mut sorted = lines.clone();
    sorted.sort();
    assert_eq!(
        lines, sorted,
        "version_requests is a HashMap, so the lines must be sorted before printing"
    );
}

#[test]
fn inverted_renders_the_dependents_tree() {
    let lines = data_lines(render(
        &result(chain_graph()),
        &nothing_found(),
        &TreeOptions {
            inverted: true,
            ..TreeOptions::default()
        },
    ));

    assert_eq!(lines.len(), 1, "the inverted tree is one pre-rendered block");
    assert!(
        lines[0].contains("leaf"),
        "the leaves are the roots of an inverted tree, got: {}",
        lines[0]
    );
}

#[test]
fn inverted_on_an_empty_graph_reports_no_dependencies() {
    let output = render(
        &result(Graph::new()),
        &nothing_found(),
        &TreeOptions {
            inverted: true,
            ..TreeOptions::default()
        },
    );

    assert_eq!(
        output,
        TreeOutput::Info {
            label: "Dependencies",
            message: "none".to_string()
        }
    );
}

#[test]
fn conflicts_outranks_licenses_duplicates_and_inverted() {
    let output = render(
        &result(chain_graph()),
        &nothing_found(),
        &TreeOptions {
            conflicts: true,
            licenses: true,
            duplicates: true,
            inverted: true,
            ..TreeOptions::default()
        },
    );

    assert_eq!(
        output,
        TreeOutput::Info {
            label: "Conflicts",
            message: "none".to_string()
        }
    );
}

#[test]
fn licenses_outranks_duplicates_and_inverted() {
    let mut res = result(chain_graph());
    res.artifacts = vec![artifact("com.example", "mid", "2.0.0")];

    let lines = data_lines(render(
        &res,
        &found("com.example:mid:2.0.0", Licensing::Declared("MIT".to_string())),
        &TreeOptions {
            licenses: true,
            duplicates: true,
            inverted: true,
            ..TreeOptions::default()
        },
    ));

    assert_eq!(lines, ["com.example:mid:2.0.0 — MIT".to_string()]);
}
