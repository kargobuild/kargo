//! Operation: build and run tests.
//!
//! `test` builds the main sources through `ops_build`, compiles each test
//! source set against that output, and runs them. Each of those is a module:
//! [`junit`] provisions the console launcher, [`jars`] the dev-dependencies,
//! [`compile`] builds the test units, [`runner`] invokes them, and
//! [`discovery`] finds entry points when there is no launcher to scan with.

mod compile;
mod discovery;
mod jars;
mod junit;
mod runner;

use std::path::{Path, PathBuf};

use kargo_util::errors::KargoError;
use kargo_util::process::CommandBuilder;
use kargo_util::ui;

use crate::ops_build::{self, BuildOptions, BuildResult};

pub use junit::needs_launcher;

/// Maven group of the JUnit Platform console launcher that `kargo test` runs tests with.
pub const JUNIT_PLATFORM_GROUP: &str = "org.junit.platform";
/// Artifact id of that launcher.
pub const JUNIT_PLATFORM_STANDALONE: &str = "junit-platform-console-standalone";
/// Version of that launcher, pinned here rather than taken from the project's own dependencies.
pub const JUNIT_PLATFORM_VERSION: &str = "1.11.4";

// Grouped because every step below reads most of it, and a step working from a
// different build result than its neighbours would be testing something other
// than what was just compiled.
struct Session<'a> {
    build: &'a BuildResult,
    project_dir: &'a Path,
    test_classes_dir: PathBuf,
    /// The launcher jar fetched for this run, if the project needed one.
    junit_standalone: Option<PathBuf>,
    filter: Option<&'a str>,
    /// The global config, for the job count and the build cache's location.
    config: kargo_core::config::Global,
    /// The daemon the test units compile in. `kargo test` compiles twice --
    /// the main sources and then the tests -- so without this it paid
    /// compiler startup twice in one command.
    daemon: Option<kargo_compiler::daemon::Daemon>,
}

impl Session<'_> {
    fn kotlin_lib(&self) -> PathBuf {
        self.build.preflight.toolchain.home.join("lib")
    }

    // `JAVA_HOME` is already pointed at the right JDK.
    fn java(&self) -> CommandBuilder {
        let java = kargo_toolchain::sdk::jdk_tool(&self.build.preflight.jdk.home, "java");
        CommandBuilder::new(java.to_string_lossy().to_string())
            .env("JAVA_HOME", self.build.preflight.jdk.home.to_string_lossy().to_string())
    }
}

/// Run project tests.
///
/// # Errors
///
/// Whatever building the main sources reports, `KargoError::Compilation` if
/// the tests do not compile, and `KargoError::TestFailure` when a test fails.
pub async fn test(project_dir: &Path, target: Option<&str>, filter: Option<&str>, verbose: bool) -> miette::Result<()> {
    let mut build = build_main(project_dir, target, verbose).await?;

    let sets = build.discovered.test_files(build.target);
    if sets.iter().all(|set| set.kotlin.is_empty()) {
        ui::status("Testing", "no test sources found");
        return Ok(());
    }

    ui::status(
        "Testing",
        &format!("{} v{}", build.manifest.package.name, build.manifest.package.version),
    );

    // The classpath the build assembled skips whatever the cache was missing,
    // and a build does not fetch dev-dependencies, so anything
    // this fetch brings in has to be assembled in.
    if ensure_dev_dependencies(project_dir, &build).await? {
        build.classpath = kargo_compiler::classpath::assemble(project_dir, build.target, &build.lockfile);
    }

    let config = crate::ops_setup::load_config();
    let daemon = config.build.daemon_allowed().then(|| {
        kargo_compiler::daemon::Daemon::for_identity(&kargo_compiler::daemon::Identity {
            kotlin_version: &build.preflight.toolchain.version.to_string(),
            jdk_home: &build.preflight.jdk.home,
            jvm_args: &[],
        })
    });

    let test_classes_dir = build.build_dir.join("test-classes");
    std::fs::create_dir_all(&test_classes_dir).map_err(KargoError::Io)?;

    let session = Session {
        build: &build,
        project_dir,
        test_classes_dir,
        junit_standalone: junit::ensure_junit_platform(project_dir, &build.manifest, &build.lockfile).await?,
        filter,
        config,
        daemon,
    };

    let plan = compile::plan(&session, sets)?;
    let files: usize = plan.units().iter().map(|unit| unit.sources.len()).sum();
    ui::status("Compiling", &format!("{files} test source file(s)"));
    kargo_compiler::job_queue::run(&plan, session.config.build.jobs as usize, |_, unit| {
        compile::compile_if_stale(&session, unit)
    })?;
    let units = plan.into_units();

    // Counts what Kargo knows -- the files it compiled. The number of tests is
    // the launcher's to report, and it does, in a summary that now arrives as
    // it is produced; the old line here said `N test(s)` about source files and
    // was wrong by a factor of six on the Ktor sample.
    ui::status("Running", &format!("tests from {files} file(s)"));

    let started = std::time::Instant::now();
    let status = runner::run(&session, &units).await?;
    runner::report(status, started.elapsed())
}

// Spun rather than silent for the same reason the main build is: on a cache that
// dropped them this is a network wait, and a wait with nothing on the stream is
// indistinguishable from a hang.
async fn ensure_dev_dependencies(project_dir: &Path, build: &BuildResult) -> miette::Result<bool> {
    let spinner = ui::spinner("Fetching test dependencies...");
    let fetched = jars::ensure_dev_dependencies(project_dir, &build.manifest, &build.lockfile, build.target).await;
    spinner.finish_and_clear();
    fetched
}

// Quietly, because this command's own output is the tests' -- but not silently:
// on a cold tree this is the longer half of a `kargo test`, and it used to pass
// with nothing printed at all, which is indistinguishable from a hang.
async fn build_main(project_dir: &Path, target: Option<&str>, verbose: bool) -> miette::Result<BuildResult> {
    let spinner = ui::spinner("Building main sources...");
    let built = build_quietly(project_dir, target, verbose).await;
    spinner.finish_and_clear();
    built
}

async fn build_quietly(project_dir: &Path, target: Option<&str>, verbose: bool) -> miette::Result<BuildResult> {
    let build = ops_build::build(
        project_dir,
        &BuildOptions {
            target: target.map(String::from),
            verbose,
            quiet: true,
            ..Default::default()
        },
    )
    .await?;

    if build.success {
        return Ok(build);
    }

    Err(KargoError::Compilation {
        message: "the build failed, so the tests were not run".into(),
    }
    .into())
}

#[cfg(test)]
mod tests {
    pub(in crate::ops_test) mod fixture {
        //! A `Session` over a temporary directory.
        //!
        //! A real one needs a completed build, a toolchain and a JDK, so the
        //! classpath and launcher logic had no way to be tested. `BuildResult`'s
        //! fields are all public, so one can be described directly.

        use std::path::{Path, PathBuf};

        use kargo_compiler::classpath::Classpath;
        use kargo_core::lockfile::Lockfile;
        use kargo_core::manifest::Manifest;
        use kargo_core::target::KotlinTarget;

        use super::Session;
        use crate::ops_build::BuildResult;
        use crate::ops_setup::PreflightResult;

        /// The one main unit a single-target build leaves behind, which the
        /// test classpath is assembled on top of.
        pub(in crate::ops_test) fn main_unit(output_dir: &Path) -> kargo_compiler::unit::CompilationUnit {
            kargo_compiler::unit::CompilationUnit {
                name: "main".into(),
                target: KotlinTarget::Jvm,
                sources: vec![],
                resource_dirs: vec![],
                classpath: vec![],
                output_dir: output_dir.to_path_buf(),
                java_target: "21".to_string(),
                compiler_args: vec![],
                is_test: false,
                generated_sources: vec![],
                processor_jars: vec![],
            }
        }

        pub(in crate::ops_test) fn build_result(root: &Path, test_jars: Vec<PathBuf>) -> BuildResult {
            let build_dir = root.join("build").join("jvm").join("dev");
            let toolchain = kargo_toolchain::discovery::ToolchainPaths {
                home: root.join("kotlin"),
                version: kargo_toolchain::version::KotlinVersion::new(2, 3, 0),
                kotlinc: root.join("kotlin").join("bin").join("kotlinc"),
                kotlin_native: None,
            };
            let manifest =
                Manifest::parse_toml("[package]\nname = \"demo\"\nversion = \"0.1.0\"\nkotlin = \"2.3.0\"\n")
                    .expect("the fixture parses");

            BuildResult {
                java_target: "21".to_string(),
                target: KotlinTarget::Jvm,
                profile_name: "dev".to_string(),
                main_units: vec![main_unit(&build_dir.join("classes").join("main"))],
                build_dir,
                output_jar: None,
                success: true,
                // The Maven layout's `main` and `test`, which is what decides
                // the main output a test unit compiles against.
                discovered: kargo_compiler::source_set_discovery::discover(root, &manifest),
                manifest,
                lockfile: Lockfile {
                    targets: Vec::new(),
                    package: vec![],
                },
                preflight: PreflightResult {
                    jdk: kargo_toolchain::sdk::JdkInfo {
                        home: root.join("jdk"),
                        version: "21".to_string(),
                    },
                    java_target: "21".to_string(),
                    android_sdk: None,
                    android_platform: None,
                    xcode: None,
                    toolchain,
                },
                classpath: Classpath {
                    test_jars,
                    ..Classpath::default()
                },
            }
        }

        pub(in crate::ops_test) fn session<'a>(root: &'a Path, build: &'a BuildResult) -> Session<'a> {
            Session {
                build,
                project_dir: root,
                test_classes_dir: build.build_dir.join("test-classes"),
                junit_standalone: None,
                filter: None,
                config: kargo_core::config::Global::default(),
                daemon: None,
            }
        }
    }

    use self::fixture::{build_result, session};
    use super::*;

    #[test]
    fn the_job_count_is_always_usable() {
        assert!(
            crate::ops_setup::load_config().build.jobs > 0,
            "a zero job count would stop the compiler doing anything, so the fallback has to be real"
        );
    }

    #[test]
    fn the_kotlin_library_directory_sits_under_the_toolchain_home() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let build = build_result(tmp.path(), vec![]);
        let session = session(tmp.path(), &build);

        assert_eq!(
            session.kotlin_lib(),
            build.preflight.toolchain.home.join("lib"),
            "kotlin-test ships beside the stdlib rather than being resolved, so this is where \
             the runtime jars are found"
        );
    }
}
