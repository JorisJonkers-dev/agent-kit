// SPDX-License-Identifier: GPL-3.0-only
//! The six sandbox launchers: each is `model-gateway shell <client>` with the owner's own words after it.
//!
//! The wrappers are what setup installs out of `installer/`, so what this proves is the checked-in files: the
//! marker a setup re-run overwrites them by, the mode `install -m 0755` gives them, and the argument list a
//! session's client is started under. A stub `model-gateway` first on PATH stands in for the gateway, so this
//! starts no sandbox, asks no `sbx` and runs no client.

#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// The wrappers, and the client each one runs.
const WRAPPERS: [(&str, &str); 6] = [
    ("claude-sbx", "claude"),
    ("claude-personal-sbx", "claude-personal"),
    ("codex-sbx", "codex"),
    ("opencode-sbx", "opencode"),
    ("vibe-sbx", "vibe"),
    ("vibe-study-sbx", "vibe-study"),
];

/// What the owner may say to a launcher, as the wrappers' own headers spell it: the flags with their values, the
/// `--` that ends them, and a word with spaces in it, which a wrapper that lost its quoting would split in two.
const ARGS: [&str; 7] = ["--new", "--net", "packages", "--allow", "example.com:443", "--", "a word with spaces"];

/// Stands in for the gateway: one argument per line, so the wrapper's list is read back exactly.
const STUB: &str = "#!/usr/bin/env bash\nprintf '%s\\n' \"$@\"\n";

/// The repository root, three directories above this crate.
fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

/// The wrapper setup installs under this name.
fn wrapper(name: &str) -> PathBuf {
    root().join("installer").join(name)
}

/// A directory only this run uses, holding the stub gateway and nothing else.
fn stub_dir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("model-gateway-sbx-wrappers-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("a temporary directory");
    let stub = dir.join("model-gateway");
    fs::write(&stub, STUB).expect("the stub is written");
    fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).expect("the stub is executable");
    dir
}

/// Runs one wrapper with `ARGS`, the stub gateway first on PATH, so the real gateway on this machine never answers.
fn run(name: &str, dir: &Path) -> Output {
    Command::new(wrapper(name))
        .args(ARGS)
        .env("PATH", format!("{}:/usr/bin:/bin", dir.display()))
        .output()
        .expect("the wrapper runs")
}

/// Every wrapper is the managed file setup installs, and it names its client.
#[test]
fn every_launcher_is_a_managed_executable_of_its_own_client() {
    for (name, client) in WRAPPERS {
        let path = wrapper(name);
        let text = fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        assert!(
            text.contains("# managed by agent-kit setup-workstation.sh"),
            "{name} carries no marker, so setup leaves an installed copy of it alone"
        );
        // The bit `install -m 0755` needs, read the way the rest of the repository reads one: a checkout's umask
        // decides the rest of the mode, so only the executable bit itself is asserted.
        let mode = fs::metadata(&path).expect("the wrapper's metadata").permissions().mode();
        assert!(mode & 0o100 != 0, "{name} is not executable, so setup's `install -m 0755` would be needed by hand");
        assert!(
            text.contains(&format!("exec model-gateway shell {client} \"$@\"")),
            "{name} does not hand its own name to `model-gateway shell {client}`"
        );
    }
}

/// Every wrapper runs its client's session with its arguments exactly as it was given them.
#[test]
fn every_launcher_passes_its_arguments_through_unchanged() {
    let dir = stub_dir();
    for (name, client) in WRAPPERS {
        let out = run(name, &dir);
        let printed = String::from_utf8_lossy(&out.stdout).into_owned();
        let got: Vec<&str> = printed.lines().collect();
        let want: Vec<&str> = std::iter::once("shell")
            .chain(std::iter::once(client))
            .chain(ARGS.iter().copied())
            .collect();
        assert_eq!(
            got,
            want,
            "{name}: the gateway was run with {printed:?}, its stderr {:?}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.status.success(), "{name} exited {} instead of the stub's 0", out.status);
    }
    let _ = fs::remove_dir_all(&dir);
}
