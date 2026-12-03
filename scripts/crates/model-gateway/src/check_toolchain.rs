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

use std::path::{Path, PathBuf};

/// The directory of the toolchain whose `bin` the check's `PATH` should start with, when one of `programs` (the
/// names a check runs, as `check_confine::programs` finds them) is reached through a shim or a rustup proxy and the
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
