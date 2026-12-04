//! What a confined check's `cargo` is. On a machine that keeps its toolchain behind a version manager, the program a
//! check names (`cargo`) is not the toolchain: it is a mise or asdf shim, which runs the manager, which runs a rustup
//! proxy, which runs the real binary in `<rustup home>/toolchains/<name>/bin`. The check is given none of those
//! links (a shim's manager and the proxy's rustup are not in the rustup home), so it would start nothing. Instead
//! the gateway follows the links itself, by name and without running anything (a worktree's `rust-toolchain.toml`
//! is the delegate's, and what it names is only looked up, never run), and puts the toolchain's own `bin` first on
//! the check's `PATH`. That directory is inside the rustup home the check can already run, so no grant is added
//! and neither the manager nor rustup is reachable.
//!
//! The toolchain is the first of: `RUSTUP_TOOLCHAIN` in the gateway's environment, the `channel` of the
//! `rust-toolchain.toml` (or `rust-toolchain`) nearest the worktree, the rustup home's default. One that is not
//! installed leaves `PATH` as it was: the check then says `cargo: command not found`, as it would without a
//! toolchain.
//!
//! A cargo subcommand is the same story one step further out: `cargo llvm-cov` is no program of its own but the
//! program `cargo-llvm-cov`, which cargo looks up on `PATH` — in the caller's cargo bin (`~/.cargo/bin`), or behind
//! a version manager's shim (`~/.local/share/mise/shims/cargo-llvm-cov`), which is a link to the manager itself.
//! The check is given the directory the gateway finds it in, and the install it leads to
//! (`~/.local/share/mise/installs/aqua-taiki-e-cargo-llvm-cov/<version>/cargo-llvm-cov`), looked up by name under
//! the manager's `installs` without running anything, the install first on `PATH` so cargo runs the tool and never
//! the manager.
//!
//! A program the command line names itself and the host keeps behind a shim (`uv`, `jq`, `actionlint`) is the same
//! story without cargo: `shim_installs` follows the shim to the install the manager keeps the tool in, and that
//! install leads the check's `PATH`, ahead of the `shims` directory the manager would have run from.

use std::path::{Path, PathBuf};

/// The directory of the toolchain whose `bin` the check's `PATH` should start with, when one of `programs` (the
/// names a check runs, as `check_confine::walk` finds them) is reached through a shim or a rustup proxy and the
/// toolchain holds a program of that name. `resolved` is where each program's name leads on the gateway's `PATH`.
pub(crate) fn bin_dir(programs: &[(String, String)], rustup_home: &str, cargo_bin: Option<&str>, toolchain: Option<&str>) -> Option<String> {
    let bin = Path::new(rustup_home).join("toolchains").join(installed(rustup_home, toolchain?)?).join("bin");
    programs
        .iter()
        .filter(|(_, resolved)| is_front(resolved, cargo_bin))
        .find(|(name, _)| bin.join(Path::new(name).file_name().unwrap_or_default()).is_file())
        .map(|_| bin.to_string_lossy().into_owned())
}

/// Whether the program at `path` is a version manager's shim, a manager's binary or a rustup proxy, not a tool.
fn is_front(path: &str, cargo_bin: Option<&str>) -> bool {
    let real = std::fs::canonicalize(path).unwrap_or_else(|_| PathBuf::from(path));
    let parent = Path::new(path).parent().unwrap_or(Path::new("/"));
    let named = real.file_name().is_some_and(|name| ["mise", "asdf", "rtx", "rustup"].iter().any(|front| name == *front));
    named || parent.file_name().is_some_and(|name| name == "shims") || cargo_bin.is_some_and(|bin| parent == Path::new(bin))
}

/// The directories a check's `PATH` needs for the cargo subcommands it runs, and that it is granted run: for each
/// `(name, at)` — a name cargo looks for (`cargo-llvm-cov`) and where the gateway's `PATH` finds it — the install it
/// is run from (see `install_of`), and then the directory it was found in (cargo's `bin`, a version manager's
/// `shims`). The install leads the shims, so cargo runs the tool and not the manager; a directory appears once.
pub(crate) fn subcommand_dirs(found: &[(String, String)]) -> Vec<String> {
    let mut dirs: Vec<String> = Vec::new();
    for (name, at) in found {
        let mut wanted: Vec<String> = install_of(at, name).into_iter().collect();
        wanted.extend(Path::new(at).parent().map(|dir| dir.to_string_lossy().into_owned()));
        for dir in wanted {
            if !dirs.contains(&dir) {
                dirs.push(dir);
            }
        }
    }
    dirs
}

/// The install directories the programs a command line names (`uv`, `jq`, `actionlint`) are run from: for each
/// `(name, at)` — a name and where the gateway's `PATH` finds it — the version directory a version manager keeps
/// the tool in (`~/.local/share/mise/installs/aqua-astral-sh-uv/<version>`, see `version_holding`), and nothing for
/// a program that is no shim's. Unlike `subcommand_dirs` the directory the program was found in is not among them:
/// that directory is the `shims` one, which is a set of links to the manager, so granting it would let the check run
/// the manager; the install the shims lead to is granted instead, and leads the check's `PATH`.
pub(crate) fn shim_installs(found: &[(String, String)]) -> Vec<String> {
    let mut dirs: Vec<String> = Vec::new();
    for (name, at) in found {
        let Some(dir) = installs_dir(at).and_then(|installs| version_holding(&installs, name)) else { continue };
        let dir = dir.to_string_lossy().into_owned();
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    dirs
}

/// The install directory the program at `at`, named `name`, is run from: the directory of the real file it names,
/// when that file is named after it (cargo's own `bin`), else the version directory a version manager keeps it in
/// (`~/.local/share/mise/installs/aqua-taiki-e-cargo-llvm-cov/1.2.3/cargo-llvm-cov`). A mise shim is a link to the
/// manager itself, so the name is looked up under the manager's `installs` without running anything; none when
/// neither holds it.
fn install_of(at: &str, name: &str) -> Option<String> {
    let real = std::fs::canonicalize(at).ok()?;
    if real.file_name()? == name {
        return real.parent().map(|dir| dir.to_string_lossy().into_owned());
    }
    version_holding(&installs_dir(at)?, name).map(|dir| dir.to_string_lossy().into_owned())
}

/// The `installs` directory of the version manager whose `shims` hold `at`, and none for a program elsewhere.
fn installs_dir(at: &str) -> Option<PathBuf> {
    let shims = Path::new(at).parent()?;
    if shims.file_name()? != "shims" {
        return None;
    }
    Some(shims.parent()?.join("installs"))
}

/// The directory under `installs` that holds `name`: the newest of the versions that does (by name), either where
/// the aqua backend lays it (`<installs>/<tool>/<version>/<name>`) or in a `bin` beside it.
fn version_holding(installs: &Path, name: &str) -> Option<PathBuf> {
    let mut tools: Vec<PathBuf> = std::fs::read_dir(installs).ok()?.filter_map(|entry| Some(entry.ok()?.path())).collect();
    tools.sort();
    tools.into_iter().find_map(|tool| {
        let mut versions: Vec<PathBuf> = std::fs::read_dir(&tool).ok()?.filter_map(|entry| Some(entry.ok()?.path())).collect();
        versions.sort();
        versions.into_iter().rev().find_map(|version| held_in(&version, name))
    })
}

/// `version` when it holds `name` itself, else its `bin` when that does.
fn held_in(version: &Path, name: &str) -> Option<PathBuf> {
    if version.join(name).is_file() {
        return Some(version.to_path_buf());
    }
    let bin = version.join("bin");
    bin.join(name).is_file().then_some(bin)
}

/// The toolchain a check in `work_dir` is to use, as a name or a channel: what the environment, the nearest
/// `rust-toolchain(.toml)` or the rustup home's settings say first.
pub(crate) fn wanted(env_toolchain: Option<&str>, work_dir: &str, rustup_home: &str) -> Option<String> {
    let from_env = env_toolchain.filter(|name| !name.is_empty()).map(str::to_string);
    let from_files = || {
        Path::new(work_dir).ancestors().find_map(|dir| ["rust-toolchain.toml", "rust-toolchain"].iter().find_map(|file| channel_of(&std::fs::read_to_string(dir.join(file)).ok()?)))
    };
    let from_settings = || {
        let settings = std::fs::read_to_string(Path::new(rustup_home).join("settings.toml")).ok()?;
        settings.lines().find_map(|line| value_of(line, "default_toolchain"))
    };
    from_env.or_else(from_files).or_else(from_settings)
}

/// The value of `key = "value"` on one line.
fn value_of(line: &str, key: &str) -> Option<String> {
    let (name, value) = line.split_once('=')?;
    (name.trim() == key).then(|| value.trim().trim_matches(['"', '\'']).to_string()).filter(|value| !value.is_empty())
}

/// The channel a `rust-toolchain.toml` names (`channel = "1.100.0"`), or the whole of a legacy `rust-toolchain` file
/// (a bare channel on a line).
fn channel_of(text: &str) -> Option<String> {
    text.lines().find_map(|line| value_of(line, "channel")).or_else(|| {
        let line = text.lines().map(str::trim).find(|line| !line.is_empty() && !line.starts_with('#'))?;
        (!line.contains(['=', '[', ' '])).then(|| line.to_string())
    })
}

/// The directory name under `<rustup home>/toolchains` that `wanted` (a full name, or a channel such as `stable` or
/// `1.100.0` that a host triple follows) is installed as.
fn installed(rustup_home: &str, wanted: &str) -> Option<String> {
    let mut names: Vec<String> = std::fs::read_dir(Path::new(rustup_home).join("toolchains")).ok()?.filter_map(|entry| Some(entry.ok()?.file_name().to_string_lossy().into_owned())).collect();
    names.sort();
    names.into_iter().find(|name| name == wanted || name.starts_with(&format!("{wanted}-")))
}
