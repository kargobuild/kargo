//! `KotlinTarget` parsing and the target-family predicates.

use kargo_core::target::KotlinTarget;

#[test]
fn from_str_jvm() {
    assert_eq!(KotlinTarget::parse("jvm"), Some(KotlinTarget::Jvm));
}

#[test]
fn from_str_ios_arm64() {
    assert_eq!(KotlinTarget::parse("ios-arm64"), Some(KotlinTarget::IosArm64));
}

#[test]
fn from_str_ios_arm64_camel_case() {
    assert_eq!(KotlinTarget::parse("iosArm64"), Some(KotlinTarget::IosArm64));
}

#[test]
fn from_str_invalid() {
    assert_eq!(KotlinTarget::parse("invalid"), None);
}

#[test]
fn from_str_android() {
    assert_eq!(KotlinTarget::parse("android"), Some(KotlinTarget::Android));
}

#[test]
fn is_native_false_for_jvm_android_js_wasm() {
    assert!(!KotlinTarget::Jvm.is_native());
    assert!(!KotlinTarget::Android.is_native());
    assert!(!KotlinTarget::Js.is_native());
    assert!(!KotlinTarget::WasmJs.is_native());
    assert!(!KotlinTarget::WasmWasi.is_native());
}

#[test]
fn is_native_true_for_ios_linux() {
    assert!(KotlinTarget::IosArm64.is_native());
    assert!(KotlinTarget::LinuxX64.is_native());
}

#[test]
fn is_android_true_only_for_android() {
    assert!(KotlinTarget::Android.is_android());
    assert!(!KotlinTarget::Jvm.is_android());
    assert!(!KotlinTarget::AndroidNativeArm64.is_android());
}

#[test]
fn is_apple_true_for_all_apple_targets() {
    assert!(KotlinTarget::IosArm64.is_apple());
    assert!(KotlinTarget::IosSimulatorArm64.is_apple());
    assert!(KotlinTarget::IosX64.is_apple());
    assert!(KotlinTarget::MacosArm64.is_apple());
    assert!(KotlinTarget::MacosX64.is_apple());
    assert!(KotlinTarget::TvosArm64.is_apple());
    assert!(KotlinTarget::TvosSimulatorArm64.is_apple());
    assert!(KotlinTarget::WatchosArm64.is_apple());
    assert!(KotlinTarget::WatchosSimulatorArm64.is_apple());
}

#[test]
fn is_apple_false_for_non_apple() {
    assert!(!KotlinTarget::Jvm.is_apple());
    assert!(!KotlinTarget::Js.is_apple());
    assert!(!KotlinTarget::LinuxX64.is_apple());
    assert!(!KotlinTarget::MingwX64.is_apple());
}

#[test]
fn compiler_name_jvm() {
    assert_eq!(KotlinTarget::Jvm.compiler_name(), "kotlinc");
}

#[test]
fn compiler_name_js() {
    assert_eq!(KotlinTarget::Js.compiler_name(), "kotlinc-js");
}

#[test]
fn compiler_name_android() {
    assert_eq!(KotlinTarget::Android.compiler_name(), "kotlinc");
}

#[test]
fn compiler_name_native() {
    assert_eq!(KotlinTarget::IosArm64.compiler_name(), "kotlinc-native");
    assert_eq!(KotlinTarget::LinuxX64.compiler_name(), "kotlinc-native");
}

/// Every variant with the two spellings `parse` accepts and the names it maps
/// back to. `source_set_name` is the camelCase spelling, so it doubles as the
/// camelCase parse input.
const NAMES: &[(KotlinTarget, &str, &str)] = &[
    (KotlinTarget::Jvm, "jvm", "jvm"),
    (KotlinTarget::Android, "android", "android"),
    (KotlinTarget::Js, "js", "js"),
    (KotlinTarget::WasmJs, "wasm-js", "wasmJs"),
    (KotlinTarget::WasmWasi, "wasm-wasi", "wasmWasi"),
    (KotlinTarget::IosArm64, "ios-arm64", "iosArm64"),
    (
        KotlinTarget::IosSimulatorArm64,
        "ios-simulator-arm64",
        "iosSimulatorArm64",
    ),
    (KotlinTarget::IosX64, "ios-x64", "iosX64"),
    (KotlinTarget::MacosArm64, "macos-arm64", "macosArm64"),
    (KotlinTarget::MacosX64, "macos-x64", "macosX64"),
    (KotlinTarget::LinuxX64, "linux-x64", "linuxX64"),
    (KotlinTarget::LinuxArm64, "linux-arm64", "linuxArm64"),
    (KotlinTarget::MingwX64, "mingw-x64", "mingwX64"),
    (KotlinTarget::TvosArm64, "tvos-arm64", "tvosArm64"),
    (
        KotlinTarget::TvosSimulatorArm64,
        "tvos-simulator-arm64",
        "tvosSimulatorArm64",
    ),
    (KotlinTarget::WatchosArm64, "watchos-arm64", "watchosArm64"),
    (
        KotlinTarget::WatchosSimulatorArm64,
        "watchos-simulator-arm64",
        "watchosSimulatorArm64",
    ),
    (
        KotlinTarget::AndroidNativeArm64,
        "android-native-arm64",
        "androidNativeArm64",
    ),
    (KotlinTarget::AndroidNativeX64, "android-native-x64", "androidNativeX64"),
];

// Adding a variant stops this compiling, which is the reminder that NAMES above
// needs a row for it.
fn _names_table_is_exhaustive(target: KotlinTarget) {
    match target {
        KotlinTarget::Jvm
        | KotlinTarget::Android
        | KotlinTarget::Js
        | KotlinTarget::WasmJs
        | KotlinTarget::WasmWasi
        | KotlinTarget::IosArm64
        | KotlinTarget::IosSimulatorArm64
        | KotlinTarget::IosX64
        | KotlinTarget::MacosArm64
        | KotlinTarget::MacosX64
        | KotlinTarget::LinuxX64
        | KotlinTarget::LinuxArm64
        | KotlinTarget::MingwX64
        | KotlinTarget::TvosArm64
        | KotlinTarget::TvosSimulatorArm64
        | KotlinTarget::WatchosArm64
        | KotlinTarget::WatchosSimulatorArm64
        | KotlinTarget::AndroidNativeArm64
        | KotlinTarget::AndroidNativeX64 => {}
    }
}

#[test]
fn every_target_parses_from_both_spellings() {
    for &(target, kebab, camel) in NAMES {
        assert_eq!(
            KotlinTarget::parse(kebab),
            Some(target),
            "kebab-case `{kebab}` should parse to {target:?}"
        );
        assert_eq!(
            KotlinTarget::parse(camel),
            Some(target),
            "camelCase `{camel}` should parse to {target:?}"
        );
    }
}

#[test]
fn every_target_maps_back_to_its_names() {
    for &(target, kebab, camel) in NAMES {
        assert_eq!(
            target.kebab_name(),
            kebab,
            "{target:?} should use `{kebab}` for layout and output dirs"
        );
        assert_eq!(
            target.source_set_name(),
            camel,
            "{target:?} should use `{camel}` for source set names"
        );
    }
}

#[test]
fn no_name_is_claimed_by_two_targets() {
    let mut claims: Vec<(&str, KotlinTarget)> = NAMES
        .iter()
        .flat_map(|&(target, kebab, camel)| [(kebab, target), (camel, target)])
        .collect();
    claims.sort_by_key(|&(name, _)| name);

    for pair in claims.windows(2) {
        let (first_name, first) = pair[0];
        let (second_name, second) = pair[1];
        if first_name == second_name {
            assert_eq!(
                first, second,
                "`{first_name}` maps to both {first:?} and {second:?}, so one \
                 of them is unreachable through parse"
            );
        }
    }
}

#[test]
fn compiler_name_wasm_uses_the_jvm_compiler() {
    assert_eq!(KotlinTarget::WasmJs.compiler_name(), "kotlinc");
    assert_eq!(KotlinTarget::WasmWasi.compiler_name(), "kotlinc");
}

#[test]
fn native_and_apple_classification_is_consistent() {
    for &(target, kebab, _) in NAMES {
        if target.is_apple() {
            assert!(
                target.is_native(),
                "{kebab} is an Apple target, so it must also be native"
            );
        }
        if target.is_android() {
            assert!(
                !target.is_native(),
                "{kebab} is the Android JVM target, not a native one"
            );
        }
    }
}

#[test]
fn native_name_is_the_kotlin_native_spelling() {
    assert_eq!(KotlinTarget::IosArm64.native_name(), Some("ios_arm64"));
    assert_eq!(
        KotlinTarget::IosSimulatorArm64.native_name(),
        Some("ios_simulator_arm64")
    );
    assert_eq!(KotlinTarget::MingwX64.native_name(), Some("mingw_x64"));
}

#[test]
fn the_android_ndk_targets_drop_the_native_infix() {
    assert_eq!(
        KotlinTarget::AndroidNativeArm64.native_name(),
        Some("android_arm64"),
        "Kotlin/Native and Gradle Module Metadata both spell it without `native`, so deriving          it from the kebab name would match nothing"
    );
    assert_eq!(KotlinTarget::AndroidNativeX64.native_name(), Some("android_x64"));
}

#[test]
fn a_target_that_is_not_native_has_no_native_name() {
    for target in [
        KotlinTarget::Jvm,
        KotlinTarget::Android,
        KotlinTarget::Js,
        KotlinTarget::WasmJs,
        KotlinTarget::WasmWasi,
    ] {
        assert_eq!(target.native_name(), None, "{target} does not compile to native code");
    }
}

#[test]
fn every_native_target_has_a_native_name() {
    for &(target, kebab, _) in NAMES {
        assert_eq!(
            target.is_native(),
            target.native_name().is_some(),
            "{kebab} disagrees with itself about being native"
        );
    }
}
