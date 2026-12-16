//! The dependency graph: node identity, tree rendering, path finding and the inverted tree.

use kargo_core::dependency::JAR_PACKAGING;
use kargo_resolver::graph::{DepEdge, Graph, ResolvedNode};

fn make_node(group: &str, artifact: &str, version: &str) -> ResolvedNode {
    ResolvedNode {
        pom_fallback: false,
        group: group.to_string(),
        artifact: artifact.to_string(),
        version: version.to_string(),
        scope: "compile".to_string(),
        packaging: JAR_PACKAGING.to_string(),
        targets: vec![],
        selection: Vec::new(),
    }
}

/// Aliases for the helper above, plus the two shapes the tests below reuse.
fn node(group: &str, artifact: &str, version: &str) -> ResolvedNode {
    make_node(group, artifact, version)
}

fn edge() -> DepEdge {
    DepEdge {
        scope: "compile".to_string(),
        optional: false,
    }
}

/// `app` -> `mid` -> `leaf`, rooted at `app`.
fn chain() -> Graph {
    let mut graph = Graph::new();
    let root = graph.add_node(node("com.example", "app", "1.0.0"));
    graph.set_root(root);
    let mid = graph.add_node(node("com.example", "mid", "2.0.0"));
    let leaf = graph.add_node(node("com.example", "leaf", "3.0.0"));
    graph.add_edge(root, mid, edge());
    graph.add_edge(mid, leaf, edge());
    graph
}

#[test]
fn add_and_find() {
    let mut g = Graph::new();
    let node = make_node("org.example", "lib", "1.0");
    let idx = g.add_node(node.clone());
    assert_eq!(g.find("org.example:lib"), Some(idx));
    assert_eq!(g.node(idx).version, "1.0");
}

#[test]
fn duplicate_add_returns_same_index() {
    let mut g = Graph::new();
    let idx1 = g.add_node(make_node("org.example", "lib", "1.0"));
    let idx2 = g.add_node(make_node("org.example", "lib", "1.0"));
    assert_eq!(idx1, idx2);
}

#[test]
fn tree_printing() {
    let mut g = Graph::new();
    let root = g.add_node(make_node("com.example", "app", "1.0"));
    g.set_root(root);

    let a = g.add_node(make_node("org.a", "a", "1.0"));
    let b = g.add_node(make_node("org.b", "b", "2.0"));
    let c = g.add_node(make_node("org.c", "c", "3.0"));

    g.add_edge(
        root,
        a,
        DepEdge {
            scope: "compile".into(),
            optional: false,
        },
    );
    g.add_edge(
        root,
        b,
        DepEdge {
            scope: "compile".into(),
            optional: false,
        },
    );
    g.add_edge(
        a,
        c,
        DepEdge {
            scope: "compile".into(),
            optional: false,
        },
    );

    let tree = g.print_tree(None);
    assert!(tree.contains("com.example:app:1.0"));
    assert!(tree.contains("org.a:a:1.0"));
    assert!(tree.contains("org.b:b:2.0"));
    assert!(tree.contains("org.c:c:3.0"));
}

#[test]
fn tree_groups_by_scope() {
    let mut g = Graph::new();
    let root = g.add_node(make_node("com.example", "app", "1.0"));
    g.set_root(root);

    let a = g.add_node(make_node("org.a", "lib", "1.0"));
    let b = g.add_node(ResolvedNode {
        pom_fallback: false,
        group: "org.b".into(),
        artifact: "test-lib".into(),
        version: "2.0".into(),
        scope: "test".into(),
        packaging: JAR_PACKAGING.to_string(),
        targets: vec![],
        selection: Vec::new(),
    });

    g.add_edge(
        root,
        a,
        DepEdge {
            scope: "compile".into(),
            optional: false,
        },
    );
    g.add_edge(
        root,
        b,
        DepEdge {
            scope: "test".into(),
            optional: false,
        },
    );

    let tree = g.print_tree(None);
    assert!(tree.contains("[dependencies]"));
    assert!(tree.contains("[dev-dependencies]"));
    let dep_pos = tree.find("[dependencies]").unwrap();
    let dev_pos = tree.find("[dev-dependencies]").unwrap();
    assert!(dep_pos < dev_pos);
}

#[test]
fn find_path_exists() {
    let mut g = Graph::new();
    let root = g.add_node(make_node("com.example", "app", "1.0"));
    g.set_root(root);

    let a = g.add_node(make_node("org.a", "a", "1.0"));
    let b = g.add_node(make_node("org.b", "b", "1.0"));
    g.add_edge(
        root,
        a,
        DepEdge {
            scope: "compile".into(),
            optional: false,
        },
    );
    g.add_edge(
        a,
        b,
        DepEdge {
            scope: "compile".into(),
            optional: false,
        },
    );

    let path = g.find_path("org.b:b").unwrap();
    assert_eq!(path.len(), 3);
    assert_eq!(path[0].artifact, "app");
    assert_eq!(path[1].artifact, "a");
    assert_eq!(path[2].artifact, "b");
}

#[test]
fn find_path_not_found() {
    let mut g = Graph::new();
    let root = g.add_node(make_node("com.example", "app", "1.0"));
    g.set_root(root);
    assert!(g.find_path("org.missing:lib").is_none());
}

#[test]
fn inverted_tree() {
    let mut g = Graph::new();
    let root = g.add_node(make_node("com.example", "app", "1.0"));
    g.set_root(root);
    let a = g.add_node(make_node("org.a", "a", "1.0"));
    let b = g.add_node(make_node("org.b", "b", "1.0"));
    g.add_edge(
        root,
        a,
        DepEdge {
            scope: "compile".into(),
            optional: false,
        },
    );
    g.add_edge(
        a,
        b,
        DepEdge {
            scope: "compile".into(),
            optional: false,
        },
    );

    let inv = g.print_inverted_tree("org.b:b");
    assert!(inv.contains("org.b:b:1.0"));
    assert!(inv.contains("org.a:a:1.0"));
    assert!(inv.contains("com.example:app:1.0"));
}

#[test]
fn inverted_tree_partial_key() {
    let mut g = Graph::new();
    let root = g.add_node(make_node("com.example", "app", "1.0"));
    g.set_root(root);
    let a = g.add_node(make_node("org.a", "a", "1.0"));
    g.add_edge(
        root,
        a,
        DepEdge {
            scope: "compile".into(),
            optional: false,
        },
    );

    let inv = g.print_inverted_tree("a");
    assert!(inv.contains("org.a:a:1.0"));
    assert!(inv.contains("com.example:app:1.0"));
}

#[test]
fn find_path_partial_key() {
    let mut g = Graph::new();
    let root = g.add_node(make_node("com.example", "app", "1.0"));
    g.set_root(root);
    let a = g.add_node(make_node("org.a", "my-lib", "1.0"));
    g.add_edge(
        root,
        a,
        DepEdge {
            scope: "compile".into(),
            optional: false,
        },
    );

    let path = g.find_path("my-lib").unwrap();
    assert_eq!(path.len(), 2);
    assert_eq!(path[1].artifact, "my-lib");
}

#[test]
fn len_excludes_the_root() {
    let mut graph = Graph::new();
    let root = graph.add_node(node("com.example", "app", "1.0.0"));
    graph.set_root(root);

    assert_eq!(
        graph.len(),
        0,
        "the root is the project itself, not one of its dependencies"
    );
    assert!(graph.is_empty(), "a project with no dependencies is empty");

    graph.add_node(node("com.example", "lib", "1.0.0"));

    assert_eq!(graph.len(), 1);
    assert!(!graph.is_empty());
}

#[test]
fn len_counts_every_node_when_there_is_no_root() {
    let mut graph = Graph::new();
    graph.add_node(node("com.example", "a", "1.0.0"));
    graph.add_node(node("com.example", "b", "1.0.0"));

    assert_eq!(graph.len(), 2, "with no root set there is nothing to exclude");
    assert!(!graph.is_empty());
}

#[test]
fn a_default_graph_is_empty() {
    let graph = Graph::default();

    assert_eq!(graph.len(), 0);
    assert!(graph.is_empty());
    assert_eq!(
        graph.print_tree(None),
        "",
        "there is nothing to print, and a stray header would break piping"
    );
}

#[test]
fn printing_a_tree_with_no_root_produces_nothing() {
    let mut graph = Graph::new();
    graph.add_node(node("com.example", "orphan", "1.0.0"));

    assert_eq!(graph.print_tree(None), "", "without a root there is no tree to walk");
}

#[test]
fn a_depth_limit_caps_descent_below_the_direct_dependencies() {
    let graph = chain();

    let one = graph.print_tree(Some(1));
    assert!(
        one.contains("com.example:mid:2.0.0") && !one.contains("leaf"),
        "depth 1 is the direct dependencies: {one}"
    );

    let two = graph.print_tree(Some(2));
    assert!(
        two.contains("com.example:leaf:3.0.0"),
        "depth 2 reaches one level further: {two}"
    );
}

#[test]
fn a_depth_of_zero_still_shows_the_direct_dependencies() {
    // A subtree node is printed before the limit is tested, so 0 and 1 give
    // the same tree. Worth pinning rather than leaving to chance: `--depth 0`
    // is a plausible thing to type, and it does not mean "nothing".
    let graph = chain();

    assert_eq!(graph.print_tree(Some(0)), graph.print_tree(Some(1)));
}

#[test]
fn a_cycle_does_not_make_tree_printing_diverge() {
    let mut graph = Graph::new();
    let root = graph.add_node(node("com.example", "app", "1.0.0"));
    graph.set_root(root);
    let a = graph.add_node(node("com.example", "a", "1.0.0"));
    let b = graph.add_node(node("com.example", "b", "1.0.0"));
    graph.add_edge(root, a, edge());
    graph.add_edge(a, b, edge());
    // Maven graphs do contain cycles, and the printer tracks visited nodes.
    graph.add_edge(b, a, edge());

    let out = graph.print_tree(None);

    assert!(out.contains("com.example:a:1.0.0"), "got: {out}");
    assert!(out.contains("com.example:b:1.0.0"), "got: {out}");
}

#[test]
fn the_full_inverted_tree_lists_each_node_with_its_dependents() {
    let graph = chain();

    let out = graph.print_full_inverted_tree();

    assert!(
        out.contains("com.example:leaf:3.0.0"),
        "a leaf is a heading in an inverted tree: {out}"
    );
    assert!(
        out.contains("└── com.example:mid:2.0.0"),
        "and what depends on it is listed beneath: {out}"
    );
}

#[test]
fn the_full_inverted_tree_is_ordered_by_coordinate() {
    let mut graph = Graph::new();
    let root = graph.add_node(node("com.example", "app", "1.0.0"));
    graph.set_root(root);
    for name in ["zeta", "alpha", "mid"] {
        let idx = graph.add_node(node("com.example", name, "1.0.0"));
        graph.add_edge(root, idx, edge());
    }

    let out = graph.print_full_inverted_tree();
    let headings: Vec<&str> = out.lines().filter(|l| l.starts_with("com.example:")).collect();

    let mut sorted = headings.clone();
    sorted.sort();
    assert_eq!(
        headings, sorted,
        "petgraph's node order is an implementation detail, so the report sorts: {out}"
    );
}

#[test]
fn the_full_inverted_tree_shows_several_dependents_of_one_node() {
    let mut graph = Graph::new();
    let root = graph.add_node(node("com.example", "app", "1.0.0"));
    graph.set_root(root);
    let shared = graph.add_node(node("com.example", "shared", "1.0.0"));
    let first = graph.add_node(node("com.example", "first", "1.0.0"));
    let second = graph.add_node(node("com.example", "second", "1.0.0"));
    graph.add_edge(root, first, edge());
    graph.add_edge(root, second, edge());
    graph.add_edge(first, shared, edge());
    graph.add_edge(second, shared, edge());

    let out = graph.print_full_inverted_tree();

    assert!(
        out.contains("├── ") && out.contains("└── "),
        "two dependents need a branch connector and a final one: {out}"
    );
}

#[test]
fn the_full_inverted_tree_skips_a_node_nothing_depends_on() {
    let mut graph = Graph::new();
    let root = graph.add_node(node("com.example", "app", "1.0.0"));
    graph.set_root(root);
    graph.add_node(node("com.example", "unreferenced", "1.0.0"));

    assert_eq!(
        graph.print_full_inverted_tree(),
        "",
        "a node with no dependents has an empty chain, and an empty heading is noise"
    );
}

#[test]
fn the_full_inverted_tree_of_a_rootless_graph_is_empty() {
    let mut graph = Graph::new();
    let a = graph.add_node(node("com.example", "a", "1.0.0"));
    let b = graph.add_node(node("com.example", "b", "1.0.0"));
    graph.add_edge(a, b, edge());

    assert_eq!(graph.print_full_inverted_tree(), "");
}

#[test]
fn find_path_returns_the_whole_chain_from_the_root() {
    let graph = chain();

    let path = graph.find_path("com.example:leaf").expect("the leaf is reachable");

    assert_eq!(
        path.iter().map(|n| n.artifact.as_str()).collect::<Vec<_>>(),
        ["app", "mid", "leaf"],
        "`--why` is only useful if it shows every hop"
    );
}

#[test]
fn find_path_without_a_root_finds_nothing() {
    let mut graph = Graph::new();
    graph.add_node(node("com.example", "orphan", "1.0.0"));

    assert!(
        graph.find_path("com.example:orphan").is_none(),
        "a path has to start somewhere"
    );
}

#[test]
fn find_path_through_a_cycle_terminates() {
    let mut graph = Graph::new();
    let root = graph.add_node(node("com.example", "app", "1.0.0"));
    graph.set_root(root);
    let a = graph.add_node(node("com.example", "a", "1.0.0"));
    let b = graph.add_node(node("com.example", "b", "1.0.0"));
    graph.add_edge(root, a, edge());
    graph.add_edge(a, b, edge());
    graph.add_edge(b, a, edge());

    assert!(
        graph.find_path("com.example:b").is_some(),
        "the search tracks visited nodes rather than looping"
    );
    assert!(graph.find_path("com.example:absent").is_none());
}

#[test]
fn a_chain_renders_one_branch_per_level() {
    let tree = chain().print_tree(None);

    assert_eq!(
        tree,
        "com.example:app:1.0.0\n\
         └── com.example:mid:2.0.0\n\
         \x20   └── com.example:leaf:3.0.0\n",
        "the glyphs and the four-space continuation are the rendering, so they are pinned here"
    );
}

#[test]
fn a_node_with_a_sibling_below_it_keeps_the_vertical_line() {
    let mut graph = chain();
    let root = graph.find("com.example:app").expect("the chain is rooted at app");
    let other = graph.add_node(node("com.example", "other", "4.0.0"));
    graph.add_edge(root, other, edge());

    let tree = graph.print_tree(None);

    assert_eq!(
        tree,
        "com.example:app:1.0.0\n\
         ├── com.example:other:4.0.0\n\
         └── com.example:mid:2.0.0\n\
         \x20   └── com.example:leaf:3.0.0\n",
        "a child that is not the last keeps `|` under it so its own children stay attached"
    );
}
