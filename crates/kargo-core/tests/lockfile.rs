//! Lockfile generation, ordering, staleness and the TOML round trip.

use kargo_core::lockfile::{LockedDependencyRef, LockedPackage, Lockfile, ResolvedPackageInfo, Selection};

#[test]
fn round_trip_serialize_deserialize() {
    let lockfile = Lockfile {
        targets: Vec::new(),
        package: vec![LockedPackage {
            pom_fallback: false,
            name: "kotlin-stdlib".to_string(),
            group: "org.jetbrains.kotlin".to_string(),
            version: "1.9.0".to_string(),
            checksum: Some("abc123".to_string()),
            source: Some("maven".to_string()),
            scope: kargo_core::lockfile::Scopes::default(),
            targets: vec![],
            packaging: None,
            dependencies: vec![LockedDependencyRef {
                name: "annotations".to_string(),
                group: "org.jetbrains".to_string(),
                version: "24.0.0".to_string(),
            }],
            selection: Vec::new(),
        }],
    };

    let serialized = lockfile.to_toml().unwrap();
    let deserialized: Lockfile = toml::from_str(&serialized).unwrap();

    assert_eq!(deserialized.package.len(), 1);
    assert_eq!(deserialized.package[0].name, lockfile.package[0].name);
    assert_eq!(deserialized.package[0].group, lockfile.package[0].group);
    assert_eq!(deserialized.package[0].version, lockfile.package[0].version);
    assert_eq!(deserialized.package[0].checksum, lockfile.package[0].checksum);
    assert_eq!(deserialized.package[0].source, lockfile.package[0].source);
    assert_eq!(
        deserialized.package[0].dependencies.len(),
        lockfile.package[0].dependencies.len()
    );
}

#[test]
fn lockfile_empty_packages_serializes_deserializes() {
    let lockfile = Lockfile {
        targets: Vec::new(),
        package: vec![],
    };
    let serialized = lockfile.to_toml().unwrap();
    let deserialized: Lockfile = toml::from_str(&serialized).unwrap();
    assert!(deserialized.package.is_empty());
}

#[test]
fn generate_sorted_lockfile() {
    let packages = vec![
        ResolvedPackageInfo {
            pom_fallback: false,
            group: "org.z".to_string(),
            artifact: "z-lib".to_string(),
            version: "1.0".to_string(),
            scope: kargo_core::lockfile::Scopes::Every(vec!["compile".to_string()]),
            source: None,
            checksum: None,
            targets: vec![],
            packaging: None,
            dependencies: vec![],
            selection: Vec::new(),
        },
        ResolvedPackageInfo {
            pom_fallback: false,
            group: "org.a".to_string(),
            artifact: "a-lib".to_string(),
            version: "2.0".to_string(),
            scope: kargo_core::lockfile::Scopes::Every(vec!["compile".to_string()]),
            source: None,
            checksum: None,
            targets: vec![],
            packaging: None,
            dependencies: vec![("org.z".into(), "z-lib".into(), "1.0".into())],
            selection: Vec::new(),
        },
    ];

    let lf = Lockfile::generate(packages, Vec::new());
    assert_eq!(lf.package.len(), 2);
    assert_eq!(lf.package[0].group, "org.a");
    assert_eq!(lf.package[1].group, "org.z");
    assert_eq!(lf.package[0].dependencies.len(), 1);
}

/// Complements `round_trip_serialize_deserialize`, which starts from a `Lockfile`
/// literal: this one enters through `generate` and pins `targets`, the one field
/// that literal does not populate.
#[test]
fn generate_round_trips_through_toml() {
    let lf = Lockfile::generate(
        vec![ResolvedPackageInfo {
            pom_fallback: false,
            group: "org.example".to_string(),
            artifact: "lib".to_string(),
            version: "1.0".to_string(),
            scope: kargo_core::lockfile::Scopes::Every(vec!["compile".to_string()]),
            source: Some("https://repo.maven.apache.org/maven2".to_string()),
            checksum: Some("abc123".to_string()),
            targets: vec!["jvm".to_string()],
            packaging: None,
            dependencies: vec![],
            selection: Vec::new(),
        }],
        vec!["jvm".to_string()],
    );

    let toml_str = lf.to_toml().unwrap();
    let parsed: Lockfile = toml::from_str(&toml_str).unwrap();
    assert_eq!(parsed.package.len(), 1);
    assert_eq!(parsed.package[0].targets, vec!["jvm"]);
    assert_eq!(
        parsed.targets,
        vec!["jvm"],
        "the targets the resolution covered survive the file"
    );
}

/// A multiplatform declaration resolves to one artifact per platform, each
/// recording only its own targets, so no single package answers for all of
/// them.
#[test]
fn a_declaration_two_platform_artifacts_answer_between_them_is_covered() {
    let file = "[[package]]
name = \"lib-jvm\"
group = \"com.example\"
version = \"1.0\"
targets = [\"jvm\", \"android\"]

[package.selection]
from = \"com.example:lib:1.0\"

[package.scope]
jvm = \"compile\"
android = \"test\"

[[package]]
name = \"lib-apple\"
group = \"com.example\"
version = \"1.0\"
targets = [\"ios-arm64\"]

[package.selection]
from = \"com.example:lib:1.0\"

[package.scope]
ios-arm64 = \"compile\"
";
    let lockfile: Lockfile = toml::from_str(file).expect("the fixture lockfile parses");
    let declared = vec![(
        "com.example:lib:1.0".to_string(),
        kargo_core::lockfile::Need {
            scope: "compile".to_string(),
            targets: vec!["jvm".to_string(), "ios-arm64".to_string()],
        },
    )];

    assert!(
        lockfile.covers_scopes(&declared),
        "the JVM artifact answers for the JVM and the Apple one for iOS, so asking either to          answer for both would re-resolve the graph on every build"
    );
}

#[test]
fn is_up_to_date_check() {
    let lf = Lockfile {
        targets: Vec::new(),
        package: vec![LockedPackage {
            pom_fallback: false,
            name: "lib".to_string(),
            group: "org.example".to_string(),
            version: "1.0".to_string(),
            checksum: None,
            source: None,
            scope: kargo_core::lockfile::Scopes::default(),
            targets: vec![],
            packaging: None,
            dependencies: vec![],
            selection: Vec::new(),
        }],
    };

    assert!(lf.is_up_to_date(&[("org.example".into(), "lib".into(), "1.0".into())]));
    assert!(!lf.is_up_to_date(&[("org.example".into(), "lib".into(), "2.0".into())]));
}

#[test]
fn locked_version_lookup() {
    let lf = Lockfile {
        targets: Vec::new(),
        package: vec![LockedPackage {
            pom_fallback: false,
            name: "lib".to_string(),
            group: "org.example".to_string(),
            version: "1.0".to_string(),
            checksum: None,
            source: None,
            scope: kargo_core::lockfile::Scopes::default(),
            targets: vec![],
            packaging: None,
            dependencies: vec![],
            selection: Vec::new(),
        }],
    };

    assert_eq!(lf.locked_version("org.example", "lib"), Some("1.0"));
    assert_eq!(lf.locked_version("org.missing", "lib"), None);
}

/// `write_to` renames a temporary file into place, so a crash mid-write leaves
/// the previous lockfile intact rather than a truncated one.
#[test]
fn a_lockfile_written_to_disk_reads_back_identically() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let path = tmp.path().join("Kargo.lock");
    let lockfile = Lockfile {
        targets: Vec::new(),
        package: vec![LockedPackage {
            pom_fallback: false,
            name: "kotlin-stdlib".into(),
            group: "org.jetbrains.kotlin".into(),
            version: "2.3.0".into(),
            checksum: Some("abc123".into()),
            source: Some("https://repo.maven.apache.org/maven2".into()),
            scope: kargo_core::lockfile::Scopes::Every(vec!["compile".into()]),
            targets: vec![],
            packaging: None,
            dependencies: vec![],
            selection: Vec::new(),
        }],
    };

    lockfile.write_to(&path).expect("the temp dir is writable");
    let read_back = Lockfile::from_path(&path).expect("what was just written parses");

    assert_eq!(read_back.package.len(), 1);
    assert_eq!(read_back.package[0].name, "kotlin-stdlib");
    assert_eq!(read_back.package[0].checksum.as_deref(), Some("abc123"));
}

#[test]
fn a_written_lockfile_carries_the_do_not_edit_header() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let path = tmp.path().join("Kargo.lock");

    Lockfile {
        targets: Vec::new(),
        package: vec![],
    }
    .write_to(&path)
    .expect("the temp dir is writable");

    let text = std::fs::read_to_string(&path).expect("the file is readable");
    assert!(
        text.starts_with("# This file is auto-generated by Kargo. Do not edit."),
        "the header is what stops someone hand-editing a generated file: {text:?}"
    );
}

#[test]
fn writing_over_an_existing_lockfile_replaces_it() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let path = tmp.path().join("Kargo.lock");
    std::fs::write(&path, "# stale contents\n").expect("the temp file is writable");

    Lockfile {
        targets: Vec::new(),
        package: vec![],
    }
    .write_to(&path)
    .expect("an existing lockfile is replaced, not appended to");

    let text = std::fs::read_to_string(&path).expect("the file is readable");
    assert!(!text.contains("stale contents"), "got: {text:?}");
}

#[test]
fn a_missing_lockfile_reports_that_it_could_not_be_read() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");

    let err = Lockfile::from_path(&tmp.path().join("absent.lock")).expect_err("there is no file to read");

    assert!(
        err.to_string().contains("failed to read"),
        "a missing lockfile and a malformed one fail differently, and the \
         caller decides whether to regenerate: {err}"
    );
}

#[test]
fn a_malformed_lockfile_reports_that_it_could_not_be_parsed() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let path = tmp.path().join("Kargo.lock");
    std::fs::write(&path, "[[package]]\nname = \n").expect("the temp file is writable");

    let err = Lockfile::from_path(&path).expect_err("that is not valid TOML");

    assert!(
        err.to_string().contains("failed to parse"),
        "a hand-edited lockfile should say what is wrong with it: {err}"
    );
}

#[test]
fn a_lockfile_missing_a_required_field_is_rejected() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let path = tmp.path().join("Kargo.lock");
    // No `version`, which every locked package must carry.
    std::fs::write(&path, "[[package]]\nname = \"lib\"\ngroup = \"com.example\"\n").expect("the temp file is writable");

    assert!(
        Lockfile::from_path(&path).is_err(),
        "a package with no version pins nothing, so it must not load"
    );
}

#[test]
fn serializing_round_trips_through_a_string() {
    let lockfile = Lockfile {
        targets: Vec::new(),
        package: vec![LockedPackage {
            pom_fallback: false,
            name: "lib".into(),
            group: "com.example".into(),
            version: "1.0.0".into(),
            checksum: None,
            source: None,
            scope: kargo_core::lockfile::Scopes::default(),
            targets: vec!["jvm".into()],
            packaging: None,
            dependencies: vec![],
            selection: Vec::new(),
        }],
    };

    let text = lockfile.to_toml().expect("the lockfile serializes");
    let parsed: Lockfile = toml::from_str(&text).expect("and parses back");

    assert_eq!(parsed.package[0].targets, vec!["jvm".to_string()]);
    assert_eq!(
        parsed.package[0].checksum, None,
        "an absent checksum stays absent rather than becoming an empty string"
    );
}

#[test]
fn an_empty_lockfile_reports_itself_as_empty() {
    let lockfile = Lockfile {
        targets: Vec::new(),
        package: vec![],
    };

    assert_eq!(lockfile.len(), 0);
    assert!(lockfile.is_empty());
}

#[test]
fn a_populated_lockfile_reports_its_package_count() {
    let lockfile = Lockfile {
        targets: Vec::new(),
        package: vec![
            LockedPackage {
                pom_fallback: false,
                name: "a".into(),
                group: "com.example".into(),
                version: "1.0.0".into(),
                checksum: None,
                source: None,
                scope: kargo_core::lockfile::Scopes::default(),
                targets: vec![],
                packaging: None,
                dependencies: vec![],
                selection: Vec::new(),
            },
            LockedPackage {
                pom_fallback: false,
                name: "b".into(),
                group: "com.example".into(),
                version: "1.0.0".into(),
                checksum: None,
                source: None,
                scope: kargo_core::lockfile::Scopes::default(),
                targets: vec![],
                packaging: None,
                dependencies: vec![],
                selection: Vec::new(),
            },
        ],
    };

    assert_eq!(lockfile.len(), 2);
    assert!(!lockfile.is_empty());
}

/// A locked package with the given name and scope, and nothing else filled in.
fn scoped(name: &str, scope: Option<&str>) -> LockedPackage {
    LockedPackage {
        pom_fallback: false,
        name: name.to_string(),
        group: "com.example".to_string(),
        version: "1.0.0".to_string(),
        checksum: None,
        source: None,
        scope: kargo_core::lockfile::Scopes::Every(scope.map(str::to_string).into_iter().collect()),
        targets: vec![],
        packaging: None,
        dependencies: vec![],
        selection: Vec::new(),
    }
}

#[test]
fn a_tool_scoped_package_is_not_a_dependency() {
    let lockfile = Lockfile {
        targets: Vec::new(),
        package: vec![
            scoped("lib", None),
            scoped(
                "junit-platform-console-standalone",
                Some(kargo_core::lockfile::TOOL_SCOPE),
            ),
        ],
    };

    let names: Vec<&str> = lockfile.dependencies().map(|pkg| pkg.name.as_str()).collect();

    assert_eq!(
        names,
        vec!["lib"],
        "a tool jar is recorded in the same list but resolved by nobody, so anything \
         asking about the dependency graph has to see past it"
    );
    assert_eq!(
        lockfile.package.len(),
        2,
        "the entry is still in the file: that is what gives it a checksum and a source"
    );
}

#[test]
fn every_resolution_scope_is_a_dependency() {
    for scope in [None, Some("compile"), Some("test"), Some("ksp"), Some("kapt")] {
        let lockfile = Lockfile {
            targets: Vec::new(),
            package: vec![scoped("lib", scope)],
        };

        assert_eq!(
            lockfile.dependencies().count(),
            1,
            "{scope:?} is a scope something resolved in, so it is a dependency"
        );
        assert!(!lockfile.package[0].is_tool(), "{scope:?} is not a tool jar");
    }
}

#[test]
fn a_jar_entry_writes_no_packaging_line() {
    let lockfile = Lockfile {
        targets: Vec::new(),
        package: vec![scoped("lib", Some("compile"))],
    };

    let text = lockfile.to_toml().expect("the lockfile serializes");

    assert!(
        !text.contains("packaging"),
        "a jar is what an absent field means, so recording it would churn every \
         lockfile already committed:\n{text}"
    );
    assert_eq!(
        lockfile.package[0].packaging(),
        "jar",
        "and a reader still gets an answer"
    );
}

#[test]
fn an_aar_entry_round_trips_its_packaging() {
    let mut appcompat = scoped("appcompat", Some("compile"));
    appcompat.packaging = Some("aar".into());
    let lockfile = Lockfile {
        targets: Vec::new(),
        package: vec![appcompat],
    };

    let text = lockfile.to_toml().expect("the lockfile serializes");
    let parsed: Lockfile = toml::from_str(&text).expect("and parses back");

    assert_eq!(
        parsed.package[0].packaging(),
        "aar",
        "the field decides which file a build fetches and what it puts on the \
         classpath, so it has to survive the file:\n{text}"
    );
}

#[test]
fn a_lockfile_without_the_field_still_parses() {
    let text = "[[package]]\nname = \"lib\"\ngroup = \"com.example\"\nversion = \"1.0.0\"\n";

    let parsed: Lockfile = toml::from_str(text).expect("an older lockfile is still a lockfile");

    assert_eq!(parsed.package[0].packaging(), "jar");
}

fn lock_written_by(version: &str) -> (tempfile::TempDir, std::path::PathBuf) {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let path = tmp.path().join("Kargo.lock");
    let text = format!(
        "kargo-version = \"{version}\"\n\n[[package]]\nname = \"lib\"\ngroup = \"com.example\"\n\
         version = \"1.0.0\"\nchecksum = \"deadbeef\"\n"
    );
    std::fs::write(&path, text).expect("the temp dir is writable");
    (tmp, path)
}

#[test]
fn a_written_lockfile_records_the_kargo_that_wrote_it() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let path = tmp.path().join("Kargo.lock");

    Lockfile::generate(vec![], Vec::new())
        .write_to(&path)
        .expect("the temp dir is writable");

    let text = std::fs::read_to_string(&path).expect("the file is readable");
    assert!(
        text.contains(&format!("kargo-version = \"{}\"", kargo_core::lockfile::WRITTEN_BY)),
        "an older Kargo reading this file has to be able to tell that a newer one wrote it: {text}"
    );
    Lockfile::from_path(&path).expect("and what was written is still a lockfile this Kargo reads");
}

#[test]
fn a_lockfile_from_an_older_kargo_is_read() {
    let (_tmp, path) = lock_written_by("0.1.0");

    kargo_core::lockfile::supported(&path).expect("every key an older Kargo wrote, this one knows");
}

#[test]
fn a_lockfile_from_a_newer_patch_of_this_release_is_read() {
    let running: semver::Version = kargo_core::lockfile::WRITTEN_BY
        .parse()
        .expect("the crate version is semver");
    let (_tmp, path) = lock_written_by(&format!("{}.{}.{}", running.major, running.minor, running.patch + 9));

    kargo_core::lockfile::supported(&path).expect(
        "a fix release changes no shape, so one developer taking it early must not stop the rest \
         of the team from building",
    );
}

#[test]
fn a_lockfile_from_a_newer_kargo_is_refused() {
    let running: semver::Version = kargo_core::lockfile::WRITTEN_BY
        .parse()
        .expect("the crate version is semver");
    let newer = format!("{}.{}.0", running.major, running.minor + 1);
    let (_tmp, path) = lock_written_by(&newer);

    let err = kargo_core::lockfile::supported(&path)
        .expect_err("reading it would drop whatever it records that this Kargo does not know");
    let rendered = format!("{err:?}");

    assert!(
        rendered.contains(&newer) && rendered.contains("kargo self update"),
        "the message has to name the version that wrote it and the way out: {rendered}"
    );
}

#[test]
fn the_digests_of_a_refused_lockfile_are_still_readable() {
    let (_tmp, path) = lock_written_by("99.0.0");

    kargo_core::lockfile::supported(&path).expect_err("its graph is refused");

    assert_eq!(
        kargo_core::lockfile::checksums(&path).get("com.example:lib:1.0.0"),
        Some(&"deadbeef".to_string()),
        "a coordinate and a digest mean the same thing whatever wrote them, and this is the only \
         thing left that can tell a corrupted cache from a correct one"
    );
}

#[test]
fn the_digests_of_a_file_that_records_none_are_empty() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let path = tmp.path().join("Kargo.lock");
    std::fs::write(
        &path,
        "[[package]]\nname = \"lib\"\ngroup = \"com.example\"\nversion = \"1.0.0\"\nchecksum = \"\"\n",
    )
    .expect("the temp dir is writable");

    assert!(
        kargo_core::lockfile::checksums(&path).is_empty(),
        "a package whose repository published no digest records none, and an empty string is not \
         a digest to verify against"
    );
}

#[test]
fn the_digests_of_a_file_that_is_not_there_are_empty() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");

    assert!(kargo_core::lockfile::checksums(&tmp.path().join("Kargo.lock")).is_empty());
}

/// The version decision has to be made about the bytes that are parsed, not
/// about a second read of the same path: a writer can replace the file between
/// the two, and then the check answered for a snapshot nobody used.
#[test]
fn reading_a_lockfile_refuses_the_snapshot_it_would_have_parsed() {
    let (_tmp, path) = lock_written_by("99.0.0");

    let err = Lockfile::from_path(&path).expect_err("the file it read is the file it refused");

    assert!(
        format!("{err:?}").contains("99.0.0"),
        "and it says so as a version refusal rather than a parse failure: {err:?}"
    );
}

#[test]
fn a_lockfile_with_no_kargo_version_is_read() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let path = tmp.path().join("Kargo.lock");
    std::fs::write(
        &path,
        "[[package]]\nname = \"lib\"\ngroup = \"com.example\"\nversion = \"1.0.0\"\n",
    )
    .expect("the temp dir is writable");

    kargo_core::lockfile::supported(&path).expect("a file written before the key existed predates it, nothing more");
}

#[test]
fn a_lockfile_that_will_not_parse_is_not_this_check_s_to_refuse() {
    let tmp = tempfile::tempdir().expect("a temp dir is available");
    let path = tmp.path().join("Kargo.lock");
    std::fs::write(&path, "this is not TOML [[[").expect("the temp dir is writable");

    kargo_core::lockfile::supported(&path)
        .expect("the reader that follows reports it, and says parse rather than version");
}

fn multiplatform(variants: &[(&str, &str)], targets: &[&str]) -> Lockfile {
    Lockfile::generate(
        vec![ResolvedPackageInfo {
            pom_fallback: false,
            group: "org.jetbrains.kotlinx".to_string(),
            artifact: "kotlinx-coroutines-core-jvm".to_string(),
            version: "1.11.0".to_string(),
            scope: kargo_core::lockfile::Scopes::Every(vec!["compile".to_string()]),
            source: None,
            checksum: None,
            targets: targets.iter().map(|t| (*t).to_string()).collect(),
            packaging: None,
            selection: Vec::from_iter((!variants.is_empty()).then(|| {
                Selection {
                    from: Some("org.jetbrains.kotlinx:kotlinx-coroutines-core:1.11.0".to_string()),
                    variants: variants
                        .iter()
                        .map(|(target, variant)| ((*target).to_string(), (*variant).to_string()))
                        .collect(),
                }
            })),
            dependencies: vec![],
        }],
        Vec::new(),
    )
}

#[test]
fn a_selected_variant_survives_the_toml_round_trip() {
    let lockfile = multiplatform(&[("jvm", "jvmApiElements-published")], &["jvm"]);

    let text = lockfile.to_toml().expect("the lockfile serializes");
    let read: Lockfile = toml::from_str(&text).expect("and reads back");

    assert_eq!(
        read.package[0]
            .selection
            .first()
            .and_then(|s| s.variants.get("jvm"))
            .map(String::as_str),
        Some("jvmApiElements-published"),
        "the variant is the only record of why this coordinate and not the one the POM named"
    );
    assert_eq!(read.package[0].targets, vec!["jvm"]);
}

#[test]
fn a_package_with_no_variant_selection_writes_no_table() {
    let lockfile = multiplatform(&[], &[]);

    let text = lockfile.to_toml().expect("the lockfile serializes");

    assert!(
        !text.contains("selection"),
        "almost nothing has a variant to record, and writing an empty table for each would          churn every lockfile in the ecosystem: {text}"
    );
}

#[test]
fn a_lockfile_written_before_variants_existed_still_reads() {
    let text = "[[package]]
name = \"guava\"
group = \"com.google.guava\"
version = \"33.0.0-jre\"
";

    let read: Lockfile = toml::from_str(text).expect("the field is optional");

    assert!(read.package[0].selection.is_empty());
}

#[test]
fn a_declaration_variant_selection_placed_elsewhere_is_still_up_to_date() {
    let lockfile = multiplatform(&[("jvm", "jvmApiElements-published")], &["jvm"]);
    let declared = [(
        "org.jetbrains.kotlinx".to_string(),
        "kotlinx-coroutines-core".to_string(),
        "1.11.0".to_string(),
    )];

    assert!(
        lockfile.is_up_to_date(&declared),
        "the manifest names the root coordinate and the lockfile records the platform artifact;          looking only for the declared one makes every build resolve the graph again"
    );
}

#[test]
fn a_declaration_at_another_version_than_the_selection_is_not_up_to_date() {
    let lockfile = multiplatform(&[("jvm", "jvmApiElements-published")], &["jvm"]);
    let declared = [(
        "org.jetbrains.kotlinx".to_string(),
        "kotlinx-coroutines-core".to_string(),
        "1.12.0".to_string(),
    )];

    assert!(
        !lockfile.is_up_to_date(&declared),
        "the selection records which version was declared when it was made, so a bump still          invalidates the lock"
    );
}

#[test]
fn a_target_with_no_recorded_selection_makes_the_lockfile_stale() {
    let lockfile = multiplatform(&[("jvm", "jvmApiElements-published")], &[]);
    let declared = DECLARED.to_string();

    assert!(
        lockfile.covers_declarations(&[(declared.clone(), vec!["jvm".to_string()])]),
        "the selection records what the JVM took, so the JVM is covered"
    );
    assert!(
        !lockfile.covers_declarations(&[(declared, vec!["jvm".to_string(), "ios-arm64".to_string()])]),
        "a target added since the lockfile was written never had its per-platform artifact          resolved, so matching versions are not enough to call the lock current"
    );
}

/// A package answers one declaration in all but the rarest graph, and every
/// lockfile ever written says so with a single table. Writing an array for that
/// case would make each of them unreadable to the Kargo that wrote it.
#[test]
fn one_selection_is_written_as_a_table_and_several_as_an_array() {
    let one = Selection {
        from: None,
        variants: std::iter::once(("jvm".to_string(), "jvmApiElements".to_string())).collect(),
    };
    let two = Selection {
        from: Some("com.example:other:1.0.0".to_string()),
        variants: std::iter::once(("jvm".to_string(), "otherJvm".to_string())).collect(),
    };

    let single = Lockfile {
        targets: Vec::new(),
        package: vec![LockedPackage {
            selection: vec![one.clone()],
            ..scoped("lib", None)
        }],
    };
    let text = single.to_toml().expect("a lockfile serializes");
    assert!(
        text.contains("[package.selection.variants]") && !text.contains("[[package.selection]]"),
        "one declaration is the shape every reader already knows: {text}"
    );

    let both = Lockfile {
        targets: Vec::new(),
        package: vec![LockedPackage {
            selection: vec![one, two],
            ..scoped("lib", None)
        }],
    };
    let text = both.to_toml().expect("a lockfile serializes");
    assert!(
        text.contains("[[package.selection]]"),
        "and two of them need an entry each: {text}"
    );

    let read: Lockfile = toml::from_str(&text).expect("what it writes it reads");
    assert_eq!(
        read.package[0].selection.len(),
        2,
        "both declarations survive the round trip"
    );
}

/// The other half of the same question: a coordinate that publishes no module
/// metadata chose nothing and never will, so demanding a selection from it
/// would call every POM-only dependency stale on every build.
#[test]
fn a_package_that_fell_back_to_its_pom_marks_the_file() {
    let fallback = Lockfile {
        targets: Vec::new(),
        package: vec![LockedPackage {
            pom_fallback: true,
            ..scoped("coroutines-core", Some("compile"))
        }],
    };
    let plain = Lockfile {
        targets: Vec::new(),
        package: vec![scoped("coroutines-core", Some("compile"))],
    };

    assert!(
        fallback.has_pom_fallback(),
        "the variant selection this package's POM promised never happened, so the file is not a          record of what a build would compile against"
    );
    assert!(
        !plain.has_pom_fallback(),
        "while the same package without the mark is a coordinate that publishes no metadata,          which is covered and stays covered"
    );
}

#[test]
fn a_lockfile_with_no_selections_covers_every_target() {
    let lockfile = Lockfile {
        targets: Vec::new(),
        package: vec![LockedPackage {
            pom_fallback: false,
            name: "guava".into(),
            group: "com.google.guava".into(),
            version: "33.0.0-jre".into(),
            checksum: None,
            source: None,
            scope: kargo_core::lockfile::Scopes::default(),
            targets: vec![],
            packaging: None,
            selection: Vec::new(),
            dependencies: vec![],
        }],
    };
    let declared = "com.google.guava:guava:33.0.0-jre".to_string();

    assert!(lockfile.covers_declarations(&[(declared, vec!["jvm".to_string(), "ios-arm64".to_string()])]));
}

#[test]
fn a_lockfile_covers_the_targets_it_was_resolved_for() {
    let lockfile = Lockfile {
        targets: vec!["jvm".to_string(), "ios-arm64".to_string()],
        package: vec![],
    };

    assert!(
        lockfile.covers_targets(&["jvm".to_string(), "ios-arm64".to_string()]),
        "the resolution answered for both, so there is nothing left to select"
    );
    assert!(
        lockfile.covers_targets(&["jvm".to_string()]),
        "dropping a target asks for less than the file already answers for"
    );
}

#[test]
fn a_target_the_lockfile_never_resolved_for_is_not_covered() {
    let lockfile = Lockfile {
        targets: vec!["jvm".to_string()],
        package: vec![],
    };

    assert!(
        !lockfile.covers_targets(&["jvm".to_string(), "ios-arm64".to_string()]),
        "no variant was ever selected for the added target, on the declaration or under it, so \
         every per-platform artifact it needs is missing from the file"
    );
}

#[test]
fn a_lockfile_that_records_no_targets_is_taken_at_its_word() {
    let lockfile = Lockfile {
        targets: Vec::new(),
        package: vec![],
    };

    assert!(
        lockfile.covers_targets(&["jvm".to_string(), "ios-arm64".to_string()]),
        "a file written before the field existed names no targets, and reading that as covering \
         none would re-resolve the graph on every build"
    );
}

const DECLARED: &str = "org.jetbrains.kotlinx:kotlinx-coroutines-core:1.11.0";

fn placed(artifact: &str, targets: &[&str], variants: &[&str]) -> ResolvedPackageInfo {
    ResolvedPackageInfo {
        pom_fallback: false,
        group: "org.jetbrains.kotlinx".to_string(),
        artifact: artifact.to_string(),
        version: "1.11.0".to_string(),
        scope: kargo_core::lockfile::Scopes::Every(vec!["compile".to_string()]),
        source: None,
        checksum: None,
        targets: targets.iter().map(|t| (*t).to_string()).collect(),
        packaging: None,
        selection: Vec::from_iter((!variants.is_empty()).then(|| {
            Selection {
                from: Some(DECLARED.to_string()),
                variants: variants
                    .iter()
                    .map(|t| ((*t).to_string(), "apiElements".to_string()))
                    .collect(),
            }
        })),
        dependencies: vec![],
    }
}

fn declaring(targets: &[&str]) -> [(String, Vec<String>); 1] {
    [(DECLARED.to_string(), targets.iter().map(|t| (*t).to_string()).collect())]
}

#[test]
fn a_declaration_split_across_platforms_is_covered_by_the_halves_together() {
    let lockfile = Lockfile::generate(
        vec![
            placed("kotlinx-coroutines-core-jvm", &["jvm"], &["jvm"]),
            placed("kotlinx-coroutines-core-iosarm64", &["ios-arm64"], &["ios-arm64"]),
        ],
        Vec::new(),
    );

    assert!(
        lockfile.covers_declarations(&declaring(&["jvm", "ios-arm64"])),
        "one package holds the JVM jar and the other the iOS klib, and between them every \
         target the declaration resolves for has an artifact"
    );
}

#[test]
fn a_target_added_to_a_split_declaration_makes_the_lockfile_stale() {
    let lockfile = Lockfile::generate(
        vec![
            placed("kotlinx-coroutines-core-jvm", &["jvm"], &["jvm"]),
            placed("kotlinx-coroutines-core-iosarm64", &["ios-arm64"], &["ios-arm64"]),
        ],
        Vec::new(),
    );

    assert!(
        !lockfile.covers_declarations(&declaring(&["jvm", "ios-arm64", "ios-x64"])),
        "neither package serves the new target, so asking each on its own finds nothing \
         missing while the artifact the target needs was never resolved"
    );
}

#[test]
fn a_declaration_resolved_where_it_was_asked_for_covers_every_target() {
    let lockfile = Lockfile::generate(vec![placed("kotlinx-coroutines-core", &[], &[])], Vec::new());

    assert!(
        lockfile.covers_declarations(&declaring(&["jvm", "ios-arm64"])),
        "a dependency that publishes its own files is every target's, and demanding a variant \
         per target here would re-resolve on every build"
    );
}

#[test]
fn a_declaration_half_in_place_and_half_redirected_is_covered_by_both() {
    let lockfile = Lockfile::generate(
        vec![
            placed("kotlinx-coroutines-core", &["jvm"], &[]),
            placed("kotlinx-coroutines-core-iosarm64", &["ios-arm64"], &["ios-arm64"]),
        ],
        Vec::new(),
    );

    assert!(
        lockfile.covers_declarations(&declaring(&["jvm", "ios-arm64"])),
        "the JVM took the coordinate it was asked for, which records no selection, so reading \
         only the redirects would call a current lockfile stale"
    );
}

/// The JVM artifact of a declaration resolved for the JVM alone, reached for
/// another target by a dependency whose POM names it outright: that path chose
/// no variant and the file records none for it.
#[test]
fn a_target_that_reached_a_package_through_a_pom_needs_no_variant_there() {
    let lockfile = Lockfile::generate(
        vec![placed("kotlinx-coroutines-core-jvm", &["jvm", "android"], &["jvm"])],
        Vec::new(),
    );

    assert!(
        lockfile.covers_declarations(&declaring(&["jvm"])),
        "the declaration resolved for the JVM and the JVM artifact it placed answers for it; \
         asking that package to show a variant for every target it serves called a current \
         lockfile stale and re-resolved the graph on every build"
    );
}
