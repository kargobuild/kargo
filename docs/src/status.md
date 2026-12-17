# Implementation Status

These docs describe Kargo as designed. This page tracks how much of it runs today.

When a page and your terminal disagree, this table is right.

| Marker | Meaning |
|---|---|
| 🟢 **Implemented** | Works today. Behaves as documented, bugs aside. |
| 🟡 **Partial** | Partly working. The notes say which part. |
| ⚪ **Planned** | Specified and designed, not yet built. Commands exit with "not yet implemented". |
| 🔴 **Blocked** | Specified, and a build that uses it fails. The notes say what blocks it. |

Last reviewed against the source tree at version **0.2.0**.

## Project setup

| Feature | Status | Notes |
|---|---|---|
| [`kargo new`](reference/commands.md#kargo-new) / [`kargo init`](reference/commands.md#kargo-init) | 🟢 | All five templates generate and build. |
| [Templates](getting-started/templates.md) `jvm`, `lib`, `kmp`, `cmp`, `android` | 🟢 | Embedded in the binary; no network needed. |
| [Manifest parsing](reference/manifest.md) | 🟢 | The full `Kargo.toml` schema parses, including sections not yet acted on. |
| [`${env:…}` interpolation](guide/secrets.md) | 🟢 | Resolved at manifest load. |
| [`.kargo.env` loading](guide/secrets.md) | 🟢 | |
| [`kargo env`](reference/commands.md#kargo-env) | 🟢 | Masked by default, `--reveal` to show. |

## Dependencies

| Feature | Status | Notes |
|---|---|---|
| [`kargo add`](reference/commands.md#kargo-add) / [`remove`](reference/commands.md#kargo-remove) | 🟢 | Format-preserving manifest edits. |
| [`kargo fetch`](reference/commands.md#kargo-fetch) / [`lock`](reference/commands.md#kargo-lock) / [`update`](reference/commands.md#kargo-update) | 🟢 | |
| [`kargo tree`](reference/commands.md#kargo-tree) | 🟢 | Including `--why`, `--conflicts`, `--licenses`, `--duplicates`, `--inverted`. |
| [`kargo outdated`](reference/commands.md#kargo-outdated) | 🟢 | |
| [`kargo audit`](guide/audit.md) | 🟢 | Live queries against the OSV database. |
| [Maven resolution](design/resolution.md) | 🟢 | POM inheritance, BOM imports, nearest-wins mediation, scopes, exclusions. |
| [Lockfile](reference/lockfile.md) | 🟢 | Deterministic and checksummed. |
| [Version catalogs](guide/version-catalogs.md) | 🟡 | `[catalog]` parses; `{ catalog = … }` references are not resolved yet. |
| [Gradle Module Metadata](design/maven.md#gradle-module-metadata) | 🟡 | A multiplatform coordinate resolves to the right per-platform artifact for each target, and `Kargo.lock` records which variant each took. A variant's own dependency list is not read yet: transitive dependencies come from the POM beside the selected artifact, and a version a library constrains only in its `.module` file is ignored — declare the version you need in `[dependencies]` if one resolves wrongly. |
| [Offline mode](reference/commands.md#kargo-build) | 🟢 | `--offline` on `build` and `fetch`. |

## Building

| Feature | Status | Notes |
|---|---|---|
| [`kargo build`](guide/building.md) | 🟢 | Covers every declared target; `--target` narrows it to one. |
| [`kargo run`](reference/commands.md#kargo-run) | 🟢 | JVM targets. |
| [`kargo check`](reference/commands.md#kargo-check) | 🟢 | |
| [`kargo clean`](reference/commands.md#kargo-clean) | 🟢 | |
| [`kargo watch`](reference/commands.md#kargo-watch) | 🟢 | |
| [Incremental compilation](design/incremental.md) | 🟢 | Fingerprint-based unit skipping, one unit per source set. |
| [Parallel compilation](design/lifecycle.md#7-compile) | 🟡 | Source sets that nothing orders compile at the same time, up to `[build] jobs`. A build with one source set has nothing to overlap; and nothing runs in parallel *within* one compile, because `-Xbackend-threads` is unsafe in the supported Kotlin versions. |
| [Local build cache](guide/build-cache.md) | 🟢 | `kargo cache stats` / `clean` / `push`. |
| [Remote build cache](guide/build-cache.md#remote-cache) | ⚪ | `[cache]` keys parse; no transport yet. |
| [Build profiles](guide/profiles.md) | 🟢 | `dev` and `release`, plus custom profiles. |
| [KSP annotation processing](guide/manifest.md#annotation-processing) | 🟢 | Processor toolchain is fetched and run before the main compile; generated sources are fed back in. |
| [KAPT annotation processing](guide/manifest.md#annotation-processing) | 🟢 | Stubs, `[kapt-options]`, and processor-named errors all work, and KAPT runs alongside KSP in one build. Every pass is a full pass — no incremental processing — and javac options have no manifest key. |
| [`--timings`](reference/commands.md#kargo-build) | 🟢 | Text output. The HTML timeline is planned. |
| [JVM target](reference/targets.md#jvm) | 🟢 | |
| [Android JVM target](reference/targets.md#android) | 🟡 | Compiles against `android.jar` and `.aar` dependencies; no resource or manifest merging. |
| [JS target](reference/targets.md#javascript) | 🟡 | Compiler backend exists; not reachable from a multi-target build yet. |
| [Native targets](reference/targets.md#native) | 🟡 | Compiler backend exists; not reachable from a multi-target build yet. |
| [WebAssembly targets](reference/targets.md#webassembly) | ⚪ | |
| [Multi-target builds](guide/multiplatform.md) | 🟡 | One command covers every declared target, but only JVM and Android compile, so the rest are skipped. |
| [Source-set hierarchy inference](reference/source-sets.md) | 🟢 | Intermediate sets are inferred from the target list, a build compiles the chain for its own target, and resources merge along it. |
| [Explicit `[source-sets.*]`](reference/source-sets.md#explicit-overrides) | 🟢 | Declared directories, parents and target groupings replace what the conventions infer. |
| [`expect`/`actual`](guide/multiplatform.md#expect-and-actual) | 🔴 | `kargo build` fails on them. `kargo check` accepts them, so a project can type-check and still not build. Until this works, share code without `expect`/`actual` — an interface in common code with a per-platform implementation does the same job. |
| [`expect`/`actual` validation](guide/multiplatform.md#expectactual-validation) | ⚪ | |
| [CInterop](guide/multiplatform.md#cinterop) | ⚪ | `[target.*.cinterop]` parses. |
| [Compose Multiplatform](guide/compose.md) | ⚪ | `[compose]` parses and source-set discovery knows about Compose resources, but the compiler-plugin module is a stub. |
| [Flavors and variants](guide/flavors.md) | 🟡 | `[flavors]` parses and `BuildConfig` generation exists, but `--flavor`, `--variant`, and `--all-variants` are accepted and ignored. |

## Testing and quality

| Feature | Status | Notes |
|---|---|---|
| [`kargo test`](guide/testing.md) | 🟡 | Runs JVM tests with `--target` and `--filter`. `--coverage`, `--report`, `--parallel`, `--flavor`, `--repeat`, and `--fail-fast` are not implemented. |
| [Coverage](guide/testing.md#coverage) | ⚪ | `[test.coverage]` parses. |
| [`kargo bench`](reference/commands.md#kargo-bench) | ⚪ | |
| [`kargo lint`](guide/lint-format.md) | ⚪ | The `kargo-lint` crate is scaffolded; the rule modules are stubs. |
| [`kargo fmt`](guide/lint-format.md#formatting) | ⚪ | The formatter module is a stub. |
| [`kargo fix`](reference/commands.md#kargo-fix) | ⚪ | |

## Toolchains

| Feature | Status | Notes |
|---|---|---|
| [Kotlin auto-download](guide/toolchains.md) | 🟢 | From JetBrains releases or a configured mirror. |
| [`kargo toolchain …`](reference/commands.md#kargo-toolchain) | 🟢 | `install`, `list`, `remove`, `use`, `path`. |
| [JDK discovery](guide/toolchains.md#jdk-discovery) | 🟢 | `JAVA_HOME`, `.kargo.env`, common install paths. |
| JDK installation | 🟢 | `kargo toolchain install --jdk [version]`. |
| [Android SDK discovery](guide/toolchains.md#android-sdk) | 🟢 | `ANDROID_HOME` / `ANDROID_SDK_ROOT` / `.kargo.env`. |
| [Apple SDK discovery](guide/toolchains.md#apple-sdks) | 🟢 | Via `xcrun`. |
| Android SDK installation | 🟢 | `kargo toolchain install --android [level]`. |
| [Kotlin compile daemon](guide/toolchains.md#the-kotlin-compile-daemon) | 🟢 | Reused across builds; `kargo cache stop-daemon` stops it. |
| [`kargo self update`](reference/commands.md#kargo-self) | 🟢 | Refuses on an npm, Homebrew, Scoop, Chocolatey, winget or Snap install, naming that channel's upgrade instead; `--force` overrides. |

## Distribution

| Feature | Status | Notes |
|---|---|---|
| [`kargo publish`](guide/publishing.md) | ⚪ | `kargo-maven` has the module in place but it returns "not yet implemented". |
| [`kargo login`](guide/publishing.md#authentication) | ⚪ | |
| [`kargo package`](guide/packaging.md) | ⚪ | |
| [Docker packaging](guide/packaging.md#docker) | ⚪ | |
| [XCFramework packaging](guide/packaging.md#apple-frameworks) | ⚪ | |
| [Artifact signing](guide/publishing.md#signing) | ⚪ | `[signing]` parses. |
| [Prebuilt binary releases](getting-started/installation.md#download-a-prebuilt-binary) | 🟢 | Five targets plus `sha256sums.txt`, published with every release. |

## Extensibility and tooling

| Feature | Status | Notes |
|---|---|---|
| [Hooks](guide/plugins.md#hooks) | ⚪ | `[hooks]` parses; the `kargo-plugin` crate is scaffolded with stub modules. |
| [Subcommand plugins](guide/plugins.md#subcommand-plugins) | ⚪ | |
| [Script plugins](guide/plugins.md#script-plugins) | ⚪ | Loader and sandbox modules are scaffolded stubs. |
| [WASM plugins](guide/plugins.md#wasm-plugins) | ⚪ | Design only. |
| [`kargo metadata`](guide/ide.md#kargo-metadata) | ⚪ | |
| [`kargo lsp`](guide/ide.md#language-server) | ⚪ | |
| [`kargo doctor`](guide/troubleshooting.md#kargo-doctor) | ⚪ | |
| [`kargo migrate`](guide/from-gradle.md#automated-migration) | ⚪ | |
| [`kargo doc`](reference/commands.md#kargo-doc) | ⚪ | |
| [`kargo repl`](reference/commands.md#kargo-repl) / [`kargo script`](reference/commands.md#kargo-script) | ⚪ | |
| [`kargo completions`](reference/commands.md#kargo-completions) | 🟢 | bash, zsh, fish, powershell, elvish. Static scripts; plugin subcommands are not completed. |
| [Workspaces](guide/workspaces.md) | 🟡 | `[workspace]` parses; member builds are not orchestrated. |

## Roadmap

Phases are delivery order, not dates.

| Phase | Scope | Status |
|---|---|---|
| 1. Foundation | Core types, manifest parsing, templates, `new` / `init` / `clean` / `env` | 🟢 Done |
| 2. Toolchain | Kotlin auto-download, JDK and SDK discovery, `toolchain` commands | 🟢 Done |
| 3. Maven and resolution | POM parsing, resolution, lockfile, `add` / `tree` / `outdated` / `audit` | 🟢 Done |
| 4. Compilation | `kotlinc` invocation, incremental builds, build cache, `build` / `run` / `test` / `check` | 🟢 Done |
| 5. KMP, Compose, flavors | Multi-target builds, source-set hierarchy, Compose plugin, variants | 🟡 In progress |
| 6. Code quality | Linter, formatter, coverage, benchmarks | ⚪ Planned |
| 7. Plugins and hooks | Hook lifecycle, subcommand discovery, script plugins | ⚪ Planned |
| 8. Packaging | Fat JAR, Docker, XCFramework, signing, publishing | ⚪ Planned |
| 9. Security and insight | Offline hardening, dependency insights, audit policy | ⚪ Planned |
| 10. IDE and DX | `metadata`, LSP, `doctor`, `migrate`, completions | 🟡 In progress |

## Keeping this honest

If a feature marked 🟢 here does not work, that is a bug worth
[filing](https://github.com/kargobuild/kargo/issues) — either in the code or in
this table. Both are mistakes.
