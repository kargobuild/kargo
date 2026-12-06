//! Phase 3 of the build: copy resources beside the classes and package both
//! into a jar.

use std::path::{Path, PathBuf};

use kargo_compiler::fingerprint;
use kargo_compiler::unit::CompilationUnit;
use kargo_util::errors::KargoError;
use kargo_util::ui;

use super::progress;
use super::Phase;

/// Stage the resources and build the jar, unless both halves of it — the
/// classes and the staged resources — are already in the one on disk.
///
/// Resources reach no compiler, so a resource-only edit leaves the compile
/// fingerprint untouched and `compiled` false. That used to skip the jar step
/// along with the compile, and the packaged artifact kept the old resource for
/// as long as no Kotlin file changed — invisible under `kargo run` and
/// `kargo test`, which read the staged directory rather than the jar, so the
/// stale value only ever showed up in what was shipped.
pub(super) fn package_output(
    phase: Phase<'_>,
    units: &[CompilationUnit],
    roots: &[PathBuf],
    compiled: bool,
) -> miette::Result<Option<PathBuf>> {
    let ctx = phase.ctx;
    let packaged = Packaged::of(ctx, units, roots);
    let moved = packaged.changed();

    if moved {
        clear(&ctx.resources_dir);
    }
    copy_resources(roots, &ctx.resources_dir);

    // One name for both exits below: a build that packaged nothing reports the
    // jar a packaging one would have written.
    let jar = format!("{}-{}.jar", ctx.manifest.package.name, ctx.manifest.package.version);
    let jar_path = ctx.build_dir.join("output").join(&jar);

    if !compiled {
        if !moved {
            return Ok(existing(&jar_path));
        }
        ui::detail("resources: changed (repackaging)");
    }

    match write_jar(phase, units, &jar, &jar_path)? {
        Some(path) => {
            packaged.mark()?;
            Ok(Some(path))
        }
        // Nothing was written -- no `jar` tool, or no classes to put in one --
        // so the marker stays where it was and the next build tries again.
        None => Ok(existing(&jar_path)),
    }
}

// Spun while it runs: `jar` is a JVM launch over every class the compile
// produced, which is long enough to be worth attributing.
fn write_jar(
    phase: Phase<'_>,
    units: &[CompilationUnit],
    jar: &str,
    jar_path: &Path,
) -> miette::Result<Option<PathBuf>> {
    let ctx = phase.ctx;
    if let Some(output_dir) = jar_path.parent() {
        std::fs::create_dir_all(output_dir).map_err(KargoError::Io)?;
    }

    let class_dirs: Vec<PathBuf> = units.iter().map(|unit| unit.output_dir.clone()).collect();
    progress::during(phase, &format!("Packaging {jar}..."), || {
        package_jar(&Jar {
            jdk_home: &ctx.preflight.jdk.home,
            class_dirs: &class_dirs,
            resources_dir: &ctx.resources_dir,
            jar_path,
            main_class: ctx.manifest.package.main_class.as_deref(),
        })
    })
}

fn existing(jar_path: &Path) -> Option<PathBuf> {
    jar_path.is_file().then(|| jar_path.to_path_buf())
}

fn holds_something(dir: &Path) -> bool {
    dir.is_dir()
        && std::fs::read_dir(dir)
            .map(|rd| rd.flatten().next().is_some())
            .unwrap_or(false)
}

// The directory itself stays: `kargo run` and `kargo test` put it on the
// classpath, and `copy_resources` needs it to copy into. Copying never removes,
// so without this a resource deleted from the source tree stays staged and keeps
// being packaged for the life of the build directory.
fn clear(resources_dir: &Path) {
    let _ = std::fs::remove_dir_all(resources_dir);
    if let Err(e) = std::fs::create_dir_all(resources_dir) {
        tracing::warn!("Failed to re-create {}: {e}", resources_dir.display());
    }
}

// One jar is packaged from every source set's resources and every unit's
// classes, so this marker is the packaging phase's and not any one unit's.
const PACKAGE_MARKER: &str = "package";

/// Forget what the jar was packaged from, so the next build packages again.
///
/// A build that fails has still written whatever the units that succeeded
/// compiled, and it does not reach packaging, so the jar on disk no longer
/// matches the classes beside it. The marker is resources and unit names, which
/// a later build can match while the classes under them have moved: reverting
/// the edit that broke the build leaves every unit current again, and the stale
/// jar would be returned as though it were this build's.
pub(super) fn invalidate(ctx: &crate::BuildContext) {
    let fp_dir = fingerprint::storage_dir(&ctx.project_dir, ctx.target.kebab_name(), &ctx.profile_name);
    if let Err(e) = fingerprint::save_resources(&fp_dir, PACKAGE_MARKER, "") {
        tracing::warn!("could not invalidate the packaging marker: {e}");
    }
}

/// What the jar on disk holds, against what this build would put in one.
///
/// The units are part of it, not only the resources: a unit the build found
/// already current says nothing about whether the jar was packaged from that
/// same set of them. Deleting a source set leaves every surviving unit
/// up-to-date, and a jar compared on resources alone would go on shipping the
/// deleted set's classes.
struct Packaged {
    fp_dir: PathBuf,
    /// What this build would package.
    current: String,
    /// What the jar on disk was packaged from, absent until one has been.
    previous: Option<String>,
}

impl Packaged {
    fn of(ctx: &crate::BuildContext, units: &[CompilationUnit], roots: &[PathBuf]) -> Self {
        let fp_dir = fingerprint::storage_dir(&ctx.project_dir, ctx.target.kebab_name(), &ctx.profile_name);
        let names: Vec<&str> = units.iter().map(|unit| unit.name.as_str()).collect();
        Self {
            current: format!("{}+{}", fingerprint::resources_hash(roots), names.join(",")),
            previous: fingerprint::load_resources(&fp_dir, PACKAGE_MARKER),
            fp_dir,
        }
    }

    // A missing marker counts as changed: it means no build has recorded what
    // it packaged, and reading that as "unchanged" would leave a project that
    // only edits resources packaging a stale jar indefinitely.
    fn changed(&self) -> bool {
        self.previous.as_deref() != Some(self.current.as_str())
    }

    fn mark(&self) -> miette::Result<()> {
        fingerprint::save_resources(&self.fp_dir, PACKAGE_MARKER, &self.current)
    }
}

pub(super) fn copy_resources(resource_dirs: &[PathBuf], target: &Path) {
    for dir in resource_dirs {
        if !dir.is_dir() {
            continue;
        }
        copy_dir_contents(dir, target);
    }
}

pub(super) fn copy_dir_contents(src: &Path, dst: &Path) {
    let Ok(entries) = std::fs::read_dir(src) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let dest = dst.join(entry.file_name());
        let is_dir = path.is_dir();
        clear_conflicting(&dest, is_dir);

        if is_dir {
            if let Err(e) = std::fs::create_dir_all(&dest) {
                tracing::warn!("Failed to create directory {}: {e}", dest.display());
            }
            copy_dir_contents(&path, &dest);
        } else if let Err(e) = std::fs::copy(&path, &dest) {
            tracing::warn!("Failed to copy {} to {}: {e}", path.display(), dest.display());
        }
    }
}

// A name a less specific source set staged as the other kind: neither
// `create_dir_all` nor `copy` replaces one with the other, so without this the
// entry that should win is dropped with nothing but a warning.
fn clear_conflicting(dest: &Path, incoming_is_dir: bool) {
    let removed = match (incoming_is_dir, dest.is_dir(), dest.is_file()) {
        (true, false, true) => std::fs::remove_file(dest),
        (false, true, false) => std::fs::remove_dir_all(dest),
        _ => return,
    };

    if let Err(e) = removed {
        tracing::warn!("Failed to replace {}: {e}", dest.display());
    }
}

/// What goes into a jar, and where it goes.
pub(super) struct Jar<'a> {
    pub(super) jdk_home: &'a Path,
    /// Each unit's output, which the jar's entries are relative to. One per
    /// source set, so a jar built from their shared parent would name every
    /// class under a source set directory that no classpath knows about.
    pub(super) class_dirs: &'a [PathBuf],
    pub(super) resources_dir: &'a Path,
    pub(super) jar_path: &'a Path,
    /// Written to the manifest as `Main-Class`, making the jar executable.
    pub(super) main_class: Option<&'a str>,
}

/// Package compiled classes and resources into a JAR using `jar` from the JDK.
pub(super) fn package_jar(jar: &Jar<'_>) -> miette::Result<Option<PathBuf>> {
    let Jar {
        jdk_home,
        class_dirs,
        resources_dir,
        jar_path,
        main_class,
    } = *jar;

    let jar_bin = kargo_toolchain::sdk::jdk_tool(jdk_home, "jar");
    if !jar_bin.is_file() {
        return Ok(None);
    }

    let populated: Vec<&PathBuf> = class_dirs.iter().filter(|dir| holds_something(dir)).collect();
    if populated.is_empty() {
        return Ok(None);
    }

    let mut args = vec!["cf".to_string(), jar_path.to_string_lossy().to_string()];

    if let Some(mc) = main_class {
        args[0] = "cfe".to_string();
        args.insert(2, mc.to_string());
    }

    for dir in populated {
        args.push("-C".into());
        args.push(dir.to_string_lossy().to_string());
        args.push(".".into());
    }

    if holds_something(resources_dir) {
        args.push("-C".into());
        args.push(resources_dir.to_string_lossy().to_string());
        args.push(".".into());
    }

    let cmd = kargo_util::process::CommandBuilder::new(jar_bin.to_string_lossy().to_string())
        .args(args)
        .env("JAVA_HOME", jdk_home.to_string_lossy().to_string());

    let output = cmd.exec().map_err(|e| KargoError::ProcessSpawn {
        program: "jar".to_string(),
        message: e.to_string(),
    })?;

    if output.status.success() {
        Ok(Some(jar_path.to_path_buf()))
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        ui::status_warn("Warning", &format!("JAR packaging failed: {stderr}"));
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops_build::tests::fixture;

    #[test]
    fn packaging_a_compiled_build_declines_without_the_jdks_jar_tool() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let ctx = fixture::context(tmp.path(), fixture::manifest(""));
        let cache = kargo_maven::cache::LocalCache::new(tmp.path());
        let opts = crate::ops_build::BuildOptions::default();
        write(&ctx.classes_dir.join("Main.class"), "");

        let jar = package_output(
            fixture::phase(&ctx, &cache, &opts),
            &[fixture::main_unit(&ctx)],
            &[],
            true,
        )
        .expect("a missing jar tool is reported as `no jar`, not an error");

        assert!(
            jar.is_none(),
            "there is no JDK under the temp dir, so there is nothing to package with"
        );
        assert!(
            ctx.build_dir.join("output").is_dir(),
            "the output directory is created before packaging is attempted"
        );
    }

    /// A build that failed leaves the jar behind the classes beside it, and the
    /// marker is resources and unit names, which a later build matches while
    /// those classes have moved underneath it.
    #[test]
    fn a_failed_build_leaves_no_marker_for_the_next_one_to_match() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let ctx = fixture::context(tmp.path(), fixture::manifest(""));
        let cache = kargo_maven::cache::LocalCache::new(tmp.path());
        let opts = crate::ops_build::BuildOptions::default();
        let units = [fixture::main_unit(&ctx)];
        let jar = ctx.build_dir.join("output").join("demo-0.1.0.jar");
        write(&jar, "packaged from the classes of a build ago");

        // What the successful build before the failing one recorded.
        Packaged::of(&ctx, &units, &[])
            .mark()
            .expect("the directory is writable");
        assert!(
            !Packaged::of(&ctx, &units, &[]).changed(),
            "the marker has to match before the failure, or the test proves nothing"
        );

        invalidate(&ctx);

        assert!(
            Packaged::of(&ctx, &units, &[]).changed(),
            "with every unit current again the jar would be handed back untouched, holding the \
             classes of the build before the one that failed"
        );
        assert_eq!(
            package_output(fixture::phase(&ctx, &cache, &opts), &units, &[], false)
                .expect("nothing to package is not a failure"),
            Some(jar),
            "there is no jar tool under the temp dir, so the stale one is still reported -- the \
             point is that packaging was reached at all"
        );
    }

    #[test]
    fn packaging_names_the_jar_after_the_package_and_version() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let ctx = fixture::context(tmp.path(), fixture::manifest(""));
        let cache = kargo_maven::cache::LocalCache::new(tmp.path());
        let opts = crate::ops_build::BuildOptions::default();
        let expected = ctx.build_dir.join("output").join("demo-0.1.0.jar");
        write(&expected, "jar");

        assert_eq!(
            package_output(
                fixture::phase(&ctx, &cache, &opts),
                &[fixture::main_unit(&ctx)],
                &[],
                false
            )
            .expect("nothing to package is not a failure"),
            Some(expected),
            "the name is what `kargo run` looks for, so it has to follow the manifest"
        );
    }

    #[test]
    fn packaging_an_uncompiled_build_reports_no_jar_rather_than_failing() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let ctx = fixture::context(tmp.path(), fixture::manifest(""));
        let cache = kargo_maven::cache::LocalCache::new(tmp.path());
        let opts = crate::ops_build::BuildOptions::default();

        let jar = package_output(
            fixture::phase(&ctx, &cache, &opts),
            &[fixture::main_unit(&ctx)],
            &[],
            false,
        )
        .expect("nothing to package is not a failure");

        assert!(
            jar.is_none(),
            "an up-to-date build with no previous jar has no artifact to report"
        );
    }

    #[test]
    fn packaging_an_uncompiled_build_finds_the_jar_a_previous_build_left() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let ctx = fixture::context(tmp.path(), fixture::manifest(""));
        let cache = kargo_maven::cache::LocalCache::new(tmp.path());
        let opts = crate::ops_build::BuildOptions::default();
        let previous = ctx.build_dir.join("output").join("demo-0.1.0.jar");
        write(&previous, "jar");

        let jar = package_output(
            fixture::phase(&ctx, &cache, &opts),
            &[fixture::main_unit(&ctx)],
            &[],
            false,
        )
        .expect("nothing to package is not a failure");

        assert_eq!(
            jar,
            Some(previous),
            "a skipped build still has an output, or `kargo run` would not find one"
        );
    }

    #[test]
    fn packaging_copies_the_resources_beside_the_classes() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let ctx = fixture::context(tmp.path(), fixture::manifest(""));
        let cache = kargo_maven::cache::LocalCache::new(tmp.path());
        let opts = crate::ops_build::BuildOptions::default();
        let resource_root = tmp.path().join("src").join("main").join("resources");
        write(&resource_root.join("app.properties"), "k=v");
        let units = [fixture::main_unit(&ctx)];
        let roots = vec![resource_root];

        package_output(fixture::phase(&ctx, &cache, &opts), &units, &roots, false)
            .expect("nothing to package is not a failure");

        assert!(
            ctx.resources_dir.join("app.properties").is_file(),
            "a resource that never reaches the output directory never reaches the jar"
        );
    }

    /// The marker a successful build would have left: the staged resources
    /// recorded as the ones the jar on disk was packaged from.
    fn mark_packaged(ctx: &crate::BuildContext, units: &[CompilationUnit], roots: &[PathBuf]) {
        Packaged::of(ctx, units, roots)
            .mark()
            .expect("the fingerprint directory is writable");
    }

    #[test]
    fn an_uncompiled_build_whose_resources_are_unchanged_does_not_repackage() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let ctx = fixture::context(tmp.path(), fixture::manifest(""));
        let cache = kargo_maven::cache::LocalCache::new(tmp.path());
        let opts = crate::ops_build::BuildOptions::default();
        let resource_root = tmp.path().join("src").join("main").join("resources");
        write(&resource_root.join("application.conf"), "port = 8080");
        let units = [fixture::main_unit(&ctx)];
        let roots = vec![resource_root];
        mark_packaged(&ctx, &units, &roots);

        package_output(fixture::phase(&ctx, &cache, &opts), &units, &roots, false)
            .expect("nothing to package is not a failure");

        assert!(
            !ctx.build_dir.join("output").exists(),
            "the jar step creates this directory before it runs, so a no-op build must \
             leave it absent rather than relaunch `jar` on every build"
        );
    }

    #[test]
    fn an_uncompiled_build_repackages_when_the_units_changed() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let ctx = fixture::context(tmp.path(), fixture::manifest(""));
        let cache = kargo_maven::cache::LocalCache::new(tmp.path());
        let opts = crate::ops_build::BuildOptions::default();
        let roots = vec![];
        let mut gone = fixture::main_unit(&ctx);
        gone.name = "jvmMain".into();
        mark_packaged(&ctx, &[fixture::main_unit(&ctx), gone], &roots);

        // The repro: a source set was deleted, so its unit is gone. Every
        // surviving unit is current, and the resources did not move, so
        // nothing else here would notice.
        package_output(
            fixture::phase(&ctx, &cache, &opts),
            &[fixture::main_unit(&ctx)],
            &roots,
            false,
        )
        .expect("nothing to package is not a failure");

        assert!(
            ctx.build_dir.join("output").is_dir(),
            "the jar on disk still holds the deleted set's classes, and a marker comparing \
             resources alone would ship it for the life of the build directory"
        );
    }

    #[test]
    fn an_uncompiled_build_repackages_when_a_resource_changed() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let ctx = fixture::context(tmp.path(), fixture::manifest(""));
        let cache = kargo_maven::cache::LocalCache::new(tmp.path());
        let opts = crate::ops_build::BuildOptions::default();
        let resource = tmp
            .path()
            .join("src")
            .join("main")
            .join("resources")
            .join("application.conf");
        write(&resource, "port = 8080");
        let units = [fixture::main_unit(&ctx)];
        let roots = vec![resource.parent().expect("a parent").to_path_buf()];
        mark_packaged(&ctx, &units, &roots);

        // The repro: only the resource moves, so nothing recompiles.
        write(&resource, "port = 9090");
        package_output(fixture::phase(&ctx, &cache, &opts), &units, &roots, false)
            .expect("nothing to package is not a failure");

        assert!(
            ctx.build_dir.join("output").is_dir(),
            "the jar holds the old value until it is rebuilt, and `kargo run` reads the \
             staged copy instead, so nothing else would reveal it"
        );
    }

    #[test]
    fn a_resource_deleted_from_the_source_tree_stops_being_staged() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let ctx = fixture::context(tmp.path(), fixture::manifest(""));
        let cache = kargo_maven::cache::LocalCache::new(tmp.path());
        let opts = crate::ops_build::BuildOptions::default();
        let root = tmp.path().join("src").join("main").join("resources");
        write(&root.join("kept.properties"), "k=v");
        write(&root.join("gone.properties"), "k=v");
        let units = [fixture::main_unit(&ctx)];
        let roots = vec![root.clone()];
        package_output(fixture::phase(&ctx, &cache, &opts), &units, &roots, true)
            .expect("nothing to package is not a failure");
        mark_packaged(&ctx, &units, &roots);

        std::fs::remove_file(root.join("gone.properties")).expect("the temp file is removable");
        package_output(fixture::phase(&ctx, &cache, &opts), &units, &roots, false)
            .expect("nothing to package is not a failure");

        assert!(
            !ctx.resources_dir.join("gone.properties").exists(),
            "copying never removes, so a deleted resource would stay staged and keep being \
             packaged for the life of the build directory"
        );
        assert!(
            ctx.resources_dir.join("kept.properties").is_file(),
            "the resources that remain have to be staged again after the clear"
        );
    }

    #[test]
    fn packaging_that_produced_no_jar_records_nothing() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let ctx = fixture::context(tmp.path(), fixture::manifest(""));
        let cache = kargo_maven::cache::LocalCache::new(tmp.path());
        let opts = crate::ops_build::BuildOptions::default();
        let resource_root = tmp.path().join("src").join("main").join("resources");
        write(&resource_root.join("application.conf"), "port = 8080");
        write(&ctx.classes_dir.join("Main.class"), "");
        let units = [fixture::main_unit(&ctx)];
        let roots = vec![resource_root];

        // There is no JDK under the temp dir, so `jar` cannot run.
        package_output(fixture::phase(&ctx, &cache, &opts), &units, &roots, true)
            .expect("a missing jar tool is reported as `no jar`, not an error");

        let fp_dir = fingerprint::storage_dir(&ctx.project_dir, ctx.target.kebab_name(), &ctx.profile_name);
        assert!(
            fingerprint::load_resources(&fp_dir, PACKAGE_MARKER).is_none(),
            "recording a hash no jar was built from would skip the repackage that is still owed"
        );
    }

    fn write(path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("the temp parent directory is writable");
        }
        std::fs::write(path, content).expect("the temp file is writable");
    }

    #[test]
    fn copy_resources_mirrors_nested_directories() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let src = tmp.path().join("res");
        write(&src.join("top.txt"), "top");
        write(&src.join("nested").join("deep").join("inner.txt"), "inner");
        let dst = tmp.path().join("out");
        std::fs::create_dir_all(&dst).expect("the temp dir is writable");

        copy_resources(&[src], &dst);

        assert_eq!(
            std::fs::read_to_string(dst.join("top.txt")).ok(),
            Some("top".to_string()),
            "a top-level resource has to land directly in the target"
        );
        assert_eq!(
            std::fs::read_to_string(dst.join("nested").join("deep").join("inner.txt")).ok(),
            Some("inner".to_string()),
            "the directory layout under a resource root has to be preserved"
        );
    }

    #[test]
    fn copy_resources_merges_several_roots_and_skips_missing_ones() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let first = tmp.path().join("a");
        let second = tmp.path().join("b");
        write(&first.join("one.txt"), "one");
        write(&second.join("two.txt"), "two");
        let dst = tmp.path().join("out");
        std::fs::create_dir_all(&dst).expect("the temp dir is writable");

        // A root that does not exist is a normal case: a source set may declare
        // a resource directory the project never created.
        copy_resources(&[first, tmp.path().join("absent"), second], &dst);

        assert!(dst.join("one.txt").is_file(), "the first root was copied");
        assert!(dst.join("two.txt").is_file(), "the second root was copied");
    }

    #[test]
    fn copy_resources_lets_the_last_root_win_a_name_collision() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let common = tmp.path().join("commonMain");
        let platform = tmp.path().join("jvmMain");
        write(&common.join("app.properties"), "shared");
        write(&platform.join("app.properties"), "jvm");
        let dst = tmp.path().join("out");
        std::fs::create_dir_all(&dst).expect("the temp dir is writable");

        copy_resources(&[common, platform], &dst);

        assert_eq!(
            std::fs::read_to_string(dst.join("app.properties")).ok(),
            Some("jvm".to_string()),
            "the more specific source set has to win"
        );
    }

    #[test]
    fn package_jar_declines_when_the_jdk_has_no_jar_tool() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let classes = tmp.path().join("classes");
        write(&classes.join("Main.class"), "");

        let packaged = package_jar(&Jar {
            jdk_home: &tmp.path().join("fake-jdk"),
            class_dirs: std::slice::from_ref(&classes),
            resources_dir: &tmp.path().join("resources"),
            jar_path: &tmp.path().join("out.jar"),
            main_class: None,
        })
        .expect("a missing jar tool is reported as `no jar`, not an error");

        assert!(
            packaged.is_none(),
            "without the JDK's jar tool there is nothing to package with"
        );
    }

    #[test]
    fn package_jar_declines_when_there_are_no_classes() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let classes = tmp.path().join("classes");
        std::fs::create_dir_all(&classes).expect("the temp dir is writable");

        let packaged = package_jar(&Jar {
            jdk_home: &tmp.path().join("fake-jdk"),
            class_dirs: std::slice::from_ref(&classes),
            resources_dir: &tmp.path().join("resources"),
            jar_path: &tmp.path().join("out.jar"),
            main_class: Some("com.example.MainKt"),
        })
        .expect("an empty classes dir is reported as `no jar`, not an error");

        assert!(packaged.is_none(), "an empty classes directory produces no artifact");
    }

    #[test]
    fn copying_a_directory_brings_its_nested_files() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let src = tmp.path().join("resources");
        let dst = tmp.path().join("out");
        write(&src.join("top.txt"), "top");
        write(&src.join("nested").join("deep").join("inner.txt"), "inner");
        std::fs::create_dir_all(&dst).expect("the temp dir is writable");

        copy_dir_contents(&src, &dst);

        assert_eq!(
            std::fs::read_to_string(dst.join("top.txt")).ok().as_deref(),
            Some("top")
        );
        assert_eq!(
            std::fs::read_to_string(dst.join("nested").join("deep").join("inner.txt"))
                .ok()
                .as_deref(),
            Some("inner"),
            "resources are packaged with their directory structure, which is \
             how they are looked up on the classpath"
        );
    }

    #[test]
    fn copying_overwrites_a_file_already_at_the_destination() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let src = tmp.path().join("resources");
        let dst = tmp.path().join("out");
        write(&src.join("config.properties"), "new");
        write(&dst.join("config.properties"), "stale");

        copy_dir_contents(&src, &dst);

        assert_eq!(
            std::fs::read_to_string(dst.join("config.properties")).ok().as_deref(),
            Some("new"),
            "a stale copy from an earlier build must not win"
        );
    }

    #[test]
    fn a_more_specific_directory_replaces_a_file_at_the_same_name() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let src = tmp.path().join("jvmMain");
        let dst = tmp.path().join("out");
        write(&src.join("config").join("app.properties"), "specific");
        write(&dst.join("config"), "shared");

        copy_dir_contents(&src, &dst);

        assert_eq!(
            std::fs::read_to_string(dst.join("config").join("app.properties"))
                .ok()
                .as_deref(),
            Some("specific"),
            "the more specific source set wins, so a file in the way is replaced"
        );
    }

    #[test]
    fn a_more_specific_file_replaces_a_directory_at_the_same_name() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let src = tmp.path().join("jvmMain");
        let dst = tmp.path().join("out");
        write(&src.join("config"), "specific");
        write(&dst.join("config").join("app.properties"), "shared");

        copy_dir_contents(&src, &dst);

        assert_eq!(
            std::fs::read_to_string(dst.join("config")).ok().as_deref(),
            Some("specific"),
            "the more specific source set wins, so a directory in the way is replaced"
        );
    }

    #[test]
    fn copying_a_directory_that_does_not_exist_is_a_no_op() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let dst = tmp.path().join("out");
        std::fs::create_dir_all(&dst).expect("the temp dir is writable");

        copy_dir_contents(&tmp.path().join("absent"), &dst);

        assert!(
            std::fs::read_dir(&dst)
                .expect("the destination still exists")
                .next()
                .is_none(),
            "a project with no resources directory is the common case, not an error"
        );
    }

    #[test]
    fn copying_an_empty_directory_creates_nothing() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let src = tmp.path().join("resources");
        let dst = tmp.path().join("out");
        std::fs::create_dir_all(&src).expect("the temp dir is writable");
        std::fs::create_dir_all(&dst).expect("the temp dir is writable");

        copy_dir_contents(&src, &dst);

        assert!(std::fs::read_dir(&dst)
            .expect("the destination still exists")
            .next()
            .is_none());
    }
}
