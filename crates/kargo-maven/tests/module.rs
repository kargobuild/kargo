//! Gradle Module Metadata: reading a `.module` file, and which of its variants
//! a given target can consume.

use kargo_core::target::KotlinTarget;
use kargo_maven::module::{self, Criteria};

fn variant(name: &str, attributes: &str, extra: &str) -> String {
    format!(r#"{{"name": "{name}", "attributes": {{{attributes}}}{extra}}}"#)
}

fn module(variants: &[String]) -> String {
    format!(
        r#"{{"formatVersion": "1.1",
            "component": {{"group": "com.example", "module": "lib", "version": "1.0.0"}},
            "variants": [{}]}}"#,
        variants.join(", ")
    )
}

fn jvm_api(name: &str, extra: &str) -> String {
    variant(
        name,
        r#""org.gradle.category": "library",
           "org.gradle.usage": "java-api",
           "org.jetbrains.kotlin.platform.type": "jvm""#,
        extra,
    )
}

fn files(name: &str) -> String {
    format!(r#", "files": [{{"name": "{name}", "url": "{name}"}}]"#)
}

fn redirect(artifact: &str) -> String {
    format!(
        r#", "available-at": {{"url": "../x", "group": "com.example",
             "module": "{artifact}", "version": "1.0.0"}}"#
    )
}

fn chosen(json: &str, target: KotlinTarget) -> String {
    let parsed = module::parse(json).expect("the fixture is valid Gradle Module Metadata");
    Criteria::for_target(target)
        .choose(&parsed, "com.example:lib:1.0.0")
        .expect("the fixture offers this target a variant")
        .expect("the fixture is a library")
        .name
        .clone()
}

#[test]
fn a_module_parses_its_component_and_variants() {
    let parsed = module::parse(&module(&[jvm_api("jvmApiElements", &files("lib-1.0.0.jar"))]))
        .expect("the fixture is valid Gradle Module Metadata");

    assert_eq!(parsed.format_version, "1.1");
    assert_eq!(parsed.coordinate(), "com.example:lib:1.0.0");
    assert_eq!(parsed.variants.len(), 1);
    assert_eq!(parsed.variants[0].files[0].name, "lib-1.0.0.jar");
}

#[test]
fn a_redirect_names_the_coordinate_the_files_live_under() {
    let parsed = module::parse(&module(&[jvm_api("jvmApiElements-published", &redirect("lib-jvm"))]))
        .expect("the fixture is valid Gradle Module Metadata");

    let at = parsed.variants[0].available_at.as_ref().expect("the fixture redirects");
    assert_eq!((at.group.as_str(), at.module.as_str()), ("com.example", "lib-jvm"));
}

#[test]
fn an_attribute_reads_whichever_json_type_it_was_written_as() {
    let parsed = module::parse(&module(&[variant(
        "mixed",
        r#""text": "jar", "flag": false, "number": 8"#,
        "",
    )]))
    .expect("the fixture is valid Gradle Module Metadata");

    let v = &parsed.variants[0];
    assert_eq!(v.attribute("text").as_deref(), Some("jar"));
    assert_eq!(
        v.attribute("flag").as_deref(),
        Some("false"),
        "a boolean attribute is a value to compare, not a reason to drop the whole file"
    );
    assert_eq!(v.attribute("number").as_deref(), Some("8"));
    assert_eq!(v.attribute("absent"), None);
}

#[test]
fn json_that_is_not_module_metadata_is_an_error() {
    let err = module::parse(r#"{"formatVersion": "1.1"}"#).expect_err("there is no component");

    assert!(
        format!("{err:?}").contains("Gradle Module Metadata"),
        "the message has to say what failed to parse: {err:?}"
    );
}

#[test]
fn a_jvm_target_takes_the_java_api_variant() {
    let json = module(&[
        jvm_api("jvmApiElements", &files("lib-1.0.0.jar")),
        variant(
            "jvmRuntimeElements",
            r#""org.gradle.category": "library",
               "org.gradle.usage": "java-runtime",
               "org.jetbrains.kotlin.platform.type": "jvm""#,
            "",
        ),
    ]);

    assert_eq!(
        chosen(&json, KotlinTarget::Jvm),
        "jvmApiElements",
        "compiling against a dependency reads its API, so the runtime variant is not a candidate"
    );
}

#[test]
fn a_library_with_no_kotlin_platform_attribute_is_a_jvm_library() {
    let json = module(&[variant(
        "apiElements",
        r#""org.gradle.category": "library", "org.gradle.usage": "java-api""#,
        "",
    )]);

    assert_eq!(
        chosen(&json, KotlinTarget::Jvm),
        "apiElements",
        "every plain Java library on Central publishes its variants without a Kotlin attribute"
    );
}

#[test]
fn the_jvm_and_android_targets_take_the_variant_built_for_each() {
    let json = module(&[
        variant(
            "jreApiElements",
            r#""org.gradle.category": "library", "org.gradle.usage": "java-api",
               "org.gradle.jvm.environment": "standard-jvm""#,
            "",
        ),
        variant(
            "androidApiElements",
            r#""org.gradle.category": "library", "org.gradle.usage": "java-api",
               "org.gradle.jvm.environment": "android""#,
            "",
        ),
    ]);

    assert_eq!(chosen(&json, KotlinTarget::Jvm), "jreApiElements");
    assert_eq!(
        chosen(&json, KotlinTarget::Android),
        "androidApiElements",
        "Guava's two JVM variants differ only here; ignoring it compiles Android against the JRE jar"
    );
}

#[test]
fn a_variant_providing_another_capability_is_not_a_candidate() {
    let junit = format!(
        r#", "capabilities": [{{"group": "com.example", "name": "lib-framework-junit",
             "version": "1.0.0"}}]{}"#,
        redirect("lib-junit")
    );
    let json = module(&[
        jvm_api("jvmApiElements", &files("lib-1.0.0.jar")),
        jvm_api("jvmJUnitApiElements", &junit),
    ]);

    assert_eq!(
        chosen(&json, KotlinTarget::Jvm),
        "jvmApiElements",
        "kotlin-test publishes its JUnit integrations under the same coordinate, and taking one \
         of them resolves a different library"
    );
}

#[test]
fn a_documentation_variant_is_never_chosen() {
    let json = module(&[
        jvm_api("jvmApiElements", &files("lib-1.0.0.jar")),
        variant(
            "jvmSourcesElements",
            r#""org.gradle.category": "documentation", "org.gradle.usage": "java-api",
               "org.jetbrains.kotlin.platform.type": "jvm""#,
            "",
        ),
    ]);

    assert_eq!(chosen(&json, KotlinTarget::Jvm), "jvmApiElements");
}

#[test]
fn a_native_target_takes_the_variant_for_its_own_architecture() {
    let native = |name: &str, target: &str| {
        variant(
            name,
            &format!(
                r#""org.gradle.category": "library", "org.gradle.usage": "kotlin-api",
                   "org.jetbrains.kotlin.platform.type": "native",
                   "org.jetbrains.kotlin.native.target": "{target}""#
            ),
            "",
        )
    };
    let json = module(&[
        native("iosArm64ApiElements", "ios_arm64"),
        native("linuxX64ApiElements", "linux_x64"),
    ]);

    assert_eq!(chosen(&json, KotlinTarget::IosArm64), "iosArm64ApiElements");
    assert_eq!(chosen(&json, KotlinTarget::LinuxX64), "linuxX64ApiElements");
}

#[test]
fn a_wasm_target_takes_the_variant_for_its_own_host() {
    let wasm = |name: &str, host: &str| {
        variant(
            name,
            &format!(
                r#""org.gradle.category": "library", "org.gradle.usage": "kotlin-api",
                   "org.jetbrains.kotlin.platform.type": "wasm",
                   "org.jetbrains.kotlin.wasm.target": "{host}""#
            ),
            "",
        )
    };
    let json = module(&[wasm("wasmJsApiElements", "js"), wasm("wasmWasiApiElements", "wasi")]);

    assert_eq!(chosen(&json, KotlinTarget::WasmJs), "wasmJsApiElements");
    assert_eq!(chosen(&json, KotlinTarget::WasmWasi), "wasmWasiApiElements");
}

#[test]
fn a_module_publishing_no_library_resolves_from_its_pom() {
    let json = module(&[variant(
        "apiElements",
        r#""org.gradle.category": "platform", "org.gradle.usage": "java-api""#,
        "",
    )]);
    let parsed = module::parse(&json).expect("the fixture is valid Gradle Module Metadata");

    let selected = Criteria::for_target(KotlinTarget::Jvm)
        .choose(&parsed, "com.example:lib:1.0.0")
        .expect("a BOM is not a failed selection");

    assert!(
        selected.is_none(),
        "a BOM has no artifact to choose, so there is nothing for variant selection to say"
    );
}

#[test]
fn a_target_the_module_does_not_publish_for_is_an_error_naming_what_it_does() {
    let json = module(&[jvm_api("jvmApiElements", &files("lib-1.0.0.jar"))]);
    let parsed = module::parse(&json).expect("the fixture is valid Gradle Module Metadata");

    let err = Criteria::for_target(KotlinTarget::IosArm64)
        .choose(&parsed, "com.example:lib:1.0.0")
        .expect_err("a JVM-only library cannot be compiled into an iOS binary");

    let report = format!("{err:?}");
    assert!(
        report.contains("com.example:lib:1.0.0") && report.contains("ios-arm64"),
        "the message has to name the coordinate and the target: {report}"
    );
    assert!(
        report.contains("jvmApiElements"),
        "and the variants there are, so the reader can see what the library does publish: {report}"
    );
}

#[test]
fn an_android_target_takes_a_standard_jvm_variant_when_that_is_all_there_is() {
    let json = module(&[variant(
        "jvmApiElements",
        r#""org.gradle.category": "library", "org.gradle.usage": "java-api",
           "org.gradle.jvm.environment": "standard-jvm",
           "org.jetbrains.kotlin.platform.type": "jvm""#,
        "",
    )]);

    assert_eq!(
        chosen(&json, KotlinTarget::Android),
        "jvmApiElements",
        "kotlin-stdlib publishes exactly this and every Android project depends on it; the          environment ranks the candidates rather than ruling them out"
    );
}

#[test]
fn a_module_publishing_only_runtime_variants_still_resolves() {
    let json = module(&[variant(
        "runtimeElements",
        r#""org.gradle.category": "library", "org.gradle.usage": "java-runtime""#,
        "",
    )]);

    assert_eq!(
        chosen(&json, KotlinTarget::Jvm),
        "runtimeElements",
        "Kargo compiles against one classpath, so a library that publishes no API variant is          still the jar a POM would have resolved"
    );
}

#[test]
fn an_android_target_takes_the_android_variant_over_the_desktop_one() {
    let android = variant(
        "releaseApiElements-published",
        r#""org.gradle.category": "library", "org.gradle.usage": "java-api",
           "org.jetbrains.kotlin.platform.type": "androidJvm""#,
        &redirect("lib-android"),
    );
    let desktop = variant(
        "desktopApiElements-published",
        r#""org.gradle.category": "library", "org.gradle.usage": "java-api",
           "org.jetbrains.kotlin.platform.type": "jvm""#,
        &redirect("lib-desktop"),
    );
    let json = module(&[android, desktop]);

    assert_eq!(
        chosen(&json, KotlinTarget::Android),
        "releaseApiElements-published",
        "androidx.lifecycle publishes exactly this pair, and reading Kotlin/Android as the plain          JVM platform type resolves an Android build against the desktop artifact"
    );
    assert_eq!(chosen(&json, KotlinTarget::Jvm), "desktopApiElements-published");
}

#[test]
fn a_jvm_target_cannot_consume_an_android_only_library() {
    let json = module(&[variant(
        "releaseApiElements-published",
        r#""org.gradle.category": "library", "org.gradle.usage": "java-api",
           "org.jetbrains.kotlin.platform.type": "androidJvm""#,
        "",
    )]);
    let parsed = module::parse(&json).expect("the fixture is valid Gradle Module Metadata");

    assert!(
        Criteria::for_target(KotlinTarget::Jvm)
            .choose(&parsed, "com.example:lib:1.0.0")
            .is_err(),
        "an Android library is not a desktop jar, so the compatibility runs one way only"
    );
}

#[test]
fn a_redirect_that_addresses_a_path_of_its_own_makes_the_file_unusable() {
    for group in ["..", "../../etc", ".private", "com/example", "C:", "%2e%2e", ".%2E"] {
        let escaping = format!(
            r#", "available-at": {{"url": "../x", "group": "{group}",
                 "module": "lib-jvm", "version": "1.0.0"}}"#
        );
        let json = module(&[jvm_api("jvmApiElements-published", &escaping)]);

        let refused = module::parse(&json);

        assert!(
            refused.is_err(),
            "a redirect is the coordinate a URL and a cache path are built from, so `{group}` \
             must not be one: {refused:?}"
        );
    }
}

#[test]
fn an_ordinary_redirect_still_parses() {
    let json = module(&[jvm_api("jvmApiElements-published", &redirect("lib-jvm"))]);

    let parsed = module::parse(&json).expect("a per-platform coordinate is what every redirect names");

    assert_eq!(parsed.variants.len(), 1);
}
