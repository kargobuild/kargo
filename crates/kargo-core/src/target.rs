//! Kotlin compilation targets: parsing their names and the family predicates built on them.

use std::fmt;

use serde::{Deserialize, Serialize};

/// Per-target configuration from `[targets.<name>]`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    /// The Java release the bytecode targets, e.g. `"17"`. Also decides which
    /// JDK preflight insists on. Absent means 21.
    #[serde(default, rename = "java-target")]
    pub java_target: Option<String>,

    /// The JavaScript module format to emit, for JS targets.
    #[serde(default, rename = "module-kind")]
    pub module_kind: Option<String>,

    /// C and Objective-C libraries to generate bindings for, by name, on
    /// Kotlin/Native targets.
    #[serde(default)]
    pub cinterop: Option<std::collections::BTreeMap<String, CInteropConfig>>,

    /// The oldest Android API the app runs on.
    #[serde(default, rename = "min-sdk")]
    pub min_sdk: Option<u32>,

    /// The Android API the app is tested against, which decides which
    /// behaviour changes apply to it.
    #[serde(default, rename = "target-sdk")]
    pub target_sdk: Option<u32>,

    /// The Android API whose classes the app compiles against. This is the
    /// platform preflight installs when it is missing.
    #[serde(default, rename = "compile-sdk")]
    pub compile_sdk: Option<u32>,
}

/// C/Objective-C interop configuration for Kotlin/Native targets.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CInteropConfig {
    /// The `.def` file describing the library to bind to.
    #[serde(rename = "def-file")]
    pub def_file: String,
    /// Headers to read declarations from, when the `.def` file does not name
    /// them itself.
    #[serde(default)]
    pub headers: Vec<String>,
    /// Extra arguments for the C compiler that parses the headers.
    #[serde(default, rename = "compiler-opts")]
    pub compiler_opts: Vec<String>,
    /// Extra arguments for the linker, such as the library to link against.
    #[serde(default, rename = "linker-opts")]
    pub linker_opts: Vec<String>,
}

/// All supported Kotlin compilation targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[expect(
    clippy::module_name_repetitions,
    reason = "`Kotlin` is not the module name repeated but the word that separates this \
              from the two other targets in the tree: the `java-target` bytecode level, and the \
              `[targets.<name>]` table, whose shape is `target::Config`. It is also the term \
              Kotlin Multiplatform itself uses."
)]
pub enum KotlinTarget {
    /// The JVM, which is also what a bare manifest builds for.
    Jvm,
    /// JVM-based Android target (standard Android apps via Kotlin/JVM).
    Android,
    /// JavaScript.
    Js,
    /// WebAssembly for a JavaScript host.
    WasmJs,
    /// WebAssembly for a WASI host.
    WasmWasi,
    /// iOS on a device.
    IosArm64,
    /// iOS on the simulator, on an Apple Silicon host.
    IosSimulatorArm64,
    /// iOS on the simulator, on an Intel host.
    IosX64,
    /// macOS on Apple Silicon.
    MacosArm64,
    /// macOS on Intel.
    MacosX64,
    /// Linux on x86-64.
    LinuxX64,
    /// Linux on ARM64.
    LinuxArm64,
    /// Windows on x86-64, built with the MinGW toolchain.
    MingwX64,
    /// tvOS on a device.
    TvosArm64,
    /// tvOS on the simulator.
    TvosSimulatorArm64,
    /// watchOS on a device.
    WatchosArm64,
    /// watchOS on the simulator.
    WatchosSimulatorArm64,
    /// Kotlin/Native Android NDK target (ARM64).
    AndroidNativeArm64,
    /// Kotlin/Native Android NDK target (x86_64).
    AndroidNativeX64,
}

impl KotlinTarget {
    /// Parse a target name (kebab-case or camelCase) into a `KotlinTarget`.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "jvm" => Some(Self::Jvm),
            "android" => Some(Self::Android),
            "js" => Some(Self::Js),
            "wasm-js" | "wasmJs" => Some(Self::WasmJs),
            "wasm-wasi" | "wasmWasi" => Some(Self::WasmWasi),
            "ios-arm64" | "iosArm64" => Some(Self::IosArm64),
            "ios-simulator-arm64" | "iosSimulatorArm64" => Some(Self::IosSimulatorArm64),
            "ios-x64" | "iosX64" => Some(Self::IosX64),
            "macos-arm64" | "macosArm64" => Some(Self::MacosArm64),
            "macos-x64" | "macosX64" => Some(Self::MacosX64),
            "linux-x64" | "linuxX64" => Some(Self::LinuxX64),
            "linux-arm64" | "linuxArm64" => Some(Self::LinuxArm64),
            "mingw-x64" | "mingwX64" => Some(Self::MingwX64),
            "tvos-arm64" | "tvosArm64" => Some(Self::TvosArm64),
            "tvos-simulator-arm64" | "tvosSimulatorArm64" => Some(Self::TvosSimulatorArm64),
            "watchos-arm64" | "watchosArm64" => Some(Self::WatchosArm64),
            "watchos-simulator-arm64" | "watchosSimulatorArm64" => Some(Self::WatchosSimulatorArm64),
            "android-native-arm64" | "androidNativeArm64" => Some(Self::AndroidNativeArm64),
            "android-native-x64" | "androidNativeX64" => Some(Self::AndroidNativeX64),
            _ => None,
        }
    }

    /// Returns `true` if this target compiles to native code (not JVM, JS, WASM, or Android).
    pub fn is_native(&self) -> bool {
        !matches!(
            self,
            Self::Jvm | Self::Android | Self::Js | Self::WasmJs | Self::WasmWasi
        )
    }

    /// Returns `true` if this is the Android JVM target.
    pub fn is_android(&self) -> bool {
        matches!(self, Self::Android)
    }

    /// Returns `true` if this target is an Apple platform (iOS, macOS, tvOS, watchOS).
    pub fn is_apple(&self) -> bool {
        matches!(
            self,
            Self::IosArm64
                | Self::IosSimulatorArm64
                | Self::IosX64
                | Self::MacosArm64
                | Self::MacosX64
                | Self::TvosArm64
                | Self::TvosSimulatorArm64
                | Self::WatchosArm64
                | Self::WatchosSimulatorArm64
        )
    }

    /// Returns the Kotlin compiler binary name for this target.
    pub fn compiler_name(&self) -> &'static str {
        match self {
            Self::Jvm | Self::Android => "kotlinc",
            Self::Js => "kotlinc-js",
            Self::WasmJs | Self::WasmWasi => "kotlinc",
            _ => "kotlinc-native",
        }
    }

    /// Returns the canonical kebab-case name used in project layout and output dirs.
    pub fn kebab_name(&self) -> &'static str {
        match self {
            Self::Jvm => "jvm",
            Self::Android => "android",
            Self::Js => "js",
            Self::WasmJs => "wasm-js",
            Self::WasmWasi => "wasm-wasi",
            Self::IosArm64 => "ios-arm64",
            Self::IosSimulatorArm64 => "ios-simulator-arm64",
            Self::IosX64 => "ios-x64",
            Self::MacosArm64 => "macos-arm64",
            Self::MacosX64 => "macos-x64",
            Self::LinuxX64 => "linux-x64",
            Self::LinuxArm64 => "linux-arm64",
            Self::MingwX64 => "mingw-x64",
            Self::TvosArm64 => "tvos-arm64",
            Self::TvosSimulatorArm64 => "tvos-simulator-arm64",
            Self::WatchosArm64 => "watchos-arm64",
            Self::WatchosSimulatorArm64 => "watchos-simulator-arm64",
            Self::AndroidNativeArm64 => "android-native-arm64",
            Self::AndroidNativeX64 => "android-native-x64",
        }
    }

    /// The Kotlin/Native target identifier, as the compiler and Gradle Module
    /// Metadata both spell it. `None` for a target that is not native.
    pub fn native_name(&self) -> Option<&'static str> {
        match self {
            Self::Jvm | Self::Android | Self::Js | Self::WasmJs | Self::WasmWasi => None,
            Self::IosArm64 => Some("ios_arm64"),
            Self::IosSimulatorArm64 => Some("ios_simulator_arm64"),
            Self::IosX64 => Some("ios_x64"),
            Self::MacosArm64 => Some("macos_arm64"),
            Self::MacosX64 => Some("macos_x64"),
            Self::LinuxX64 => Some("linux_x64"),
            Self::LinuxArm64 => Some("linux_arm64"),
            Self::MingwX64 => Some("mingw_x64"),
            Self::TvosArm64 => Some("tvos_arm64"),
            Self::TvosSimulatorArm64 => Some("tvos_simulator_arm64"),
            Self::WatchosArm64 => Some("watchos_arm64"),
            Self::WatchosSimulatorArm64 => Some("watchos_simulator_arm64"),
            Self::AndroidNativeArm64 => Some("android_arm64"),
            Self::AndroidNativeX64 => Some("android_x64"),
        }
    }

    /// Returns the source set name suffix used in project layout (e.g. "jvm" for `jvmMain/`).
    pub fn source_set_name(&self) -> &'static str {
        match self {
            Self::Jvm => "jvm",
            Self::Android => "android",
            Self::Js => "js",
            Self::WasmJs => "wasmJs",
            Self::WasmWasi => "wasmWasi",
            Self::IosArm64 => "iosArm64",
            Self::IosSimulatorArm64 => "iosSimulatorArm64",
            Self::IosX64 => "iosX64",
            Self::MacosArm64 => "macosArm64",
            Self::MacosX64 => "macosX64",
            Self::LinuxX64 => "linuxX64",
            Self::LinuxArm64 => "linuxArm64",
            Self::MingwX64 => "mingwX64",
            Self::TvosArm64 => "tvosArm64",
            Self::TvosSimulatorArm64 => "tvosSimulatorArm64",
            Self::WatchosArm64 => "watchosArm64",
            Self::WatchosSimulatorArm64 => "watchosSimulatorArm64",
            Self::AndroidNativeArm64 => "androidNativeArm64",
            Self::AndroidNativeX64 => "androidNativeX64",
        }
    }
}

impl fmt::Display for KotlinTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.kebab_name())
    }
}
