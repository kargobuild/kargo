//! Source-set discovery for single-target and KMP layouts, intermediate sets included.

use kargo_compiler::source_set_discovery::{collect_kotlin_files, discover};
use kargo_core::manifest::Manifest;

fn minimal_manifest(targets: &[&str]) -> Manifest {
    manifest_with(targets, "")
}

fn manifest_with(targets: &[&str], sections: &str) -> Manifest {
    let tables: String = targets.iter().map(|t| format!("[targets.{t}]\n")).collect();
    let toml = format!(
        r#"
[package]
name = "test"
version = "0.1.0"
kotlin = "2.3.0"
{tables}
{sections}
"#
    );
    Manifest::parse_toml(&toml).unwrap()
}

#[test]
fn single_target_layout() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    std::fs::create_dir_all(src.join("main/kotlin")).unwrap();
    std::fs::create_dir_all(src.join("test/kotlin")).unwrap();

    let manifest = minimal_manifest(&["jvm"]);
    let result = discover(tmp.path(), &manifest);

    assert_eq!(result.main_sources.len(), 1);
    assert_eq!(result.main_sources[0].name, "main");
    assert_eq!(result.test_sources.len(), 1);
    assert_eq!(result.test_sources[0].name, "test");
}

#[test]
fn kmp_layout() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    std::fs::create_dir_all(src.join("commonMain/kotlin")).unwrap();
    std::fs::create_dir_all(src.join("jvmMain/kotlin")).unwrap();
    std::fs::create_dir_all(src.join("jsMain/kotlin")).unwrap();

    let manifest = minimal_manifest(&["jvm", "js"]);
    let result = discover(tmp.path(), &manifest);

    assert!(result.main_sources.len() >= 3);
    let names: Vec<&str> = result.main_sources.iter().map(|s| s.name.as_str()).collect();
    assert!(names.contains(&"commonMain"));
    assert!(names.contains(&"jvmMain"));
    assert!(names.contains(&"jsMain"));
}

#[test]
fn collect_kt_files() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("src/main/kotlin/com/example");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("Main.kt"), "fun main() {}").unwrap();
    std::fs::write(dir.join("Helper.kt"), "class Helper").unwrap();
    std::fs::write(dir.join("readme.txt"), "not kotlin").unwrap();

    let files = collect_kotlin_files(&[tmp.path().join("src/main/kotlin")]);
    assert_eq!(files.len(), 2);
    assert!(files.iter().all(|f| f.extension().unwrap() == "kt"));
}

/// `depends_on` entries for one source set, by name.
fn depends_on(sources: &[kargo_core::source_set::SourceSet], name: &str) -> Vec<String> {
    sources
        .iter()
        .find(|s| s.name == name)
        .unwrap_or_else(|| panic!("no source set named {name}: {:?}", names(sources)))
        .depends_on
        .iter()
        .cloned()
        .collect()
}

fn names(sources: &[kargo_core::source_set::SourceSet]) -> Vec<&str> {
    sources.iter().map(|s| s.name.as_str()).collect()
}

/// A KMP project with `src/commonMain` and the named source set directories.
fn kmp_project(targets: &[&str], source_sets: &[&str]) -> (tempfile::TempDir, Manifest) {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join("src/commonMain/kotlin")).unwrap();
    for name in source_sets {
        std::fs::create_dir_all(tmp.path().join("src").join(name).join("kotlin")).unwrap();
    }
    let manifest = minimal_manifest(targets);
    (tmp, manifest)
}

#[test]
fn two_apple_targets_get_a_shared_intermediate_source_set() {
    let (tmp, manifest) = kmp_project(&["ios-arm64", "macos-arm64"], &["appleMain", "appleTest"]);

    let result = discover(tmp.path(), &manifest);

    assert!(
        names(&result.main_sources).contains(&"appleMain"),
        "code shared between two Apple targets needs somewhere to live: {:?}",
        names(&result.main_sources)
    );
    assert!(
        names(&result.test_sources).contains(&"appleTest"),
        "and so do its tests: {:?}",
        names(&result.test_sources)
    );
}

#[test]
fn an_intermediate_main_depends_on_its_parent_in_the_hierarchy() {
    let (tmp, manifest) = kmp_project(&["ios-arm64", "macos-arm64"], &["appleMain"]);

    let result = discover(tmp.path(), &manifest);

    let apple = depends_on(&result.main_sources, "appleMain");
    assert!(
        apple.iter().any(|d| d.ends_with("Main")),
        "appleMain has to sit under something, or `expect`/`actual` cannot resolve: {apple:?}"
    );
}

#[test]
fn an_intermediate_test_depends_on_both_its_parent_test_and_its_own_main() {
    let (tmp, manifest) = kmp_project(&["ios-arm64", "macos-arm64"], &["appleMain", "appleTest"]);

    let result = discover(tmp.path(), &manifest);

    let apple_test = depends_on(&result.test_sources, "appleTest");
    assert!(
        apple_test.contains(&"appleMain".to_string()),
        "a test source set sees its own main: {apple_test:?}"
    );
    assert!(
        apple_test.iter().any(|d| d.ends_with("Test")),
        "and inherits the test utilities above it: {apple_test:?}"
    );
}

#[test]
fn a_leaf_target_depends_on_its_nearest_ancestor() {
    let (tmp, manifest) = kmp_project(&["ios-arm64", "macos-arm64"], &["appleMain", "iosMain", "iosArm64Main"]);

    let result = discover(tmp.path(), &manifest);

    let ios = depends_on(&result.main_sources, "iosArm64Main");
    assert!(
        ios.contains(&"iosMain".to_string()),
        "the hierarchy is iosArm64 -> ios -> apple -> native -> common, so the \
         leaf hangs off `ios` and not off `apple` or `common`: {ios:?}"
    );
    assert!(
        names(&result.main_sources).contains(&"iosMain"),
        "the intermediate it depends on has to exist: {:?}",
        names(&result.main_sources)
    );
}

#[test]
fn a_single_target_kmp_project_hangs_its_leaf_off_common() {
    let (tmp, manifest) = kmp_project(&["jvm"], &["jvmMain"]);

    let result = discover(tmp.path(), &manifest);

    assert!(
        depends_on(&result.main_sources, "jvmMain").contains(&"commonMain".to_string()),
        "with no intermediate to share, the leaf depends on common directly"
    );
}

#[test]
fn common_is_never_added_as_an_intermediate() {
    let (tmp, manifest) = kmp_project(&["ios-arm64", "macos-arm64", "linux-x64"], &["nativeMain", "appleMain"]);

    let result = discover(tmp.path(), &manifest);

    let common_count = result.main_sources.iter().filter(|s| s.name == "commonMain").count();
    assert_eq!(
        common_count,
        1,
        "commonMain is added once up front, and must not be re-added as an \
         intermediate: {:?}",
        names(&result.main_sources)
    );
}

#[test]
fn every_source_set_is_declared_exactly_once() {
    let (tmp, manifest) = kmp_project(
        &["ios-arm64", "ios-x64", "macos-arm64", "linux-x64", "jvm"],
        &[
            "nativeMain",
            "nativeTest",
            "appleMain",
            "appleTest",
            "iosMain",
            "iosTest",
            "iosArm64Main",
            "iosX64Main",
            "macosMain",
            "macosArm64Main",
            "linuxMain",
            "linuxX64Main",
            "jvmMain",
            "jvmTest",
        ],
    );

    let result = discover(tmp.path(), &manifest);

    for sources in [&result.main_sources, &result.test_sources] {
        let mut seen = names(sources);
        let before = seen.len();
        seen.sort_unstable();
        seen.dedup();
        assert_eq!(
            seen.len(),
            before,
            "a duplicated source set would compile the same files twice: {:?}",
            names(sources)
        );
    }
}

#[test]
fn an_unparseable_target_name_is_skipped() {
    let (tmp, manifest) = kmp_project(&["jvm", "not-a-real-target"], &["jvmMain"]);

    let result = discover(tmp.path(), &manifest);

    assert!(
        !names(&result.main_sources)
            .iter()
            .any(|n| n.contains("not-a-real-target")),
        "a target Kargo does not know has no source set layout: {:?}",
        names(&result.main_sources)
    );
    assert!(
        names(&result.main_sources).contains(&"jvmMain"),
        "and it must not stop the targets around it being discovered"
    );
}

#[test]
fn a_source_set_the_project_never_created_is_not_materialized() {
    let (tmp, manifest) = kmp_project(&["ios-arm64", "ios-simulator-arm64"], &["iosMain"]);

    let result = discover(tmp.path(), &manifest);

    assert_eq!(
        names(&result.main_sources),
        vec!["commonMain", "iosMain"],
        "one iosMain is the normal way to serve two iOS targets, and the per-target \
         sets the project did not create are not source sets"
    );
}

#[test]
fn a_leaf_hangs_off_the_nearest_ancestor_that_exists() {
    let (tmp, manifest) = kmp_project(&["ios-arm64", "macos-arm64"], &["appleMain", "iosArm64Main"]);

    let result = discover(tmp.path(), &manifest);

    assert!(
        depends_on(&result.main_sources, "iosArm64Main").contains(&"appleMain".to_string()),
        "with no iosMain directory the gap is skipped rather than depended on: {:?}",
        names(&result.main_sources)
    );
}

#[test]
fn a_test_set_without_a_main_set_of_its_own_sees_the_one_above_it() {
    let (tmp, manifest) = kmp_project(&["ios-arm64", "macos-arm64"], &["appleMain", "iosTest"]);

    let result = discover(tmp.path(), &manifest);

    assert!(
        depends_on(&result.test_sources, "iosTest").contains(&"appleMain".to_string()),
        "iosTest has no iosMain to see, so it sees the nearest main set that exists"
    );
}

#[test]
fn js_and_wasm_targets_share_an_intermediate() {
    let (tmp, manifest) = kmp_project(&["js", "wasm-js"], &["jsAndWasmMain"]);

    let result = discover(tmp.path(), &manifest);

    assert!(
        names(&result.main_sources).contains(&"jsAndWasmMain"),
        "code shared by the JS and Wasm targets lives in one set: {:?}",
        names(&result.main_sources)
    );
}

#[test]
fn an_intermediate_comes_before_the_leaf_under_it() {
    let (tmp, manifest) = kmp_project(&["ios-arm64"], &["nativeMain", "appleMain", "iosMain", "iosArm64Main"]);

    let result = discover(tmp.path(), &manifest);

    assert_eq!(
        names(&result.main_sources),
        vec!["commonMain", "nativeMain", "appleMain", "iosMain", "iosArm64Main"],
        "a set is declared after the one it depends on"
    );
}

fn chain_names(sources: Vec<&kargo_core::source_set::SourceSet>) -> Vec<&str> {
    sources.iter().map(|s| s.name.as_str()).collect()
}

#[test]
fn the_chain_for_a_target_runs_from_common_down_to_its_own_set() {
    let (tmp, manifest) = kmp_project(&["ios-arm64"], &["nativeMain", "appleMain", "iosMain", "iosArm64Main"]);

    let result = discover(tmp.path(), &manifest);

    assert_eq!(
        chain_names(result.main_chain(kargo_core::target::KotlinTarget::IosArm64)),
        vec!["commonMain", "nativeMain", "appleMain", "iosMain", "iosArm64Main"],
        "the compilation sees every ancestor, and resources merge in this order so \
         the most specific set wins a name collision"
    );
}

#[test]
fn the_chain_for_a_target_leaves_out_another_targets_source_sets() {
    let (tmp, manifest) = kmp_project(&["jvm", "ios-arm64"], &["jvmMain", "appleMain", "iosArm64Main"]);

    let result = discover(tmp.path(), &manifest);

    assert_eq!(
        chain_names(result.main_chain(kargo_core::target::KotlinTarget::Jvm)),
        vec!["commonMain", "jvmMain"],
        "a JVM build must not compile the Apple code: {:?}",
        names(&result.main_sources)
    );
}

#[test]
fn the_test_chain_mirrors_the_main_chain() {
    let (tmp, manifest) = kmp_project(
        &["ios-arm64"],
        &["appleMain", "appleTest", "iosArm64Main", "iosArm64Test"],
    );

    let result = discover(tmp.path(), &manifest);

    assert_eq!(
        chain_names(result.test_chain(kargo_core::target::KotlinTarget::IosArm64)),
        vec!["commonTest", "appleTest", "iosArm64Test"],
        "the `*Test` sets stand in the same relationships as the `*Main` ones"
    );
}

#[test]
fn the_maven_layout_set_is_the_whole_chain() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join("src/main/kotlin")).unwrap();

    let result = discover(tmp.path(), &minimal_manifest(&["jvm"]));

    assert_eq!(
        chain_names(result.main_chain(kargo_core::target::KotlinTarget::Jvm)),
        vec!["main"],
        "a single-target project has no hierarchy to walk"
    );
}

#[test]
fn each_source_set_carries_its_own_files() {
    let (tmp, manifest) = kmp_project(&["jvm"], &["jvmMain", "jvmTest"]);
    std::fs::write(tmp.path().join("src/commonMain/kotlin/Shared.kt"), "fun shared() {}").unwrap();
    std::fs::write(tmp.path().join("src/jvmMain/kotlin/Jvm.kt"), "fun jvm() {}").unwrap();
    std::fs::write(tmp.path().join("src/jvmTest/kotlin/JvmTest.kt"), "fun test() {}").unwrap();

    let result = discover(tmp.path(), &manifest);
    let main = result.main_files(kargo_core::target::KotlinTarget::Jvm);
    let test = result.test_files(kargo_core::target::KotlinTarget::Jvm);

    assert_eq!(
        main.iter().map(|set| set.set.as_str()).collect::<Vec<_>>(),
        vec!["commonMain", "jvmMain"],
        "one unit is described per set, so the files have to arrive separated by set"
    );
    assert_eq!(
        main[1]
            .kotlin
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().to_string())
            .collect::<Vec<_>>(),
        vec!["Jvm.kt".to_string()],
        "commonMain's file belongs to commonMain's unit, not to jvmMain's: {:?}",
        main[1].kotlin
    );
    assert_eq!(
        test.iter()
            .filter(|set| !set.kotlin.is_empty())
            .map(|set| set.set.as_str())
            .collect::<Vec<_>>(),
        vec!["jvmTest"],
        "`commonTest` is in every chain whether or not its directory is, and a set holding \
         nothing is not a unit"
    );
}

#[test]
fn a_test_set_reaches_only_the_main_sets_below_its_own() {
    let (tmp, manifest) = kmp_project(&["jvm", "linux-x64"], &["jvmMain", "jvmTest", "linuxX64Main"]);

    let result = discover(tmp.path(), &manifest);

    assert_eq!(
        chain_names(result.main_ancestors_of("jvmTest", kargo_core::target::KotlinTarget::Jvm)),
        vec!["commonMain", "jvmMain"],
        "a test compiles against its own main set and everything above it"
    );
    assert!(
        result
            .main_ancestors_of("jvmTest", kargo_core::target::KotlinTarget::Jvm)
            .iter()
            .all(|set| set.name != "linuxX64Main"),
        "another platform's output on the classpath would put its sources in this test's \
         fingerprint"
    );
}

/// The shape `tests/projects/kmp-sample` is built on: a declared set whose
/// sources sit outside `src/`, grouped onto `jvm`, so the target's own set
/// hangs off it and the chain is three deep.
#[test]
fn a_declared_grouping_puts_itself_between_common_and_the_targets_own_set() {
    let (tmp, _) = kmp_project(&["jvm"], &["jvmMain", "jvmTest"]);
    std::fs::create_dir_all(tmp.path().join("legacy/src/kotlin")).unwrap();
    let manifest = manifest_with(
        &["jvm"],
        "[source-sets.legacyMain]\n\
         kotlin = [\"legacy/src/kotlin\"]\n\
         depends-on = [\"commonMain\"]\n\
         targets = [\"jvm\"]\n",
    );

    let result = discover(tmp.path(), &manifest);

    assert_eq!(
        chain_names(result.main_chain(kargo_core::target::KotlinTarget::Jvm)),
        vec!["commonMain", "legacyMain", "jvmMain"],
        "a grouping the hierarchy has no place for still has to compile before the set it covers"
    );
    assert_eq!(
        result.main_files(kargo_core::target::KotlinTarget::Jvm)[1].kotlin.len(),
        0,
        "the declared root is empty here; what matters is that it replaced src/legacyMain"
    );
    assert_eq!(
        chain_names(result.main_ancestors_of("jvmTest", kargo_core::target::KotlinTarget::Jvm)),
        vec!["commonMain", "legacyMain", "jvmMain"],
        "a test compiles against every main set its own set sits under"
    );
}

#[test]
fn a_test_set_the_project_does_not_have_reaches_no_main_output() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join("src/main/kotlin")).unwrap();

    let result = discover(tmp.path(), &minimal_manifest(&["jvm"]));

    assert!(
        result
            .main_ancestors_of("jvmTest", kargo_core::target::KotlinTarget::Jvm)
            .is_empty(),
        "an unknown name must reach nothing rather than every main set there is"
    );
}
