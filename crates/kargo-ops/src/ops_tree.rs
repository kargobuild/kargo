//! Operation: display the dependency tree.

use std::collections::BTreeMap;
use std::path::Path;

use kargo_core::manifest::Manifest;
use kargo_maven::cache::LocalCache;
use kargo_maven::download;
use kargo_maven::pom::effective::Source;
use kargo_maven::pom::Pom;
use kargo_resolver::resolver::{self, ResolutionResult, ResolvedArtifact};
use kargo_util::ui;

/// Options for `kargo tree`.
#[derive(Default)]
pub struct TreeOptions {
    /// Maximum tree depth to display.
    pub depth: Option<usize>,
    /// Show inverted tree for a specific dependency.
    pub why: Option<String>,
    /// Show only duplicated dependencies.
    pub duplicates: bool,
    /// Show version conflicts.
    pub conflicts: bool,
    /// Show licenses from POM metadata.
    pub licenses: bool,
    /// Show inverted tree (dependents instead of dependencies).
    pub inverted: bool,
}

/// What is known about each resolved artifact's license, keyed by
/// `group:artifact:version`. [`licenses`] is what fills it.
pub type Licenses = BTreeMap<String, Licensing>;

/// What is known about one artifact's license.
///
/// An artifact that declares no license and one whose POM could not be read
/// print differently on purpose: the first is an answer a compliance review
/// can act on, the second is a hole in the data that looked identical to one
/// until this was split.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Licensing {
    /// The license name the POM declares.
    Declared(String),
    /// The POM was read and names no license.
    Undeclared,
    /// No POM could be read for the artifact, so nothing is known either way.
    Unreadable,
}

impl Licensing {
    fn label(&self) -> &str {
        match self {
            Self::Declared(name) => name,
            Self::Undeclared => "none declared",
            Self::Unreadable => "unknown (no POM)",
        }
    }
}

/// What `kargo tree` has decided to print, before it reaches the terminal.
///
/// Resolution needs a network and a populated cache; choosing a mode and
/// rendering it needs neither. Keeping them apart is what lets [`render`] be
/// tested against a hand-built [`ResolutionResult`].
#[derive(Debug, PartialEq, Eq)]
pub enum TreeOutput {
    /// Pipeable lines, one per `ui::data` call.
    Data(Vec<String>),
    /// An informational status line.
    Info {
        /// The left-hand label, e.g. `Conflicts`.
        label: &'static str,
        /// What there is to say, e.g. `none`.
        message: String,
    },
    /// A warning status line.
    Warn {
        /// The left-hand label, e.g. `Not found`.
        label: &'static str,
        /// What went wrong, naming what was asked for.
        message: String,
    },
}

/// Pick the output for a resolved graph and the requested mode.
///
/// The modes are mutually exclusive and checked in the order the flags are
/// documented, so passing two of them shows the first rather than both.
///
/// `found` is what [`licenses`] looked up, and is read only by `--licenses`.
pub fn render(result: &ResolutionResult, found: &Licenses, opts: &TreeOptions) -> TreeOutput {
    if let Some(ref target) = opts.why {
        return why(result, target);
    }
    if opts.conflicts {
        return conflicts(result);
    }
    if opts.licenses {
        return license_lines(result, found);
    }
    if opts.duplicates {
        return duplicates(result);
    }
    if opts.inverted {
        return inverted(result);
    }

    TreeOutput::Data(vec![result.graph.print_tree(opts.depth).trim_end().to_string()])
}

// `--why <target>`: the chain from the root to one artifact, indented. A target
// that is not in the graph is a warning rather than an error -- the graph
// resolved fine, the question just has no answer.
fn why(result: &ResolutionResult, target: &str) -> TreeOutput {
    let Some(path) = result.graph.find_path(target) else {
        return TreeOutput::Warn {
            label: "Not found",
            message: format!("`{target}` is not in the graph"),
        };
    };

    let mut lines = vec![format!("Path to {target}:")];
    lines.extend(
        path.iter()
            .enumerate()
            .map(|(depth, node)| format!("{}{node}", "  ".repeat(depth))),
    );
    TreeOutput::Data(lines)
}

fn conflicts(result: &ResolutionResult) -> TreeOutput {
    if result.conflicts.is_empty() {
        return TreeOutput::Info {
            label: "Conflicts",
            message: "none".to_string(),
        };
    }

    // Pre-rendered multi-line block: trimmed so `data` supplies the single
    // trailing newline rather than doubling it.
    TreeOutput::Data(vec![result.conflicts.to_string().trim_end().to_string()])
}

/// Every resolved artifact's license, read out of its effective POM.
///
/// The artifact's own POM file is not enough: a project declares its license
/// once, at the top of its parent chain, so reading one file answers
/// "unknown" for a third of a real graph -- every netty, httpcomponents and
/// slf4j artifact among them. Resolution has already cached the chain, so in
/// all but the case of a POM that could not be fetched at all this is a read
/// from the cache.
pub async fn licenses(result: &ResolutionResult, source: &Source<'_>) -> Licenses {
    let mut found = Licenses::new();
    for artifact in &result.artifacts {
        let pom = source
            .lineage(&artifact.group, &artifact.artifact, &artifact.version)
            .await
            .ok()
            .flatten();
        found.insert(coordinate(artifact), pom.map_or(Licensing::Unreadable, declared));
    }
    found
}

// A `<license>` carrying only a url names nothing printable, so a POM whose
// entries are all like that reads as undeclared rather than as a blank name.
fn declared(pom: Pom) -> Licensing {
    pom.licenses
        .iter()
        .find_map(|license| license.name.clone())
        .map_or(Licensing::Undeclared, Licensing::Declared)
}

// `--licenses`: one line per artifact. An artifact missing from the index reads
// as unreadable rather than being left out, since a missing line looks like a
// missing dependency.
fn license_lines(result: &ResolutionResult, found: &Licenses) -> TreeOutput {
    TreeOutput::Data(
        result
            .artifacts
            .iter()
            .map(|artifact| {
                let key = coordinate(artifact);
                let licensing = found.get(&key).unwrap_or(&Licensing::Unreadable);
                format!("{key} — {}", licensing.label())
            })
            .collect(),
    )
}

// `group:artifact:version`, which is how `Licenses` is keyed.
fn coordinate(artifact: &ResolvedArtifact) -> String {
    format!("{}:{}:{}", artifact.group, artifact.artifact, artifact.version)
}

fn duplicates(result: &ResolutionResult) -> TreeOutput {
    let mut lines: Vec<String> = result
        .version_requests
        .iter()
        .filter(|(_, versions)| versions.len() > 1)
        .map(|(key, versions)| {
            let resolved = result
                .graph
                .find(key)
                .map(|idx| result.graph.node(idx).version.as_str())
                .unwrap_or("?");
            let mut requested: Vec<&str> = versions.iter().map(String::as_str).collect();
            requested.sort_unstable();
            format!("{key} (resolved {resolved}) — requested: {}", requested.join(", "))
        })
        .collect();

    // A map iteration order is not stable across runs, so sort the lines
    // rather than leaving the report in whatever order hashing produced.
    lines.sort();

    if lines.is_empty() {
        return TreeOutput::Info {
            label: "Duplicates",
            message: "none".to_string(),
        };
    }
    TreeOutput::Data(lines)
}

fn inverted(result: &ResolutionResult) -> TreeOutput {
    let tree = result.graph.print_full_inverted_tree();
    if tree.is_empty() {
        return TreeOutput::Info {
            label: "Dependencies",
            message: "none".to_string(),
        };
    }

    TreeOutput::Data(vec![tree.trim_end().to_string()])
}

fn emit(output: TreeOutput) {
    match output {
        TreeOutput::Data(lines) => {
            for line in lines {
                ui::data(&line);
            }
        }
        TreeOutput::Info { label, message } => ui::status_info(label, &message),
        TreeOutput::Warn { label, message } => ui::status_warn(label, &message),
    }
}

/// Display the dependency tree for the project.
///
/// # Errors
///
/// `KargoError::Manifest` if the manifest cannot be read, and whatever
/// resolution reports. A `--why` target that is not in the graph is a warning,
/// not an error.
pub async fn tree(project_root: &Path, opts: &TreeOptions) -> miette::Result<()> {
    let manifest_path = project_root.join("Kargo.toml");
    let manifest = Manifest::from_path(&manifest_path)?;
    let repos = resolver::build_repos(&manifest);
    let cache = LocalCache::shared(project_root);

    let existing_lock = crate::read_lockfile(project_root)?;

    let sp = ui::spinner("Resolving dependencies...");
    let client = download::build_client()?;
    let result = resolver::resolve(&resolver::Request {
        manifest: &manifest,
        repos: &repos,
        cache: &cache,
        lockfile: existing_lock.as_ref(),
        pin_versions: true,
        client: &client,
    })
    .await?;
    sp.finish_and_clear();

    let found = if opts.licenses {
        licenses(&result, &Source::new(&client, &repos, &cache)).await
    } else {
        Licenses::new()
    };
    emit(render(&result, &found, opts));

    Ok(())
}
