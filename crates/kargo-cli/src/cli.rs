//! CLI argument definitions for Kargo.
//!
//! Uses `clap` derive macros to define the full command surface. Each command
//! corresponds to a handler in the [`super::commands`] module.

use clap::{Parser, Subcommand};

use kargo_util::ui::Verbosity;

mod action;
mod args;
mod color;

pub use action::{CacheAction, FlavorAction, PluginAction, SelfAction, TargetAction, ToolchainAction, VariantAction};
pub use args::AddArgs;
pub use color::ColorArg;

#[derive(Parser, Debug)]
#[command(
    name = "kargo",
    version,
    about = "A Cargo-inspired build tool for Kotlin",
    long_about = "Kargo is a fast, modern build and dependency management tool for Kotlin \
                  with first-class support for Kotlin Multiplatform and Compose Multiplatform."
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,

    /// Enable verbose output
    #[arg(short, long, global = true, conflicts_with = "quiet")]
    pub verbose: bool,

    /// Print only warnings and errors
    #[arg(short, long, global = true)]
    pub quiet: bool,

    /// Control colored output
    #[arg(long, global = true, value_name = "WHEN", default_value = "auto")]
    pub color: ColorArg,
    /// Work from the local cache only, reaching no repository
    #[arg(long, global = true)]
    pub offline: bool,
    /// Compile in a fresh JVM instead of reusing the compiler daemon
    #[arg(long, global = true)]
    pub no_daemon: bool,
}

impl Cli {
    /// Resolve the output verbosity from the `-q` and `-v` flags.
    pub fn verbosity(&self) -> Verbosity {
        match (self.quiet, self.verbose) {
            (true, _) => Verbosity::Quiet,
            (false, true) => Verbosity::Verbose,
            (false, false) => Verbosity::Normal,
        }
    }
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Create a new Kargo project
    ///
    /// Asks for the name and the template when neither is given.
    New {
        /// Project name
        name: Option<String>,
        /// Project template: jvm, lib, kmp, cmp, android, ktor, spring [default: jvm]
        #[arg(short, long)]
        template: Option<String>,
    },

    /// Initialize Kargo in an existing directory
    Init {
        /// Project template: jvm, lib, kmp, cmp, android, ktor, spring
        #[arg(short, long, default_value = "jvm")]
        template: String,
    },

    /// Build the project
    Build {
        /// Build one target instead of every target the project declares
        #[arg(short, long)]
        target: Option<String>,
        /// Build profile
        #[arg(short, long)]
        profile: Option<String>,
        /// Build in release mode
        #[arg(long)]
        release: bool,
        /// Build a specific flavor
        #[arg(long)]
        flavor: Option<String>,
        /// Build a specific variant
        #[arg(long)]
        variant: Option<String>,
        /// Build all variants
        #[arg(long)]
        all_variants: bool,
        /// Print build timings
        #[arg(long)]
        timings: bool,
    },

    /// Build and run the project
    Run {
        /// Build target
        #[arg(short, long)]
        target: Option<String>,
        /// Build variant
        #[arg(long)]
        variant: Option<String>,
        /// Arguments to pass to the program
        #[arg(last = true)]
        args: Vec<String>,
    },

    /// Run tests
    Test {
        /// Build target
        #[arg(short, long)]
        target: Option<String>,
        /// Filter test names
        #[arg(short, long)]
        filter: Option<String>,
        /// Build flavor
        #[arg(long)]
        flavor: Option<String>,
        /// Build variant
        #[arg(long)]
        variant: Option<String>,
        /// Run tests in parallel
        #[arg(long)]
        parallel: bool,
        /// Enable code coverage
        #[arg(long)]
        coverage: bool,
        /// Report formats (e.g. junit,html)
        #[arg(long)]
        report: Option<String>,
    },

    /// Type-check without compiling
    Check {
        /// Build variant
        #[arg(long)]
        variant: Option<String>,
    },

    /// Remove build artifacts
    Clean {
        /// Clean specific variant only
        #[arg(long)]
        variant: Option<String>,
    },

    /// Add a dependency
    Add(AddArgs),

    /// Remove a dependency
    #[command(alias = "rm")]
    Remove {
        /// Dependency name
        dep: String,
        /// Remove from dev dependencies
        #[arg(long)]
        dev: bool,
        /// Remove from a specific target
        #[arg(long)]
        target: Option<String>,
        /// Remove from a specific flavor
        #[arg(long)]
        flavor: Option<String>,
    },

    /// Update dependencies to latest compatible versions
    Update {
        /// Allow major version bumps
        #[arg(long)]
        major: bool,
        /// Update a specific dependency only
        #[arg(long)]
        dep: Option<String>,
        /// Show what would be updated without changing files
        #[arg(long)]
        dry_run: bool,
    },

    /// Download dependencies without building
    Fetch {
        /// Re-verify checksums of cached artifacts against the lockfile
        #[arg(long)]
        verify: bool,
        /// Download only what a build needs, leaving the dev-dependencies out
        #[arg(long, conflicts_with = "dev_only")]
        skip_dev: bool,
        /// Download only the dev-dependencies
        #[arg(long)]
        dev_only: bool,
    },

    /// Regenerate the lockfile
    Lock,

    /// Print the dependency tree
    Tree {
        /// Maximum depth
        #[arg(long)]
        depth: Option<u32>,
        /// Show duplicate dependencies
        #[arg(long)]
        duplicates: bool,
        /// Show inverted tree (dependents)
        #[arg(long)]
        inverted: bool,
        /// Explain why a dependency is included
        #[arg(long, rename_all = "kebab-case")]
        why: Option<String>,
        /// Show version conflicts
        #[arg(long)]
        conflicts: bool,
        /// Show dependency licenses
        #[arg(long)]
        licenses: bool,
    },

    /// Show outdated dependencies
    Outdated {
        /// Include major version bumps
        #[arg(long)]
        major: bool,
    },

    /// Scan dependencies for known vulnerabilities (OSV database)
    Audit {
        /// Minimum severity to fail on: low, moderate, high, critical
        #[arg(long)]
        fail_on: Option<String>,
    },

    /// Run the linter
    Lint {
        /// Auto-fix violations
        #[arg(long)]
        fix: bool,
    },

    /// Format source code
    Fmt {
        /// Check formatting without modifying files
        #[arg(long)]
        check: bool,
    },

    /// Auto-fix all suggestions
    Fix,

    /// Generate KDoc documentation
    Doc {
        /// Open in browser
        #[arg(long)]
        open: bool,
    },

    /// Run benchmarks
    Bench {
        /// Compare against a baseline
        #[arg(long)]
        compare: Option<String>,
    },

    /// Watch for file changes, rebuild and run
    Watch {
        /// Only build, don't run
        #[arg(long)]
        build_only: bool,
    },

    /// Publish to a Maven repository
    Publish,

    /// Create a distributable package
    Package {
        /// Build a Docker image
        #[arg(long)]
        docker: bool,
        /// Build iOS universal framework
        #[arg(long)]
        ios_universal: bool,
    },

    /// Launch Kotlin REPL
    Repl,

    /// Run a Kotlin script
    Script {
        /// Script file path
        file: String,
    },

    /// Emit machine-readable project metadata
    Metadata {
        /// Output format
        #[arg(long, default_value = "json")]
        format: String,
    },

    /// Generate shell completions
    Completions {
        /// Shell to generate the script for
        shell: clap_complete::Shell,

        /// Write the script where the shell reads it, instead of to stdout
        #[arg(long)]
        install: bool,
    },

    /// Manage plugins
    Plugin {
        #[command(subcommand)]
        action: PluginAction,
    },

    /// Manage KMP targets
    Target {
        #[command(subcommand)]
        action: TargetAction,
    },

    /// Manage build variants
    Variant {
        #[command(subcommand)]
        action: VariantAction,
    },

    /// Manage build flavors
    Flavor {
        #[command(subcommand)]
        action: FlavorAction,
    },

    /// Manage Kotlin toolchains
    Toolchain {
        #[command(subcommand)]
        action: ToolchainAction,
    },

    /// Manage Kargo itself
    #[command(name = "self")]
    SelfCmd {
        #[command(subcommand)]
        action: SelfAction,
    },

    /// Manage build cache
    Cache {
        #[command(subcommand)]
        action: CacheAction,
    },

    /// Print resolved environment variables
    Env {
        /// Show secret values unmasked
        #[arg(long)]
        reveal: bool,
    },

    /// Diagnose project health
    Doctor,

    /// Migrate from a Gradle project
    Migrate,

    /// Start Language Server Protocol server
    Lsp,
}

pub fn parse() -> Cli {
    Cli::parse()
}

#[cfg(test)]
mod tests {
    use kargo_util::ui::ColorChoice;

    use super::*;

    /// Parse an argument list as `kargo` would, program name included.
    fn parse_args(args: &[&str]) -> Cli {
        let mut argv = vec!["kargo"];
        argv.extend_from_slice(args);
        Cli::try_parse_from(argv).unwrap_or_else(|e| panic!("`kargo {args:?}` should parse: {e}"))
    }

    /// The error from an argument list that must not parse.
    fn reject(args: &[&str]) -> clap::Error {
        let mut argv = vec!["kargo"];
        argv.extend_from_slice(args);
        Cli::try_parse_from(argv)
            .err()
            .unwrap_or_else(|| panic!("`kargo {args:?}` should not parse"))
    }

    #[test]
    fn every_documented_command_parses() {
        // One invocation per subcommand, with its required arguments. A command
        // that stops parsing is one a user cannot reach at all, so this is the
        // broadest guard in the file.
        let invocations: &[&[&str]] = &[
            &["new", "demo"],
            &["init"],
            &["build"],
            &["run"],
            &["test"],
            &["check"],
            &["clean"],
            &["add", "com.example:lib:1.0"],
            &["remove", "lib"],
            &["update"],
            &["fetch"],
            &["lock"],
            &["tree"],
            &["outdated"],
            &["audit"],
            &["lint"],
            &["fmt"],
            &["fix"],
            &["doc"],
            &["bench"],
            &["watch"],
            &["publish"],
            &["package"],
            &["repl"],
            &["script", "build.kts"],
            &["metadata"],
            &["completions", "bash"],
            &["plugin", "list"],
            &["target", "list"],
            &["variant", "list"],
            &["flavor", "add", "tier", "paid"],
            &["toolchain", "list"],
            &["self", "info"],
            &["cache", "stats"],
            &["env"],
            &["doctor"],
            &["migrate"],
            &["lsp"],
        ];

        for args in invocations {
            parse_args(args);
        }
    }

    #[test]
    fn an_unknown_command_is_rejected() {
        assert_eq!(
            reject(&["frobnicate"]).kind(),
            clap::error::ErrorKind::InvalidSubcommand
        );
    }

    #[test]
    fn no_command_at_all_is_rejected() {
        // The subcommand is not optional, so bare `kargo` has to print help
        // rather than do something arbitrary.
        assert!(Cli::try_parse_from(["kargo"]).is_err());
    }

    #[test]
    fn verbosity_follows_the_quiet_and_verbose_flags() {
        assert_eq!(parse_args(&["build"]).verbosity(), Verbosity::Normal);
        assert_eq!(parse_args(&["build", "--verbose"]).verbosity(), Verbosity::Verbose);
        assert_eq!(parse_args(&["build", "--quiet"]).verbosity(), Verbosity::Quiet);
    }

    #[test]
    fn the_short_output_flags_mean_the_same() {
        assert_eq!(parse_args(&["build", "-v"]).verbosity(), Verbosity::Verbose);
        assert_eq!(parse_args(&["build", "-q"]).verbosity(), Verbosity::Quiet);
    }

    #[test]
    fn quiet_and_verbose_together_are_rejected() {
        // Declared as `conflicts_with`, so the contradiction is caught at parse
        // time rather than resolved silently by `verbosity()`.
        assert_eq!(
            reject(&["build", "-q", "-v"]).kind(),
            clap::error::ErrorKind::ArgumentConflict
        );
    }

    #[test]
    fn the_output_flags_are_global() {
        // Declared `global = true`, so they are accepted after the subcommand
        // as well as before it.
        assert_eq!(parse_args(&["-v", "build"]).verbosity(), Verbosity::Verbose);
        assert_eq!(parse_args(&["build", "-v"]).verbosity(), Verbosity::Verbose);
    }

    #[test]
    fn color_defaults_to_auto_and_accepts_each_value() {
        assert_eq!(parse_args(&["build"]).color, ColorArg::Auto);
        assert_eq!(parse_args(&["build", "--color", "auto"]).color, ColorArg::Auto);
        assert_eq!(parse_args(&["build", "--color", "always"]).color, ColorArg::Always);
        assert_eq!(parse_args(&["build", "--color", "never"]).color, ColorArg::Never);
    }

    #[test]
    fn an_unknown_color_value_is_rejected() {
        assert_eq!(
            reject(&["build", "--color", "sometimes"]).kind(),
            clap::error::ErrorKind::InvalidValue
        );
    }

    #[test]
    fn each_color_arg_maps_to_its_util_counterpart() {
        // `kargo-util` must not depend on clap, so the two enums are separate
        // and this conversion is the only thing keeping them in step.
        assert!(matches!(ColorChoice::from(ColorArg::Auto), ColorChoice::Auto));
        assert!(matches!(ColorChoice::from(ColorArg::Always), ColorChoice::Always));
        assert!(matches!(ColorChoice::from(ColorArg::Never), ColorChoice::Never));
    }

    #[test]
    fn the_default_color_arg_is_auto() {
        assert_eq!(ColorArg::default(), ColorArg::Auto);
    }

    #[test]
    fn new_leaves_an_unnamed_template_to_the_command() {
        match parse_args(&["new", "demo"]).command {
            Command::New { name, template } => {
                assert_eq!(name.as_deref(), Some("demo"));
                assert_eq!(
                    template, None,
                    "the default is applied by the command, not here, so that a template typed at the prompt is not overwritten by one clap filled in"
                );
            }
            other => panic!("expected New, got {other:?}"),
        }
    }

    #[test]
    fn new_with_no_arguments_parses_rather_than_failing() {
        match parse_args(&["new"]).command {
            Command::New { name, template } => {
                assert_eq!(name, None, "a missing name is the prompt's cue, not a usage error");
                assert_eq!(template, None);
            }
            other => panic!("expected New, got {other:?}"),
        }
    }

    #[test]
    fn new_takes_a_template_either_way() {
        for args in [["new", "demo", "--template", "lib"], ["new", "demo", "-t", "lib"]] {
            match parse_args(&args).command {
                Command::New { template, .. } => assert_eq!(template.as_deref(), Some("lib")),
                other => panic!("expected New, got {other:?}"),
            }
        }
    }

    #[test]
    fn init_defaults_to_the_jvm_template_too() {
        match parse_args(&["init"]).command {
            Command::Init { template } => assert_eq!(template, "jvm"),
            other => panic!("expected Init, got {other:?}"),
        }
    }

    #[test]
    fn build_defaults_to_nothing_selected() {
        let cli = parse_args(&["build"]);
        assert!(!cli.offline, "the network is open until an invocation says otherwise");

        match cli.command {
            Command::Build {
                target,
                profile,
                release,
                flavor,
                variant,
                all_variants,
                timings,
            } => {
                assert_eq!((target, profile, flavor, variant), (None, None, None, None));
                assert!(!release && !all_variants && !timings);
            }
            other => panic!("expected Build, got {other:?}"),
        }
    }

    /// The two scope flags are the halves of one choice, so clap rejects the
    /// pair rather than a runtime check picking a winner.
    #[test]
    fn the_fetch_scope_flags_are_each_other_s_opposite() {
        for (args, expected) in [
            (vec!["fetch"], (false, false)),
            (vec!["fetch", "--skip-dev"], (true, false)),
            (vec!["fetch", "--dev-only"], (false, true)),
        ] {
            match parse_args(&args).command {
                Command::Fetch { skip_dev, dev_only, .. } => assert_eq!(
                    (skip_dev, dev_only),
                    expected,
                    "`kargo {}` selects the wrong half",
                    args.join(" ")
                ),
                other => panic!("expected Fetch, got {other:?}"),
            }
        }

        let err = reject(&["fetch", "--skip-dev", "--dev-only"]).to_string();
        assert!(
            err.contains("--dev-only") && err.contains("--skip-dev"),
            "the conflict has to name both flags, since either alone is valid: {err}"
        );
    }

    /// `--offline` is one invocation-wide flag rather than a copy per
    /// subcommand, because the switch everything consults is process-wide. It
    /// has to be accepted both before and after the subcommand, and on the
    /// commands that never declared it.
    #[test]
    fn offline_is_global() {
        for args in [
            vec!["--offline", "build"],
            vec!["build", "--offline"],
            vec!["fetch", "--offline"],
            vec!["lock", "--offline"],
        ] {
            assert!(
                parse_args(&args).offline,
                "`kargo {}` has to set the offline switch",
                args.join(" ")
            );
        }
    }

    #[test]
    fn build_accepts_every_flag_it_documents() {
        match parse_args(&[
            "build",
            "--target",
            "jvm",
            "--profile",
            "dev",
            "--release",
            "--flavor",
            "paid",
            "--variant",
            "paidDebug",
            "--all-variants",
            "--offline",
            "--timings",
        ])
        .command
        {
            Command::Build {
                target,
                profile,
                release,
                flavor,
                variant,
                all_variants,
                timings,
            } => {
                assert_eq!(target.as_deref(), Some("jvm"));
                assert_eq!(profile.as_deref(), Some("dev"));
                assert_eq!(flavor.as_deref(), Some("paid"));
                assert_eq!(variant.as_deref(), Some("paidDebug"));
                assert!(release && all_variants && timings);
            }
            other => panic!("expected Build, got {other:?}"),
        }
    }

    #[test]
    fn build_takes_the_short_target_and_profile_flags() {
        match parse_args(&["build", "-t", "js", "-p", "release"]).command {
            Command::Build { target, profile, .. } => {
                assert_eq!(target.as_deref(), Some("js"));
                assert_eq!(profile.as_deref(), Some("release"));
            }
            other => panic!("expected Build, got {other:?}"),
        }
    }

    #[test]
    fn run_passes_trailing_arguments_to_the_program() {
        // `args` is `last = true`, so everything after `--` belongs to the
        // program and must not be read as kargo's own flags.
        match parse_args(&["run", "--", "--verbose", "positional"]).command {
            Command::Run { args, .. } => assert_eq!(
                args,
                vec!["--verbose".to_string(), "positional".to_string()],
                "a flag after `--` is the program's, not kargo's"
            ),
            other => panic!("expected Run, got {other:?}"),
        }
    }

    #[test]
    fn run_without_trailing_arguments_has_none() {
        match parse_args(&["run", "-t", "jvm"]).command {
            Command::Run { target, args, .. } => {
                assert_eq!(target.as_deref(), Some("jvm"));
                assert!(args.is_empty());
            }
            other => panic!("expected Run, got {other:?}"),
        }
    }

    #[test]
    fn add_takes_a_coordinate_and_its_section_flags() {
        match parse_args(&[
            "add",
            "com.example:lib:1.0",
            "--dev",
            "--target",
            "jvm",
            "--flavor",
            "paid",
        ])
        .command
        {
            Command::Add(args) => {
                assert_eq!(args.dep, "com.example:lib:1.0");
                assert!(args.dev);
                assert_eq!(args.target.as_deref(), Some("jvm"));
                assert_eq!(args.flavor.as_deref(), Some("paid"));
            }
            other => panic!("expected Add, got {other:?}"),
        }
    }

    /// A coordinate may omit the version, and `--version` is the explicit
    /// spelling. Both have to reach the handler.
    #[test]
    fn add_accepts_a_versionless_coordinate_with_a_version_flag_and_a_rename() {
        match parse_args(&[
            "add",
            "io.ktor:ktor-server-core-jvm",
            "--version",
            "3.6.2",
            "--rename",
            "ktor-server",
        ])
        .command
        {
            Command::Add(args) => {
                assert_eq!(args.dep, "io.ktor:ktor-server-core-jvm");
                assert_eq!(args.version.as_deref(), Some("3.6.2"));
                assert_eq!(args.rename.as_deref(), Some("ktor-server"));
            }
            other => panic!("expected Add, got {other:?}"),
        }
    }

    #[test]
    fn add_leaves_the_version_unset_when_the_coordinate_omits_it() {
        match parse_args(&["add", "io.ktor:ktor-server-core-jvm"]).command {
            Command::Add(args) => {
                assert!(
                    args.version.is_none() && args.rename.is_none(),
                    "an absent flag is what sends `add` to the repositories for a version"
                );
            }
            other => panic!("expected Add, got {other:?}"),
        }
    }

    #[test]
    fn remove_is_reachable_as_rm() {
        // The alias is documented, so dropping it would break muscle memory.
        match parse_args(&["rm", "lib"]).command {
            Command::Remove { dep, .. } => assert_eq!(dep, "lib"),
            other => panic!("expected Remove, got {other:?}"),
        }
    }

    #[test]
    fn tree_parses_its_report_selectors() {
        match parse_args(&[
            "tree",
            "--depth",
            "2",
            "--duplicates",
            "--inverted",
            "--why",
            "com.example:lib",
            "--conflicts",
            "--licenses",
        ])
        .command
        {
            Command::Tree {
                depth,
                duplicates,
                inverted,
                why,
                conflicts,
                licenses,
            } => {
                assert_eq!(depth, Some(2));
                assert_eq!(why.as_deref(), Some("com.example:lib"));
                assert!(duplicates && inverted && conflicts && licenses);
            }
            other => panic!("expected Tree, got {other:?}"),
        }
    }

    #[test]
    fn a_non_numeric_tree_depth_is_rejected() {
        assert_eq!(
            reject(&["tree", "--depth", "deep"]).kind(),
            clap::error::ErrorKind::ValueValidation
        );
    }

    /// `build` takes `--release`; `test` does not, so a suite cannot be run
    /// against a release build. Pinned because the asymmetry reads as a bug
    /// when the flag is rejected, and because adding it later should be a
    /// deliberate change rather than an accident.
    #[test]
    fn test_does_not_accept_release_the_way_build_does() {
        assert!(
            matches!(
                parse_args(&["build", "--release"]).command,
                Command::Build { release: true, .. }
            ),
            "`build --release` is the flag this is contrasted with"
        );
        assert_eq!(
            reject(&["test", "--release"]).kind(),
            clap::error::ErrorKind::UnknownArgument
        );
    }

    #[test]
    fn toolchain_install_takes_a_bare_version() {
        match parse_args(&["toolchain", "install", "2.3.0"]).command {
            Command::Toolchain {
                action: ToolchainAction::Install { version, jdk, android },
            } => {
                assert_eq!(version.as_deref(), Some("2.3.0"));
                assert_eq!((jdk, android), (None, None));
            }
            other => panic!("expected toolchain install, got {other:?}"),
        }
    }

    #[test]
    fn the_sdk_flags_have_a_default_when_given_no_value() {
        // Declared `num_args = 0..=1` with a `default_missing_value`, so
        // `--jdk` on its own is 21 and `--android` on its own is 35. Those
        // defaults are the documented behaviour of the bare flags.
        match parse_args(&["toolchain", "install", "--jdk", "--android"]).command {
            Command::Toolchain {
                action: ToolchainAction::Install { jdk, android, .. },
            } => {
                assert_eq!(jdk.as_deref(), Some("21"));
                assert_eq!(android.as_deref(), Some("35"));
            }
            other => panic!("expected toolchain install, got {other:?}"),
        }
    }

    #[test]
    fn the_sdk_flags_take_an_explicit_value() {
        match parse_args(&["toolchain", "install", "--jdk", "17", "--android", "34"]).command {
            Command::Toolchain {
                action: ToolchainAction::Install { jdk, android, .. },
            } => {
                assert_eq!(jdk.as_deref(), Some("17"));
                assert_eq!(android.as_deref(), Some("34"));
            }
            other => panic!("expected toolchain install, got {other:?}"),
        }
    }

    #[test]
    fn toolchain_remove_separates_a_version_from_the_sdk_flags() {
        match parse_args(&["toolchain", "remove", "--jdk", "21", "--android"]).command {
            Command::Toolchain {
                action: ToolchainAction::Remove { version, jdk, android },
            } => {
                assert_eq!(version, None);
                assert_eq!(jdk.as_deref(), Some("21"));
                assert!(android, "`--android` is a bare flag here, not a level");
            }
            other => panic!("expected toolchain remove, got {other:?}"),
        }
    }

    #[test]
    fn toolchain_use_requires_a_version() {
        assert_eq!(
            reject(&["toolchain", "use"]).kind(),
            clap::error::ErrorKind::MissingRequiredArgument
        );
        assert!(matches!(
            parse_args(&["toolchain", "use", "2.3.0"]).command,
            Command::Toolchain {
                action: ToolchainAction::Use { .. }
            }
        ));
    }

    #[test]
    fn the_self_command_is_spelled_self_not_self_cmd() {
        // The variant is `SelfCmd` because `self` is a keyword; the rename is
        // what makes the documented spelling work.
        assert!(matches!(
            parse_args(&["self", "update", "--check"]).command,
            Command::SelfCmd {
                action: SelfAction::Update {
                    check: true,
                    force: false
                }
            }
        ));
    }

    #[test]
    fn the_cache_actions_each_parse() {
        /// The action behind `kargo cache <...>`, for a one-line comparison.
        fn action(args: &[&str]) -> String {
            match parse_args(args).command {
                Command::Cache { action } => format!("{action:?}"),
                other => panic!("expected Cache, got {other:?}"),
            }
        }

        assert_eq!(action(&["cache", "stats"]), "Stats");
        assert_eq!(action(&["cache", "clean"]), "Clean");
        assert_eq!(action(&["cache", "push"]), "Push");
        assert_eq!(
            action(&["cache", "stop-daemon"]),
            "StopDaemon",
            "a multi-word variant is reachable in kebab-case"
        );
    }

    #[test]
    fn a_nested_action_that_does_not_exist_is_rejected() {
        assert!(Cli::try_parse_from(["kargo", "cache", "obliterate"]).is_err());
        assert!(Cli::try_parse_from(["kargo", "toolchain", "frobnicate"]).is_err());
    }

    #[test]
    fn the_plugin_target_and_flavor_actions_carry_their_names() {
        assert!(matches!(
            parse_args(&["plugin", "install", "ktlint"]).command,
            Command::Plugin {
                action: PluginAction::Install { .. }
            }
        ));
        assert!(matches!(
            parse_args(&["target", "add", "js"]).command,
            Command::Target {
                action: TargetAction::Add { .. }
            }
        ));
        assert!(matches!(
            parse_args(&["flavor", "remove", "tier", "paid"]).command,
            Command::Flavor {
                action: FlavorAction::Remove { .. }
            }
        ));
        assert!(matches!(
            parse_args(&["variant", "info", "paidDebug"]).command,
            Command::Variant {
                action: VariantAction::Info { .. }
            }
        ));
    }

    #[test]
    fn help_and_version_are_reported_as_their_own_outcomes() {
        // clap returns these as errors so the caller exits 0 rather than
        // treating the printed help as a failure.
        assert_eq!(reject(&["--help"]).kind(), clap::error::ErrorKind::DisplayHelp);
        assert_eq!(reject(&["--version"]).kind(), clap::error::ErrorKind::DisplayVersion);
    }
}
