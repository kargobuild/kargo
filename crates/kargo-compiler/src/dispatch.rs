//! Target-agnostic compiler dispatch.
//!
//! Defines the [`TargetCompiler`] trait that all backend compilers implement,
//! and [`resolve`] which picks the correct backend for a given
//! [`KotlinTarget`]. Adding a new target backend requires implementing
//! `TargetCompiler` and registering it here — zero changes to the build
//! orchestration layer.

use std::path::PathBuf;

use kargo_core::target::KotlinTarget;
use kargo_toolchain::discovery::ToolchainPaths;

use crate::env::BuildEnv;
use crate::unit::{CompilationOutput, CompilationUnit};

/// Trait implemented by each target-specific compiler backend.
pub trait TargetCompiler {
    /// Compile the given unit and produce output artifacts.
    ///
    /// `sources` is the unit's sources already expanded, the way
    /// [`build_args`](crate::kotlinc::build_args) takes them: the caller has
    /// walked the generated directories to decide the unit is stale, and
    /// walking them again here is a second pass over the whole tree.
    ///
    /// # Errors
    ///
    /// Whatever the backend reports when it cannot be run at all. Code that
    /// does not compile is a failing [`CompilationOutput`], not an error.
    fn compile(&self, unit: &CompilationUnit, sources: &[PathBuf], env: &BuildEnv)
        -> miette::Result<CompilationOutput>;

    /// Type-check without producing permanent output artifacts.
    ///
    /// # Errors
    ///
    /// As [`compile`](Self::compile).
    fn check_only(
        &self,
        unit: &CompilationUnit,
        sources: &[PathBuf],
        env: &BuildEnv,
    ) -> miette::Result<CompilationOutput>;

    /// The target this compiler handles.
    fn target(&self) -> KotlinTarget;

    /// Path to the compiler binary for this target.
    fn compiler_binary(&self, toolchain: &ToolchainPaths) -> PathBuf;
}

/// What a compiler is resolved for.
pub struct Request {
    /// The target being compiled, which decides the backend.
    pub target: KotlinTarget,
    /// The Kotlin distribution to compile with.
    pub toolchain: ToolchainPaths,
    /// The JDK the compiler runs on.
    pub jdk_home: PathBuf,
    /// The daemon to compile in, or `None` for a fresh JVM per build.
    pub daemon: Option<crate::daemon::Daemon>,
}

/// Whether a backend that can compile `target` exists at all.
///
/// [`resolve`] answers for every target, but for the ones below it answers with
/// a backend whose every call is `NotImplemented`. A caller planning a build
/// over several targets needs to know that before it starts, so that a target
/// nothing can compile is left out with a reason rather than failing partway
/// through. Keep this in step with the arms of `resolve`.
pub fn is_implemented(target: KotlinTarget) -> bool {
    matches!(target, KotlinTarget::Jvm | KotlinTarget::Android)
}

/// The [`TargetCompiler`] backend for a given target.
pub fn resolve(request: Request) -> Box<dyn TargetCompiler> {
    match request.target {
        KotlinTarget::Jvm | KotlinTarget::Android => {
            let mut compiler = crate::kotlinc::JvmCompiler::new(request.target, request.toolchain, request.jdk_home);
            if let Some(daemon) = request.daemon {
                compiler = compiler.with_daemon(daemon);
            }
            Box::new(compiler)
        }
        KotlinTarget::Js => Box::new(crate::kotlinc_js::JsCompiler::new(request.target)),
        _ if request.target.is_native() => Box::new(crate::kotlinc_native::NativeCompiler::new(request.target)),
        _ => Box::new(UnsupportedCompiler(request.target)),
    }
}

// Stands in for targets with no backend yet, such as WASM without the native
// flag.
struct UnsupportedCompiler(KotlinTarget);

impl TargetCompiler for UnsupportedCompiler {
    fn compile(
        &self,
        _unit: &CompilationUnit,
        _sources: &[PathBuf],
        _env: &BuildEnv,
    ) -> miette::Result<CompilationOutput> {
        Err(kargo_util::errors::KargoError::NotImplemented {
            what: format!("Compilation for target {}", self.0),
            help: "JVM targets build today; see https://kargo.build/status.html".to_string(),
        }
        .into())
    }

    fn check_only(
        &self,
        _unit: &CompilationUnit,
        _sources: &[PathBuf],
        _env: &BuildEnv,
    ) -> miette::Result<CompilationOutput> {
        Err(kargo_util::errors::KargoError::NotImplemented {
            what: format!("Type-checking for target {}", self.0),
            help: "JVM targets type-check today; see https://kargo.build/status.html".to_string(),
        }
        .into())
    }

    fn target(&self) -> KotlinTarget {
        self.0
    }

    fn compiler_binary(&self, _toolchain: &ToolchainPaths) -> PathBuf {
        PathBuf::from("unsupported")
    }
}
