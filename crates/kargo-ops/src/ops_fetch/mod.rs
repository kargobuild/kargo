//! Operation: resolve and download all dependencies.
//!
//! `fetch` is the orchestration. [`cached`] decides what is already on disk
//! and still trustworthy, [`fetching`] downloads the rest, [`tools`] acquires
//! the jars Kargo provisions for itself, [`prune`] decides what the cache is
//! allowed to forget, and [`verify`] is the standalone `--verify` pass.

mod cached;
mod fetching;
mod prune;
mod record;
pub(crate) mod tools;
mod verify;

use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};

use kargo_core::lockfile::{Lockfile, ResolvedPackageInfo};
use kargo_core::manifest::Manifest;
use kargo_maven::cache::LocalCache;
use kargo_maven::download;
use kargo_resolver::resolver::{self, ResolutionResult};
use kargo_util::ui;

pub(crate) use cached::contradiction;
pub(crate) use record::previous_sources;
pub use record::resolution_to_lockfile_packages;
pub use verify::verify_checksums;

/// The scope a dev-dependency resolves in, and the one `--skip-dev` leaves
/// out.
///
/// Maven's name for it rather than Kargo's: it is what a POM says, what the
/// resolver propagates, and what `Kargo.lock` has always written.
pub const DEV_SCOPE: &str = "test";

/// Options for `kargo fetch`.
#[derive(Default)]
pub struct FetchOptions {
    /// Report the full counts and name every artifact no repository served.
    pub verbose: bool,
    /// Which of the resolved artifacts to download.
    pub scope: Scope,
}

/// Which of a resolution's artifacts a fetch downloads.
///
/// Resolution itself is never narrowed: the graph is walked whole and the
/// lockfile written whole whichever of these is asked for, so a partial fetch
/// cannot leave a partial lockfile behind.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Scope {
    /// Everything the resolution names.
    #[default]
    All,
    /// Everything but the dev-dependencies: what a build or a release image
    /// needs, and nothing it will not open.
    SkipDev,
    /// Only the dev-dependencies, for the test stage of a layered build whose
    /// earlier layer already holds the rest.
    DevOnly,
}

impl Scope {
    fn wants(self, scope: &str) -> bool {
        let dev = scope == DEV_SCOPE;
        match self {
            Scope::All => true,
            Scope::SkipDev => !dev,
            Scope::DevOnly => dev,
        }
    }
}

/// Fetch all dependencies: resolve, download artifacts to the project cache,
/// and update the lockfile.
///
/// # Errors
///
/// `KargoError::Manifest` if the manifest cannot be read, whatever resolution
/// and the downloads report, and `KargoError::Lockfile` if `Kargo.lock` cannot
/// be written.
pub async fn fetch(project_root: &Path, opts: &FetchOptions) -> miette::Result<()> {
    let started = Instant::now();
    let manifest = Manifest::from_path(&project_root.join("Kargo.toml"))?;
    let repos = resolver::build_repos(&manifest);
    let cache = LocalCache::shared(project_root);
    let existing_lock = crate::load_lockfile(project_root);

    let client = download::build_client()?;
    let result = resolve(
        &resolver::Request {
            manifest: &manifest,
            repos: &repos,
            cache: &cache,
            lockfile: existing_lock.as_ref(),
            pin_versions: true,
            client: &client,
        },
        opts.verbose,
    )
    .await?;

    let baseline = cached::baseline(existing_lock.as_ref(), &project_root.join("Kargo.lock"));
    let (to_download, verified) = selected(&result, &cache, &baseline, opts.scope)?;
    let downloaded = download(
        &fetching::Request {
            artifacts: to_download,
            repos: &repos,
            cache: &cache,
            client: &client,
            expected: baseline.digests(),
        },
        opts.verbose,
    )
    .await?;

    let download_count = downloaded.len() as u32;
    let mut recorded = record::fetched(&result, existing_lock.as_ref(), verified.checksums, downloaded);

    let tools = provision_tools(&tools::Request {
        manifest: &manifest,
        result: &result,
        cache: &cache,
        repos: &repos,
        baseline: baseline.digests(),
        previous: existing_lock.as_ref(),
    })
    .await?;
    recorded.extend(tools.packages);

    let pruned = prune::stale_artifacts(&cache, &manifest, &result);
    Lockfile::generate(recorded, resolver::target_names(&manifest)).write_to(&project_root.join("Kargo.lock"))?;

    report(
        &Summary {
            total: result.artifacts.len(),
            downloaded: download_count,
            up_to_date: verified.up_to_date,
            pruned,
            tools: tools.count,
            elapsed: started.elapsed(),
        },
        opts.verbose,
    );
    Ok(())
}

// Spun while it walks, and conflicts are named only under `-v`.
async fn resolve(request: &resolver::Request<'_>, verbose: bool) -> miette::Result<ResolutionResult> {
    let spinner = ui::spinner("Resolving dependencies...");
    let result = resolver::resolve(request).await?;
    spinner.finish_and_clear();

    if !result.conflicts.is_empty() && verbose {
        ui::diagnostic(result.conflicts.to_string().trim_end());
    }
    Ok(result)
}

struct Tools {
    count: u32,
    packages: Vec<ResolvedPackageInfo>,
}

// Both answers come out of one survey, which is why they are returned together:
// the corrupted jars it deleted are also jars to download, and the checksums it
// kept are what the lockfile records for the rest. The baseline is the caller's
// to establish, because verifying against one and creating one are different
// acts, and an artifact absent from it is having its first digest recorded.
fn selected<'a>(
    result: &'a ResolutionResult,
    cache: &LocalCache,
    baseline: &cached::Baseline,
    scope: Scope,
) -> miette::Result<(Vec<&'a resolver::ResolvedArtifact>, cached::Verified<'a>)> {
    let survey = cached::survey(result, cache);
    let mut to_download = survey.missing.clone();
    let verified = survey.verify(baseline)?;
    to_download.extend(verified.corrupted.iter().copied());
    to_download.retain(|artifact| artifact.scope.all().iter().any(|reached| scope.wants(reached)));
    Ok((to_download, verified))
}

// Spun: on a cold cache this is minutes of network with nothing else on the
// stream.
async fn download(
    request: &fetching::Request<'_>,
    verbose: bool,
) -> miette::Result<HashMap<String, fetching::Fetched>> {
    let spinner = ui::spinner(&format!("Downloading {} dependencies...", request.artifacts.len()));
    let downloaded = fetching::download_all(request, verbose).await;
    spinner.finish_and_clear();
    downloaded
}

// Spun for the same reason resolution is: on a cold cache the JUnit launcher
// alone is several megabytes, and a wait with nothing on the stream is
// indistinguishable from a hang. Recording happens after the download rather
// than beside it, so the digest written is of the jar that is now in the cache.
async fn provision_tools(request: &tools::Request<'_>) -> miette::Result<Tools> {
    let spinner = ui::spinner("Fetching tool jars...");
    let provisioned = tools::provision(request).await;
    spinner.finish_and_clear();
    let provisioned = provisioned?;

    Ok(Tools {
        count: provisioned.count,
        packages: tools::recorded(&tools::Recording {
            result: request.result,
            cache: request.cache,
            previous: request.previous,
            learned: &provisioned.sources,
            baseline: request.baseline,
        })?,
    })
}

struct Summary {
    total: usize,
    downloaded: u32,
    up_to_date: u32,
    pruned: u32,
    /// Jars Kargo provisions for itself rather than resolves, counted apart
    /// because they are not dependencies: the number is not comparable with
    /// the others, however many of them `Kargo.lock` records.
    tools: u32,
    /// How long the whole fetch took, which is the part a cold cache makes
    /// worth knowing.
    elapsed: Duration,
}

impl Summary {
    // Counts first and duration last, the way `build`, `check` and `test` close
    // theirs.
    fn line(&self, verbose: bool) -> Option<String> {
        let Summary {
            total,
            downloaded,
            up_to_date,
            pruned,
            elapsed,
            ..
        } = *self;
        let took = ui::elapsed(elapsed);
        let tools = self.tool_jars();

        if downloaded > 0 || pruned > 0 || self.tools > 0 || verbose {
            return Some(format!(
                "{total} dependencies, {downloaded} downloaded, {up_to_date} up-to-date, {pruned} pruned{tools} in {took}"
            ));
        }
        if total > 0 {
            return Some(format!("all {total} dependencies up-to-date{tools} in {took}"));
        }
        None
    }

    // Named only when this fetch had to get some: a `0 tool jars` on every warm
    // fetch would be noise, and the number is not comparable with the others --
    // these are Kargo's own tooling, not anything the project declared.
    fn tool_jars(&self) -> String {
        match self.tools {
            0 => String::new(),
            n => format!(", {n} tool jar(s)"),
        }
    }
}

fn report(summary: &Summary, verbose: bool) {
    if let Some(line) = summary.line(verbose) {
        ui::status("Fetched", &line);
    }
}

/// Collect `(group, artifact, version)` from all direct dependency sections.
pub fn collect_declared_deps(manifest: &Manifest) -> Vec<(String, String, String)> {
    use kargo_core::dependency::{Dependency, MavenCoordinate};

    let mut declared = Vec::new();

    let extract = |dep: &Dependency| -> Option<(String, String, String)> {
        match dep {
            Dependency::Short(s) => {
                let coord = MavenCoordinate::parse(s)?;
                Some((coord.group_id, coord.artifact_id, coord.version))
            }
            Dependency::Detailed(d) => Some((d.group.clone(), d.artifact.clone(), d.version.clone())),
            Dependency::Catalog(_) => None,
        }
    };

    for dep in manifest.dependencies.values() {
        if let Some(t) = extract(dep) {
            declared.push(t);
        }
    }
    for dep in manifest.dev_dependencies.values() {
        if let Some(t) = extract(dep) {
            declared.push(t);
        }
    }
    for target_deps in manifest.target.values() {
        for dep in target_deps.dependencies.values() {
            if let Some(t) = extract(dep) {
                declared.push(t);
            }
        }
    }

    for dep in manifest.ksp.values() {
        if let Some(t) = extract(dep) {
            declared.push(t);
        }
    }
    for dep in manifest.kapt.values() {
        if let Some(t) = extract(dep) {
            declared.push(t);
        }
    }

    declared
}

#[cfg(test)]
mod tests {

    use super::*;

    fn summary(downloaded: u32, pruned: u32, total: usize) -> Summary {
        Summary {
            total,
            downloaded,
            up_to_date: total as u32 - downloaded,
            pruned,
            tools: 0,
            elapsed: Duration::from_millis(1500),
        }
    }

    #[test]
    fn a_fetch_that_downloaded_something_reports_the_counts_and_the_duration() {
        let line = summary(2, 0, 5).line(false).expect("a download is always reported");

        assert_eq!(
            line, "5 dependencies, 2 downloaded, 3 up-to-date, 0 pruned in 1.50s",
            "the duration closes the line, as it does on build, check and test"
        );
    }

    #[test]
    fn a_fetch_that_only_pruned_is_still_reported() {
        assert!(
            summary(0, 1, 5)
                .line(false)
                .is_some_and(|line| line.ends_with("in 1.50s")),
            "deleting from the cache is work the user asked about, so it gets a line"
        );
    }

    #[test]
    fn a_warm_cache_reports_the_duration_on_the_up_to_date_line() {
        let line = summary(0, 0, 5)
            .line(false)
            .expect("a warm fetch still says what it found");

        assert_eq!(
            line, "all 5 dependencies up-to-date in 1.50s",
            "the short line is the one a warm cache prints, so it needs the duration too"
        );
    }

    #[test]
    fn a_project_with_no_dependencies_prints_nothing() {
        assert!(
            summary(0, 0, 0).line(false).is_none(),
            "there is no elapsed time worth reporting for a fetch that had nothing to do"
        );
    }

    /// A fetch whose dependency cache was already warm can still have spent
    /// its time downloading the JUnit launcher, so a line that said "all
    /// up-to-date" has to say what it actually did.
    #[test]
    fn a_tool_jar_is_reported_even_when_every_dependency_was_cached() {
        let mut warm = summary(0, 0, 5);
        warm.tools = 1;

        assert_eq!(
            warm.line(false),
            Some("5 dependencies, 0 downloaded, 5 up-to-date, 0 pruned, 1 tool jar(s) in 1.50s".to_string()),
            "a tool jar is work done, so it earns the full line rather than `all up-to-date`"
        );
    }

    #[test]
    fn no_tool_jars_leaves_the_line_as_it_was() {
        assert!(
            !summary(2, 0, 5)
                .line(false)
                .is_some_and(|line| line.contains("tool jar")),
            "the count is not comparable with the others, so a zero would be noise"
        );
    }

    #[test]
    fn the_default_scope_downloads_everything_resolution_named() {
        assert_eq!(Scope::default(), Scope::All, "a plain `kargo fetch` narrows nothing");
        for scope in ["compile", "runtime", "provided", DEV_SCOPE, "ksp", "kapt"] {
            assert!(Scope::All.wants(scope), "`{scope}` belongs to a full fetch");
        }
    }

    #[test]
    fn skip_dev_takes_every_scope_but_the_dev_one() {
        assert!(
            !Scope::SkipDev.wants(DEV_SCOPE),
            "a release image build has no classpath to put a test jar on"
        );
        for scope in ["compile", "runtime", "provided", "ksp", "kapt"] {
            assert!(
                Scope::SkipDev.wants(scope),
                "`{scope}` is not a dev-dependency, so --skip-dev still wants it"
            );
        }
    }

    #[test]
    fn dev_only_takes_the_dev_scope_and_nothing_else() {
        assert!(
            Scope::DevOnly.wants(DEV_SCOPE),
            "the test stage of a layered build is what this mode is for"
        );
        for scope in ["compile", "runtime", "provided", "ksp", "kapt"] {
            assert!(
                !Scope::DevOnly.wants(scope),
                "`{scope}` came from the layer below, so --dev-only leaves it alone"
            );
        }
    }

    #[test]
    fn verbose_reports_the_full_counts_even_when_nothing_happened() {
        assert_eq!(
            summary(0, 0, 5).line(true),
            Some("5 dependencies, 0 downloaded, 5 up-to-date, 0 pruned in 1.50s".to_string()),
            "-v asks for the breakdown, which the short line does not carry"
        );
    }
}
