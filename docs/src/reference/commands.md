# Command Reference

> Every command Kargo accepts. The status marker reflects what runs today —
> 🟢 implemented, 🟡 partial, ⚪ planned. Planned commands parse and then exit with
> "this command is not yet implemented". See [Implementation Status](../status.md).

## Global flags

These work on every command.

| Flag | Status | Effect |
|---|---|---|
| `-v, --verbose` | 🟢 | Full compiler command lines and resolution detail. |
| `-q, --quiet` | 🟢 | Print only warnings and errors. Cannot be combined with `-v`. |
| `--color <when>` | 🟢 | `auto` (default), `always`, or `never`. |

## Exit codes

| Code | Meaning |
|---|---|
| 0 | Success |
| 1 | Failure with no more specific code |
| 2 | Command invoked incorrectly |
| 3 | Manifest, lockfile, or config problem |
| 4 | Dependency resolution failed |
| 5 | Network or repository failure |
| 6 | Missing or unusable toolchain |
| 101 | Compilation, annotation processing, or test failure |

`kargo run` exits with the status of the program it ran.

`kargo audit --fail-on <severity>` and `kargo lint` fail the command on what they
find rather than only printing it, which is what makes either usable as a CI
gate. Without `--fail-on`, an audit reports and still succeeds.

| Command | Status | Purpose |
|---|---|---|
| [`new`](#kargo-new) | 🟢 | Create a project |
| [`init`](#kargo-init) | 🟢 | Add Kargo to an existing directory |
| [`build`](#kargo-build) | 🟢 | Compile |
| [`run`](#kargo-run) | 🟢 | Compile and execute |
| [`test`](#kargo-test) | 🟡 | Run tests |
| [`check`](#kargo-check) | 🟢 | Type-check only |
| [`clean`](#kargo-clean) | 🟢 | Remove build output |
| [`watch`](#kargo-watch) | 🟢 | Rebuild on change |
| [`add`](#kargo-add) | 🟢 | Add a dependency |
| [`remove`](#kargo-remove) | 🟢 | Remove a dependency |
| [`update`](#kargo-update) | 🟢 | Update locked versions |
| [`fetch`](#kargo-fetch) | 🟢 | Download without building |
| [`lock`](#kargo-lock) | 🟢 | Regenerate the lockfile |
| [`tree`](#kargo-tree) | 🟢 | Print the dependency graph |
| [`outdated`](#kargo-outdated) | 🟢 | Show available updates |
| [`audit`](#kargo-audit) | 🟢 | Scan for vulnerabilities |
| [`env`](#kargo-env) | 🟢 | Show the resolved environment |
| [`toolchain`](#kargo-toolchain) | 🟢 | Manage Kotlin, JDK, and Android SDKs |
| [`cache`](#kargo-cache) | 🟢 | Manage the build cache and compile daemon |
| [`self`](#kargo-self) | 🟢 | Manage the Kargo installation |
| [`lint`](#kargo-lint) | ⚪ | Run the linter |
| [`fmt`](#kargo-fmt) | ⚪ | Format sources |
| [`fix`](#kargo-fix) | ⚪ | Apply auto-fixes |
| [`doc`](#kargo-doc) | ⚪ | Generate KDoc |
| [`bench`](#kargo-bench) | ⚪ | Run benchmarks |
| [`publish`](#kargo-publish) | ⚪ | Publish to a Maven repository |
| [`package`](#kargo-package) | ⚪ | Create a distributable |
| [`repl`](#kargo-repl) | ⚪ | Kotlin REPL |
| [`script`](#kargo-script) | ⚪ | Run a Kotlin script |
| [`metadata`](#kargo-metadata) | ⚪ | Emit the project model as JSON |
| [`completions`](#kargo-completions) | 🟢 | Shell completions |
| [`plugin`](#kargo-plugin) | ⚪ | Manage plugins |
| [`target`](#kargo-target) | ⚪ | Manage targets |
| [`variant`](#kargo-variant) | ⚪ | Inspect build variants |
| [`flavor`](#kargo-flavor) | ⚪ | Manage flavors |
| [`doctor`](#kargo-doctor) | ⚪ | Diagnose project health |
| [`migrate`](#kargo-migrate) | ⚪ | Migrate from Gradle |
| [`lsp`](#kargo-lsp) | ⚪ | Language server |

## kargo new

> 🟢 Implemented.

```bash
kargo new <name> [-t|--template <template>]
```

Creates a directory named `<name>` containing a manifest, lockfile, `.gitignore`,
`.kargo.env`, and source files.

| Argument | Default | Notes |
|---|---|---|
| `<name>` | required | Also the package name. Alphanumeric, `-`, `_`. |
| `-t, --template` | `jvm` | `jvm`, `lib`, `kmp`, `cmp`, `android` |

See [Project Templates](../getting-started/templates.md).

## kargo init

> 🟢 Implemented.

```bash
kargo init [-t|--template <template>]
```

Adds Kargo to the current directory: manifest, lockfile, `.gitignore`,
`.kargo.env`. Writes no source files and never overwrites an existing file.

## kargo build

> 🟢 Implemented. 🟡 Flavor and variant flags are accepted but not yet applied.

```bash
kargo build [flags]
```

| Flag | Status | Effect |
|---|---|---|
| `-t, --target <name>` | 🟢 | Build one [target](targets.md). |
| `-p, --profile <name>` | 🟢 | Build with a named [profile](../guide/profiles.md). |
| `--release` | 🟢 | Shorthand for `--profile release`. |
| `--offline` | 🟢 | Resolve only from the local cache. |
| `--timings` | 🟢 | Print per-phase timings. |
| `--flavor <name>` | 🟡 | Accepted, not applied. |
| `--variant <name>` | 🟡 | Accepted, not applied. |
| `--all-variants` | 🟡 | Accepted, not applied. |

Output goes to `build/<target>/<profile>/`. See
[Building and Running](../guide/building.md).

## kargo run

> 🟢 Implemented for JVM targets.

```bash
kargo run [-t|--target <name>] [--variant <name>] [-- <args>...]
```

Builds, then executes `package.main-class`. Everything after `--` is passed to
your program.

```bash
kargo run -- --port 8080
```

The program runs on Kargo's own streams: its output reaches the terminal while
it runs, and it can read stdin. Stopping Kargo stops the program, on `SIGTERM`
as well as Ctrl-C.

## kargo test

> 🟡 Partial — `--target` and `--filter` work; the rest are accepted but not implemented.

```bash
kargo test [flags]
```

| Flag | Status | Effect |
|---|---|---|
| `-t, --target <name>` | 🟢 | Test one target. |
| `-f, --filter <pattern>` | 🟢 | Substring match on the fully qualified test name. |
| `--coverage` | ⚪ | Instrument and report coverage. |
| `--report <formats>` | ⚪ | `junit`, `html`, comma-separated. |
| `--parallel` | ⚪ | Run test classes concurrently. |
| `--flavor <name>` | ⚪ | Test one flavor. |
| `--variant <name>` | ⚪ | Test one variant. |

See [Testing](../guide/testing.md).

## kargo check

> 🟢 Implemented.

```bash
kargo check [--variant <name>]
```

Type-checks without producing artifacts.

## kargo clean

> 🟢 Implemented.

```bash
kargo clean [--variant <target>/<profile>]
```

With no flag, removes `build/` along with the metadata describing it,
`.kargo/fingerprints/` and `.kargo/incremental/`. With `--variant`, removes that
variant's output and incremental state only — for example `--variant jvm/dev`.
Downloaded dependencies under `.kargo/dependencies/` are a cache and survive
either; [`kargo cache clean`](#kargo-cache) owns them.

## kargo watch

> 🟢 Implemented.

```bash
kargo watch [--build-only]
```

Rebuilds — and by default re-runs — on source or manifest changes. A program
still running from the previous cycle is stopped first, so watching a server
restarts it on each change rather than waiting for it to exit. Ending the
session stops the program too, on `SIGTERM` as well as Ctrl-C.

## kargo add

> 🟢 Implemented.

```bash
kargo add <group:artifact[:version]> [--version <v>] [--rename <key>]
          [--dev] [--target <name>] [--flavor <name>]
```

Verifies the artifact exists, then updates `Kargo.toml` and `Kargo.lock`.
Existing formatting and comments are preserved, and the entry is inserted in
alphabetical order.

Omit the version and Kargo takes the current release from the first repository
that lists the artifact, reporting it as `(latest)`. Snapshots are never
chosen. With `--offline` an omitted version is an error rather than a guess.

| Flag | Effect |
|---|---|
| `--version <v>` | The version, instead of naming it in the coordinate. Giving it both ways is an error. |
| `--rename <key>` | The manifest key to file it under. Defaults to the artifact id. |
| none | Writes to `[dependencies]` |
| `--dev` | Writes to `[dev-dependencies]` |
| `--target jvm` | Writes to `[target.jvm.dependencies]` |
| `--flavor free` | Writes to `[flavor.free.dependencies]` |

## kargo remove

> 🟢 Implemented. Alias: `kargo rm`.

```bash
kargo remove <key> [--dev] [--target <name>] [--flavor <name>]
```

Takes the manifest key, not the coordinate.

## kargo update

> 🟢 Implemented.

```bash
kargo update [--major] [--dep <key>] [--dry-run]
```

Updates `Kargo.lock` to the newest semver-compatible versions. `--major` allows
breaking bumps, `--dep` limits the update to one dependency, `--dry-run` reports
without writing.

## kargo fetch

> 🟢 Implemented.

```bash
kargo fetch [--verify] [--skip-dev | --dev-only] [--offline]
```

Downloads everything in the lockfile without building.

| Flag | Does |
|---|---|
| `--verify` | Re-checks the checksums of already-cached artifacts. |
| `--skip-dev` | Downloads everything but the dev-dependencies. |
| `--dev-only` | Downloads only the dev-dependencies. |
| `--offline` | Reaches no repository, reporting what the cache is missing instead of filling it. |

The two scope flags are the halves of one choice and cannot be combined. Both
resolve the whole graph and write the whole lockfile — only the downloads
narrow, so a partial fetch never leaves a partial `Kargo.lock`. They are for
layered builds: `--skip-dev` for an image layer that only builds, `--dev-only`
for a test stage on top of it. See
[Continuous Integration](../guide/ci.md#keeping-the-test-jars-out-of-the-image).

A fetch leaves nothing for a later command to download: the test runner and the
annotation processing tooling come with the dependency graph, so `kargo build`
and `kargo test` both work under `--offline` afterwards.

## kargo lock

> 🟢 Implemented.

```bash
kargo lock
```

Resolves the manifest and rewrites `Kargo.lock`.

## kargo tree

> 🟢 Implemented.

```bash
kargo tree [flags]
```

| Flag | Shows |
|---|---|
| `--depth <n>` | Only the first `n` levels. |
| `--why <name>` | The path from your manifest to that artifact. |
| `--duplicates` | Artifacts present at more than one version. |
| `--conflicts` | Version conflicts and how each was resolved. |
| `--licenses` | The license of every artifact. |
| `--inverted` | Dependents instead of dependencies. |

## kargo outdated

> 🟢 Implemented.

```bash
kargo outdated [--major]
```

Lists dependencies with newer versions available. `--major` includes breaking
bumps.

## kargo audit

> 🟢 Implemented.

```bash
kargo audit [--fail-on <severity>]
```

Checks the resolved graph against [OSV](https://osv.dev). `--fail-on` takes
`low`, `moderate`, `high`, or `critical`; without it a finding is reported, the
last line says the command was not asked to gate on it, and it succeeds. See
[Auditing Dependencies](../guide/audit.md).

## kargo env

> 🟢 Implemented.

```bash
kargo env [--reveal]
```

Prints the resolved environment from `.kargo.env` and the process environment,
with secret-looking values masked. `--reveal` unmasks them.

## kargo toolchain

> 🟢 Implemented.

```bash
kargo toolchain install [<kotlin-version>] [--jdk [<major>]] [--android [<level>]]
kargo toolchain list
kargo toolchain remove [<kotlin-version>] [--jdk <major>] [--android]
kargo toolchain use <kotlin-version>
kargo toolchain path
```

```bash
kargo toolchain install 2.4.21
kargo toolchain install --jdk 21
kargo toolchain install --android 36
kargo toolchain install 2.4.21 --jdk --android
```

`use` sets the default for new projects; it never overrides a project's
`package.kotlin`. See [Toolchains](../guide/toolchains.md).

## kargo cache

> 🟢 Implemented.

```bash
kargo cache stats         # size and entry count, plus the project's .kargo/
kargo cache clean         # clear the local build cache and the project's .kargo/
kargo cache push          # push outputs to the remote cache (⚪ no transport yet)
kargo cache stop-daemon   # stop the Kotlin compile daemon
```

See [The Build Cache](../guide/build-cache.md).

## kargo self

> 🟢 Implemented.

```bash
kargo self update [--check] [--force]
kargo self info
kargo self clean
```

`info` prints versions, config paths, and cache sizes. `clean` removes unused
toolchains and stale cache entries.

`update` replaces the running binary with the newest release, after checking the
download against the release's published checksums. If it cannot verify the
download it installs nothing and leaves the current binary in place.
`--check` only reports whether a newer version exists.

`update` refuses when a package manager owns the binary — npm, Homebrew, Scoop,
Chocolatey, winget or Snap — because replacing the file leaves that manager
reporting a version it did not install, and with npm the next `npm install`
reverts it. The refusal names the channel's own upgrade command and exits 2.
`--check` is never refused, since it installs nothing; `--force` replaces the
binary anyway. See [Updating](../getting-started/installation.md#updating).

Once the new binary is in place, `update` regenerates every completion script
installed with [`kargo completions --install`](#kargo-completions), so they
describe the version now on disk. A script that cannot be rewritten is a
warning: the upgrade itself already succeeded. Nothing is reported when no
completions were installed.

## kargo lint

> ⚪ Planned.

```bash
kargo lint [--fix]
```

Runs the built-in linter against `[lint]` configuration. See
[Linting and Formatting](../guide/lint-format.md).

## kargo fmt

> ⚪ Planned.

```bash
kargo fmt [--check]
```

Formats sources per `[format]`. `--check` reports without writing and exits
non-zero if anything would change.

## kargo fix

> ⚪ Planned.

```bash
kargo fix
```

Applies every auto-fixable lint and formatting suggestion.

## kargo doc

> ⚪ Planned.

```bash
kargo doc [--open]
```

Generates KDoc into `build/docs/`. `--open` opens it in a browser.

## kargo bench

> ⚪ Planned.

```bash
kargo bench [--compare <baseline>]
```

Runs kotlinx-benchmark benchmarks. `--compare` diffs against a stored baseline.

## kargo publish

> ⚪ Planned.

```bash
kargo publish
```

Publishes JAR, POM, sources, and KDoc to a Maven repository, signing if
`[signing]` is configured. See [Publishing](../guide/publishing.md).

## kargo package

> ⚪ Planned.

```bash
kargo package [--docker] [--ios-universal]
```

Creates a distributable. `--docker` builds a container image; `--ios-universal`
builds an XCFramework. See [Packaging](../guide/packaging.md).

## kargo repl

> ⚪ Planned.

```bash
kargo repl
```

Starts a Kotlin REPL with your project's classpath loaded.

## kargo script

> ⚪ Planned.

```bash
kargo script <file.kts>
```

Runs a Kotlin script against the project's dependencies.

## kargo metadata

> ⚪ Planned.

```bash
kargo metadata [--format json]
```

Emits the resolved project model — targets, source sets, classpaths, compiler
arguments — for editors and plugins. See
[Editors and IDEs](../guide/ide.md#kargo-metadata).

## kargo completions

> 🟢 Implemented.

```bash
kargo completions <bash|zsh|fish|powershell|elvish> [--install]
```

Writes a completion script to stdout, generated from the command surface this
binary actually has — so the completions match the version installed rather
than the version the docs were written for.

`--install` writes it where the shell reads it instead, and reports the path.
Three shells load it from there on their own; for the other two the output
names the one line to add to a profile. Installing again replaces the file, and
[`kargo self update`](#kargo-self) does exactly that for every shell installed
this way, so an upgrade does not leave completions describing the old binary.

| Shell | `--install` writes | Loaded |
|---|---|---|
| bash | `$XDG_DATA_HOME/bash-completion/completions/kargo` | automatically |
| fish | `$XDG_CONFIG_HOME/fish/completions/kargo.fish` | automatically |
| zsh | `~/.zfunc/_kargo` | needs an `fpath` line |
| powershell | `$KARGO_HOME/completions/kargo.ps1` | needs a dot-source line |
| elvish | `$KARGO_HOME/completions/kargo.elv` | needs an `eval` line |

`XDG_DATA_HOME` and `XDG_CONFIG_HOME` fall back to `~/.local/share` and
`~/.config`; `KARGO_HOME` falls back to `~/.kargo`.

An unrecognized shell is a usage error, exit `2`.

The per-shell setup, in full:
[Shell completions](../getting-started/installation.md#shell-completions).

## kargo plugin

> ⚪ Planned.

```bash
kargo plugin install <name>
kargo plugin list
kargo plugin remove <name>
```

See [Plugins and Hooks](../guide/plugins.md).

## kargo target

> ⚪ Planned.

```bash
kargo target add <target>
kargo target list
kargo target remove <target>
```

Edits `[targets]` and creates the matching source-set directories.

## kargo variant

> ⚪ Planned.

```bash
kargo variant list
kargo variant info <name>
```

`list` prints every variant in the flavor-by-profile matrix minus exclusions.
`info` prints one variant's source sets, dependencies, and build config. See
[Flavors and Variants](../guide/flavors.md).

## kargo flavor

> ⚪ Planned.

```bash
kargo flavor add <dimension> <name>
kargo flavor remove <dimension> <name>
```

Edits `[flavors]`.

## kargo doctor

> ⚪ Planned.

```bash
kargo doctor
```

Checks toolchain availability, SDK versions, unused dependencies, missing
`actual` declarations, and cache health. See
[Troubleshooting](../guide/troubleshooting.md#kargo-doctor).

## kargo migrate

> ⚪ Planned.

```bash
kargo migrate
```

Reads Gradle build files and writes a `Kargo.toml`, reporting what it could not
translate. See [Coming from Gradle](../guide/from-gradle.md#automated-migration).

## kargo lsp

> ⚪ Planned.

```bash
kargo lsp
```

Starts a Language Server Protocol server on stdio. See
[Editors and IDEs](../guide/ide.md#language-server).
