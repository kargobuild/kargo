//! Keeping `Kargo.lock` in step with the manifest, and trusting the cache.

use std::path::Path;

use kargo_core::lockfile::{LockedPackage, Lockfile};
use kargo_core::manifest::Manifest;
use kargo_maven::cache::LocalCache;
use kargo_util::errors::{Integrity, KargoError};

/// Ensure the lockfile is present and current before a build reads it.
///
/// Resolves again when it is missing, unreadable, out of step with the
/// manifest, or names JARs the cache does not have. Then verifies the cached
/// JARs against the checksums it records, which is what catches a corrupted
/// or tampered-with cache.
///
/// # Errors
///
/// `KargoError::Manifest` if the manifest cannot be read, `KargoError::Lockfile`
/// if `Kargo.lock` is in a newer format than this build reads, whatever a
/// re-resolve reports, and `Integrity::Cached` if a cached JAR does not
/// match what the lockfile records.
pub async fn ensure_lockfile(project_dir: &Path) -> miette::Result<()> {
    let lockfile_path = project_dir.join("Kargo.lock");
    // Ahead of everything, the early return included: a project that declares
    // no dependencies still has the build read its lockfile, and a file this
    // Kargo cannot read in full is not one to read part of.
    kargo_core::lockfile::supported(&lockfile_path)?;

    let manifest = Manifest::from_path(&project_dir.join("Kargo.toml"))?;
    if declares_no_dependencies(&manifest) {
        return Ok(());
    }

    if needs_resolve(project_dir, &manifest, &lockfile_path)? {
        crate::ops_fetch::fetch(project_dir, &crate::ops_fetch::FetchOptions::default()).await?;
    }

    // A lockfile that still will not read is the resolver's problem to
    // report, not this check's.
    if let Ok(lockfile) = Lockfile::from_path(&lockfile_path) {
        verify_cached_checksums(project_dir, &lockfile)?;
    }
    Ok(())
}

/// Whether a build would read this lockfile as it stands, rather than
/// resolving over it.
///
/// The same question [`ensure_lockfile`] asks itself, asked by `kargo audit`:
/// a scan of the lockfile is a scan of what a build will compile against only
/// while that is true. Of the `Lockfile` the caller holds rather than of the
/// path, so the answer is about the snapshot the caller goes on to use -- a
/// `fetch` running beside it can replace the file between the two.
pub fn lockfile_is_current(project_dir: &Path, manifest: &Manifest, lockfile: &Lockfile) -> bool {
    declares_no_dependencies(manifest) || covers_the_build(project_dir, manifest, lockfile)
}

// Every section resolution reads, `[target.<name>.dependencies]` included: a
// project whose only dependency is one target's still has a graph to keep
// current, and returning early here skipped the whole check for it.
fn declares_no_dependencies(manifest: &Manifest) -> bool {
    manifest.dependencies.is_empty()
        && manifest.dev_dependencies.is_empty()
        && manifest.ksp.is_empty()
        && manifest.kapt.is_empty()
        && manifest.target.values().all(|target| target.dependencies.is_empty())
}

// Answers whether the lockfile has to be resolved again, and refuses outright
// the one case where "cannot read it" must not mean "replace it". The check is
// made here as well as by the caller because the two reads are not the same
// read: a newer Kargo can publish its own lockfile in between, and this is the
// answer the `fetch` below acts on.
fn needs_resolve(project_dir: &Path, manifest: &Manifest, lockfile_path: &Path) -> miette::Result<bool> {
    kargo_core::lockfile::supported(lockfile_path)?;

    let Ok(lockfile) = Lockfile::from_path(lockfile_path) else {
        return Ok(true);
    };

    Ok(!covers_the_build(project_dir, manifest, &lockfile))
}

// Whether this lockfile answers for everything a build of this manifest needs.
fn covers_the_build(project_dir: &Path, manifest: &Manifest, lockfile: &Lockfile) -> bool {
    let declared = crate::ops_fetch::collect_declared_deps(manifest);
    if !lockfile.is_up_to_date(&declared) {
        return false;
    }

    // Matching versions are not enough once targets are in play: a target
    // added since the lockfile was written has no variant recorded for it, and
    // the per-platform artifacts it needs were never resolved.
    if !lockfile.covers_targets(&kargo_resolver::resolver::target_names(manifest)) {
        return false;
    }
    if !lockfile.covers_declarations(&kargo_resolver::resolver::declarations(manifest)) {
        return false;
    }
    if !lockfile.covers_scopes(&kargo_resolver::resolver::declared_scopes(manifest)) {
        return false;
    }
    // Asked of the file rather than of a declaration: a transitive package
    // falls back to its POM the same way, and the manifest never named it.
    if lockfile.has_pom_fallback() {
        return false;
    }

    // An accurate lockfile is still not enough: the build compiles against
    // the JARs themselves, so one missing from the cache means resolving
    // again to fetch it.
    let cache = LocalCache::shared(project_dir);
    !lockfile.package.iter().any(|pkg| is_missing_from_cache(pkg, &cache))
}

// Four scopes are exempt, on one rule: a JAR the build itself never opens is
// fetched by whatever pass does open it, so its absence says nothing about
// whether the lockfile is current. KSP and KAPT processors are fetched by
// annotation processing; a dev-dependency is fetched by `kargo test`, which
// compiles the only source set those JARs are on; and a tool jar is provisioned
// by the command that runs it. Treating a missing test JAR as a stale lockfile
// made every `kargo build` on a cache that had dropped one re-resolve the whole
// graph -- a network round trip per direct dependency -- to recover JARs it
// would not put on a classpath.
fn is_missing_from_cache(pkg: &LockedPackage, cache: &LocalCache) -> bool {
    let never_opened = |scope: &str| {
        matches!(
            scope,
            "ksp" | "kapt" | crate::ops_fetch::DEV_SCOPE | kargo_core::lockfile::TOOL_SCOPE
        )
    };
    if !pkg.scope.is_empty() && pkg.scopes().iter().all(|scope| never_opened(scope)) {
        return false;
    }

    cache.get_locked(pkg).is_none()
}

// Entries without a recorded checksum, or with nothing cached, are skipped
// rather than failed.
fn verify_cached_checksums(project_dir: &Path, lockfile: &kargo_core::lockfile::Lockfile) -> miette::Result<()> {
    let cache = kargo_maven::cache::LocalCache::shared(project_dir);

    let mut tasks: Vec<(String, std::path::PathBuf, String)> = Vec::new();

    for pkg in &lockfile.package {
        let expected = match &pkg.checksum {
            Some(c) if !c.is_empty() => c.clone(),
            _ => continue,
        };

        let jar_path = match cache.get_locked(pkg) {
            Some(p) => p,
            None => continue,
        };

        let key = format!("{}:{}:{}", pkg.group, pkg.name, pkg.version);
        tasks.push((key, jar_path, expected));
    }

    let results: Vec<miette::Result<()>> = std::thread::scope(|s| {
        let handles: Vec<_> = tasks
            .iter()
            .map(|(key, jar_path, expected)| {
                let key = key.clone();
                let jar_path = jar_path.clone();
                let expected = expected.clone();
                s.spawn(move || -> miette::Result<()> {
                    let actual = kargo_util::hash::sha256_file_streaming(&jar_path).map_err(|e| KargoError::Fs {
                        message: format!("Failed to read cached JAR {key}: {e}"),
                    })?;
                    if actual != expected {
                        return Err(Integrity::Cached {
                            message: format!(
                                "Checksum mismatch for {key}\n  \
                                 expected: {expected}\n  \
                                 actual:   {actual}",
                            ),
                        }
                        .into());
                    }
                    Ok(())
                })
            })
            .collect();

        handles
            .into_iter()
            .map(|h| h.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic)))
            .collect()
    });

    for result in results {
        result?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const MANIFEST: &str = "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nkotlin = \"2.3.0\"\n";
    const JAR_BYTES: &[u8] = b"jar!";
    /// A well-formed digest that is deliberately not the one of `JAR_BYTES`.
    const WRONG_SHA256: &str = "8c25c1bf85d4c0d9c0ea0b1a1c60fcca0b7cdbd9ea4f2b0bf1e7eb0ee2d4b40a";

    /// [`needs_resolve`] where the file is one this Kargo can read, which is
    /// every case below but the one that asserts the refusal itself.
    fn resolving(project_dir: &Path, manifest: &Manifest, lockfile_path: &Path) -> bool {
        needs_resolve(project_dir, manifest, lockfile_path).expect("this Kargo wrote what it reads here")
    }

    fn write(path: &Path, bytes: &[u8]) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("the temp parent directory is writable");
        }
        std::fs::write(path, bytes).expect("the temp file is writable");
    }

    fn cache_jar(project: &Path, group: &str, name: &str, version: &str) -> String {
        let jar = project
            .join(".kargo")
            .join("dependencies")
            .join(group.replace('.', "/"))
            .join(name)
            .join(version)
            .join(format!("{name}-{version}.jar"));
        write(&jar, JAR_BYTES);
        kargo_util::hash::sha256_file_streaming(&jar).expect("the cached JAR is readable")
    }

    /// A project whose lockfile claims a newer Kargo wrote it.
    ///
    /// The dependency is what gets the check past the early return, and the
    /// manifest and the lockfile agree about it, so nothing but the version
    /// stands between this project and a build.
    fn project_locked_by_a_newer_kargo(dir: &Path) -> std::path::PathBuf {
        write(
            &dir.join("Kargo.toml"),
            format!("{MANIFEST}[dependencies]\nlib = \"com.example:lib:1.0.0\"\n").as_bytes(),
        );
        let lockfile_path = dir.join("Kargo.lock");
        write(
            &lockfile_path,
            b"kargo-version = \"99.0.0\"\n\n[[package]]\nname = \"lib\"\ngroup = \"com.example\"\nversion = \"1.0.0\"\n",
        );
        cache_jar(dir, "com.example", "lib", "1.0.0");
        lockfile_path
    }

    /// The caller checks this too, and the two checks are not redundant: a
    /// newer Kargo can replace the file between them, and this is the answer
    /// the fetch acts on.
    #[test]
    fn the_staleness_check_refuses_a_newer_lockfile_rather_than_calling_it_stale() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let lockfile_path = project_locked_by_a_newer_kargo(tmp.path());
        let manifest = Manifest::from_path(&tmp.path().join("Kargo.toml")).expect("the fixture manifest is valid");

        let err = needs_resolve(tmp.path(), &manifest, &lockfile_path)
            .expect_err("stale would mean replace it, which is the one thing this must not do");

        assert!(
            format!("{err:?}").contains("99.0.0"),
            "the message names the Kargo that wrote it: {err:?}"
        );
    }

    #[tokio::test]
    async fn a_lockfile_from_a_newer_kargo_stops_the_build() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let lockfile_path = project_locked_by_a_newer_kargo(tmp.path());
        let before = std::fs::read_to_string(&lockfile_path).expect("the file is readable");

        let err = ensure_lockfile(tmp.path())
            .await
            .expect_err("building against a file this Kargo cannot read in full is not an option");

        assert!(
            format!("{err:?}").contains("99.0.0"),
            "the message names the Kargo that wrote it: {err:?}"
        );
        assert_eq!(
            std::fs::read_to_string(&lockfile_path).expect("the file is readable"),
            before,
            "and the file stands: re-resolving it away would discard a graph this build cannot \
             represent, and the newer Kargo would write it back on its next run"
        );
    }

    fn locked(name: &str, checksum: Option<&str>) -> LockedPackage {
        LockedPackage {
            pom_fallback: false,
            name: name.into(),
            group: "com.example".into(),
            version: "1.0.0".into(),
            checksum: checksum.map(str::to_string),
            source: None,
            scope: kargo_core::lockfile::Scopes::default(),
            targets: vec![],
            packaging: None,
            dependencies: vec![],
            selection: Vec::new(),
        }
    }

    /// A lockfile that records one scope per target answers a declaration for
    /// the target it declares, and only for that one.
    #[test]
    fn a_target_the_file_records_no_scope_for_is_stale() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        write(
            &tmp.path().join("Kargo.toml"),
            format!(
                "{MANIFEST}[targets.jvm]

[targets.ios-arm64]

[target.jvm.dependencies]
core = \"com.example:core:1.0.0\"

[target.ios-arm64.dependencies]
core = \"com.example:core:1.0.0\"
"
            )
            .as_bytes(),
        );
        let lockfile_path = tmp.path().join("Kargo.lock");
        write(
            &lockfile_path,
            b"kargo-version = \"0.1.0\"

targets = [\"jvm\", \"ios-arm64\"]

[[package]]
name = \"core\"
group = \"com.example\"
version = \"1.0.0\"

[package.scope]
jvm = \"compile\"
",
        );
        cache_jar(tmp.path(), "com.example", "core", "1.0.0");
        let manifest = Manifest::from_path(&tmp.path().join("Kargo.toml")).expect("the fixture manifest is valid");

        assert!(
            resolving(tmp.path(), &manifest, &lockfile_path),
            "iOS declares it too, and a file that records a scope for the JVM alone leaves iOS              nothing to compile against"
        );
    }

    #[test]
    fn a_dev_dependency_the_file_records_more_broadly_is_not_stale() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        write(
            &tmp.path().join("Kargo.toml"),
            format!(
                "{MANIFEST}[dev-dependencies]
mockk = \"com.example:mockk:1.0.0\"
"
            )
            .as_bytes(),
        );
        let lockfile_path = tmp.path().join("Kargo.lock");
        write(
            &lockfile_path,
            b"kargo-version = \"0.1.0\"

[[package]]
name = \"mockk\"
group = \"com.example\"
version = \"1.0.0\"
scope = \"compile\"
",
        );
        cache_jar(tmp.path(), "com.example", "mockk", "1.0.0");
        let manifest = Manifest::from_path(&tmp.path().join("Kargo.toml")).expect("the fixture manifest is valid");

        assert!(
            !resolving(tmp.path(), &manifest, &lockfile_path),
            "something else compiles against it, which is the test path as well, so asking for the              literal test scope beside it would re-resolve the graph on every build"
        );
    }

    #[test]
    fn a_dependency_moved_out_of_dev_dependencies_is_stale() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        write(
            &tmp.path().join("Kargo.toml"),
            format!(
                "{MANIFEST}[dependencies]
mockk = \"com.example:mockk:1.0.0\"
"
            )
            .as_bytes(),
        );
        let lockfile_path = tmp.path().join("Kargo.lock");
        write(
            &lockfile_path,
            b"kargo-version = \"0.1.0\"

[[package]]
name = \"mockk\"
group = \"com.example\"
version = \"1.0.0\"
scope = \"test\"
",
        );
        cache_jar(tmp.path(), "com.example", "mockk", "1.0.0");
        let manifest = Manifest::from_path(&tmp.path().join("Kargo.toml")).expect("the fixture manifest is valid");

        assert!(
            resolving(tmp.path(), &manifest, &lockfile_path),
            "the manifest now compiles against what it used to only test with, and a file that              records the test scope keeps it off the compile classpath however current its version              looks"
        );
    }

    #[test]
    fn verify_cached_checksums_accepts_a_jar_that_matches() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let digest = cache_jar(tmp.path(), "com.example", "lib", "1.0.0");
        let lockfile = Lockfile {
            targets: Vec::new(),
            package: vec![locked("lib", Some(&digest))],
        };

        verify_cached_checksums(tmp.path(), &lockfile).expect("a JAR whose digest matches the lockfile verifies");
    }

    #[test]
    fn verify_cached_checksums_rejects_a_jar_that_does_not() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        cache_jar(tmp.path(), "com.example", "lib", "1.0.0");
        let lockfile = Lockfile {
            targets: Vec::new(),
            package: vec![locked("lib", Some(WRONG_SHA256))],
        };

        let err = verify_cached_checksums(tmp.path(), &lockfile)
            .expect_err("a cached JAR that disagrees with the lockfile must not build");
        let msg = err.to_string();

        assert!(
            msg.contains("com.example:lib:1.0.0") && msg.contains(WRONG_SHA256),
            "the message names the artifact and the expected digest: {msg}"
        );
    }

    #[test]
    fn verify_cached_checksums_skips_entries_with_nothing_to_compare() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        cache_jar(tmp.path(), "com.example", "no-checksum", "1.0.0");
        let lockfile = Lockfile {
            targets: Vec::new(),
            package: vec![
                locked("no-checksum", None),
                locked("blank-checksum", Some("")),
                locked("not-cached", Some(WRONG_SHA256)),
            ],
        };

        verify_cached_checksums(tmp.path(), &lockfile)
            .expect("an entry with no checksum or no cached JAR has nothing to disagree with");
    }

    #[test]
    fn a_manifest_declaring_nothing_needs_no_lockfile() {
        let manifest = Manifest::parse_toml(MANIFEST).expect("the fixture manifest is valid TOML");

        assert!(
            declares_no_dependencies(&manifest),
            "with no dependencies in any section there is nothing for a lockfile to record"
        );
    }

    #[test]
    fn a_processor_dependency_is_enough_to_need_a_lockfile() {
        let manifest = Manifest::parse_toml(&format!(
            "{MANIFEST}[ksp]\nroom = \"androidx.room:room-compiler:2.6.1\"\n"
        ))
        .expect("the fixture manifest is valid TOML");

        assert!(
            !declares_no_dependencies(&manifest),
            "a KSP processor is resolved and locked like any other dependency"
        );
    }

    #[test]
    fn a_target_specific_dependency_is_enough_to_need_a_lockfile() {
        let manifest = Manifest::parse_toml(&format!(
            "{MANIFEST}[target.jvm.dependencies]\nguava = \"com.google.guava:guava:33.0.0-jre\"\n"
        ))
        .expect("the fixture manifest is valid TOML");

        assert!(
            !declares_no_dependencies(&manifest),
            "resolution reads the section, so a project declaring only there still has a graph \
             whose freshness and checksums have to be checked"
        );
    }

    #[test]
    fn a_missing_lockfile_has_to_be_resolved() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let manifest = Manifest::parse_toml(MANIFEST).expect("the fixture manifest is valid TOML");

        assert!(
            resolving(tmp.path(), &manifest, &tmp.path().join("Kargo.lock")),
            "there is nothing to read, so the build cannot trust anything yet"
        );
    }

    #[test]
    fn a_lockfile_that_will_not_parse_has_to_be_resolved() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let lockfile_path = tmp.path().join("Kargo.lock");
        write(&lockfile_path, b"this is not TOML [[[");
        let manifest = Manifest::parse_toml(MANIFEST).expect("the fixture manifest is valid TOML");

        assert!(
            resolving(tmp.path(), &manifest, &lockfile_path),
            "an unreadable lockfile is no better than a missing one"
        );
    }

    fn two_target_project() -> Manifest {
        Manifest::parse_toml(&format!(
            "{MANIFEST}[dependencies]\nlib = \"com.example:lib:1.0.0\"\n[targets.jvm]\n[targets.ios-arm64]\n"
        ))
        .expect("the fixture manifest is valid TOML")
    }

    fn lock_resolved_for(targets: &str) -> String {
        format!("targets = {targets}\n\n[[package]]\nname = \"lib\"\ngroup = \"com.example\"\nversion = \"1.0.0\"\n")
    }

    #[test]
    fn a_target_added_since_the_lockfile_was_written_has_to_be_resolved() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let lockfile_path = tmp.path().join("Kargo.lock");
        write(&lockfile_path, lock_resolved_for("[\"jvm\"]").as_bytes());
        cache_jar(tmp.path(), "com.example", "lib", "1.0.0");

        assert!(
            resolving(tmp.path(), &two_target_project(), &lockfile_path),
            "the package names no targets, which means every target the project had when the file \
             was written, so only the file's own target set can say that the one added since was \
             never resolved for"
        );
    }

    #[test]
    fn a_lockfile_resolved_for_every_declared_target_stands() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let lockfile_path = tmp.path().join("Kargo.lock");
        write(&lockfile_path, lock_resolved_for("[\"jvm\", \"ios-arm64\"]").as_bytes());
        cache_jar(tmp.path(), "com.example", "lib", "1.0.0");

        assert!(
            !resolving(tmp.path(), &two_target_project(), &lockfile_path),
            "both targets were resolved for and the JAR is cached, so re-resolving would cost a \
             network round trip per direct dependency for nothing"
        );
    }

    #[test]
    fn a_locked_jar_missing_from_the_cache_has_to_be_resolved() {
        let cache = LocalCache::new(Path::new("nowhere"));

        assert!(
            is_missing_from_cache(&locked("lib", None), &cache),
            "the build compiles against the JAR itself, so an accurate lockfile is not enough"
        );
    }

    #[test]
    fn a_processor_jar_missing_from_the_cache_is_not_a_stale_lockfile() {
        let cache = LocalCache::new(Path::new("nowhere"));
        let mut processor = locked("room-compiler", None);
        processor.scope = kargo_core::lockfile::Scopes::Every(vec!["ksp".to_string()]);

        assert!(
            !is_missing_from_cache(&processor, &cache),
            "a KSP JAR is fetched by the pass that needs it, so its absence says nothing"
        );
    }

    #[test]
    fn a_processor_the_code_also_compiles_against_still_has_to_be_cached() {
        let cache = LocalCache::new(Path::new("nowhere"));
        let mut processor = locked("room-compiler", None);
        processor.scope = kargo_core::lockfile::Scopes::Every(vec!["compile".to_string(), "ksp".to_string()]);

        assert!(
            is_missing_from_cache(&processor, &cache),
            "the build puts this JAR on the compile classpath as well, so the exemption the              processor scope would earn does not apply"
        );
    }

    /// The launcher is provisioned by the command that runs it, so the rule
    /// the processor scopes follow applies to it too -- and here it matters
    /// more, because `kargo build` never opens the launcher at all.
    #[test]
    fn a_tool_jar_missing_from_the_cache_is_not_a_stale_lockfile() {
        let cache = LocalCache::new(Path::new("nowhere"));
        let mut tool = locked("junit-platform-console-standalone", None);
        tool.scope = kargo_core::lockfile::Scopes::Every(vec![kargo_core::lockfile::TOOL_SCOPE.to_string()]);

        assert!(
            !is_missing_from_cache(&tool, &cache),
            "a build that re-resolved the whole graph to recover the test launcher would pay \
             a network round trip per direct dependency for a jar it will not put on a classpath"
        );
    }

    /// The same rule as the processor scopes, for the same reason: a build
    /// compiles `main` against the compile JARs and never opens a test-scope
    /// one, so a missing test JAR must not cost a full re-resolve.
    #[test]
    fn a_dev_dependency_missing_from_the_cache_is_not_a_stale_lockfile() {
        let cache = LocalCache::new(Path::new("nowhere"));
        let mut dev = locked("kotlin-test", None);
        dev.scope = kargo_core::lockfile::Scopes::Every(vec![crate::ops_fetch::DEV_SCOPE.to_string()]);

        assert!(
            !is_missing_from_cache(&dev, &cache),
            "a build has no classpath to put a test JAR on, so its absence says nothing"
        );
    }
}
