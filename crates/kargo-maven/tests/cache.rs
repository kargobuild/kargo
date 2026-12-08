//! The local artifact cache: its layout, round trips, misses and pruning.

use kargo_maven::cache::LocalCache;

#[test]
fn cache_put_and_get() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = LocalCache::new(tmp.path());

    cache
        .put_jar("org.example", "lib", "1.0", None, b"fake jar data")
        .unwrap();

    let path = cache.get_jar("org.example", "lib", "1.0", None);
    assert!(path.is_some());
    let content = std::fs::read(path.unwrap()).unwrap();
    assert_eq!(content, b"fake jar data");
}

#[test]
fn cache_pom_round_trip() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = LocalCache::new(tmp.path());

    let pom_xml = r#"<?xml version="1.0"?>
<project>
  <groupId>org.example</groupId>
  <artifactId>lib</artifactId>
  <version>1.0</version>
</project>"#;

    cache.put_pom("org.example", "lib", "1.0", pom_xml).unwrap();
    let pom = cache.get_pom("org.example", "lib", "1.0");
    assert!(pom.is_some());
    assert_eq!(pom.unwrap().artifact_id.as_deref(), Some("lib"));
}

#[test]
fn cache_miss() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = LocalCache::new(tmp.path());
    assert!(cache.get_jar("com.missing", "lib", "1.0", None).is_none());
    assert!(!cache.has_artifact("com.missing", "lib", "1.0"));
}

#[test]
fn cache_layout_mirrors_maven() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = LocalCache::new(tmp.path());
    cache
        .put(
            "org.jetbrains.kotlin",
            "kotlin-stdlib",
            "2.3.0",
            "kotlin-stdlib-2.3.0.jar",
            b"x",
        )
        .unwrap();

    let expected = tmp
        .path()
        .join(".kargo/dependencies/org/jetbrains/kotlin/kotlin-stdlib/2.3.0/kotlin-stdlib-2.3.0.jar");
    assert!(expected.is_file());
}

#[test]
fn prune_removes_stale_artifacts() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = LocalCache::new(tmp.path());

    cache.put_jar("org.example", "lib", "1.0", None, b"old jar").unwrap();
    cache.put_jar("org.example", "lib", "2.0", None, b"new jar").unwrap();
    cache.put_jar("org.other", "util", "3.0", None, b"keep").unwrap();

    assert!(cache.has_artifact("org.example", "lib", "1.0"));
    assert!(cache.has_artifact("org.example", "lib", "2.0"));
    assert!(cache.has_artifact("org.other", "util", "3.0"));

    let mut keep = std::collections::HashSet::new();
    keep.insert(("org.example".into(), "lib".into(), "2.0".into()));
    keep.insert(("org.other".into(), "util".into(), "3.0".into()));

    let pruned = cache.prune(&keep);
    assert_eq!(pruned, 1);

    assert!(!cache.has_artifact("org.example", "lib", "1.0"));
    assert!(cache.has_artifact("org.example", "lib", "2.0"));
    assert!(cache.has_artifact("org.other", "util", "3.0"));
}

#[test]
fn prune_cleans_empty_parent_dirs() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = LocalCache::new(tmp.path());

    cache.put_jar("org.removed", "gone", "1.0", None, b"data").unwrap();

    let keep = std::collections::HashSet::new();
    let pruned = cache.prune(&keep);
    assert_eq!(pruned, 1);

    assert!(!cache.artifact_dir("org.removed", "gone", "1.0").exists());
}

#[test]
fn a_coordinate_that_would_escape_the_store_is_refused() {
    let tmp = tempfile::tempdir().expect("a temp dir for the cache");
    let cache = LocalCache::new(tmp.path());

    for (group, artifact, version) in [
        ("com.example", "..", "1.0.0"),
        ("com.example", "lib", "../../../escaped"),
        ("../../..", "lib", "1.0.0"),
        ("com.example", "a/b", "1.0.0"),
        (".evil", "lib", "1.0.0"),
        ("...", "lib", "1.0.0"),
        ("com..example", "lib", "1.0.0"),
        ("C:", "lib", "1.0.0"),
        ("com.example", "C:lib", "1.0.0"),
        ("com.example", "lib", "C:1.0.0"),
        ("com.example", "lib", "..\\..\\escaped"),
    ] {
        let stored = cache.put(group, artifact, version, "x.jar", b"payload");

        assert!(
            stored.is_err(),
            "a coordinate arrives from a POM or a `.module` file, so {group}:{artifact}:{version}              must not decide where a write lands"
        );
    }
    assert_eq!(
        stored_files(tmp.path()),
        0,
        "a refused coordinate leaves nothing behind, in the store or anywhere under it"
    );
}

fn stored_files(root: &std::path::Path) -> usize {
    let Ok(entries) = std::fs::read_dir(root) else {
        return 0;
    };
    entries
        .flatten()
        .map(|entry| match entry.path().is_dir() {
            true => stored_files(&entry.path()),
            false => 1,
        })
        .sum()
}

#[test]
fn an_ordinary_coordinate_still_stores() {
    let tmp = tempfile::tempdir().expect("a temp dir for the cache");
    let cache = LocalCache::new(tmp.path());

    let stored = cache
        .put("com.example", "lib", "1.0.0", "lib-1.0.0.jar", b"payload")
        .expect("an ordinary coordinate is not an escape");

    assert!(stored.is_file());
}
