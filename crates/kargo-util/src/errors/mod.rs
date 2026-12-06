//! Kargo's error type.
//!
//! Every variant carries a diagnostic code and, where there is a sensible next
//! step, a `help` line that miette prints under the message. A variant exists
//! when it can say something a generic message cannot: which file to look at,
//! which command to run, which tool is missing.
//!
//! [`KargoError::exit_code`] maps a failure onto the process exit status, so
//! scripts can branch on the kind of failure rather than parsing output. That
//! mapping, and the codes it returns, are a documented interface of their own
//! and live in `exit`.

use miette::Diagnostic;
use thiserror::Error;

mod exit;

pub use exit::{EXIT_BUILD, EXIT_FAILURE, EXIT_MANIFEST, EXIT_NETWORK, EXIT_RESOLUTION, EXIT_TOOLCHAIN, EXIT_USAGE};

/// Unified error type for all Kargo operations.
#[derive(Debug, Error, Diagnostic)]
pub enum KargoError {
    /// I/O operation failed, with no path context to add.
    #[error("I/O error: {0}")]
    #[diagnostic(code(kargo::io))]
    Io(#[from] std::io::Error),

    /// A filesystem operation failed where the path matters.
    #[error("{message}")]
    #[diagnostic(
        code(kargo::fs),
        help("Check that the path exists, is writable, and that the disk is not full")
    )]
    Fs {
        /// What failed, including the path it failed on.
        message: String,
    },

    /// Invalid or malformed manifest (e.g. Kargo.toml).
    #[error("Manifest error: {message}")]
    #[diagnostic(
        code(kargo::manifest),
        help("Check Kargo.toml against the manifest reference: https://kargo.build/reference/manifest.html")
    )]
    Manifest {
        /// What is wrong, naming the key or section where possible.
        message: String,
    },

    /// The lockfile could not be read, parsed, or written.
    #[error("Lockfile error: {message}")]
    #[diagnostic(
        code(kargo::lockfile),
        help("Delete Kargo.lock and run `kargo lock` to regenerate it")
    )]
    Lockfile {
        /// What is wrong, and which of read, parse or write it was.
        message: String,
    },

    /// The global config at `~/.kargo/config.toml` is unusable.
    #[error("Config error: {message}")]
    #[diagnostic(
        code(kargo::config),
        help("Check ~/.kargo/config.toml, or delete it to fall back to the defaults")
    )]
    Config {
        /// What is wrong with the file, as the parser reported it.
        message: String,
    },

    /// A project template could not be read or rendered.
    #[error("Template error: {message}")]
    #[diagnostic(
        code(kargo::template),
        help("This is a bug in Kargo; please report it at https://github.com/kargobuild/kargo/issues")
    )]
    Template {
        /// What failed: reading the template, or rendering it.
        message: String,
    },

    /// The requested template does not exist.
    #[error("Unknown template `{name}`")]
    #[diagnostic(code(kargo::unknown_template), help("Available templates: {available}"))]
    UnknownTemplate {
        /// The template that was asked for.
        name: String,
        /// The ones that exist, comma-separated, for the help line.
        available: String,
    },

    /// The target path is already occupied.
    #[error("{what} already exists")]
    #[diagnostic(
        code(kargo::already_exists),
        help("Pick a different name, or run `kargo init` inside an existing directory")
    )]
    AlreadyExists {
        /// The path that is already there.
        what: String,
    },

    /// The command was invoked incorrectly.
    #[error("{message}")]
    #[diagnostic(code(kargo::usage), help("{help}"))]
    Usage {
        /// What was wrong with the invocation.
        message: String,
        /// The correct forms, one per line.
        help: String,
    },

    /// Dependency resolution failed (version conflicts, missing deps, etc.).
    #[error("Dependency resolution failed: {message}")]
    #[diagnostic(
        code(kargo::resolution),
        help("Run `kargo tree --conflicts` to see how versions were resolved")
    )]
    Resolution {
        /// Which coordinate could not be resolved, and why.
        message: String,
    },

    /// A dependency was named that the manifest does not declare.
    #[error("Dependency `{name}` is not in Kargo.toml")]
    #[diagnostic(
        code(kargo::dependency_not_found),
        help("Dependencies are addressed by manifest key, not coordinate; `kargo tree` lists them")
    )]
    DependencyNotFound {
        /// The dependency key as the caller spelled it.
        name: String,
    },

    /// A dependency publishes Gradle Module Metadata, but none of its
    /// variants is one the target being built can consume.
    #[error("{coordinate} publishes no variant for target {target}")]
    #[diagnostic(
        code(kargo::no_variant),
        help("It publishes: {available}. Drop the dependency for this target, or depend on the platform artifact by its own coordinate")
    )]
    NoVariant {
        /// `group:artifact:version` of the dependency.
        coordinate: String,
        /// The target that could not consume it.
        target: String,
        /// Every variant the module publishes, comma-separated.
        available: String,
    },

    /// Gradle Module Metadata pointed from one coordinate to another far
    /// enough to be a cycle rather than a publication.
    #[error("{coordinate} is {limit} variant redirects from the dependency that asked for it")]
    #[diagnostic(
        code(kargo::variant_redirects),
        help("The module metadata points in a circle or a chain this long, which no publication does. Depend on the platform artifact by its own coordinate")
    )]
    VariantRedirects {
        /// `group:artifact:version` the chain reached.
        coordinate: String,
        /// How many hops are allowed before the chain is refused.
        limit: usize,
    },

    /// A Maven repository returned something unparseable.
    #[error("Maven metadata error: {message}")]
    #[diagnostic(
        code(kargo::maven_metadata),
        help("The repository may have returned a malformed or partial response; retry, or use --offline to work from the cache")
    )]
    MavenMetadata {
        /// What could not be parsed, and from which repository.
        message: String,
    },

    /// A downloaded or cached artifact did not match its expected checksum.
    #[error("{message}")]
    #[diagnostic(
        code(kargo::checksum),
        help("The cached artifact may be corrupt; `kargo fetch` replaces it, and `kargo self clean` empties the artifact cache if that is not enough")
    )]
    Checksum {
        /// The coordinate, the expected digest and the actual one.
        message: String,
    },

    /// A self-update download could not be verified against the checksums the
    /// release publishes. Distinct from `Checksum`, whose next step is to clear
    /// the artifact cache: here there is nothing cached, the file is a binary
    /// about to replace the running one, and the only safe move is not to
    /// install it.
    #[error("{message}")]
    #[diagnostic(
        code(kargo::self_update_integrity),
        help("The update was not installed. Download it yourself from https://github.com/kargobuild/kargo/releases/latest and check it against sha256sums.txt before replacing the binary")
    )]
    SelfUpdateIntegrity {
        /// Which asset failed, and what was expected of it.
        message: String,
    },

    /// `self update` was asked to replace a binary a package manager owns.
    #[error("Kargo was installed with {manager}, which manages this binary")]
    #[diagnostic(
        code(kargo::managed_install),
        help("Update it with `{update}`. `kargo self update --force` replaces the file anyway, and {manager} then reports a version it did not install")
    )]
    ManagedInstall {
        /// The package manager that placed the file, as a user would name it.
        manager: String,
        /// The command that updates Kargo on that channel.
        update: String,
    },

    /// A repository asked Kargo to slow down, and went on asking.
    ///
    /// Separate from [`Network`](KargoError::Network) because the next step is
    /// different: nothing is wrong with the connection, and the advice to check
    /// it wastes the reader's time.
    #[error("Rate limited: {url} after {attempts} attempts")]
    #[diagnostic(
        code(kargo::rate_limited),
        help("The repository is throttling this address. Wait and retry, authenticate to raise the limit, configure a mirror in [repositories], or warm the cache with `kargo fetch` when it lets up and work from it with --offline")
    )]
    RateLimited {
        /// The URL that kept being refused.
        url: String,
        /// How many times it was asked.
        attempts: u32,
    },

    /// Network request or download failed.
    #[error("Network error: {message}")]
    #[diagnostic(
        code(kargo::network),
        help("Check your connection and proxy settings, or use --offline to build from the cache")
    )]
    Network {
        /// The URL and what went wrong reaching it.
        message: String,
    },

    /// Not in the cache, and `--offline` forbids fetching it. Distinct from
    /// [`Network`](KargoError::Network): nothing was attempted, so there is no
    /// connection to diagnose -- the question is what the cache is missing.
    #[error("Offline: {wanted} is not in the cache")]
    #[diagnostic(
        code(kargo::offline),
        help("Looked in {looked_in}. Run the same command without --offline, or `kargo fetch`, to populate the cache")
    )]
    Offline {
        /// What was wanted: a coordinate, a URL, or a toolchain version.
        wanted: String,
        /// Where Kargo looked for it.
        looked_in: String,
    },

    /// Toolchain (Kotlin/Java) discovery or configuration failed.
    #[error("Toolchain error: {message}")]
    #[diagnostic(
        code(kargo::toolchain),
        help("Run `kargo toolchain list` to see what is installed, or `kargo self info` for the full environment")
    )]
    Toolchain {
        /// What is missing or unusable, and which version was wanted.
        message: String,
    },

    /// An executable or JAR that a build step needs is missing.
    #[error("{tool} not found at {path}")]
    #[diagnostic(
        code(kargo::missing_tool),
        help("Run `kargo toolchain install` to repair the toolchain, or set JAVA_HOME if this is a JDK tool")
    )]
    MissingTool {
        /// The tool's name, as a user would install it.
        tool: String,
        /// Where it was looked for, so a wrong `home` is visible.
        path: String,
    },

    /// A child process could not be started.
    #[error("Failed to run {program}: {message}")]
    #[diagnostic(
        code(kargo::process_spawn),
        help("Check that {program} is executable and on PATH; `kargo self info` shows the paths Kargo resolved")
    )]
    ProcessSpawn {
        /// The program that could not be started.
        program: String,
        /// The operating system's reason.
        message: String,
    },

    /// Compilation of Kotlin or native code failed.
    #[error("Compilation failed: {message}")]
    #[diagnostic(
        code(kargo::compilation),
        help("Fix the diagnostics printed above; `kargo check` re-runs the type-check alone")
    )]
    Compilation {
        /// The compiler's own diagnostics, relayed.
        message: String,
    },

    /// An annotation processor reported an error, or crashed.
    ///
    /// Separate from [`Compilation`](KargoError::Compilation) so the failure
    /// can name the processor rather than read as an opaque javac error.
    #[error("{processor} failed during annotation processing: {message}")]
    #[diagnostic(
        code(kargo::annotation_processing),
        help("Fix the processor diagnostics printed above. {processor} is declared in Kargo.toml; `kargo tree` shows what it pulls in")
    )]
    AnnotationProcessing {
        /// The processor that failed, so the user knows what to remove.
        processor: String,
        /// What it reported, or how it crashed.
        message: String,
    },

    /// Tests ran and did not pass.
    #[error("{message}")]
    #[diagnostic(
        code(kargo::test_failure),
        help("Re-run a single test with `kargo test --filter <name>`")
    )]
    TestFailure {
        /// A summary of what failed; the run's own output is relayed separately.
        message: String,
    },

    /// No tests were discovered or matched.
    #[error("{message}")]
    #[diagnostic(code(kargo::no_tests), help("{help}"))]
    NoTestsFound {
        /// What was searched: the filter, or the source set.
        message: String,
        /// How to widen the search.
        help: String,
    },

    /// `kargo run` could not determine what to execute.
    #[error("Could not determine the main class")]
    #[diagnostic(
        code(kargo::main_class),
        help("Set `main-class` under [package] in Kargo.toml, e.g. main-class = \"com.example.MainKt\"")
    )]
    MainClassNotFound,

    /// The program `kargo run` launched exited non-zero.
    ///
    /// Carries the child's status so [`exit_code`](KargoError::exit_code) can
    /// pass it through, rather than flattening every failure to 1.
    #[error("Program exited with code {code}")]
    #[diagnostic(code(kargo::program_failed))]
    ProgramFailed {
        /// The child's exit status, passed through unchanged.
        code: i32,
    },

    /// A version string could not be parsed.
    #[error("{message}")]
    #[diagnostic(
        code(kargo::version),
        help("Versions must be semver, e.g. 2.0.21; see https://semver.org")
    )]
    Version {
        /// The string that would not parse, and what was expected.
        message: String,
    },

    /// The command or target parses but is not built yet.
    ///
    /// `help` says what does work instead, which is the part a caller actually
    /// needs; the status page alone does not tell them what to do right now.
    #[error("{what} is not implemented yet")]
    #[diagnostic(code(kargo::not_implemented), help("{help}"))]
    NotImplemented {
        /// The command or target that is not built yet.
        what: String,
        /// What works instead, right now.
        help: String,
    },

    /// Catch-all. Prefer a variant above: it can name a next step, and this
    /// cannot.
    #[error("{message}")]
    #[diagnostic(code(kargo::error))]
    Generic {
        /// The whole message, since there is no structure to carry.
        message: String,
    },
}

/// Convenience alias for `miette::Result<T>`.
pub type KargoResult<T> = miette::Result<T>;
