//! Variant-aware placement: which coordinate a dependency resolves to for
//! each target it serves.
//!
//! A module that publishes its own files resolves where it was asked for. A
//! multiplatform one publishes a variant per platform pointing at a coordinate
//! of its own, so one dependency becomes one placement per platform -- which
//! is what lets `io.ktor:ktor-client-core` mean the JVM jar in a JVM build and
//! the iOS klib in an iOS build.

use std::collections::BTreeMap;

use kargo_core::lockfile::Selection;
use kargo_core::target::KotlinTarget;
use kargo_maven::module::{Criteria, Module};

use super::super::request::{QueueEntry, Request};
use super::super::reuse::Placed;
use super::Walk;

// Only so a module whose variants point back at it cannot spin.
const MAX_REDIRECTS: usize = 4;

/// One coordinate a dependency's targets resolve to.
pub(super) struct Placement {
    /// Maven group id of the coordinate holding the artifact.
    pub group: String,
    /// Maven artifact id of it.
    pub artifact: String,
    /// Its version, which a redirect may state differently.
    pub version: String,
    /// The targets that land here.
    pub targets: Vec<KotlinTarget>,
    /// The variant each of those targets chose, by target name.
    pub variants: BTreeMap<String, String>,
}

/// Where each of `asked`'s targets resolves its module to, grouped by
/// coordinate.
///
/// An empty result means the module has nothing to say: it publishes no
/// library variant under its own coordinate, as a BOM and a documentation-only
/// module do, and resolves from its POM like anything else.
///
/// # Errors
///
/// `KargoError::NoVariant` when the module publishes libraries but one of the
/// targets can consume none of them.
pub(super) fn placements(module: &Module, asked: &QueueEntry) -> miette::Result<Vec<Placement>> {
    let mut found: BTreeMap<(String, String, String), Placement> = BTreeMap::new();
    let coordinate = asked.coord_key();

    for &target in &asked.targets {
        let Some(variant) = Criteria::for_target(target).choose(module, &coordinate)? else {
            return Ok(Vec::new());
        };
        // Not `module.component`: a per-platform publication names the root
        // module it belongs to rather than itself.
        let (group, artifact, version) = match variant.available_at.as_ref() {
            Some(at) => (at.group.clone(), at.module.clone(), at.version.clone()),
            None => (asked.group.clone(), asked.artifact.clone(), asked.version.clone()),
        };

        let placement = found
            .entry((group.clone(), artifact.clone(), version.clone()))
            .or_insert_with(|| Placement {
                group,
                artifact,
                version,
                targets: Vec::new(),
                variants: BTreeMap::new(),
            });
        placement.targets.push(target);
        placement.variants.insert(target.to_string(), variant.name.clone());
    }

    Ok(found.into_values().collect())
}

// `None` when the record answers for none of `wanted`.
fn replaying(placed: &Placed, wanted: &[KotlinTarget]) -> Option<Placement> {
    let targets: Vec<KotlinTarget> = wanted
        .iter()
        .copied()
        .filter(|&target| placed.chose(target).is_some())
        .collect();
    if targets.is_empty() {
        return None;
    }

    Some(Placement {
        group: placed.group.clone(),
        artifact: placed.artifact.clone(),
        version: placed.version.clone(),
        variants: targets
            .iter()
            .filter_map(|&target| Some((target.to_string(), placed.chose(target)?.to_string())))
            .collect(),
        targets,
    })
}

fn staying(entry: &QueueEntry, targets: Vec<KotlinTarget>, recorded: Option<&Placed>) -> Placement {
    let variants = targets
        .iter()
        .filter_map(|&target| Some((target.to_string(), recorded?.chose(target)?.to_string())))
        .collect();
    Placement {
        group: entry.group.clone(),
        artifact: entry.artifact.clone(),
        version: entry.version.clone(),
        targets,
        variants,
    }
}

impl Placement {
    fn coord_key(&self) -> String {
        format!("{}:{}:{}", self.group, self.artifact, self.version)
    }

    /// Whether this placement is the coordinate that was already asked for.
    pub(super) fn is_at(&self, entry: &QueueEntry) -> bool {
        (&self.group, &self.artifact, &self.version) == (&entry.group, &entry.artifact, &entry.version)
    }

    /// The request this placement becomes, carrying over everything the
    /// original inherited.
    ///
    /// The parent, scope, depth and exclusions all come across: a redirect is
    /// not another level of the graph but the same dependency under the
    /// coordinate it was published at, so nearest-wins must still measure it
    /// from where it was declared.
    pub(super) fn entry(&self, from: &QueueEntry) -> QueueEntry {
        QueueEntry {
            group: self.group.clone(),
            artifact: self.artifact.clone(),
            version: self.version.clone(),
            scope: from.scope.clone(),
            depth: from.depth,
            parent_key: from.parent_key.clone(),
            exclusions: from.exclusions.clone(),
            targets: self.targets.clone(),
            selection: Some(Selection {
                // Omitted where it is this coordinate, which answers for itself.
                from: Some(from.declared_at()).filter(|declared| declared != &self.coord_key()),
                variants: self.variants.clone(),
            }),
            hops: from.hops + 1,
        }
    }
}

impl Walk<'_> {
    // `None`: every target this entry served resolves elsewhere, and has been
    // requeued there.
    pub(super) fn placed(&mut self, entry: QueueEntry) -> Option<QueueEntry> {
        let found = match self.modules.get(&entry.coord_key()) {
            Some(module) => placements(module, &entry),
            None => Ok(self.replayed(&entry)),
        };
        let placements = match found {
            Ok(placements) => placements,
            Err(e) => {
                self.failure = Some(e);
                return None;
            }
        };
        if placements.is_empty() {
            return Some(entry);
        }
        // Accepting the coordinate here instead would put whatever the chain
        // last pointed at into the graph without ever asking whether this
        // target can consume it. Absent or unusable metadata is the POM
        // fallback; a chain this long is a broken publication, and a hand-edited
        // lockfile whose records point in a circle is the same shape.
        if entry.hops >= MAX_REDIRECTS {
            self.failure = Some(
                kargo_util::errors::KargoError::VariantRedirects {
                    coordinate: entry.coord_key(),
                    limit: MAX_REDIRECTS,
                }
                .into(),
            );
            return None;
        }

        self.spread(entry, placements)
    }

    fn spread(&mut self, entry: QueueEntry, placements: Vec<Placement>) -> Option<QueueEntry> {
        let mut stays = None;
        for placement in placements {
            if placement.is_at(&entry) {
                stays = Some(placement);
                continue;
            }
            let mut redirected = placement.entry(&entry);
            if self.direct_keys.contains(&entry.key()) {
                self.direct_keys.insert(redirected.key());
            }
            self.mediate(&mut redirected);
            self.queue.push_front(redirected);
        }

        stays.map(|placement| entry.staying_at(placement.targets, placement.variants))
    }

    // Metadata that cannot be reached is not evidence that a dependency stopped
    // being multiplatform. `Kargo.lock` recorded which coordinate each of the
    // declaration's targets resolved to, so an outage replays those rather than
    // resolving the POM's own coordinate and overwriting the record with it.
    //
    // Keyed on the declaration rather than this entry's own coordinate: a
    // chain's intermediate hop is not what the file recorded a placement for,
    // and resolving it from its POM would strand the declaration half way.
    fn replayed(&self, entry: &QueueEntry) -> Vec<Placement> {
        let Some(recorded) = self.placements.get(&entry.declared_at()) else {
            return Vec::new();
        };

        let mut wanted = entry.targets.clone();
        let mut placements = Vec::new();
        for placed in recorded.iter().filter(|placed| !placed.is_at(&entry.coord_key())) {
            let Some(placement) = replaying(placed, &wanted) else {
                continue;
            };
            wanted.retain(|target| !placement.targets.contains(target));
            placements.push(placement);
        }

        // Not one to requeue -- it is a variant chosen here -- but the targets
        // it names still hold the choice the file recorded for them.
        let here = recorded.iter().find(|placed| placed.is_at(&entry.coord_key()));
        if placements.is_empty() && here.is_none() {
            return Vec::new();
        }

        tracing::debug!(
            "{} has no reachable module metadata; replaying the placements Kargo.lock recorded",
            entry.coord_key()
        );
        // A target with nothing recorded is one the declaration did not serve
        // when the file was written, and the POM's own coordinate is all that
        // is left to answer it -- for that target, not for the declaration,
        // whose other platforms were recorded and still hold.
        if !wanted.is_empty() {
            placements.push(staying(entry, wanted, here));
        }
        placements
    }

    // A redirect names a coordinate of its own, so what `Kargo.lock` pinned for
    // it and the Kotlin release everything aligns to both still have a say --
    // the same say they would have had if a POM had named it.
    fn mediate(&mut self, redirected: &mut QueueEntry) {
        let key = redirected.key();
        let (resolved, overridden) = self.answer(&key, &redirected.group, &redirected.version);
        if resolved == redirected.version {
            return;
        }

        let request = Request {
            group: redirected.group.clone(),
            artifact: redirected.artifact.clone(),
            declared: redirected.version.clone(),
            resolved: resolved.clone(),
            overridden,
        };
        redirected.version = resolved;
        self.record_override(&request);
    }

    // Whether this path needs the placed node for anything it was not already
    // recorded as covering.
    pub(super) fn also_reached_for(&mut self, entry: &QueueEntry, node: petgraph::graph::NodeIndex) -> bool {
        let reach = crate::graph::Reach {
            need: kargo_core::lockfile::Need {
                scope: entry.scope.clone(),
                targets: entry.targets.iter().map(ToString::to_string).collect(),
            },
            targets: self.narrowed_targets(entry),
            selection: entry.selection.clone(),
            pom_fallback: self.fell_back_to_the_pom(entry),
        };
        self.graph.merge_reach(node, reach)
    }

    // Empty means every target, which is what the lockfile omits the field
    // for. Which targets, not how many: a processor is resolved for the JVM
    // whatever the project builds for, so counting would record an
    // Android-only project's processor as the Android target's.
    pub(super) fn narrowed_targets(&self, entry: &QueueEntry) -> Vec<String> {
        if self.targets.iter().all(|target| entry.targets.contains(target)) {
            return Vec::new();
        }
        entry.targets.iter().map(ToString::to_string).collect()
    }
}
