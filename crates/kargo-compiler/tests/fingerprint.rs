//! Build fingerprinting: what changes the hash, what does not, and the mtime marker round trip.

mod support;

use std::path::{Path, PathBuf};

use kargo_compiler::fingerprint::{self, Fingerprint};
use kargo_core::target::KotlinTarget;
use support::{unit, write};

#[test]
fn storage_dir_keeps_each_target_and_profile_apart() {
    let project = Path::new("/project");

    let dev = fingerprint::storage_dir(project, "jvm", "dev");
    let release = fingerprint::storage_dir(project, "jvm", "release");
    let android = fingerprint::storage_dir(project, "android", "dev");

    assert_eq!(
        dev,
        project.join(".kargo").join("fingerprints").join("jvm").join("dev"),
        "fingerprints live under .kargo/, not in build/, so a clean of build/ keeps them"
    );
    assert_ne!(
        dev, release,
        "a dev build and a release build must not share a fingerprint"
    );
    assert_ne!(dev, android, "two targets must not share a fingerprint either");
}

/// Compute a fingerprint for a one-source unit, letting the caller mutate it.
fn fingerprint_of(tmp: &Path, mutate: impl FnOnce(&mut kargo_compiler::unit::CompilationUnit)) -> Fingerprint {
    let source = tmp.join("src").join("Main.kt");
    if !source.is_file() {
        write(&source, "fun main() {}");
    }
    let mut u = unit("main", tmp.join("out"));
    u.sources = vec![source];
    mutate(&mut u);
    fingerprint::compute(&u, "2.3.0")
}

#[test]
fn compute_is_deterministic_for_identical_inputs() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");

    let first = fingerprint_of(tmp.path(), |_| {});
    let again = fingerprint_of(tmp.path(), |_| {});

    assert_eq!(
        first, again,
        "an unchanged unit has to hash the same, or every build recompiles"
    );
    assert_eq!(first.hash.len(), 64, "the fingerprint is a hex SHA-256: {}", first.hash);
}

#[test]
fn compute_tracks_source_contents_not_just_paths() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let source = tmp.path().join("src").join("Main.kt");
    write(&source, "fun main() {}");

    let before = fingerprint_of(tmp.path(), |_| {});
    write(&source, "fun main() { println(1) }");
    let after = fingerprint_of(tmp.path(), |_| {});

    assert_ne!(before, after, "editing a source file has to change the fingerprint");
}

#[test]
fn compute_distinguishes_every_input_that_changes_the_output() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let baseline = fingerprint_of(tmp.path(), |_| {});

    let cases: Vec<(&str, Fingerprint)> = vec![
        ("unit name", fingerprint_of(tmp.path(), |u| u.name = "test".into())),
        (
            "target",
            fingerprint_of(tmp.path(), |u| u.target = KotlinTarget::Android),
        ),
        ("test flag", fingerprint_of(tmp.path(), |u| u.is_test = true)),
        (
            "jvm target",
            fingerprint_of(tmp.path(), |u| u.java_target = "17".into()),
        ),
        (
            "compiler args",
            fingerprint_of(tmp.path(), |u| u.compiler_args = vec!["-Werror".into()]),
        ),
        (
            "classpath",
            fingerprint_of(tmp.path(), |u| u.classpath = vec![PathBuf::from("/d/lib.jar")]),
        ),
        (
            "processor jars",
            fingerprint_of(tmp.path(), |u| u.processor_jars = vec![PathBuf::from("/d/proc.jar")]),
        ),
    ];

    for (what, fp) in cases {
        assert_ne!(
            baseline, fp,
            "changing the {what} has to change the fingerprint, or the change is \
             silently not rebuilt"
        );
    }
}

#[test]
fn compute_changes_with_the_kotlin_version() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let source = tmp.path().join("Main.kt");
    write(&source, "fun main() {}");
    let mut u = unit("main", tmp.path().join("out"));
    u.sources = vec![source];

    assert_ne!(
        fingerprint::compute(&u, "2.3.0"),
        fingerprint::compute(&u, "2.2.0"),
        "a compiler upgrade has to invalidate the cache — the bytecode differs"
    );
}

#[test]
fn compute_ignores_classpath_order_but_not_membership() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let a = PathBuf::from("/deps/a.jar");
    let b = PathBuf::from("/deps/b.jar");

    let one = fingerprint_of(tmp.path(), |u| u.classpath = vec![a.clone(), b.clone()]);
    let other = fingerprint_of(tmp.path(), |u| u.classpath = vec![b.clone(), a.clone()]);

    assert_eq!(
        one, other,
        "the classpath is sorted before hashing, so resolution order does not \
         cause a spurious rebuild"
    );
}

#[test]
fn compute_hashes_classpath_file_names_not_full_paths() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");

    let one = fingerprint_of(tmp.path(), |u| {
        u.classpath = vec![PathBuf::from("/home/a/.kargo/cache/com/example/lib/1.0/lib-1.0.jar")]
    });
    let other = fingerprint_of(tmp.path(), |u| {
        u.classpath = vec![PathBuf::from("/opt/shared/com/example/lib/1.0/lib-1.0.jar")]
    });

    assert_eq!(
        one, other,
        "only the JAR's own name and its version directory are hashed, so the same \
         dependency cached under a different home does not force a rebuild -- which \
         is what lets two machines share a build cache"
    );
}

#[test]
fn compute_separates_two_android_platforms() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");

    let thirty_five = fingerprint_of(tmp.path(), |u| {
        u.target = KotlinTarget::Android;
        u.classpath = vec![PathBuf::from("/sdk/platforms/android-35/android.jar")];
    });
    let thirty_six = fingerprint_of(tmp.path(), |u| {
        u.target = KotlinTarget::Android;
        u.classpath = vec![PathBuf::from("/sdk/platforms/android-36/android.jar")];
    });

    assert_ne!(
        thirty_five, thirty_six,
        "changing compile-sdk has to recompile; the two platforms are different classes"
    );
}

#[test]
fn compute_keeps_one_android_platform_stable_across_sdk_roots() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");

    let managed = fingerprint_of(tmp.path(), |u| {
        u.target = KotlinTarget::Android;
        u.classpath = vec![PathBuf::from(
            "/home/me/.kargo/android-sdk/platforms/android-36/android.jar",
        )];
    });
    let system = fingerprint_of(tmp.path(), |u| {
        u.target = KotlinTarget::Android;
        u.classpath = vec![PathBuf::from(
            "/usr/local/lib/android/sdk/platforms/android-36/android.jar",
        )];
    });

    assert_eq!(
        managed, system,
        "the API level identifies the platform; where the SDK happens to be installed \
         must not change a cache key"
    );
}

#[test]
fn compute_tracks_the_contents_of_a_classpath_directory() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let classes = tmp.path().join("build").join("jvm").join("dev").join("classes");
    write(&classes.join("GreeterKt.class"), "greet(String)");

    let before = fingerprint_of(tmp.path(), |u| u.classpath = vec![classes.clone()]);
    write(&classes.join("GreeterKt.class"), "greet(String, Boolean)");
    let after = fingerprint_of(tmp.path(), |u| u.classpath = vec![classes.clone()]);

    assert_ne!(
        before, after,
        "the directory's name is the constant `classes`, so hashing the name alone \
         made a recompiled main invisible to the test unit"
    );
}

#[test]
fn compute_skips_sources_it_cannot_read() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let mut u = unit("main", tmp.path().join("out"));
    u.sources = vec![tmp.path().join("gone.kt")];

    let fp = fingerprint::compute(&u, "2.3.0");

    assert_eq!(
        fp.hash.len(),
        64,
        "an unreadable source contributes nothing rather than panicking"
    );
}

#[test]
fn compute_includes_generated_sources() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let generated = tmp.path().join("generated");

    let without = fingerprint_of(tmp.path(), |_| {});
    write(&generated.join("BuildConfig.kt"), "object BuildConfig");
    let with = fingerprint_of(tmp.path(), |u| u.generated_sources = vec![generated.clone()]);

    assert_ne!(
        without, with,
        "generated code is compiled too, so it belongs in the fingerprint"
    );
}

#[test]
fn max_mtime_is_nonzero_for_a_real_source() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let source = tmp.path().join("Main.kt");
    write(&source, "fun main() {}");
    let mut u = unit("main", tmp.path().join("out"));
    u.sources = vec![source];

    assert!(
        fingerprint::max_mtime(&u) > 0,
        "a file that exists has a modification time"
    );
}

#[test]
fn max_mtime_is_zero_when_nothing_can_be_stated() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let mut u = unit("main", tmp.path().join("out"));
    u.sources = vec![tmp.path().join("gone.kt")];
    u.generated_sources = vec![tmp.path().join("no-such-dir")];

    assert_eq!(
        fingerprint::max_mtime(&u),
        0,
        "a unit with no readable inputs reports 0 rather than failing"
    );
}

#[test]
fn max_mtime_reaches_into_nested_generated_directories() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let generated = tmp.path().join("generated");
    write(&generated.join("deep").join("nested").join("Gen.kt"), "x");

    let mut u = unit("main", tmp.path().join("out"));
    u.generated_sources = vec![generated];

    assert!(
        fingerprint::max_mtime(&u) > 0,
        "a generated file at any depth has to count, or regenerating it is missed"
    );
}

#[test]
fn mtime_round_trips_through_the_marker_file() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let fp_dir = tmp.path().join("fingerprints");

    fingerprint::save_mtime(&fp_dir, "main", 12_345, 7).expect("the marker is writable");

    assert_eq!(
        fingerprint::load_mtime(&fp_dir, "main"),
        Some((12_345, 7)),
        "both the timestamp and the source count have to survive"
    );
}

#[test]
fn save_mtime_creates_the_fingerprint_directory() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let fp_dir = tmp.path().join("a").join("b").join("c");

    fingerprint::save_mtime(&fp_dir, "main", 1, 1).expect("the first build has no fingerprint directory yet");

    assert!(fp_dir.is_dir(), "the nested path was created");
}

#[test]
fn load_mtime_accepts_a_marker_written_before_counts_were_stored() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    // Markers from an older Kargo hold only the timestamp. Rejecting them would
    // force a full rebuild on the first build after an upgrade.
    write(&tmp.path().join("main.mtime"), "999\n");

    assert_eq!(
        fingerprint::load_mtime(tmp.path(), "main"),
        Some((999, 0)),
        "a count of 0 is the sentinel for `unknown`"
    );
}

#[test]
fn load_mtime_rejects_a_marker_it_cannot_parse() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    write(&tmp.path().join("main.mtime"), "not-a-number");
    write(&tmp.path().join("other.mtime"), "123 not-a-count");

    assert_eq!(
        fingerprint::load_mtime(tmp.path(), "main"),
        None,
        "a corrupt marker reads as absent, which forces a rebuild"
    );
    assert_eq!(fingerprint::load_mtime(tmp.path(), "other"), None);
}

#[test]
fn load_mtime_without_a_marker_is_none() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");

    assert_eq!(fingerprint::load_mtime(tmp.path(), "main"), None);
}

#[test]
fn mtime_markers_are_kept_per_unit() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");

    fingerprint::save_mtime(tmp.path(), "main", 100, 1).expect("writable");
    fingerprint::save_mtime(tmp.path(), "test", 200, 2).expect("writable");

    assert_eq!(fingerprint::load_mtime(tmp.path(), "main"), Some((100, 1)));
    assert_eq!(
        fingerprint::load_mtime(tmp.path(), "test"),
        Some((200, 2)),
        "main and test compile separately, so their markers cannot collide"
    );
}

#[test]
fn fingerprint_round_trips_through_disk() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let fp = Fingerprint { hash: "a".repeat(64) };

    fingerprint::save(tmp.path(), "main", &fp).expect("the fingerprint is writable");

    assert_eq!(fingerprint::load(tmp.path(), "main"), Some(fp));
}

#[test]
fn load_trims_whitespace_around_a_stored_hash() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let hash = "b".repeat(64);
    write(&fingerprint::path(tmp.path(), "main"), &format!("  {hash}\n"));

    assert_eq!(
        fingerprint::load(tmp.path(), "main").map(|f| f.hash),
        Some(hash),
        "a trailing newline must not read as a different fingerprint"
    );
}

#[test]
fn save_creates_the_fingerprint_directory() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let fp_dir = tmp.path().join("deep").join("fingerprints");

    fingerprint::save(&fp_dir, "main", &Fingerprint { hash: "c".repeat(64) })
        .expect("the first build has no fingerprint directory yet");

    assert!(fp_dir.is_dir());
}

#[test]
fn load_without_a_stored_fingerprint_is_none() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");

    assert_eq!(fingerprint::load(tmp.path(), "main"), None);
}

#[test]
fn the_fingerprint_byte_format_is_unchanged() {
    use sha2::{Digest, Sha256};

    // A stored fingerprint is a cache key, so changing what `compute` hashes
    // silently invalidates every project's build cache. This spells the byte
    // sequence out independently: if the two ever disagree, the format moved
    // and that has to be a deliberate decision, not a refactor's side effect.
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let source = tmp.path().join("Main.kt");
    write(&source, "fun main() {}");

    let mut u = unit("main", PathBuf::from("/out"));
    u.sources = vec![source.clone()];
    u.compiler_args = vec!["-Werror".into()];
    u.classpath = vec![PathBuf::from("/d/b.jar"), PathBuf::from("/d/a.jar")];
    u.processor_jars = vec![PathBuf::from("/d/p.jar")];

    let mut hasher = Sha256::new();
    for part in [
        "unit:",
        "main",
        "\n",
        "kotlin:",
        "2.3.0",
        "\n",
        "target:",
        "jvm",
        "\n",
        "jvm-target:",
        "21",
        "\n",
    ] {
        hasher.update(part.as_bytes());
    }
    for flag in kargo_compiler::kotlinc::ADDED_FLAGS {
        hasher.update(b"flag:");
        hasher.update(flag.as_bytes());
        hasher.update(b"\n");
    }
    for part in [
        "test:", "false", "\n", "arg:", "-Werror", "\n", "cp:", "d/a.jar", "\n", "cp:", "d/b.jar", "\n",
    ] {
        hasher.update(part.as_bytes());
    }
    hasher.update(b"src:");
    hasher.update(source.to_string_lossy().as_bytes());
    hasher.update(b":");
    hasher.update(Sha256::digest(b"fun main() {}"));
    hasher.update(b"\n");
    hasher.update(b"proc:");
    hasher.update(b"p.jar");
    hasher.update(b"\n");
    let expected = kargo_util::hash::hex(&hasher.finalize());

    assert_eq!(
        fingerprint::compute(&u, "2.3.0").hash,
        expected,
        "the fingerprint format changed, which invalidates every stored build cache"
    );
}

/// The settings hash for a one-source unit, letting the caller mutate it.
fn settings_of(
    tmp: &Path,
    kotlin_version: &str,
    mutate: impl FnOnce(&mut kargo_compiler::unit::CompilationUnit),
) -> String {
    let source = tmp.join("src").join("Main.kt");
    if !source.is_file() {
        write(&source, "fun main() {}");
    }
    let mut u = unit("main", tmp.join("out"));
    u.sources = vec![source];
    mutate(&mut u);
    fingerprint::settings_hash(&u, kotlin_version)
}

#[test]
fn the_settings_hash_is_stable_for_identical_settings() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");

    assert_eq!(
        settings_of(tmp.path(), "2.3.0", |_| {}),
        settings_of(tmp.path(), "2.3.0", |_| {}),
        "unchanged settings have to hash the same, or the fast path never hits"
    );
}

#[test]
fn the_settings_hash_covers_every_input_that_is_not_source_content() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let baseline = settings_of(tmp.path(), "2.3.0", |_| {});

    let cases = [
        ("Kotlin version", settings_of(tmp.path(), "2.4.0", |_| {})),
        (
            "unit name",
            settings_of(tmp.path(), "2.3.0", |u| u.name = "test".into()),
        ),
        (
            "target",
            settings_of(tmp.path(), "2.3.0", |u| u.target = KotlinTarget::Android),
        ),
        ("test flag", settings_of(tmp.path(), "2.3.0", |u| u.is_test = true)),
        (
            "compiler args",
            settings_of(tmp.path(), "2.3.0", |u| u.compiler_args = vec!["-Werror".into()]),
        ),
        (
            "jvm target",
            settings_of(tmp.path(), "2.3.0", |u| u.java_target = "17".into()),
        ),
        (
            "classpath",
            settings_of(tmp.path(), "2.3.0", |u| {
                u.classpath = vec![PathBuf::from("/deps/lib.jar")]
            }),
        ),
        (
            "processor jars",
            settings_of(tmp.path(), "2.3.0", |u| {
                u.processor_jars = vec![PathBuf::from("/deps/proc.jar")]
            }),
        ),
    ];

    for (what, hash) in cases {
        assert_ne!(
            baseline, hash,
            "a change to the {what} touches no source file, so the settings hash \
             is the only thing that can notice it"
        );
    }
}

#[test]
fn the_settings_hash_ignores_source_contents() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let source = tmp.path().join("src").join("Main.kt");
    write(&source, "fun main() {}");

    let before = settings_of(tmp.path(), "2.3.0", |_| {});
    write(&source, "fun main() { println(1) }");
    let after = settings_of(tmp.path(), "2.3.0", |_| {});

    assert_eq!(
        before, after,
        "reading sources is exactly the cost the fast path exists to avoid; the \
         content fingerprint is what catches an edit"
    );
}

#[test]
fn the_settings_hash_reads_nothing_it_is_only_named() {
    // Every path on the unit is fictional, so a hash still coming back proves
    // nothing was opened.
    let mut u = unit("main", PathBuf::from("/nowhere/out"));
    u.sources = vec![PathBuf::from("/nowhere/Main.kt")];
    u.classpath = vec![PathBuf::from("/nowhere/lib.jar")];
    u.processor_jars = vec![PathBuf::from("/nowhere/proc.jar")];

    assert_eq!(fingerprint::settings_hash(&u, "2.3.0").len(), 64);
}

#[test]
fn the_settings_hash_tracks_the_contents_of_a_classpath_directory() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    // What `kargo test` puts first on the test unit's classpath: the directory
    // the main build just wrote.
    let classes = tmp.path().join("build").join("jvm").join("dev").join("classes");
    write(&classes.join("GreeterKt.class"), "greet(String)");

    let before = settings_of(tmp.path(), "2.3.0", |u| u.classpath = vec![classes.clone()]);
    write(&classes.join("GreeterKt.class"), "greet(String, Boolean)");
    let after = settings_of(tmp.path(), "2.3.0", |u| u.classpath = vec![classes.clone()]);

    assert_ne!(
        before, after,
        "the settings hash is the only tier that can see main's output, so a main \
         recompile unnoticed here runs stale test classes against new main classes"
    );
}

#[test]
fn a_classpath_directory_is_hashed_at_any_depth() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let classes = tmp.path().join("classes");
    let nested = classes.join("com").join("demo").join("Greeter.class");
    write(&nested, "greet(String)");

    let before = settings_of(tmp.path(), "2.3.0", |u| u.classpath = vec![classes.clone()]);
    write(&nested, "greet(String, Boolean)");
    let after = settings_of(tmp.path(), "2.3.0", |u| u.classpath = vec![classes.clone()]);

    assert_ne!(
        before, after,
        "a package puts every class file in a subdirectory, so a shallow walk would \
         see nothing at all"
    );
}

#[test]
fn a_classpath_directory_hashes_by_contents_not_by_where_it_sits() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let one = tmp.path().join("a").join("classes");
    let other = tmp.path().join("b").join("classes");
    write(&one.join("com").join("Greeter.class"), "greet(String)");
    write(&other.join("com").join("Greeter.class"), "greet(String)");

    assert_eq!(
        settings_of(tmp.path(), "2.3.0", |u| u.classpath = vec![one]),
        settings_of(tmp.path(), "2.3.0", |u| u.classpath = vec![other]),
        "the same output tree checked out elsewhere is not a change, so files are \
         named relative to the directory"
    );
}

#[test]
fn a_jar_on_the_classpath_is_still_hashed_by_name_alone() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let jar = tmp.path().join("lib-1.0.jar");
    write(&jar, "jar bytes");

    let before = settings_of(tmp.path(), "2.3.0", |u| u.classpath = vec![jar.clone()]);
    write(&jar, "rewritten jar bytes");
    let after = settings_of(tmp.path(), "2.3.0", |u| u.classpath = vec![jar.clone()]);

    assert_eq!(
        before, after,
        "a resolved dependency's version is in its file name, so opening every JAR on \
         the classpath would cost more than the staleness it caught"
    );
}

#[test]
fn the_settings_hash_round_trips_through_its_marker() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let hash = "d".repeat(64);

    fingerprint::save_settings(tmp.path(), "main", &hash).expect("the marker is writable");

    assert_eq!(
        fingerprint::load_settings(tmp.path(), "main"),
        Some(hash),
        "what was saved has to read back identically"
    );
}

#[test]
fn save_settings_creates_the_fingerprint_directory() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let fp_dir = tmp.path().join("deep").join("fingerprints");

    fingerprint::save_settings(&fp_dir, "main", "abc").expect("the first build has no fingerprint directory yet");

    assert!(fp_dir.is_dir());
}

#[test]
fn load_settings_without_a_marker_is_none() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");

    assert_eq!(
        fingerprint::load_settings(tmp.path(), "main"),
        None,
        "a unit built before this marker existed reads as absent"
    );
}

#[test]
fn load_settings_treats_an_empty_marker_as_absent() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    write(&tmp.path().join("main.settings"), "   \n");

    assert_eq!(
        fingerprint::load_settings(tmp.path(), "main"),
        None,
        "an empty marker would otherwise compare equal to nothing and skip a build"
    );
}

#[test]
fn save_settings_reports_a_directory_it_cannot_create() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    // A file where the fingerprint directory's parent has to go, so creating it
    // cannot succeed.
    let blocker = tmp.path().join("blocker");
    write(&blocker, "not a directory");

    let err = fingerprint::save_settings(&blocker.join("fingerprints"), "main", "abc")
        .expect_err("the marker directory cannot be created under a file");

    assert!(
        !err.to_string().is_empty(),
        "a marker that cannot be written has to surface as an error, not a silent \
         skip that makes the next build trust a stale marker"
    );
}

#[test]
fn save_settings_reports_a_marker_it_cannot_write() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    // A directory occupying the marker's own path.
    std::fs::create_dir_all(tmp.path().join("main.settings")).expect("the temp dir is writable");

    let err = fingerprint::save_settings(tmp.path(), "main", "abc")
        .expect_err("a directory cannot be overwritten with a file");

    assert!(
        err.to_string().contains("settings marker"),
        "the message names what failed to write: {err}"
    );
}

#[test]
fn settings_markers_are_kept_per_unit() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");

    fingerprint::save_settings(tmp.path(), "main", "aaa").expect("writable");
    fingerprint::save_settings(tmp.path(), "test", "bbb").expect("writable");

    assert_eq!(fingerprint::load_settings(tmp.path(), "main").as_deref(), Some("aaa"));
    assert_eq!(
        fingerprint::load_settings(tmp.path(), "test").as_deref(),
        Some("bbb"),
        "main and test compile separately, so their markers cannot collide"
    );
}

/// One resource root holding `application.conf`.
fn with_resources(tmp: &Path, content: &str) -> Vec<PathBuf> {
    let root = tmp.join("src").join("main").join("resources");
    write(&root.join("application.conf"), content);
    vec![root]
}

#[test]
fn the_resources_hash_tracks_what_the_resource_roots_hold() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");

    let before = fingerprint::resources_hash(&with_resources(tmp.path(), "port = 8080"));
    let after = fingerprint::resources_hash(&with_resources(tmp.path(), "port = 9090"));

    assert_ne!(
        before, after,
        "the jar step compares this, so a resource edit it cannot see is a resource edit \
         that never reaches the jar"
    );
}

#[test]
fn the_resources_hash_covers_a_nested_resource() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let root = tmp.path().join("resources");
    let nested = root.join("i18n").join("messages.properties");
    write(&nested, "greeting=hello");
    let roots = vec![root];

    let before = fingerprint::resources_hash(&roots);
    write(&nested, "greeting=hi");
    let after = fingerprint::resources_hash(&roots);

    assert_ne!(
        before, after,
        "resources are packaged with their directory structure, so a nested one counts too"
    );
}

#[test]
fn the_resources_hash_ignores_the_order_of_the_roots() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let one = tmp.path().join("common");
    let other = tmp.path().join("jvm");
    write(&one.join("a.properties"), "a");
    write(&other.join("b.properties"), "b");

    let discovered = fingerprint::resources_hash(&[one.clone(), other.clone()]);

    assert_eq!(
        discovered,
        fingerprint::resources_hash(&[other, one]),
        "the roots are copied into one staged directory, where the order they were \
         discovered in does not survive"
    );
}

#[test]
fn the_resources_hash_notices_a_resource_that_is_gone() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let roots = with_resources(tmp.path(), "port = 8080");

    let before = fingerprint::resources_hash(&roots);
    std::fs::remove_file(
        tmp.path()
            .join("src")
            .join("main")
            .join("resources")
            .join("application.conf"),
    )
    .expect("the temp file is removable");
    let after = fingerprint::resources_hash(&roots);

    assert_ne!(
        before, after,
        "a deleted resource has to repackage too, or the jar keeps shipping it"
    );
}

#[test]
fn the_compile_fingerprint_ignores_resources() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let source = tmp.path().join("Main.kt");
    write(&source, "fun main() {}");
    let mut u = unit("main", tmp.path().join("out"));
    u.resource_dirs = with_resources(tmp.path(), "port = 8080");
    u.sources = vec![source];

    let before = fingerprint::compute(&u, "2.3.0");
    write(
        &tmp.path()
            .join("src")
            .join("main")
            .join("resources")
            .join("application.conf"),
        "port = 9090",
    );
    let after = fingerprint::compute(&u, "2.3.0");

    assert_eq!(
        before, after,
        "nothing under a resource root reaches the compiler, so folding resources into \
         this would recompile a whole source set to repackage one config line"
    );
}

#[test]
fn the_resources_hash_round_trips_through_its_marker() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let hash = "e".repeat(64);

    fingerprint::save_resources(tmp.path(), "main", &hash).expect("the marker is writable");

    assert_eq!(fingerprint::load_resources(tmp.path(), "main"), Some(hash));
}

#[test]
fn load_resources_without_a_marker_is_none() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");

    assert_eq!(
        fingerprint::load_resources(tmp.path(), "main"),
        None,
        "a build that has never packaged counts as stale, which packages once"
    );
}

#[test]
fn the_resources_marker_is_kept_apart_from_the_settings_one() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");

    fingerprint::save_settings(tmp.path(), "main", "aaa").expect("writable");
    fingerprint::save_resources(tmp.path(), "main", "bbb").expect("writable");

    assert_eq!(fingerprint::load_settings(tmp.path(), "main").as_deref(), Some("aaa"));
    assert_eq!(
        fingerprint::load_resources(tmp.path(), "main").as_deref(),
        Some("bbb"),
        "the compile decision and the packaging decision are independent, so their \
         markers cannot share a file"
    );
}

#[test]
fn save_resources_reports_a_marker_it_cannot_write() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    std::fs::create_dir_all(tmp.path().join("main.resources")).expect("the temp dir is writable");

    let err = fingerprint::save_resources(tmp.path(), "main", "abc")
        .expect_err("a directory cannot be overwritten with a file");

    assert!(
        err.to_string().contains("resources marker"),
        "the message names which marker failed to write: {err}"
    );
}

#[test]
fn the_fingerprint_path_is_named_after_the_unit() {
    let fp_dir = Path::new("/fp");

    assert_eq!(fingerprint::path(fp_dir, "main"), fp_dir.join("main.txt"));
    assert_ne!(fingerprint::path(fp_dir, "main"), fingerprint::path(fp_dir, "test"));
}

#[test]
fn compute_hashes_many_sources_in_a_stable_order() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let mut u = unit("main", tmp.path().join("out"));
    // Enough files to be split across several threads.
    u.sources = (0..64)
        .map(|i| {
            let src = tmp.path().join(format!("Source{i}.kt"));
            write(&src, &format!("fun f{i}() {{}}"));
            src
        })
        .collect();

    let first = fingerprint::compute(&u, "2.3.0");
    u.sources.reverse();
    let reversed = fingerprint::compute(&u, "2.3.0");

    assert_eq!(
        first, reversed,
        "the digests are combined in sorted order, so neither the order the unit lists \
         its sources in nor the order the threads finish in may change the hash"
    );

    write(&tmp.path().join("Source37.kt"), "fun f37() { println(1) }");
    assert_ne!(
        first,
        fingerprint::compute(&u, "2.3.0"),
        "one edited file among many still has to change the fingerprint"
    );
}
