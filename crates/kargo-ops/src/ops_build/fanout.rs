//! Which targets one `kargo build` covers, and why it leaves the rest out.
//!
//! A multiplatform project declares targets this host cannot build and targets
//! Kargo cannot build yet. Compiling them anyway reports a compiler failure for
//! something the developer could not have done differently, so they are named
//! and left out instead, and the build still succeeds on what it did cover.

use std::path::Path;
use std::time::Instant;

use kargo_core::manifest::Manifest;
use kargo_core::target::KotlinTarget;
use kargo_util::errors::KargoError;
use kargo_util::ui;

use super::{backend, package, prepare, report_outcome, result_of, units};
use super::{BuildOptions, BuildResult, Phase, Prepared};

/// Why a declared target is not part of this build.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Skip {
    /// Nothing on this host can compile it, whatever Kargo supports.
    WrongHost,
    /// Kargo has no backend for it yet.
    Unsupported,
    /// Its source sets hold no Kotlin.
    NoSources,
}

impl Skip {
    /// What to tell the developer, in the imperative the rest of the output
    /// uses.
    pub fn explanation(self, target: KotlinTarget) -> String {
        match self {
            Self::WrongHost => format!("{target} needs a macOS host"),
            Self::Unsupported => format!("{target} is not supported yet"),
            Self::NoSources => format!("{target} has no sources"),
        }
    }
}

/// Why `target` cannot be built here, or `None` when it can.
///
/// The host comes first because it is the permanent answer: a Linux machine
/// will not build for iOS however much of Kotlin/Native Kargo grows, and
/// saying "not supported yet" there would promise a release that fixes it.
fn skip_reason(target: KotlinTarget) -> Option<Skip> {
    if target.is_apple() && !cfg!(target_os = "macos") {
        return Some(Skip::WrongHost);
    }
    if !kargo_compiler::dispatch::is_implemented(target) {
        return Some(Skip::Unsupported);
    }
    None
}

/// The targets a build covers, and the declared ones it does not.
struct Selection {
    /// Every target this build will compile, in the order the manifest
    /// declares them.
    building: Vec<KotlinTarget>,
    /// The declared targets left out, each with the reason.
    skipped: Vec<(KotlinTarget, Skip)>,
}

impl Selection {
    /// Say which declared targets are being left out and why.
    ///
    /// One line each rather than one line listing them: a reader scanning for
    /// their own target finds it on its own line.
    fn report(&self) {
        for (target, why) in &self.skipped {
            ui::status_info("Skipping", &why.explanation(*target));
        }
    }
}

/// What `kargo build` covers: every declared target it can build, or just the
/// one `requested` names.
///
/// # Errors
///
/// `KargoError::Manifest` if `requested` is not a target this project
/// declares, and `KargoError::NotImplemented` if it is one that cannot be
/// built here — an explicit `--target` is a question, and silently skipping it
/// would answer by doing nothing and reporting success.
fn select(manifest: &Manifest, requested: Option<&str>) -> miette::Result<Selection> {
    if let Some(name) = requested {
        let target = crate::context::declared_target(manifest, name)?;
        if let Some(why) = skip_reason(target) {
            return Err(KargoError::NotImplemented {
                what: why.explanation(target),
                help: "see https://kargo.build/status.html for what builds today".to_string(),
            }
            .into());
        }
        return Ok(Selection {
            building: vec![target],
            skipped: Vec::new(),
        });
    }

    let mut selection = Selection {
        building: Vec::new(),
        skipped: Vec::new(),
    };
    for target in crate::context::declared_targets(manifest)? {
        match skip_reason(target) {
            Some(why) => selection.skipped.push((target, why)),
            None => selection.building.push(target),
        }
    }
    Ok(selection)
}

/// What a build covering several targets produced.
pub struct Built {
    /// One result per target that was compiled, in declaration order.
    pub targets: Vec<BuildResult>,
    /// The declared targets left out, each with the reason, already reported.
    pub skipped: Vec<(KotlinTarget, Skip)>,
}

impl Built {
    /// Whether every target that was built succeeded. A failure is reported as
    /// an error instead, so this is never `false` today.
    pub fn success(&self) -> bool {
        self.targets.iter().all(|target| target.success)
    }
}

/// One target's build, loaded and prepared, waiting for the compiler.
///
/// Owns what a [`Phase`] borrows: every target's context has to outlive the
/// one plan they are all compiled from.
struct Ready {
    ctx: crate::BuildContext,
    prepared: Prepared,
    daemon: Option<kargo_compiler::daemon::Daemon>,
    buildtools: Option<kargo_compiler::buildtools::Toolchain>,
}

/// Build every target the project declares, or the one `--target` names.
///
/// The targets this host or this Kargo cannot build are named and left out
/// rather than handed to a compiler that will refuse them, so a multiplatform
/// project builds what it can in one command.
///
/// # Errors
///
/// Whatever loading the context, preparing the generated sources, compiling and
/// packaging report, and `KargoError::NotImplemented` if `--target` named a
/// target that cannot be built here.
pub async fn build_all(project_dir: &Path, opts: &BuildOptions) -> miette::Result<Built> {
    let start = Instant::now();

    if opts.offline && !opts.quiet {
        ui::status_info("Offline", "resolving from the local cache only");
    }

    // The manifest decides the targets and the targets decide which SDKs have
    // to be there, so selection comes first: a project declaring an iOS target
    // on a host with no Xcode still builds its JVM one.
    let manifest = crate::ops_setup::load_manifest(project_dir)?;
    let selection = select(&manifest, opts.target.as_deref())?;
    if !opts.quiet {
        selection.report();
    }

    let shared =
        crate::context::Shared::load(project_dir, opts.profile.as_deref(), opts.release, &selection.building).await?;
    if opts.verbose {
        crate::ops_setup::print_preflight_summary(&shared.preflight);
        ui::blank();
    }

    let (ready, skipped) = prepare_each(&shared, selection, opts).await?;
    if ready.is_empty() {
        ui::status_warn("Warning", "no Kotlin source files to compile");
        return Ok(Built {
            targets: Vec::new(),
            skipped,
        });
    }

    let targets = compile_each(ready, opts, start)?;
    Ok(Built { targets, skipped })
}

// Every target that is going to be compiled, loaded and with its generated
// sources on disk, plus whatever was left out along the way.
//
// Sequential: preparation runs the annotation processors, which write into one
// generated tree per target but share the one artifact cache underneath.
async fn prepare_each(
    shared: &crate::context::Shared,
    selection: Selection,
    opts: &BuildOptions,
) -> miette::Result<(Vec<Ready>, Vec<(KotlinTarget, Skip)>)> {
    let mut ready = Vec::new();
    let mut skipped = selection.skipped;

    for target in selection.building {
        let ctx = crate::BuildContext::for_target(shared, target)?;
        let prepared = prepare(&ctx, opts).await?;
        // Per target rather than once for the project: a project can hold
        // `jvmMain` and no `iosMain`, which is one target to build rather than
        // an empty one to report as a failure.
        if !prepared.has_sources() {
            skipped.push((target, Skip::NoSources));
            if !opts.quiet {
                ui::status_info("Skipping", &Skip::NoSources.explanation(target));
            }
            continue;
        }

        if !opts.quiet {
            ui::status("Compiling", &compiling_line(&ctx));
        }
        let daemon = backend::daemon(&ctx);
        let buildtools = backend::provision(&ctx, prepared.cache(), daemon.clone()).await;
        ready.push(Ready {
            ctx,
            prepared,
            daemon,
            buildtools,
        });
    }

    Ok((ready, skipped))
}

// One plan over every target, then each target's own jar. Packaging runs while
// the phases are still borrowed, and the contexts are taken apart afterwards:
// a `BuildResult` owns the context its target was built with.
fn compile_each(ready: Vec<Ready>, opts: &BuildOptions, start: Instant) -> miette::Result<Vec<BuildResult>> {
    let phases: Vec<Phase<'_>> = ready
        .iter()
        .map(|target| Phase {
            buildtools: target.buildtools.as_ref(),
            daemon: target.daemon.as_ref(),
            ..target.prepared.phase(&target.ctx, opts)
        })
        .collect();

    let compiled = super::schedule::run_every_target(&phases).inspect_err(|_| {
        for target in &ready {
            package::invalidate(&target.ctx);
        }
    })?;

    let mut jars = Vec::with_capacity(phases.len());
    for (phase, compilation) in phases.iter().zip(&compiled) {
        let jar = package::package_output(
            *phase,
            &compilation.units,
            &units::resource_roots(phase.ctx),
            compilation.compiled(),
        )
        // Every target that has not been packaged yet, not just this one: the
        // ones behind it keep the marker their last build left, and a retry
        // would read that as a jar already holding what was just compiled.
        .inspect_err(|_| {
            for behind in phases.iter().skip(jars.len()) {
                package::invalidate(behind.ctx);
            }
        })?;
        if !opts.quiet {
            report_outcome(*phase, compilation, jar.as_deref(), start.elapsed());
        }
        jars.push(jar);
    }
    drop(phases);

    Ok(ready
        .into_iter()
        .zip(compiled)
        .zip(jars)
        .map(|((target, compilation), jar)| result_of(target.ctx, compilation.units, jar))
        .collect())
}

fn compiling_line(ctx: &crate::BuildContext) -> String {
    format!(
        "{} v{} ({} {})",
        ctx.manifest.package.name, ctx.manifest.package.version, ctx.target, ctx.profile_name
    )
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
    fn every_declared_target_that_can_be_built_is() {
        let selection = select(&manifest("[targets.jvm]\n[targets.android]\n"), None).expect("both are declared");

        assert_eq!(
            selection.building,
            vec![KotlinTarget::Android, KotlinTarget::Jvm],
            "one command covers the project, which is the whole point of declaring more than one"
        );
        assert!(selection.skipped.is_empty(), "nothing stands in the way of either");
    }

    #[test]
    fn a_target_with_no_backend_is_skipped_rather_than_failed() {
        let selection = select(&manifest("[targets.jvm]\n[targets.js]\n"), None).expect("both are declared");

        assert_eq!(selection.building, vec![KotlinTarget::Jvm], "the JVM still builds");
        assert_eq!(
            selection.skipped,
            vec![(KotlinTarget::Js, Skip::Unsupported)],
            "a compiler failure for a target nobody could have built reads as the project's fault"
        );
    }

    #[test]
    fn an_apple_target_off_a_mac_names_the_host_rather_than_the_backend() {
        let reason = skip_reason(KotlinTarget::IosArm64);

        let expected = match cfg!(target_os = "macos") {
            true => Skip::Unsupported,
            false => Skip::WrongHost,
        };
        assert_eq!(
            reason,
            Some(expected),
            "off a Mac the host is the permanent answer, and saying `not supported yet` there \
             would promise a release that fixes it"
        );
    }

    #[test]
    fn a_requested_target_that_cannot_be_built_is_an_error() {
        let refused = select(&manifest("[targets.jvm]\n[targets.js]\n"), Some("js"));

        assert!(
            refused.is_err(),
            "skipping what was asked for would do nothing and report success"
        );
    }

    #[test]
    fn a_requested_target_narrows_the_build_to_it() {
        let selection = select(&manifest("[targets.jvm]\n[targets.android]\n"), Some("jvm")).expect("jvm is declared");

        assert_eq!(
            selection.building,
            vec![KotlinTarget::Jvm],
            "--target is how a multi-target project builds one of them"
        );
    }

    #[test]
    fn a_requested_target_the_project_does_not_declare_is_an_error() {
        let refused = select(&manifest("[targets.jvm]\n"), Some("js"));

        assert!(
            refused.is_err(),
            "the usual cause is a typo, and building the JVM instead hides it"
        );
    }

    #[test]
    fn a_target_key_that_is_not_a_target_is_refused() {
        let refused = select(
            &manifest(
                "[targets.jmv]
",
            ),
            None,
        );

        assert!(
            refused.is_err(),
            "dropping the key would build for the JVM and report success, with the typo still              in the file"
        );
    }

    #[test]
    fn a_manifest_declaring_no_targets_builds_for_the_jvm() {
        let selection = select(&manifest(""), None).expect("a bare manifest is valid");

        assert_eq!(
            selection.building,
            vec![KotlinTarget::Jvm],
            "a single-target project should not have to say so"
        );
    }
}
