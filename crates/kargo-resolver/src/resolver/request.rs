//! What one POM dependency contributes to the walk.
//!
//! The queue entry a dependency becomes, the two versions a request carries --
//! what was asked for and what resolution answered -- and the reading of a
//! single `<dependency>` element: its scope, its exclusions, and whether it
//! survives the ones it inherited.

use std::collections::HashSet;

use kargo_core::lockfile::Selection;
use kargo_core::target::KotlinTarget;
use kargo_maven::pom::{Dependency, Pom};

/// One coordinate waiting to be resolved, with the context it inherited.
pub(super) struct QueueEntry {
    pub group: String,
    pub artifact: String,
    pub version: String,
    pub scope: String,
    pub depth: usize,
    pub parent_key: Option<String>,
    pub exclusions: HashSet<String>,
    /// The targets this coordinate is being resolved for. Narrows when a
    /// multiplatform dependency sends them to different platform artifacts.
    pub targets: Vec<KotlinTarget>,
    /// What variant selection decided, where it is what named this
    /// coordinate.
    pub selection: Option<Selection>,
    /// How many redirects led here, which is what bounds a module pointing at
    /// a module pointing back.
    pub hops: usize,
}

/// Why the version about to be visited is not the one the POM asked for.
///
/// Carried rather than inferred from `declared != resolved`: there are now two
/// reasons a request is answered differently, and `kargo tree --conflicts`
/// has to say which, since one is reproducibility and the other is a
/// correctness rule the user did not ask for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Override {
    /// Nothing overrode it; the POM's version stands.
    None,
    /// `Kargo.lock` answered, so the build stays reproducible.
    Lockfile,
    /// Aligned to `package.kotlin`, because the Kotlin artifacts ship as one
    /// release and crash when split.
    KotlinRelease,
}

impl Override {
    /// The `reason` a conflict report prints for this override.
    pub fn reason(self) -> &'static str {
        match self {
            Self::None => "",
            Self::Lockfile => "pinned by Kargo.lock",
            Self::KotlinRelease => "aligned to package.kotlin",
        }
    }
}

/// One dependency request, as the POM asked for it and as resolution answered.
#[derive(Debug, Clone)]
pub(super) struct Request {
    pub group: String,
    pub artifact: String,
    /// The version the POM asked for, before anything else had a say.
    pub declared: String,
    /// The version that will actually be visited.
    pub resolved: String,
    /// What changed it, if anything did.
    pub overridden: Override,
}

impl Request {
    pub fn key(&self) -> String {
        format!("{}:{}", self.group, self.artifact)
    }

    /// Whether this request is worth reporting as a disagreement.
    pub fn was_overridden(&self) -> bool {
        self.overridden != Override::None && self.declared != self.resolved
    }
}

/// What one POM adds to the walk.
#[derive(Default)]
pub(super) struct Contribution {
    /// The dependencies to visit.
    pub entries: Vec<QueueEntry>,
    /// The requests something answered differently, which are worth reporting.
    pub overridden: Vec<Request>,
}

impl QueueEntry {
    /// `group:artifact`, which is what "the same dependency" means here --
    /// version is what the walk is deciding.
    pub fn key(&self) -> String {
        format!("{}:{}", self.group, self.artifact)
    }

    pub fn coord_key(&self) -> String {
        format!("{}:{}:{}", self.group, self.artifact, self.version)
    }

    /// The coordinate whose declaration this entry answers, across however
    /// many redirects led to it.
    ///
    /// A chain's intermediate coordinate is not what the manifest or a POM
    /// named, so recording it would leave a freshness check unable to
    /// recognise the declaration it came from.
    pub fn declared_at(&self) -> String {
        self.selection
            .as_ref()
            .and_then(|selection| selection.from.clone())
            .unwrap_or_else(|| self.coord_key())
    }

    /// The same request, at the version resolution settled on.
    pub fn at_version(self, version: String) -> Self {
        Self { version, ..self }
    }

    /// The same request, narrowed to the targets a placement kept here, with
    /// the variants they chose at this coordinate.
    ///
    /// Recorded for the placement that stayed as well as for the ones that
    /// redirected: a module whose variant has no `available-at` is selected
    /// where it stands, and a lockfile that says nothing about it cannot be
    /// told from one written while the module's metadata was unreachable.
    ///
    /// A variant already carried wins, because it is the one that chose this
    /// coordinate -- the redirect that led here -- and this one only confirms
    /// where the chain ended.
    pub fn staying_at(self, targets: Vec<KotlinTarget>, chose: std::collections::BTreeMap<String, String>) -> Self {
        let coordinate = self.coord_key();
        let mut narrowed = self.narrowed_to(targets);
        let chosen: Vec<(String, String)> = narrowed
            .targets
            .iter()
            .filter_map(|target| {
                let name = target.to_string();
                Some((name.clone(), chose.get(&name)?.clone()))
            })
            .collect();

        // Nothing chosen and nothing carried records nothing: this is the POM
        // fallback, and a selection naming no variant would read as a choice
        // that was made.
        if chosen.is_empty() && narrowed.selection.is_none() {
            return narrowed;
        }

        let selection = narrowed.selection.get_or_insert_with(|| Selection {
            from: None,
            variants: std::collections::BTreeMap::new(),
        });
        for (target, variant) in chosen {
            selection.variants.entry(target).or_insert(variant);
        }
        if selection.from.as_ref() == Some(&coordinate) {
            selection.from = None;
        }
        narrowed
    }

    /// The same request, serving only the targets that stayed here.
    ///
    /// The variants go with them: a selection recorded for a target that
    /// resolved somewhere else describes a different artifact.
    pub fn narrowed_to(self, targets: Vec<KotlinTarget>) -> Self {
        let selection = self.selection.map(|selection| Selection {
            variants: targets
                .iter()
                .filter_map(|target| {
                    let name = target.to_string();
                    Some((name.clone(), selection.variants.get(&name)?.clone()))
                })
                .collect(),
            ..selection
        });
        Self {
            targets,
            selection,
            ..self
        }
    }
}

/// The scope to treat a POM dependency as having: its own, the one
/// `dependencyManagement` supplies, or `compile`.
///
/// Management carries a scope as often as it carries a version, and reading
/// only the version puts test-only artifacts on the compile classpath: the
/// `netty-*` POMs declare `org.mockito:mockito-core` and
/// `com.google.code.gson:gson` with neither, and `netty-parent` manages both
/// as `test`.
pub(super) fn scope_for(dep: &Dependency, pom: &Pom) -> String {
    dep.scope
        .clone()
        .or_else(|| pom.managed(&dep.group_id, &dep.artifact_id)?.scope.clone())
        .unwrap_or_else(|| "compile".to_string())
}

/// Whether this entry's inherited exclusions cover the dependency, by
/// `group:artifact` or by the whole group.
pub(super) fn excluded(entry: &QueueEntry, dep: &Dependency) -> bool {
    entry
        .exclusions
        .contains(&format!("{}:{}", dep.group_id, dep.artifact_id))
        || entry.exclusions.contains(&dep.group_id)
}

/// Report a dependency left out of the graph for want of a version.
///
/// Dropping it silently is what made a short classpath undebuggable: the build
/// succeeds and the program fails at runtime, arbitrarily far from the POM that
/// could not be resolved.
pub(super) fn warn_dropped(entry: &QueueEntry, dep: &Dependency) {
    kargo_util::ui::status_warn(
        "Warning",
        &format!(
            "no version for {}:{} in {}; leaving it out of the graph",
            dep.group_id,
            dep.artifact_id,
            entry.coord_key()
        ),
    );
}

/// This entry's exclusions plus the ones the dependency declares, which apply
/// to everything below it.
pub(super) fn inherited_exclusions(entry: &QueueEntry, dep: &Dependency) -> HashSet<String> {
    let mut exclusions = entry.exclusions.clone();
    for excl in &dep.exclusions {
        match excl.artifact_id.as_ref() {
            Some(artifact) => exclusions.insert(format!("{}:{artifact}", excl.group_id)),
            None => exclusions.insert(excl.group_id.clone()),
        };
    }
    exclusions
}
