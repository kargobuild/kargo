//! Provisioning the dev-dependency jars the test classpath needs.
//!
//! `kargo build` stopped treating a test-scope jar missing from the cache as a
//! stale lockfile: it compiles `main`, and those jars are on no classpath it
//! assembles. That makes `kargo test` the command that has to fetch them --
//! the same rule annotation processing already follows for its own processor
//! jars.

use std::path::Path;

use kargo_core::lockfile::Lockfile;
use kargo_core::manifest::Manifest;
use kargo_core::target::KotlinTarget;
use kargo_maven::cache::LocalCache;

use crate::ops_fetch::DEV_SCOPE;

/// Fetch every dev-dependency the lockfile names but the cache does not hold,
/// reporting whether anything arrived.
///
/// By coordinate rather than by re-resolving: the lockfile already settled the
/// versions, and a full re-resolve to recover one jar is the cost that was
/// taken out of `kargo build`. Bringing it back here would move the problem
/// rather than fix it.
pub(super) async fn ensure_dev_dependencies(
    project_dir: &Path,
    manifest: &Manifest,
    lockfile: &Lockfile,
    target: KotlinTarget,
) -> miette::Result<bool> {
    let cache = LocalCache::shared(project_dir);
    let missing = missing_dev_jars(lockfile, &cache, target);
    if missing.is_empty() {
        return Ok(false);
    }

    let repos = kargo_resolver::resolver::build_repos(manifest);
    let mut fetched = false;
    for (group, name, version) in missing {
        let jar = kargo_compiler::plugins::ensure_maven_jar(&cache, &repos, (&group, &name, &version)).await?;
        fetched |= jar.is_some();
    }
    Ok(fetched)
}

// By target as well as by scope, for the reason `classpath::assemble` filters
// by it: a multiplatform dev-dependency resolves to one artifact per platform,
// and the ones this run will not compile against are not its to fetch.
fn missing_dev_jars(lockfile: &Lockfile, cache: &LocalCache, target: KotlinTarget) -> Vec<(String, String, String)> {
    lockfile
        .package
        .iter()
        .filter(|pkg| pkg.scopes().contains(&DEV_SCOPE))
        .filter(|pkg| pkg.serves(target.kebab_name()))
        .filter(|pkg| cache.get_locked(pkg).is_none())
        .map(|pkg| (pkg.group.clone(), pkg.name.clone(), pkg.version.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use kargo_core::lockfile::LockedPackage;

    use super::*;

    fn locked(name: &str, scope: Option<&str>) -> LockedPackage {
        LockedPackage {
            pom_fallback: false,
            name: name.into(),
            group: "com.example".into(),
            version: "1.0.0".into(),
            checksum: None,
            source: None,
            scope: kargo_core::lockfile::Scopes::Every(scope.map(str::to_string).into_iter().collect()),
            targets: vec![],
            packaging: None,
            dependencies: vec![],
            selection: Vec::new(),
        }
    }

    fn serving(name: &str, targets: &[&str]) -> LockedPackage {
        LockedPackage {
            targets: targets.iter().map(|t| (*t).to_string()).collect(),
            ..locked(name, Some(DEV_SCOPE))
        }
    }

    #[test]
    fn only_the_dev_scope_is_this_command_s_to_fetch() {
        let cache = LocalCache::new(Path::new("nowhere"));
        let lockfile = Lockfile {
            targets: Vec::new(),
            package: vec![
                locked("kotlin-test", Some(DEV_SCOPE)),
                locked("guava", Some("compile")),
                locked("ktor-server-core", None),
                locked("room-compiler", Some("ksp")),
            ],
        };

        let missing = missing_dev_jars(&lockfile, &cache, KotlinTarget::Jvm);

        assert_eq!(
            missing,
            vec![("com.example".into(), "kotlin-test".into(), "1.0.0".into())],
            "a compile jar is the build's to fetch and a processor jar the KSP pass's; \
             picking those up here would fetch what is not this pass's to fetch"
        );
    }

    #[test]
    fn only_the_target_under_test_is_fetched_for() {
        let cache = LocalCache::new(Path::new("nowhere"));
        let lockfile = Lockfile {
            targets: vec!["jvm".to_string(), "ios-arm64".to_string()],
            package: vec![
                serving("kotlin-test-jvm", &["jvm"]),
                serving("kotlin-test-iosarm64", &["ios-arm64"]),
                serving("kotlin-test-annotations", &[]),
            ],
        };

        let missing = missing_dev_jars(&lockfile, &cache, KotlinTarget::Jvm);

        assert_eq!(
            missing,
            vec![
                ("com.example".into(), "kotlin-test-jvm".into(), "1.0.0".into()),
                ("com.example".into(), "kotlin-test-annotations".into(), "1.0.0".into()),
            ],
            "the iOS klib is on no classpath this run assembles, and a package naming no target \
             is every target's"
        );
    }

    #[test]
    fn a_cached_dev_dependency_is_not_fetched_again() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let cache = LocalCache::new(tmp.path());
        cache
            .put_jar("com.example", "kotlin-test", "1.0.0", None, b"jar!")
            .expect("the cache is writable");
        let lockfile = Lockfile {
            targets: Vec::new(),
            package: vec![locked("kotlin-test", Some(DEV_SCOPE))],
        };

        assert!(
            missing_dev_jars(&lockfile, &cache, KotlinTarget::Jvm).is_empty(),
            "the common case is a warm cache, which must reach no repository"
        );
    }

    #[tokio::test]
    async fn a_lockfile_with_no_dev_dependencies_fetches_nothing() {
        let tmp = tempfile::tempdir().expect("a temp dir is available");
        let manifest = Manifest::parse_toml("[package]\nname = \"demo\"\nversion = \"0.1.0\"\nkotlin = \"2.3.0\"\n")
            .expect("the fixture parses");
        let lockfile = Lockfile {
            targets: Vec::new(),
            package: vec![locked("guava", Some("compile"))],
        };

        let fetched = ensure_dev_dependencies(tmp.path(), &manifest, &lockfile, KotlinTarget::Jvm)
            .await
            .expect("having nothing to do is not a failure");

        assert!(
            !fetched,
            "a project without dev-dependencies must not contact a repository to find that out"
        );
    }
}
