//! A `kargo` that can reach neither the developer's machine nor the network.
//!
//! The `e2e_*` targets are the only ones allowed either, which
//! `docs/src/contributing/testing.md` states and this enforces. Every other
//! target drives the real binary, and the binary does more than its name
//! suggests: `kargo new` installs a Kotlin toolchain, installs a JDK and
//! resolves a lockfile, so a suite that ran it with the inherited environment
//! spent and rewrote whoever's `~/.kargo` was there -- 474 MB and 44 seconds
//! into a cold one, invisible against a warm one.
//!
//! So the global directory, the home directory and the Android SDK all point
//! into the test's own temporary directory, and `--offline` refuses the
//! downloads anyway. What the scaffold writes is what these tests assert; what
//! a repository answers belongs to the opt-in tier.

use std::path::Path;

use assert_cmd::Command;

/// The real `kargo`, sandboxed into `dir` and offline, with `dir` as its
/// working directory.
///
/// A test that runs in a subdirectory of its sandbox -- `kargo init` in a
/// project that already exists -- chains its own `current_dir` onto this.
#[allow(deprecated)]
pub fn kargo(dir: &Path) -> Command {
    let mut cmd = Command::cargo_bin("kargo").expect("the binary is built by the test harness");
    cmd.current_dir(dir)
        .arg("--offline")
        .env("KARGO_HOME", dir.join("kargo-home"))
        .env("HOME", dir)
        .env("USERPROFILE", dir)
        .env_remove("ANDROID_HOME")
        .env_remove("ANDROID_SDK_ROOT");
    cmd
}
