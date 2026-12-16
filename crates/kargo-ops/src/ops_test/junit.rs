//! Provisioning the JUnit Platform console launcher.
//!
//! The launcher is only worth fetching for a project that declares a test
//! framework at all; everything else falls back to running a `fun main()`.

use std::path::{Path, PathBuf};

use kargo_maven::cache::LocalCache;

use super::{JUNIT_PLATFORM_GROUP, JUNIT_PLATFORM_STANDALONE, JUNIT_PLATFORM_VERSION};

/// Whether these artifact names imply a JUnit-based test runner.
///
/// Two questions have to agree on the answer: what `kargo test` runs tests
/// with, and what `kargo fetch` must put in the cache for it -- which is also
/// what a prune must leave alone. They were two predicates over two different
/// inputs, locked package names here and the manifest's dev-dependency
/// coordinates in `ops_fetch::prune`, and only this one knew `jupiter`. A
/// project whose framework arrived under a name the manifest does not spell
/// would be told by one that the launcher was needed and by the other that it
/// was safe to delete, which is a cache that re-downloads it every cycle.
pub fn needs_launcher<'a>(artifacts: impl IntoIterator<Item = &'a str>) -> bool {
    artifacts
        .into_iter()
        .any(|name| name.starts_with("kotlin-test") || name.contains("junit") || name.contains("jupiter"))
}

// Decides between the JUnit path and the `fun main()` fallback.
//
// The tool jars are excluded, and that is load-bearing rather than tidy: the
// launcher is itself recorded in the lockfile, and its name contains `junit`.
// Reading the whole file would make this answer "yes" because a previous fetch
// recorded the launcher -- the predicate satisfying itself -- and a project that
// has since dropped its test framework would keep taking the JUnit path while
// `ops_fetch` read the resolution and said otherwise.
fn lockfile_needs_junit(lockfile: &kargo_core::lockfile::Lockfile) -> bool {
    needs_launcher(lockfile.dependencies().map(|pkg| pkg.name.as_str()))
}

/// The console launcher jar, fetching it if the project needs one and the
/// cache does not already hold it.
///
/// Fetched through the project's own `[repositories]`, like everything else: it
/// used to come from a hardcoded Central, so a project on a mirror-only
/// network could resolve and build but not test.
pub(super) async fn ensure_junit_platform(
    project_dir: &Path,
    manifest: &kargo_core::manifest::Manifest,
    lockfile: &kargo_core::lockfile::Lockfile,
) -> miette::Result<Option<PathBuf>> {
    if !lockfile_needs_junit(lockfile) {
        return Ok(None);
    }

    let cache = LocalCache::shared(project_dir);

    if let Some(path) = cache.get_jar(
        JUNIT_PLATFORM_GROUP,
        JUNIT_PLATFORM_STANDALONE,
        JUNIT_PLATFORM_VERSION,
        None,
    ) {
        return Ok(Some(path));
    }

    let repos = kargo_resolver::resolver::build_repos(manifest);
    let path = kargo_compiler::plugins::ensure_maven_jar(
        &cache,
        &repos,
        (JUNIT_PLATFORM_GROUP, JUNIT_PLATFORM_STANDALONE, JUNIT_PLATFORM_VERSION),
    )
    .await?;

    Ok(path)
}

#[cfg(test)]
mod tests {
    use kargo_core::lockfile::{LockedPackage, Lockfile};

    use super::*;

    fn locked(name: &str) -> LockedPackage {
        LockedPackage {
            pom_fallback: false,
            name: name.into(),
            group: "com.example".into(),
            version: "1.0.0".into(),
            checksum: None,
            source: None,
            scope: kargo_core::lockfile::Scopes::default(),
            targets: vec![],
            packaging: None,
            dependencies: vec![],
            selection: Vec::new(),
        }
    }

    #[test]
    fn lockfile_needs_junit_recognises_every_test_framework_spelling() {
        for name in ["kotlin-test", "kotlin-test-junit5", "junit", "junit-jupiter-api"] {
            assert!(
                lockfile_needs_junit(&Lockfile {
                    targets: Vec::new(),
                    package: vec![locked(name)]
                }),
                "`{name}` means the project runs tests through the JUnit platform"
            );
        }
    }

    #[test]
    fn lockfile_needs_junit_is_false_for_a_project_without_a_test_framework() {
        let lockfile = Lockfile {
            targets: Vec::new(),
            package: vec![locked("kotlinx-coroutines-core")],
        };

        assert!(
            !lockfile_needs_junit(&lockfile),
            "nothing should be downloaded for a project that runs `fun main()` tests"
        );
    }

    /// The predicate must not read Kargo's own launcher as evidence that the
    /// project uses JUnit. The entry's name contains `junit`, so until the
    /// tool scope was filtered out this answered yes to a lockfile that held
    /// nothing but the launcher a previous fetch recorded -- and `ops_fetch`,
    /// which reads the resolution, would have said no.
    #[test]
    fn lockfile_needs_junit_ignores_the_launcher_it_recorded_itself() {
        let mut launcher = locked("junit-platform-console-standalone");
        launcher.group = "org.junit.platform".into();
        launcher.scope = kargo_core::lockfile::Scopes::Every(vec![kargo_core::lockfile::TOOL_SCOPE.into()]);

        assert!(
            !lockfile_needs_junit(&Lockfile {
                targets: Vec::new(),
                package: vec![launcher.clone()]
            }),
            "a project that has dropped its test framework runs `fun main()` tests again, \
             whatever the last fetch left in the file"
        );
        assert!(
            lockfile_needs_junit(&Lockfile {
                targets: Vec::new(),
                package: vec![launcher, locked("kotlin-test")]
            }),
            "the framework beside it is what the answer comes from"
        );
    }

    #[test]
    fn lockfile_needs_junit_is_false_for_an_empty_lockfile() {
        assert!(!lockfile_needs_junit(&Lockfile {
            targets: Vec::new(),
            package: vec![]
        }));
    }

    #[tokio::test]
    async fn ensure_junit_platform_fetches_nothing_without_a_test_framework() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let lockfile = Lockfile {
            targets: Vec::new(),
            package: vec![locked("kotlinx-serialization-json")],
        };

        let manifest = kargo_core::manifest::Manifest::parse_toml(
            "[package]
name = \"demo\"
version = \"0.1.0\"
kotlin = \"2.3.0\"
",
        )
        .expect("the fixture manifest is valid TOML");

        let jar = ensure_junit_platform(tmp.path(), &manifest, &lockfile)
            .await
            .expect("declining to fetch is not a failure");

        assert!(
            jar.is_none(),
            "the console launcher is not downloaded for a project that cannot use it"
        );
    }
}
