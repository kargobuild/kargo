//! The spinner that says which phase of the build is running.
//!
//! A build does four slow things behind two status lines — annotation
//! processing, the compile, and the jar, after generating `BuildConfig.kt` —
//! and none of them used to say so while they ran. Each phase routes its own
//! subprocess through [`during`], so the line on the stream always names what
//! is being waited on.

use kargo_compiler::unit::CompilationUnit;
use kargo_util::ui;

use super::Phase;

/// Run `work` under a spinner naming the phase it covers.
///
/// Quiet is the build's own flag rather than `ui`'s verbosity: `kargo run` and
/// `kargo test` build with `quiet` set because the stream belongs to the
/// program they are about to run, while the invocation itself is not `-q`.
/// Everything else the spinner has to stay out of the way of — `-q`, a
/// redirected stream, a diagnostic printed the moment the work fails — is
/// [`ui::while_spinning`]'s to decide.
///
/// A concurrent build has no spinner at all: there is one line for a spinner to
/// redraw, so several units in flight would each erase the others'. Those
/// builds report through [`announce`] instead.
pub(crate) fn during<T>(phase: Phase<'_>, label: &str, work: impl FnOnce() -> T) -> T {
    match phase.opts.quiet || phase.concurrent {
        true => work(),
        false => ui::while_spinning(label, work),
    }
}

/// Name the unit a concurrent build is starting on.
pub(crate) fn announce(phase: Phase<'_>, unit: &CompilationUnit) {
    if let Some(line) = announcement(phase, unit) {
        ui::status("Compiling", &line);
    }
}

// One whole line per unit as it starts, rather than a spinner tracking all of
// them: two units starting at once cannot garble each other's line, and what
// the build is waiting on stays on the stream. `None` when there is no second
// unit to confuse the line with, which is where the spinner reports better.
fn announcement(phase: Phase<'_>, unit: &CompilationUnit) -> Option<String> {
    (phase.concurrent && !phase.opts.quiet).then(|| format!("{} ({} source file(s))", unit.name, unit.sources.len()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops_build::tests::fixture;
    use crate::ops_build::BuildOptions;

    /// Both branches have to run the work exactly once: the quiet one is the
    /// only path `kargo run` and `kargo test` ever take.
    #[test]
    fn the_work_runs_and_its_value_is_returned_whether_or_not_it_is_spun() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let ctx = fixture::context(tmp.path(), fixture::manifest(""));
        let cache = kargo_maven::cache::LocalCache::new(tmp.path());

        for quiet in [true, false] {
            let opts = BuildOptions {
                quiet,
                ..BuildOptions::default()
            };
            let phase = fixture::phase(&ctx, &cache, &opts);
            let mut runs = 0;

            let returned = during(phase, "Packaging demo-0.1.0.jar", || {
                runs += 1;
                "done"
            });

            assert_eq!(runs, 1, "quiet = {quiet} must not skip or repeat the phase");
            assert_eq!(returned, "done", "quiet = {quiet} must hand the work's value back");
        }
    }

    #[test]
    fn a_concurrent_phase_runs_the_work_without_claiming_the_spinner_line() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let ctx = fixture::context(tmp.path(), fixture::manifest(""));
        let cache = kargo_maven::cache::LocalCache::new(tmp.path());
        let opts = BuildOptions::default();
        let phase = Phase {
            concurrent: true,
            ..fixture::phase(&ctx, &cache, &opts)
        };
        let mut runs = 0;

        let returned = during(phase, "Compiling 3 source file(s)...", || {
            runs += 1;
            "done"
        });

        assert_eq!(runs, 1, "the work still has to run exactly once");
        assert_eq!(
            returned, "done",
            "a build that overlaps its units loses the spinner, not the compile"
        );
    }

    #[test]
    fn a_concurrent_build_names_the_unit_it_is_starting_on() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let ctx = fixture::context(tmp.path(), fixture::manifest(""));
        let cache = kargo_maven::cache::LocalCache::new(tmp.path());
        let opts = BuildOptions::default();
        let mut unit = fixture::main_unit(&ctx);
        unit.name = "jvmMain".to_string();
        unit.sources = vec![tmp.path().join("Jvm.kt"), tmp.path().join("More.kt")];
        let phase = Phase {
            concurrent: true,
            ..fixture::phase(&ctx, &cache, &opts)
        };

        assert_eq!(
            announcement(phase, &unit).as_deref(),
            Some("jvmMain (2 source file(s))"),
            "with no spinner this line is the only thing on the stream while the unit compiles"
        );
        announce(phase, &unit);
    }

    #[test]
    fn a_build_with_one_unit_keeps_its_spinner_and_announces_nothing() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let ctx = fixture::context(tmp.path(), fixture::manifest(""));
        let cache = kargo_maven::cache::LocalCache::new(tmp.path());
        let opts = BuildOptions::default();
        let phase = fixture::phase(&ctx, &cache, &opts);

        assert!(
            announcement(phase, &fixture::main_unit(&ctx)).is_none(),
            "a single-target project would get a status line and a spinner saying the same thing"
        );
    }

    #[test]
    fn a_quiet_build_announces_nothing_even_with_units_in_flight() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let ctx = fixture::context(tmp.path(), fixture::manifest(""));
        let cache = kargo_maven::cache::LocalCache::new(tmp.path());
        let opts = BuildOptions {
            quiet: true,
            ..BuildOptions::default()
        };
        let phase = Phase {
            concurrent: true,
            ..fixture::phase(&ctx, &cache, &opts)
        };

        assert!(
            announcement(phase, &fixture::main_unit(&ctx)).is_none(),
            "`kargo run` and `kargo test` own the stream for the program they are about to run"
        );
    }
}
