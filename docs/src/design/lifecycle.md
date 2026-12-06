# Build Lifecycle

> **Status:** 🟢 Phases 1 and 3 through 8 run today. 🟡 Variant resolution and ⚪ hook dispatch are not wired in. See [Implementation Status](../status.md).

What happens between `kargo build` and a JAR. Useful when a build surprises you;
not required reading.

```mermaid
graph TD
    LOAD["1 · Load manifest"] --> VARIANTS["2 · Resolve variants"]
    VARIANTS --> RESOLVE["3 · Resolve dependencies"]
    RESOLVE --> FETCH["4 · Fetch artifacts"]
    FETCH --> CODEGEN["5 · Generate code"]
    CODEGEN --> PLAN["6 · Plan the unit graph"]
    PLAN --> COMPILE["7 · Compile"]
    COMPILE --> PACKAGE["8 · Package"]
```

The order is fixed. Kargo has no user-defined task graph, which is the trade it
makes: less expressive than Gradle, and far easier to reason about when something
goes wrong.

## 1. Load the manifest

Read `Kargo.toml`, interpolate `${env:…}` from `.kargo.env` and the environment,
parse, and validate. Validation happens here so a typo in a version string fails
in milliseconds rather than after a download.

## 2. Resolve variants

> 🟡 Not applied yet.

Expand `[flavors]` × profiles into [variants](../guide/flavors.md), subtract
exclusions, and select which to build from `--variant`, `--flavor`, or the
configured default.

## 3. Resolve dependencies

With a current lockfile, this is a read. Otherwise Kargo fetches POMs, walks the
transitive graph, mediates conflicts [nearest-wins](resolution.md), and writes
`Kargo.lock`.

## 4. Fetch artifacts

Download whatever the lockfile names and is not already in `~/.kargo/cache/`,
verifying checksums. `--offline` skips the network and fails if anything is
missing.

## 5. Generate code

`BuildConfig` from `[build-config]` and flavors, then [KSP and
KAPT](../guide/manifest.md#annotation-processing) processors.

Before the graph rather than after it, because the generated sources are part
of what a unit compiles: a unit cannot be described, let alone fingerprinted,
until they are on disk. That is also why generated code takes part in
incremental builds correctly.

## 6. Plan the unit graph

Discover [source sets](../reference/source-sets.md) from the project layout and
build a graph of [compilation units](../reference/glossary.md#compilation-unit).
Each unit is one compiler invocation; edges are "must compile before". A graph
with a cycle in it fails here, naming the source sets in the cycle, so nothing
is compiled before the plan is known to be runnable.

`kargo test` plans its test source sets the same way, after the main ones are
built.

Each unit is then fingerprinted — source hashes, dependency set, compiler
arguments, compiler version, target — and units whose fingerprint is unchanged
are dropped from the plan. See [Incremental Compilation](incremental.md).

## 7. Compile

Surviving units are dispatched to the compiler backend for their target —
`kotlinc`, `kotlinc-js`, or `kotlinc-native`.

Units the graph does not order against each other are dispatched together, up
to [`[build] jobs`](../reference/config.md#build) at a time. The first unit to
fail is the one the build reports, and units that had not started do not start.
A project with a single source set has one unit, so the limit has nothing to
overlap there.

A fingerprint miss checks the [build cache](../guide/build-cache.md) before
actually compiling; a hit restores the output instead.

## 8. Package

Assemble the output for the target: a JAR for the JVM, a klib or framework for
Native, a bundle for JS. [`kargo package`](../guide/packaging.md) does more
elaborate work on top of this.

Resources are staged beside the classes here, and this phase decides for itself
whether to run: it has its own fingerprint over the resource files, so editing
only a resource rebuilds the JAR without recompiling anything, and editing only
Kotlin does not re-read the resources.

## Where hooks fire

> ⚪ Planned.

Every phase boundary is a [hook](../guide/plugins.md#hooks) point:

| Boundary | Hooks |
|---|---|
| Around phase 3 | `pre-resolve`, `post-resolve` |
| Around phase 4 | `pre-fetch`, `post-fetch` |
| Around phases 5–8 | `pre-build`, `post-build` |
| Around phase 7 | `pre-compile`, `post-compile` |
| Per variant | `pre-variant-build`, `post-variant-build` |

A non-zero exit from a `pre-*` hook stops the build.

## What the other commands do

| Command | Phases |
|---|---|
| `kargo check` | 1–7, no artifact assembly |
| `kargo test` | 1–8, then compile and run test units |
| `kargo fetch` | 1, 3, 4 |
| `kargo lock` | 1, 3 |
| `kargo tree` | 1, 3, then print |
| `kargo run` | 1–8, then execute |

This is why `kargo check` is the fast feedback loop: it does everything that
finds errors and nothing that assembles an artifact. It still runs phase 6 —
skipping it would have the type-check miss the generated sources and report
unresolved references to code the build compiles — and the classes phase 7
produces go to a temporary directory it discards.

## Next

- [Dependency Resolution](resolution.md)
- [Incremental Compilation](incremental.md)
- [Plugins and Hooks](../guide/plugins.md)
