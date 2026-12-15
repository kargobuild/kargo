//! Matching a module's variants against the target being built.
//!
//! Gradle negotiates attributes in two stages, and conflating them either
//! rejects artifacts that work or takes the wrong one: incompatible values
//! rule a variant out, and what is left is then ranked by preference.
//! [`Criteria::can_consume`] is the first, [`Criteria::preferred`] the second.

use kargo_core::target::KotlinTarget;

use super::{Module, Variant};

/// `org.gradle.category`: whether the variant publishes a library at all.
pub(super) const CATEGORY: &str = "org.gradle.category";
/// The only [`CATEGORY`] resolution consumes; documentation and platforms are
/// published as variants too.
pub(super) const LIBRARY: &str = "library";
/// `org.gradle.usage`: which classpath the variant belongs on.
pub(super) const USAGE: &str = "org.gradle.usage";
/// `org.jetbrains.kotlin.platform.type`: which Kotlin platform it targets.
pub(super) const PLATFORM_TYPE: &str = "org.jetbrains.kotlin.platform.type";

const JVM_ENVIRONMENT: &str = "org.gradle.jvm.environment";
const NATIVE_TARGET: &str = "org.jetbrains.kotlin.native.target";
const WASM_TARGET: &str = "org.jetbrains.kotlin.wasm.target";

// Compiling reads a dependency's API; Kotlin spells that `kotlin-api`, Java `java-api`.
const API_USAGES: [&str; 2] = ["java-api", "kotlin-api"];

const JVM: &str = "jvm";
const ANDROID_JVM: &str = "androidJvm";
const JS: &str = "js";
const WASM: &str = "wasm";
const NATIVE: &str = "native";

/// What a target needs from a module.
pub struct Criteria {
    target: KotlinTarget,
    platform: &'static str,
    compatible: &'static [&'static str],
    jvm_environment: Option<&'static str>,
    native_target: Option<&'static str>,
    wasm_target: Option<&'static str>,
}

impl Criteria {
    /// The attributes `target` can consume.
    pub fn for_target(target: KotlinTarget) -> Self {
        let (platform, compatible) = platforms_of(target);
        Self {
            target,
            platform,
            compatible,
            jvm_environment: jvm_environment_of(target),
            native_target: target.native_name(),
            wasm_target: wasm_target_of(target),
        }
    }

    /// The variant this target compiles against.
    ///
    /// `coordinate` is the `group:artifact:version` the module was asked for,
    /// which the diagnostic names. Not read off the module: a per-platform
    /// publication's `component` is the root coordinate it belongs to rather
    /// than its own.
    ///
    /// `Ok(None)` means the module is not a variant-aware artifact: it
    /// publishes no library variant under its own coordinate, which is what a
    /// BOM and a documentation-only module look like. Those resolve from their
    /// POM like anything else.
    ///
    /// # Errors
    ///
    /// `KargoError::NoVariant`, naming every variant the module publishes,
    /// when it offers libraries but none this target can consume.
    pub fn choose<'m>(&self, module: &'m Module, coordinate: &str) -> miette::Result<Option<&'m Variant>> {
        let libraries: Vec<&'m Variant> = module.library_variants().collect();
        if libraries.is_empty() {
            return Ok(None);
        }

        let consumable: Vec<&'m Variant> = libraries.into_iter().filter(|v| self.can_consume(v)).collect();
        let Some(chosen) = self.preferred(&consumable) else {
            return Err(kargo_util::errors::KargoError::NoVariant {
                coordinate: coordinate.to_string(),
                target: self.target.to_string(),
                available: module.variant_names(),
            }
            .into());
        };
        Ok(Some(chosen))
    }

    // The attributes whose values make a variant unusable rather than merely
    // second choice.
    fn can_consume(&self, variant: &Variant) -> bool {
        self.platform_matches(variant)
            && agrees(variant, NATIVE_TARGET, self.native_target)
            && agrees(variant, WASM_TARGET, self.wasm_target)
    }

    fn platform_matches(&self, variant: &Variant) -> bool {
        let declared = platform_of(variant);
        declared == self.platform || self.compatible.contains(&declared)
    }

    // Narrowed in the order the preferences rank: a library built for this
    // target's own platform, then its API, which is what compiling against a
    // dependency reads, then the JVM environment it was built for.
    fn preferred<'m>(&self, consumable: &[&'m Variant]) -> Option<&'m Variant> {
        let own_platform = keep(consumable, |variant| platform_of(variant) == self.platform);
        let api = keep(&own_platform, is_api);
        let built_for = keep(&api, |variant| {
            variant.attribute(JVM_ENVIRONMENT).as_deref() == self.jvm_environment
        });
        built_for.first().copied()
    }
}

// Every plain Java library on Central omits the attribute, and is a JVM
// publication.
fn platform_of(variant: &Variant) -> &str {
    match variant.attributes.get(PLATFORM_TYPE) {
        Some(super::Attribute::Text(declared)) => declared,
        _ => JVM,
    }
}

// Narrowing to nothing means no candidate is better than another, which leaves
// the ranking where it was rather than rejecting them all.
fn keep<'m>(candidates: &[&'m Variant], wanted: impl Fn(&Variant) -> bool) -> Vec<&'m Variant> {
    let narrowed: Vec<&'m Variant> = candidates.iter().copied().filter(|v| wanted(v)).collect();
    match narrowed.is_empty() {
        true => candidates.to_vec(),
        false => narrowed,
    }
}

fn agrees(variant: &Variant, attribute: &str, expected: Option<&str>) -> bool {
    match (variant.attribute(attribute), expected) {
        (Some(declared), Some(wanted)) => declared == wanted,
        _ => true,
    }
}

fn is_api(variant: &Variant) -> bool {
    variant
        .attribute(USAGE)
        .is_some_and(|usage| API_USAGES.contains(&usage.as_str()))
}

// Kotlin/Android is a platform type of its own, and `androidx.lifecycle`
// publishes an `androidJvm` variant beside a `jvm` one that is the desktop
// build. Plain JVM is the compatible second choice rather than the only one:
// `kotlin-stdlib` publishes no Android variant and every Android project needs
// it.
fn platforms_of(target: KotlinTarget) -> (&'static str, &'static [&'static str]) {
    match target {
        KotlinTarget::Jvm => (JVM, &[]),
        KotlinTarget::Android => (ANDROID_JVM, &[JVM]),
        KotlinTarget::Js => (JS, &[]),
        KotlinTarget::WasmJs | KotlinTarget::WasmWasi => (WASM, &[]),
        _ => (NATIVE, &[]),
    }
}

// Which JVM a library was built for, within either JVM platform type.
fn jvm_environment_of(target: KotlinTarget) -> Option<&'static str> {
    match target {
        KotlinTarget::Jvm => Some("standard-jvm"),
        KotlinTarget::Android => Some("android"),
        _ => None,
    }
}

fn wasm_target_of(target: KotlinTarget) -> Option<&'static str> {
    match target {
        KotlinTarget::WasmJs => Some("js"),
        KotlinTarget::WasmWasi => Some("wasi"),
        _ => None,
    }
}
