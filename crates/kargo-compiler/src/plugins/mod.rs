//! Kotlin compiler plugin management: KSP and KAPT annotation processing.
//!
//! Supports two KSP modes:
//!
//! - **KSP1** (versions like `2.2.21-2.0.5`): Runs as a `kotlinc` compiler
//!   plugin via `-Xplugin`. The `symbol-processing-cmdline` JAR is fetched
//!   from Maven Central and loaded as part of a KSP-only compilation pass
//!   that generates sources before the main build.
//!
//! - **KSP2** (versions `2.3.0`+): Runs as a standalone pre-build step via
//!   `java -cp ... KSPJvmMain`. The `symbol-processing-aa` and runtime
//!   dependencies are fetched from GitHub Releases and Maven Central.
//!   KSP2 processes sources and outputs generated `.kt` files that the
//!   main `kotlinc` compilation then picks up.

pub mod kapt;
pub mod ksp;

pub use kapt::*;
pub use ksp::*;

use std::path::{Path, PathBuf};

use kargo_core::dependency::Dependency;
use kargo_core::manifest::Manifest;
use kargo_maven::cache::LocalCache;
use kargo_maven::repository::Repository;
use kargo_util::errors::Integrity;
use kargo_util::ui;

/// Shared context for annotation processing invocations (KSP2, KSP1, KAPT).
#[derive(Clone, Copy)]
pub struct ApContext<'a> {
    /// Every processor the manifest declares, of either kind. A pass filters
    /// this to its own.
    pub processors: &'a [ProcessorInfo],
    /// Where a declared processor's JAR is looked up.
    pub cache: &'a LocalCache,
    /// The sources the processors see.
    pub sources: &'a [PathBuf],
    /// The project's own dependencies, which a processor often reads types
    /// from.
    pub library_jars: &'a [PathBuf],
    /// JARs from this pass's own scope, `[ksp]` or `[kapt]`. Decides which
    /// processors the pass runs.
    pub processor_scope_jars: &'a [PathBuf],
    /// JARs from every processor scope. Classes load from all of them, because
    /// a coordinate carries only one scope in the lockfile.
    pub all_processor_jars: &'a [PathBuf],
    /// The Kotlin distribution, whose `lib/` supplies the stdlib a processor
    /// written in Kotlin needs.
    pub kotlin_home: &'a Path,
    /// The JDK the pass runs on.
    pub jdk_home: &'a Path,
    /// The project root, which processors are told so generated code can
    /// refer to paths relative to it.
    pub project_dir: &'a Path,
    /// Where the pass writes, under which each tool takes its own directory.
    pub generated_dir: &'a Path,
}

/// A detected annotation processor.
#[derive(Debug, Clone)]
pub struct ProcessorInfo {
    /// The key the manifest declared it under.
    pub name: String,
    /// Maven group id.
    pub group: String,
    /// Maven artifact id.
    pub artifact: String,
    /// The version to fetch.
    pub version: String,
    /// Which tool runs it, which decides the whole shape of the pass.
    pub kind: ProcessorKind,
}

/// Which annotation processing tool runs a processor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessorKind {
    /// Kotlin Symbol Processing, declared under `[ksp]`.
    Ksp,
    /// The Kotlin annotation processor, declared under `[kapt]`.
    Kapt,
}

/// Detect KSP and KAPT processors from the manifest.
pub fn detect_processors(manifest: &Manifest, _cache: &LocalCache) -> Vec<ProcessorInfo> {
    let mut processors = Vec::new();

    for (name, dep) in &manifest.ksp {
        if let Some(info) = parse_processor(name, dep, ProcessorKind::Ksp) {
            processors.push(info);
        }
    }

    for (name, dep) in &manifest.kapt {
        if let Some(info) = parse_processor(name, dep, ProcessorKind::Kapt) {
            processors.push(info);
        }
    }

    processors
}

fn parse_processor(name: &str, dep: &Dependency, kind: ProcessorKind) -> Option<ProcessorInfo> {
    match dep {
        Dependency::Short(coord) => {
            let parts: Vec<&str> = coord.split(':').collect();
            if parts.len() < 3 {
                return None;
            }
            Some(ProcessorInfo {
                name: name.to_string(),
                group: parts[0].to_string(),
                artifact: parts[1].to_string(),
                version: parts[2].to_string(),
                kind,
            })
        }
        Dependency::Detailed(d) => Some(ProcessorInfo {
            name: name.to_string(),
            group: d.group.clone(),
            artifact: d.artifact.clone(),
            version: d.version.clone(),
            kind,
        }),
        Dependency::Catalog(_) => None,
    }
}

/// Download a single Maven JAR if not already cached.
///
/// Searches `repos` in order, the way POM and artifact fetching does. It used
/// to go straight to a hardcoded Maven Central, so a project configured
/// against a mirror or an authenticated internal repository resolved and built
/// but could not fetch its tool jars -- the JUnit launcher, the KSP jars, a
/// compiler plugin -- and failed naming a URL the manifest never mentions.
///
/// # Errors
///
/// As [`provision_maven_jar`], which this passes no expected digest: the jars
/// it fetches -- the KSP toolchain, a compiler plugin -- are in no lockfile, so
/// there is nothing recorded for them to disagree with.
pub async fn ensure_maven_jar(
    cache: &LocalCache,
    repos: &[Repository],
    coord: (&str, &str, &str),
) -> miette::Result<Option<PathBuf>> {
    Ok(provision_maven_jar(cache, repos, coord, None)
        .await?
        .map(|jar| jar.path))
}

/// A tool jar in the cache, and where this call learned it came from.
#[derive(Debug, Clone)]
pub struct Provisioned {
    /// Where the jar is on disk.
    pub path: PathBuf,
    /// The repository that served it, and `None` when the cache already held
    /// it: nothing was downloaded, so nothing was learned, and an inferred
    /// provenance is worse than none.
    pub source: Option<String>,
}

/// [`ensure_maven_jar`], reporting which repository served the jar.
///
/// Split out for the lockfile's sake: a tool jar is recorded with the `tool`
/// scope, and `source` is one of the two fields that recording it exists to
/// fill in.
///
/// `expected` is the digest the project already records for this jar, which
/// the bytes are checked against before they reach the cache. An empty string
/// is no digest, the way a lockfile's own readers take it.
///
/// # Errors
///
/// `Integrity::Served` if every repository that has the jar served something
/// other than `expected`, `KargoError::RateLimited` if they were all throttling,
/// `KargoError::Network` if they failed in any other mixture of ways, or
/// `KargoError::Io` if the jar arrived but cannot be cached. A jar no
/// repository has is `Ok(None)` and a warning.
pub async fn provision_maven_jar(
    cache: &LocalCache,
    repos: &[Repository],
    coord: (&str, &str, &str),
    expected: Option<&str>,
) -> miette::Result<Option<Provisioned>> {
    let (group, artifact, version) = coord;
    let expected = expected.filter(|digest| !digest.is_empty());
    if let Some(path) = cache.get_jar(group, artifact, version, None) {
        return Ok(Some(Provisioned { path, source: None }));
    }

    let client = kargo_maven::download::build_client()?;
    let label = format!("{artifact}:{version}");
    let mut served = Vec::new();
    let mut refused = Vec::new();

    for repo in repos {
        let url = repo.jar_url(group, artifact, version, None);
        match kargo_maven::download::artifact(&client, repo, &url, &label).await {
            Ok(Some(data)) => {
                // The repository's own sidecar, which says these are the bytes
                // it meant to serve. Unconditional, the way the artifact path
                // has always had it: a tool jar reaching the store is one every
                // later command takes by path without hashing.
                if let Err(why) = kargo_maven::checksum::verify(&client, repo, &url, &data).await {
                    refused.push((repo.name.clone(), why));
                    continue;
                }

                // And then against what the project records, which the sidecar
                // cannot answer for: the repository publishes both.
                let digest = kargo_util::hash::sha256_bytes(&data);
                if expected.is_some_and(|locked| locked != digest) {
                    served.push(format!("{}: served {digest}", repo.name));
                    continue;
                }

                return Ok(Some(Provisioned {
                    path: cache.put_jar(group, artifact, version, None, &data)?,
                    source: Some(repo.url.clone()),
                }));
            }
            Ok(None) => {}
            Err(why) => refused.push((repo.name.clone(), why)),
        }
    }

    if !served.is_empty() {
        return Err(Integrity::Served {
            message: format!(
                "No repository served the {group}:{artifact}:{version} that Kargo.lock records.\n  \
                 expected: {}\n  \
                 served:   {}",
                expected.unwrap_or_default(),
                served.join("; ")
            ),
        }
        .into());
    }

    if !refused.is_empty() {
        return Err(kargo_maven::download::nothing_served(
            &format!("the {group}:{artifact}:{version} tool jar"),
            refused,
        ));
    }

    ui::status_warn("Warning", &format!("JAR not found: {group}:{artifact}:{version}"));
    Ok(None)
}

/// Fetch processor JARs from the project's repositories if not already cached.
///
/// # Errors
///
/// As [`provision_maven_jar`], for the first processor whose jar cannot be
/// fetched.
pub async fn ensure_processor_jars(
    processors: &[ProcessorInfo],
    cache: &LocalCache,
    repos: &[Repository],
) -> miette::Result<()> {
    for proc in processors {
        if cache
            .get_jar(&proc.group, &proc.artifact, &proc.version, None)
            .is_some()
        {
            continue;
        }
        ensure_maven_jar(cache, repos, (&proc.group, &proc.artifact, &proc.version)).await?;
    }
    Ok(())
}
