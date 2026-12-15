//! The effective POM: a published POM with its parent chain applied, its
//! properties interpolated and its BOM imports merged.
//!
//! A POM as published is rarely enough to resolve from. Most of the ecosystem
//! declares a dependency's version once, in a parent POM's
//! `<dependencyManagement>` or in an imported BOM, and leaves it off the
//! dependency itself -- so reading a POM alone finds no version and drops the
//! dependency.
//!
//! Assembling it needs the network, which is why this sits here rather than
//! beside [`Pom`](crate::pom::Pom): the parent of a parent is another fetch.

use std::collections::{HashSet, VecDeque};

use reqwest::Client;

use crate::cache::LocalCache;
use crate::pom::Pom;
use crate::repository::Repository;

// Real parent chains are two or three links; the cap is only there so a POM
// whose parent is itself cannot spin.
const MAX_PARENT_DEPTH: usize = 32;

// An import can import further BOMs, so the same bound applies for the same
// reason.
const MAX_IMPORTS: usize = 64;

type Coordinate = (String, String, String);

/// Where POMs come from: the repositories to search, in order, fronted by the
/// local cache.
pub struct Source<'a> {
    client: &'a Client,
    repos: &'a [Repository],
    cache: &'a LocalCache,
}

/// A POM and the repository that served it.
pub struct Served<'a> {
    /// The POM itself.
    pub pom: Pom,
    /// The repository it was fetched from, which is the one a file published
    /// beside it should be read from too: a POM says a `.module` exists, not
    /// which repository is entitled to answer with one.
    ///
    /// `None` when the cache answered. A cached file records no repository,
    /// and the store is machine-wide, so the fetch that put it there may have
    /// been another checkout's.
    pub repository: Option<&'a Repository>,
}

impl<'a> Source<'a> {
    /// Read POMs from `repos`, caching them in `cache`.
    pub fn new(client: &'a Client, repos: &'a [Repository], cache: &'a LocalCache) -> Self {
        Self { client, repos, cache }
    }

    /// Fetch a POM as published, from the first repository that has it.
    ///
    /// `Ok(None)` means no repository had it, which is a miss rather than a
    /// failure: a caller resolving a parent or a BOM carries on without it.
    ///
    /// # Errors
    ///
    /// `KargoError::Network` only when every repository that was asked failed:
    /// one erroring is not the end of the search, since a mirror further down
    /// the list may have the POM. The message names all of them.
    pub async fn raw(&self, group: &str, artifact: &str, version: &str) -> miette::Result<Option<Pom>> {
        Ok(self
            .served_raw(group, artifact, version)
            .await?
            .map(|served| served.pom))
    }

    async fn served_raw(&self, group: &str, artifact: &str, version: &str) -> miette::Result<Option<Served<'a>>> {
        if let Some(pom) = self.cache.get_pom(group, artifact, version) {
            return Ok(Some(Served { pom, repository: None }));
        }

        // A repository that errors is not the end of the search: a mirror two
        // lines down may well have the POM, and aborting here lost it. Only
        // when every repository that was asked failed does the failure become
        // the answer, and then it names all of them.
        let mut failures = Vec::new();
        for repo in self.repos {
            match self.cache.fetch_pom(self.client, repo, group, artifact, version).await {
                Ok(Some(pom)) => {
                    return Ok(Some(Served {
                        pom,
                        repository: Some(repo),
                    }))
                }
                Ok(None) => {}
                Err(e) => failures.push(format!("{}: {e}", repo.name)),
            }
        }

        if !failures.is_empty() {
            return Err(kargo_util::errors::KargoError::Network {
                message: format!(
                    "no repository served {group}:{artifact}:{version} ({})",
                    failures.join("; ")
                ),
            }
            .into());
        }

        Ok(None)
    }

    /// Fetch a POM and make it effective: parent chain applied, properties
    /// interpolated, imported BOMs' managed versions merged in.
    ///
    /// This is what resolution should read; [`Source::raw`] is the file as
    /// published.
    ///
    /// # Errors
    ///
    /// As [`lineage`](Self::lineage).
    pub async fn resolve(&self, group: &str, artifact: &str, version: &str) -> miette::Result<Option<Pom>> {
        Ok(self.served(group, artifact, version).await?.map(|served| served.pom))
    }

    /// As [`resolve`](Self::resolve), naming the repository that served the
    /// POM so a file published beside it is read from the same one.
    ///
    /// # Errors
    ///
    /// As [`resolve`](Self::resolve).
    pub async fn served(&self, group: &str, artifact: &str, version: &str) -> miette::Result<Option<Served<'a>>> {
        let Some(mut served) = self.served_lineage(group, artifact, version).await? else {
            return Ok(None);
        };
        self.merge_imports(&mut served.pom).await?;
        Ok(Some(served))
    }

    /// Fetch a POM with its parent chain applied: the ancestors' properties,
    /// coordinates, licenses and managed versions folded in and the `${...}`
    /// references resolved.
    ///
    /// Interpolation runs once, at the end: a managed version written as
    /// `${netty.version}` in a parent is only resolvable after that parent's
    /// properties have arrived.
    ///
    /// This is the whole of an effective POM except imported BOMs, which can
    /// only affect `dependencyManagement` -- so a caller reading anything else
    /// out of a POM, a license for instance, should ask for this rather than
    /// pay for the imports.
    ///
    /// # Errors
    ///
    /// As [`raw`](Self::raw). A parent no repository has ends the chain with a
    /// warning rather than an error.
    pub async fn lineage(&self, group: &str, artifact: &str, version: &str) -> miette::Result<Option<Pom>> {
        Ok(self
            .served_lineage(group, artifact, version)
            .await?
            .map(|served| served.pom))
    }

    async fn served_lineage(&self, group: &str, artifact: &str, version: &str) -> miette::Result<Option<Served<'a>>> {
        let Some(mut served) = self.served_raw(group, artifact, version).await? else {
            return Ok(None);
        };

        for ancestor in self.ancestors(&served.pom).await? {
            served.pom.apply_parent(&ancestor);
        }
        served.pom.resolve_properties();
        Ok(Some(served))
    }

    // Nearest first, which is the order inheritance has to be applied in for
    // the nearer declaration to win. A link that no repository has ends the
    // chain with a warning rather than failing the resolution: what it would
    // have contributed is missing, and the dependencies that needed it are
    // reported where they are dropped.
    async fn ancestors(&self, pom: &Pom) -> miette::Result<Vec<Pom>> {
        let mut chain = Vec::new();
        let mut next = pom.parent.clone();

        while let Some(parent) = next {
            if chain.len() >= MAX_PARENT_DEPTH {
                tracing::warn!(
                    "parent chain deeper than {MAX_PARENT_DEPTH} POMs at {}:{}; stopping",
                    parent.group_id,
                    parent.artifact_id
                );
                break;
            }
            let Some(ancestor) = self.raw(&parent.group_id, &parent.artifact_id, &parent.version).await? else {
                tracing::warn!(
                    "parent POM {}:{}:{} not found in any repository; \
                     versions it manages will be missing",
                    parent.group_id,
                    parent.artifact_id,
                    parent.version
                );
                break;
            };
            next = ancestor.parent.clone();
            chain.push(ancestor);
        }

        Ok(chain)
    }

    // An import is weaker than what the POM and its ancestors already
    // constrain, and a BOM reached through another BOM is weaker again, so a
    // breadth-first queue with `Pom::absorb_management` gives Maven's
    // precedence without a second pass.
    async fn merge_imports(&self, pom: &mut Pom) -> miette::Result<()> {
        let mut seen: HashSet<Coordinate> = HashSet::new();
        let mut pending: VecDeque<Coordinate> = imports(pom).into_iter().collect();

        while let Some(coordinate) = pending.pop_front() {
            if seen.len() >= MAX_IMPORTS {
                tracing::warn!("more than {MAX_IMPORTS} BOM imports in one POM; stopping");
                break;
            }
            if !seen.insert(coordinate.clone()) {
                continue;
            }

            let (group, artifact, version) = coordinate;
            let Some(bom) = self.lineage(&group, &artifact, &version).await? else {
                tracing::warn!(
                    "imported BOM {group}:{artifact}:{version} not found in any repository; \
                     versions it manages will be missing"
                );
                continue;
            };
            pending.extend(imports(&bom));
            pom.absorb_management(bom.dependency_management.iter().filter(|d| !d.is_bom_import()));
        }

        Ok(())
    }
}

// An import with no version is dropped: there is nothing to fetch, and the POM
// that declared it is the only place that could have said which release.
fn imports(pom: &Pom) -> Vec<Coordinate> {
    pom.bom_imports()
        .iter()
        .filter_map(|d| {
            let version = d.version.as_deref().filter(|v| !v.is_empty())?;
            Some((d.group_id.clone(), d.artifact_id.clone(), version.to_string()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{imports, Pom};
    use crate::pom::Dependency;

    fn managed(group: &str, artifact: &str, version: Option<&str>, scope: Option<&str>) -> Dependency {
        Dependency {
            group_id: group.to_string(),
            artifact_id: artifact.to_string(),
            version: version.map(str::to_string),
            scope: scope.map(str::to_string),
            type_: scope.map(|_| "pom".to_string()),
            ..Dependency::default()
        }
    }

    #[test]
    fn only_import_entries_count_as_imports() {
        let pom = Pom {
            dependency_management: vec![
                managed("com.example", "bom", Some("1.0.0"), Some("import")),
                managed("com.example", "lib", Some("2.0.0"), None),
            ],
            ..Pom::default()
        };

        assert_eq!(
            imports(&pom),
            vec![("com.example".to_string(), "bom".to_string(), "1.0.0".to_string())],
            "a plain managed entry constrains a version; it does not name a POM to fetch"
        );
    }

    #[test]
    fn an_import_without_a_version_is_not_fetchable() {
        let pom = Pom {
            dependency_management: vec![
                managed("com.example", "unversioned", None, Some("import")),
                managed("com.example", "empty", Some(""), Some("import")),
            ],
            ..Pom::default()
        };

        assert!(
            imports(&pom).is_empty(),
            "guessing a BOM's version would import the wrong constraints: {:?}",
            imports(&pom)
        );
    }
}
