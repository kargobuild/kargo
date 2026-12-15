//! High-level operations wiring the CLI to the subsystems beneath it: one module per `kargo`
//! command.

#![warn(clippy::unwrap_used, clippy::expect_used, clippy::panic_in_result_fn)]

pub mod install_channel;
pub mod ops_add;
pub mod ops_audit;
pub mod ops_build;
pub mod ops_cache;
pub mod ops_check;
pub mod ops_clean;
pub mod ops_completions;
pub mod ops_fetch;
pub mod ops_init;
pub mod ops_lock;
pub mod ops_new;
pub mod ops_outdated;
pub mod ops_remove;
pub mod ops_run;
pub mod ops_self;
pub mod ops_self_update;
pub mod ops_setup;
pub mod ops_test;
pub mod ops_toolchain;
pub mod ops_tree;
pub mod ops_update;
pub mod ops_watch;

use std::path::{Path, PathBuf};

use kargo_compiler::build_cache::BuildCache;
use kargo_compiler::classpath::{self, Classpath};
use kargo_compiler::env::BuildEnv;
use kargo_compiler::source_set_discovery::{self, DiscoveredSources};
use kargo_core::config;
use kargo_core::lockfile::Lockfile;
use kargo_core::manifest::Manifest;
use kargo_core::target::KotlinTarget;
use kargo_util::errors::KargoError;

use crate::ops_setup::PreflightResult;

/// Shared build context assembled once and reused by build, test, run, check.
pub struct BuildContext {
    /// The project root, which every path here is derived from.
    pub project_dir: PathBuf,
    /// The parsed `Kargo.toml`.
    pub manifest: Manifest,
    /// The resolved versions. Empty when the project has no lockfile yet.
    pub lockfile: Lockfile,
    /// The toolchains and SDKs the build will use, already verified present.
    pub preflight: PreflightResult,
    /// The global `~/.kargo/config.toml`, or its defaults.
    pub config: config::Global,
    /// The target being built, which decides the compiler and the output layout.
    pub target: KotlinTarget,
    /// The profile's settings, from `[profile.<name>]` or the built-in default.
    pub profile: kargo_core::profile::Profile,
    /// The profile's name, which appears in the output path.
    pub profile_name: String,
    /// `build/<target>/<profile>`, the root of everything this build writes.
    pub build_dir: PathBuf,
    /// Where compiled classes go.
    pub classes_dir: PathBuf,
    /// Where resources are staged for packaging.
    pub resources_dir: PathBuf,
    /// Where annotation processors write their output.
    pub generated_dir: PathBuf,
    /// The JARs to compile against, by scope.
    pub classpath: Classpath,
    /// The `KARGO_*` variables a build script or compiler plugin can read.
    pub env: BuildEnv,
    /// The source sets found on disk.
    pub discovered: DiscoveredSources,
}

impl BuildContext {
    /// Load all project metadata and resolve build configuration.
    ///
    /// # Errors
    ///
    /// `KargoError::Manifest` if there is no readable `Kargo.toml`,
    /// `KargoError::Usage` if it declares no target by the requested name, and
    /// whatever the lockfile and preflight steps report about a missing
    /// toolchain, SDK or dependency.
    pub async fn load(
        project_dir: &Path,
        target: Option<&str>,
        profile: Option<&str>,
        release: bool,
    ) -> miette::Result<Self> {
        let preflight = crate::ops_setup::preflight(project_dir).await?;
        crate::ops_setup::ensure_lockfile(project_dir).await?;

        let manifest = Manifest::from_path(&project_dir.join("Kargo.toml"))?;
        let lockfile = load_lockfile(project_dir).unwrap_or(Lockfile {
            targets: Vec::new(),
            package: vec![],
        });

        let target = requested_target(&manifest, target)?;
        let profile_name = profile_name(profile, release);
        let dirs = Directories::create(project_dir, &target, &profile_name)?;
        let config = crate::ops_setup::load_config();

        let env = BuildEnv::new(&kargo_compiler::env::BuildFacts {
            manifest: &manifest,
            project_root: project_dir,
            build_dir: &dirs.build,
            target_name: target.kebab_name(),
            profile: &profile_name,
            kotlin_version: &preflight.toolchain.version.to_string(),
            toolchain_dir: &preflight.toolchain.home,
            jobs: config.build.jobs,
        });

        Ok(BuildContext {
            project_dir: project_dir.to_path_buf(),
            classpath: classpath::assemble(project_dir, target, &lockfile),
            discovered: source_set_discovery::discover(project_dir, &manifest),
            profile: resolved_profile(&manifest, &profile_name),
            build_dir: dirs.build,
            classes_dir: dirs.classes,
            resources_dir: dirs.resources,
            generated_dir: dirs.generated,
            manifest,
            lockfile,
            preflight,
            config,
            target,
            profile_name,
            env,
        })
    }
}

// The one asked for, else the manifest's first, else JVM. A name the project
// does not declare is an error listing what it does, since the usual cause is a
// typo or a target that was never added.
fn requested_target(manifest: &Manifest, requested: Option<&str>) -> miette::Result<KotlinTarget> {
    let name = requested
        .or_else(|| manifest.targets.keys().next().map(String::as_str))
        .unwrap_or("jvm");

    KotlinTarget::parse(name).ok_or_else(|| {
        KargoError::Manifest {
            message: format!(
                "unknown target `{name}`; this project declares: {}",
                manifest.targets.keys().cloned().collect::<Vec<_>>().join(", ")
            ),
        }
        .into()
    })
}

fn profile_name(requested: Option<&str>, release: bool) -> String {
    match (requested, release) {
        (Some(name), _) => name.to_string(),
        (None, true) => "release".to_string(),
        (None, false) => "dev".to_string(),
    }
}

fn resolved_profile(manifest: &Manifest, name: &str) -> kargo_core::profile::Profile {
    manifest.profile.get(name).cloned().unwrap_or_else(|| {
        if name == "release" {
            kargo_core::profile::Profile::release()
        } else {
            kargo_core::profile::Profile::dev()
        }
    })
}

struct Directories {
    build: PathBuf,
    classes: PathBuf,
    resources: PathBuf,
    generated: PathBuf,
}

impl Directories {
    // The compiler and the annotation processors are told these paths rather
    // than asked to create them, so they have to exist first.
    fn create(project_dir: &Path, target: &KotlinTarget, profile_name: &str) -> miette::Result<Self> {
        let build = project_dir.join("build").join(target.kebab_name()).join(profile_name);

        let dirs = Self {
            classes: build.join("classes"),
            resources: build.join("resources"),
            generated: build.join("generated"),
            build,
        };

        for dir in [&dirs.build, &dirs.classes, &dirs.resources, &dirs.generated] {
            std::fs::create_dir_all(dir).map_err(KargoError::Io)?;
        }
        Ok(dirs)
    }
}

/// The project's existing lockfile, if it has one that parses.
///
/// A missing or unreadable lockfile is not an error: it means resolution runs
/// from scratch rather than reusing locked versions. That includes one a newer
/// Kargo wrote, which is right only for the commands that exist to replace the
/// file; a command that reads it wants [`read_lockfile`].
pub fn load_lockfile(project_root: &Path) -> Option<Lockfile> {
    let path = project_root.join("Kargo.lock");
    path.is_file().then(|| Lockfile::from_path(&path).ok()).flatten()
}

/// The project's existing lockfile, refusing one a newer Kargo wrote.
///
/// For the commands that report on the file rather than replace it. Taking the
/// refusal as "no lockfile" would have them resolve a fresh graph and present
/// it as the project's: an audit would clear versions nobody has shipped, and a
/// tree would trace paths through artifacts the build does not use -- both
/// while the file they were asked about sits there unread.
///
/// # Errors
///
/// `KargoError::Lockfile` when `Kargo.lock` was written by a newer Kargo than
/// this one.
pub fn read_lockfile(project_root: &Path) -> miette::Result<Option<Lockfile>> {
    let path = project_root.join("Kargo.lock");
    kargo_core::lockfile::supported(&path)?;
    Ok(load_lockfile(project_root))
}

/// `kargo_compiler::classpath::string_with_stdlib`, re-exported for convenience.
pub fn classpath_string_with_stdlib(jars: &[PathBuf], kotlin_home: &Path) -> String {
    kargo_compiler::classpath::string_with_stdlib(jars, kotlin_home)
}

/// The build cache the global config asks for.
///
/// Every construction goes through here, because `[cache] dir` and `max-size`
/// once reached none of them, and three call sites re-deriving them is how
/// that comes back.
pub fn build_cache(config: &config::Global) -> BuildCache {
    BuildCache::new(config.cache.dir_path(), config.cache.max_size.as_deref())
        .writing(config.cache.write.unwrap_or(true))
}

/// Discover a project's source sets.
///
/// Re-exported so `kargo watch` can find the directories to watch without
/// `kargo-cli` depending on `kargo-compiler`, which the crate dependency
/// direction in CLAUDE.md forbids.
pub fn discover_sources(project_dir: &Path, manifest: &Manifest) -> DiscoveredSources {
    source_set_discovery::discover(project_dir, manifest)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(body: &str) -> Manifest {
        Manifest::parse_toml(&format!(
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nkotlin = \"2.3.0\"\n{body}"
        ))
        .expect("the fixture manifest is valid TOML")
    }

    #[test]
    fn the_named_target_wins_over_the_manifests_first() {
        let declared = manifest("[targets.jvm]\n[targets.js]\n");

        let target = requested_target(&declared, Some("js")).expect("js is declared");

        assert_eq!(
            target.kebab_name(),
            "js",
            "an explicit --target is what the user asked for"
        );
    }

    #[test]
    fn without_a_named_target_the_manifests_first_is_built() {
        let declared = manifest("[targets.js]\n");

        let target = requested_target(&declared, None).expect("the manifest declares one");

        assert_eq!(
            target.kebab_name(),
            "js",
            "a single-target project should not need the flag"
        );
    }

    #[test]
    fn a_project_declaring_no_targets_builds_for_the_jvm() {
        let target = requested_target(&manifest(""), None).expect("the default target is always valid");

        assert_eq!(
            target.kebab_name(),
            "jvm",
            "the JVM is the default a bare manifest means"
        );
    }

    #[test]
    fn an_undeclared_target_is_an_error_listing_what_is_declared() {
        let declared = manifest("[targets.jvm]\n[targets.js]\n");

        let err = requested_target(&declared, Some("wasm")).expect_err("wasm is not declared here");
        let message = err.to_string();

        assert!(
            message.contains("unknown target `wasm`"),
            "the message has to quote what was asked for: {message}"
        );
        assert!(
            message.contains("jvm") && message.contains("js"),
            "listing what is declared is what turns a typo into a fix: {message}"
        );
    }

    #[test]
    fn the_profile_name_prefers_what_was_asked_for() {
        assert_eq!(profile_name(Some("bench"), false), "bench");
        assert_eq!(
            profile_name(Some("dev"), true),
            "dev",
            "a named profile wins over --release, which is only a shorthand for one"
        );
        assert_eq!(profile_name(None, true), "release");
        assert_eq!(profile_name(None, false), "dev");
    }

    #[test]
    fn a_declared_profile_overrides_the_built_in_one() {
        let declared = manifest("[profile.release]\noptimization = false\n");

        let profile = resolved_profile(&declared, "release");

        assert_eq!(
            profile.optimization,
            Some(false),
            "the manifest's settings are the point of declaring a profile, and the \
             built-in release profile optimizes"
        );
    }

    #[test]
    fn an_undeclared_profile_falls_back_by_name() {
        let bare = manifest("");

        assert_eq!(
            resolved_profile(&bare, "release").optimization,
            Some(true),
            "release means the release defaults even when the manifest is silent"
        );
        assert_eq!(
            resolved_profile(&bare, "anything-else").debug,
            Some(true),
            "a name nobody declared is a dev build, not a failure"
        );
    }

    #[test]
    fn the_build_directories_are_created_under_target_and_profile() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let target = KotlinTarget::parse("jvm").expect("jvm is a target");

        let dirs = Directories::create(tmp.path(), &target, "release").expect("the temp dir is writable");

        assert!(
            dirs.build
                .ends_with(std::path::Path::new("build").join("jvm").join("release")),
            "two builds for different targets or profiles must not share a directory: {}",
            dirs.build.display()
        );
        for dir in [&dirs.build, &dirs.classes, &dirs.resources, &dirs.generated] {
            assert!(
                dir.is_dir(),
                "the compiler is told this path rather than asked to create it: {}",
                dir.display()
            );
        }
    }
}
