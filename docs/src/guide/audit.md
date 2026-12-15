# Auditing Dependencies

> **Status:** 🟢 Implemented — `kargo audit` queries the live OSV database. ⚪ The `[audit]` policy section (ignore lists, severity gates) is planned.

```bash
kargo audit
```

Every artifact your build compiles against is checked against
[OSV](https://osv.dev), Google's open vulnerability database, which aggregates
GitHub Security Advisories, the Maven ecosystem's advisories, and others.

```text
    Scanning 47 packages

  GHSA-xxxx-yyyy-zzzz  high
    com.fasterxml.jackson.core:jackson-databind 2.13.0
    Deserialization of untrusted data
    Fixed in 2.13.4.2
    https://osv.dev/GHSA-xxxx-yyyy-zzzz
      via io.ktor:ktor-serialization-jackson 2.3.0

  1 vulnerability found (1 high)
```

The `via` line is the part that matters in practice: it names what pulled the
vulnerable artifact in, which tells you whether you can fix it by bumping one
direct dependency.

## What it scans

What a build of this project would compile against. When `Kargo.lock` is what a
build would read as it stands, that is what gets scanned — no resolution, no
repository, and an answer about the artifacts that ship. The closing line says
`locked` when that is what happened:

```text
    Audit  47 dependencies locked — none vulnerable in 1.9s
```

When a build *would not* read it — a declaration changed, a target added, a jar
missing from the cache — there is nothing to scan but a fresh resolution, and the
line says `resolved fresh` instead. Treat that as a scan of what a build is about
to produce rather than of what it last produced, and `kargo lock` makes the two
the same thing again.

The distinction matters because a resolution is not a reread of the lockfile. A
multiplatform dependency resolves to one artifact per platform, chosen from what
your repositories publish *now*; a build with a current lockfile asks no
repository at all. Scanning a resolution regardless meant a clean report could
be about an artifact your build does not use.

## Filtering by severity

```bash
kargo audit --fail-on high        # exit non-zero only for high and critical
kargo audit --fail-on critical
kargo audit --fail-on low         # anything at all fails
```

Severities, lowest to highest: `low`, `moderate`, `high`, `critical`. An
advisory OSV publishes without a CVSS v3 score is reported as `unknown` and
counts as `low`: not knowing how bad something is cannot be a reason to let it
through the gate that means anything at all. The gates above `low` are about
scored severity, so an unscored advisory clears those.

Without `--fail-on`, a scan reports what it finds and succeeds, because it was
never asked to judge anything. It says so on its last line:

```text
⚠        Audit 47 dependencies locked in 1.9s; no --fail-on, so the findings above did not fail it
```

That line is printed under `-q` as well, so a CI log that shows nothing else
still shows it. A step that gates on the exit status needs a threshold.

Pick the gate that matches what you will actually act on. An audit that fails
every build on an unfixable `low` in a test-only dependency gets silenced
entirely, which is worse than a gate set at `high`.

## Fixing what it finds

```bash
kargo tree --why jackson-databind       # find the path in
kargo update jackson-databind           # take the newest compatible version
kargo update --major jackson-databind   # if the fix is a major bump
```

When the vulnerable artifact arrives transitively and the parent has not updated,
declare the fixed version directly:

```toml
[dependencies]
jackson-databind = "com.fasterxml.jackson.core:jackson-databind:2.13.4.2"
```

Nearest-wins [resolution](../design/resolution.md) means a direct declaration
beats any transitive one. This is the standard override, and it works today.

## Policy

> **Status:** ⚪ Planned.

```toml
[audit]
ignore = [
    "GHSA-xxxx-yyyy-zzzz",   # test-only dependency, not reachable at runtime
]
fail-on = "high"
```

Every entry in `ignore` should carry a comment saying why. An unexplained ignore
list is indistinguishable from an abandoned one, and the next person cannot tell
whether the risk was assessed or just silenced.

## In CI

```yaml
- run: kargo audit --fail-on high
```

Two placements, and they answer different questions:

| Where | Question answered |
|---|---|
| On every pull request | Did this change introduce a vulnerability? |
| On a daily schedule | Did a vulnerability get published against code we already shipped? |

The scheduled run is the one teams skip and then need. Advisories are published
against versions you already depend on, with no commit on your side to trigger a
PR build.

See [Continuous Integration](ci.md).

## Limitations worth knowing

`kargo audit` tells you a vulnerable *version* is in your graph. It does not tell
you the vulnerable *code path* is reachable from your application. A
deserialization flaw in a library you only call for one trivial helper may not be
exploitable in your context — but reachability analysis is not something a
dependency graph can answer, so the audit does not pretend to.

It also requires network access for OSV itself. The graph costs nothing extra
when your lockfile is current; when it is not, the scan resolves one, which
needs your repositories too.

## Other supply-chain checks

```bash
kargo tree --licenses      # what you are shipping, legally
kargo tree --duplicates    # the same library at several versions
kargo fetch --verify       # re-verify every cached checksum
```

Checksums are verified on every download and every cache read, not only when you
ask — a tampered or truncated artifact fails the build rather than producing a
confusing compiler error.

## Next

- [Dependencies](dependencies.md) — updating and overriding
- [Continuous Integration](ci.md)
