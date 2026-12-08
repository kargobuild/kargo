//! Repeat visits: which version answers, and how wide a scope. A child module
//! so that it still sees `Walk`'s private fields.

use kargo_maven::pom::{Dependency, Pom};

use crate::conflict::Conflict;

use super::super::broader_scope;
use super::super::request::{Override, QueueEntry, Request};
use super::Walk;

// One release, or `kotlin-reflect` loads a stdlib class that is not there.
// Not `org.jetbrains.kotlinx`, which is released on its own schedule.
const KOTLIN_RELEASE_GROUP: &str = "org.jetbrains.kotlin";

fn resolve_hard_pin(declared: &str) -> String {
    crate::version::Range::parse(declared)
        .and_then(|range| range.pinned().map(ToString::to_string))
        .unwrap_or_else(|| declared.to_string())
}

impl Walk<'_> {
    pub(super) fn already_nearer(&mut self, entry: &QueueEntry, key: &str) -> bool {
        let Some((chosen, chosen_depth)) = self.resolved.get(key) else {
            return false;
        };
        if *chosen_depth > entry.depth {
            return false;
        }

        if *chosen != entry.version {
            self.conflicts.add(Conflict {
                group: entry.group.clone(),
                artifact: entry.artifact.clone(),
                requested: entry.version.clone(),
                resolved: chosen.clone(),
                reason: format!("nearest wins (depth {} vs {})", chosen_depth, entry.depth),
            });
        }
        true
    }

    // Distance decides the version; breadth decides the scope and the targets.
    // An artifact a compile path needs must not stay off the compile
    // classpath, and one a second platform needs must not be recorded for only
    // the first. The subtree inherits both, so either widening replays it.
    pub(super) fn widen(&mut self, entry: &QueueEntry, key: &str) {
        let Some(node) = self.graph.find(key) else {
            return;
        };
        let broader = broader_scope(&self.graph.node(node).scope, &entry.scope);
        let reached_more = self.also_reached_for(entry, node);
        if broader.is_none() && !reached_more {
            return;
        }

        if let Some(broader) = broader.clone() {
            self.graph.set_scope(node, broader);
        }
        self.link(entry, node);

        let settled = QueueEntry {
            group: entry.group.clone(),
            artifact: entry.artifact.clone(),
            version: self.graph.node(node).version.clone(),
            scope: broader.unwrap_or_else(|| self.graph.node(node).scope.clone()),
            depth: entry.depth,
            parent_key: entry.parent_key.clone(),
            exclusions: entry.exclusions.clone(),
            targets: entry.targets.clone(),
            selection: entry.selection.clone(),
            hops: entry.hops,
        };
        let contribution = self
            .poms
            .get(&settled.coord_key())
            .map(|pom| self.children(&settled, pom, key));

        if let Some(contribution) = contribution {
            // The replay can reach what the first path excluded, so its
            // rewrites are not always ones `visit` has already recorded.
            for overridden in contribution.overridden {
                self.record_override(&overridden);
            }
            for child in contribution.entries {
                self.queue.push_back(child);
            }
        }
    }

    pub(super) fn version_for(&self, dep: &Dependency, pom: &Pom) -> Option<Request> {
        let declared = dep.version.clone().or_else(|| {
            pom.managed_version(&dep.group_id, &dep.artifact_id)
                .map(ToString::to_string)
        })?;
        if declared.is_empty() {
            return None;
        }
        let declared = resolve_hard_pin(&declared);

        let dep_key = format!("{}:{}", dep.group_id, dep.artifact_id);
        let (resolved, overridden) = self.answer(&dep_key, &dep.group_id, &declared);

        Some(Request {
            group: dep.group_id.clone(),
            artifact: dep.artifact_id.clone(),
            declared,
            resolved,
            overridden,
        })
    }

    // The manifest, then `package.kotlin`, then the lockfile. Alignment goes
    // ahead of the lockfile because a pin from before it recorded the split
    // versions, and honouring that would reproduce the crash.
    pub(super) fn answer(&self, dep_key: &str, group: &str, declared: &str) -> (String, Override) {
        if self.direct_keys.contains(dep_key) {
            return (declared.to_string(), Override::None);
        }
        if group == KOTLIN_RELEASE_GROUP && declared != self.kotlin {
            return (self.kotlin.clone(), Override::KotlinRelease);
        }
        match self.locked.get(dep_key) {
            Some(pinned) => (pinned.clone(), Override::Lockfile),
            None => (declared.to_string(), Override::None),
        }
    }
}
