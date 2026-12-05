# Sample projects

Real Kotlin projects used as inputs to the end-to-end tier. They are test data,
not demos: a change here changes what CI asserts.

| Sample | What it exercises | Driven by |
|---|---|---|
| `jvm-sample` | Plain JVM build: jar packaging, resources, `BuildConfig`, `run`, `test` | `e2e_sample_projects` |
| `kmp-sample` | One compilation per source set, three deep: `commonMain`, a declared `legacyMain` with its sources outside `src/`, and `jvmMain`. Covers `internal` shared across separate compilations, `[source-sets.*]` with `targets`, resources merged most-specific-last, a test source set per main one, and the Kotlin 2.4 incremental backend | `e2e_sample_projects` |
| `ksp-sample` | KSP: Koin Annotations, plus Ktor and kotlinx-serialization at runtime | `e2e_sample_projects` |
| `kapt-sample` | KAPT: Dagger 2, stub generation, `[kapt-options]`, processor errors | `e2e_annotation_processing` |
| `mixed-ap-sample` | KAPT and KSP in one build, each running only its own processors | `e2e_annotation_processing` |

Both targets live in `crates/kargo-cli/tests/` and are opt-in, because they need
Maven Central, a Kotlin toolchain, and a JDK:

```bash
KARGO_E2E=1 cargo test -p kargo-cli --test e2e_sample_projects
KARGO_E2E=1 cargo test -p kargo-cli --test e2e_annotation_processing
```

Every test works on a copy of the sample, so a run never leaves a `build/`
directory or a rewritten lockfile behind here. The copy includes the sample's
`.kargo/` dependency cache if there is one, so running the samples once makes
later runs offline-fast; `kargo fetch` in a sample directory populates it
without building, which is what the CI job does to warm its cache.

Each `Kargo.lock` is committed and asserted byte for byte against what
resolution regenerates. Change a dependency and you have to commit the new
lockfile with it.

To drive one by hand:

```bash
cd tests/projects/kapt-sample && ../../../target/debug/kargo run
```
