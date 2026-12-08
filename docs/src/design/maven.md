# Maven Compatibility

> **Status:** 🟢 Reading from Maven repositories is fully implemented. 🟡 Gradle Module Metadata picks the platform artifact; a variant's own dependency list is not read yet. ⚪ Publishing is planned.

Kargo is a Maven client. It does not define a new package format, run a registry,
or ask libraries to republish. Anything you can consume from Gradle or Maven, you
can consume from Kargo.

## Repository layout

Standard Maven layout, with the group id's dots becoming path separators:

```text
https://repo.maven.apache.org/maven2/
  org/jetbrains/kotlinx/kotlinx-coroutines-core/1.8.0/
    kotlinx-coroutines-core-1.8.0.pom
    kotlinx-coroutines-core-1.8.0.jar
    kotlinx-coroutines-core-1.8.0.module          # Gradle Module Metadata
    kotlinx-coroutines-core-1.8.0-sources.jar
    *.sha1, *.sha256, *.md5
```

So any static file server with this layout is a usable repository — including an
S3 bucket or a directory served over HTTP.

## Metadata

| File | Read for |
|---|---|
| `<artifact>-<version>.pom` | Dependencies, properties, parent, packaging |
| `maven-metadata.xml` (artifact level) | Available versions, latest, release |
| `maven-metadata.xml` (version level) | Timestamped SNAPSHOT builds |
| `<artifact>-<version>.module` | Gradle Module Metadata, for multiplatform variants |

## Gradle Module Metadata

A `.module` file is a JSON document describing an artifact's *variants* — JVM
runtime, JVM API, iOS arm64, and so on — with the attributes needed to pick one.
This is how a single coordinate like `io.ktor:ktor-client-core:2.3.0` serves every
Kotlin platform.

Kargo matches those attributes against each target you build for, so one line in
your manifest resolves to the right artifact per platform:

```toml
[targets.jvm]
[targets.ios-arm64]

[dependencies]
# One coordinate. The JVM target compiles against ktor-client-core-jvm, the iOS
# target against ktor-client-core-iosarm64.
ktor-client-core = "io.ktor:ktor-client-core:3.1.1"
```

What rules a variant out is the platform: the Kotlin platform it was built for
(`jvm`, `js`, `native`, `wasm`), down to the architecture for native and the
host for wasm, plus the category, so sources and BOMs are never mistaken for the
library.

What ranks the rest is preference. The API of a dependency is what you compile
against, so an API variant wins; then the JVM environment, which is how an
Android build gets a library's Android build where there is one. Where there is
not — `kotlin-stdlib` publishes one JVM variant for everybody — the Android
build takes it, the way Gradle does.

`Kargo.lock` records the variant each target took; see the
[lockfile format](../reference/lockfile.md#packagevariants).

A dependency that publishes no variant your target can use fails the
resolution, naming the variants it does publish. That is the case a POM alone
cannot see: a JVM-only library in an iOS build used to resolve and then fail to
link.

Artifacts without a `.module` file resolve from the POM alone, which is all a
JVM-only library needs.

What decides whether Kargo looks for one is the POM, not the directory listing:
Gradle writes a marker into every POM it publishes module metadata beside, and
Kargo reads that marker the way Gradle does. So a POM-only graph costs one
request per coordinate as before, and a `.module` published without the marker
in its POM — which nothing in the Gradle toolchain produces — is not consulted.

Where Kargo looks for it is the repository that served the POM. The file
decides which artifact the coordinate resolves to, and that is not a question
another repository in your list gets to answer, however the marker got there. A
file that does not parse, or that points a variant at a coordinate addressing a
path of its own, is neither cached nor acted on: the coordinate falls back to
its POM.

> **Status:** 🟡 Variant selection picks the artifact; a variant's own
> dependency list is not read yet, so transitive dependencies — and the
> versions they ask for — come from the POM beside the artifact it selected. A
> version constraint a library states only in its `.module` file has no effect.
> If a dependency resolves to a version you did not expect, declare the one you
> need in `[dependencies]`, where it wins outright.

## Checksums

Every download is verified against the published `sha256` when available, falling
back to `sha1`. Cached artifacts are re-verified on read, not only on download,
and `Kargo.lock` records the checksum independently — so a repository that serves
different bytes for the same coordinate fails the build rather than silently
changing what you compile.

```bash
kargo fetch --verify     # re-verify the whole cache against the lockfile
```

## Authentication

```toml
[repositories]
internal = { url = "https://nexus.example.com/repository/maven-releases", username = "${env:NEXUS_USER}", password = "${env:NEXUS_PASS}" }
token-based = { url = "https://maven.pkg.github.com/acme/libs", username = "${env:GITHUB_ACTOR}", password = "${env:GITHUB_TOKEN}" }
```

HTTP Basic, which is what Nexus, Artifactory, GitHub Packages, and Maven Central's
staging API all accept. Credentials come from [`.kargo.env`](../guide/secrets.md)
or [global config](../reference/config.md#credentials), never a committed
manifest.

## The local cache

`~/.kargo/cache/` mirrors the Maven layout:

```text
~/.kargo/cache/
  org/jetbrains/kotlinx/kotlinx-coroutines-core/1.8.0/
    kotlinx-coroutines-core-1.8.0.jar
    kotlinx-coroutines-core-1.8.0.pom
```

Mirroring the remote layout rather than inventing a flat store means the cache is
inspectable with `ls`, and `--offline` is just "resolve against this directory".

```bash
kargo fetch              # populate it
kargo build --offline    # use only what is here
kargo self clean         # prune it
```

## Repository order

Repositories are tried in declaration order, with Maven Central last. The first
repository that has the artifact wins, and the lockfile records which one it was —
so a later change in repository order cannot silently swap an artifact's source.

## Publishing

> **Status:** ⚪ Planned.

The upload side of the same protocol: JAR, POM, sources, KDoc, GPG signatures, and
checksums, PUT to the repository. SNAPSHOT versions get timestamped; release
versions are immutable. See [Publishing](../guide/publishing.md).

## What Kargo does not do

| Not supported | Why |
|---|---|
| POM profile activation | Makes resolution depend on the resolving machine |
| Dynamic version ranges | Same reason — versions are exact |
| `LATEST` and `RELEASE` | Deprecated in Maven, non-reproducible |
| Maven plugins | A different execution model entirely |
| `settings.xml` | Kargo has its own [config](../reference/config.md) |

Each omission trades expressiveness for a build that produces the same output
tomorrow as it does today.

A range naming exactly one version — `[2.6.1]` — is resolved, since it is an
exact version. A wider range is not.

## Next

- [Dependency Resolution](resolution.md)
- [Publishing](../guide/publishing.md)
