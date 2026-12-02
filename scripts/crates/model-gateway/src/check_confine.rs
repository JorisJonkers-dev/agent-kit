//! Running a check confined. A check is a command the caller fixed (`cargo check`, `npm test`, `make`), run with
//! `sh -c` in a worktree that a delegate wrote. It therefore runs the delegate's code: a `build.rs`, a procedural
//! macro, a Makefile, a test. Run on the host with the gateway's reach, that code could read `~/.ssh`, the
//! gateway's own state, the keychain, and (when a model is shown the output) hand all of it back. So whenever a
//! check's output goes back to a model, the check runs through `agent-launcher confine` (ADR-0016: Seatbelt on
//! macOS, Landlock on Linux), and runs with no more than this module grants:
//!
//! - **Read and run**: the worktree; the system runtime the launcher always grants (`/usr`, `/bin`, `/System`, ...);
//!   the programs the command names (`--run-from`, which grants each program's own install and no shared prefix);
//!   the rustup home, the Xcode command line tools (a linker), and the caller's registry and git caches of cargo,
//!   read only. A caller adds more with `AGENT_KIT_CHECK_RUN` (programs' install directories) and
//!   `AGENT_KIT_CHECK_READ`, each a `:`-separated list of paths that must exist.
//! - **Write**: the worktree (its `target` directory is inside it) and one private temporary directory, made for
//!   the check and removed after it, which is also its `HOME`, `TMPDIR` and `CARGO_HOME`.
//! - **Network**: none (`--no-network`): no connect, no bind, and on macOS no name lookup either.
//! - **Environment**: `PATH`, locale and terminal variables, and the few this module sets; no token or key of the
//!   gateway's environment is passed on.
//! - **Not reachable**: the rest of `$HOME` (`~/.ssh`, `~/.config`, `~/.cargo/credentials.toml`), the gateway's
//!   state and every run directory (the answer channel is the gateway's to read and write, never the check's), the
//!   repository's own git directory beside the worktree, the login keychain.
//!
//! A machine that cannot hold this (no `agent-launcher`, no Seatbelt, a Landlock kernel older than ABI 4) refuses
//! the check with `inner-check-unconfined` and runs nothing: it never runs it with less.
//!
//! A check whose output is not shown to a model (a plain `check` with no repair or ladder) is run as it always
//! was, on the host, by passing `confine: false`.

use crate::error::GatewayError;
use crate::launchers::DELEGATION_MARK;
use crate::ports::{Files, Process, ProcessCommand, ProcessResult};
use crate::text::join;
use std::collections::{BTreeMap, HashMap};

/// The program that holds the confinement.
pub const LAUNCHER: &str = "agent-launcher";

/// The refusal code of a machine that cannot confine a check.
pub const UNCONFINED: &str = "inner-check-unconfined";

/// Extra directories whose programs the check may run, `:`-separated.
pub const RUN_VARIABLE: &str = "AGENT_KIT_CHECK_RUN";

/// Extra paths the check may read, `:`-separated.
pub const READ_VARIABLE: &str = "AGENT_KIT_CHECK_READ";

/// Where Apple's command line tools (the linker) are, when they are installed.
const DEVELOPER_TOOLS: [&str; 2] = ["/Library/Developer/CommandLineTools", "/Applications/Xcode.app/Contents/Developer"];

/// What one check is run with.
pub struct CheckRun<'a> {
    pub files: &'a dyn Files,
    pub process: &'a dyn Process,
    /// The gateway's environment, which names where the toolchain's homes are.
    pub env: &'a HashMap<String, String>,
    /// The directory the check's private temporary directory is made in.
    pub temp: &'a str,
    pub command: &'a str,
    pub work_dir: &'a str,
    pub timeout_ms: u64,
    /// Whether the check's output goes back to a model (a delegate's inner check, a repair or ladder loop): then it
    /// runs confined. `false` is the plain check of a caller who reads its output alone.
    pub confine: bool,
}

fn unconfined(message: impl Into<String>) -> GatewayError {
    GatewayError::new(UNCONFINED, message.into())
}

/// The check, `sh -c <command>` in the worktree, confined when `run.confine` says its output reaches a model. A
/// check that cannot start is an `Err`; a machine that cannot confine is `inner-check-unconfined`, and nothing ran.
pub fn confined_check(run: &CheckRun) -> Result<ProcessResult, GatewayError> {
    if !run.confine {
        let command = ProcessCommand {
            command: "sh".to_string(),
            args: vec!["-c".to_string(), run.command.to_string()],
            cwd: Some(run.work_dir.to_string()),
            env: BTreeMap::from([(DELEGATION_MARK.to_string(), "1".to_string())]),
            timeout_ms: Some(run.timeout_ms),
            stdin: None,
        };
        return run.process.run(&command).map_err(|message| GatewayError::new("check-cannot-start", message));
    }
    let launcher = launcher(run.process)?;
    let private = run.files.temp_dir(run.temp, "model-gateway-check-").map_err(|error| unconfined(format!("cannot make the check's private directory in {}: {}", run.temp, error.message)))?;
    let result = confined(run, &launcher, &private);
    let _ = run.files.remove(&private);
    result
}

fn launcher(process: &dyn Process) -> Result<String, GatewayError> {
    process.resolve(LAUNCHER).ok_or_else(|| unconfined(format!("{LAUNCHER} is not on PATH, so the check cannot be confined; it is not run unconfined (install the agent-kit tools)")))
}

/// Whether this machine can hold the confinement a check needs, for the worktree: the launcher is there and says
/// it can apply the profile. Asked before a run starts, so a machine that cannot is told before anything is spent.
pub fn probe(process: &dyn Process, work_dir: &str) -> Result<(), GatewayError> {
    let launcher = launcher(process)?;
    let command = ProcessCommand {
        command: launcher,
        args: ["confine", "--check", "--write", work_dir, "--no-network"].iter().map(|word| (*word).to_string()).collect(),
        cwd: Some(work_dir.to_string()),
        env: BTreeMap::new(),
        timeout_ms: Some(30_000),
        stdin: None,
    };
    match process.run(&command) {
        Ok(result) if result.exit_code == 0 => Ok(()),
        Ok(result) => Err(unconfined(format!("this machine cannot confine the check: {}", first_line(&format!("{}{}", result.stderr, result.stdout))))),
        Err(message) => Err(unconfined(format!("cannot start {LAUNCHER} to confine the check: {message}"))),
    }
}

fn first_line(text: &str) -> String {
    text.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or("no reason given").to_string()
}

fn confined(run: &CheckRun, launcher: &str, private: &str) -> Result<ProcessResult, GatewayError> {
    let home = join(&[private, "home"]);
    let tmp = join(&[private, "tmp"]);
    let cargo_home = join(&[private, "cargo-home"]);
    for dir in [&home, &tmp, &cargo_home] {
        run.files.mkdir_all(dir).map_err(|error| unconfined(format!("cannot make {dir}: {}", error.message)))?;
    }
    let mut args = vec!["confine".to_string()];
    let mut grant = |flag: &str, path: &str| args.extend([flag.to_string(), path.to_string()]);
    grant("--write", run.work_dir);
    // A build script, a test and a procedural macro are programs the worktree holds.
    grant("--run", run.work_dir);
    grant("--write", private);
    let user_home = run.env.get("HOME").filter(|home| !home.is_empty());
    let from_home = |name: &str, dir: &str| run.env.get(name).filter(|path| !path.is_empty()).cloned().or_else(|| user_home.map(|home| join(&[home, dir])));
    let rustup_home = from_home("RUSTUP_HOME", ".rustup").filter(|path| is_dir(path));
    if let Some(rustup) = &rustup_home {
        grant("--run", rustup);
    }
    // The registry and git caches of cargo, read only and by name: never the credentials or the config beside them.
    let real_cargo = from_home("CARGO_HOME", ".cargo");
    for cache in ["registry", "git"] {
        let Some(source) = real_cargo.as_deref().map(|cargo| join(&[cargo, cache])).filter(|path| is_dir(path)) else { continue };
        if std::os::unix::fs::symlink(&source, join(&[&cargo_home, cache])).is_ok() {
            grant("--read", &source);
        }
    }
    for tools in DEVELOPER_TOOLS.iter().copied().filter(|path| is_dir(path)) {
        grant("--run", tools);
    }
    for program in programs(run.command, run.process) {
        grant("--run-from", &program);
    }
    for (variable, flag) in [(RUN_VARIABLE, "--run"), (READ_VARIABLE, "--read")] {
        for path in run.env.get(variable).into_iter().flat_map(|paths| paths.split(':')).filter(|path| !path.is_empty()) {
            grant(flag, path);
        }
    }
    let mut env = BTreeMap::from([
        (DELEGATION_MARK.to_string(), "1".to_string()),
        ("HOME".to_string(), home),
        ("TMPDIR".to_string(), tmp),
        ("CARGO_HOME".to_string(), cargo_home),
        ("CARGO_NET_OFFLINE".to_string(), "true".to_string()),
    ]);
    if let Some(rustup) = rustup_home {
        env.insert("RUSTUP_HOME".to_string(), rustup);
    }
    args.push("--no-network".to_string());
    for name in env.keys().filter(|name| !matches!(name.as_str(), "HOME" | "TMPDIR")) {
        args.extend(["--env".to_string(), name.clone()]);
    }
    args.extend(["--".to_string(), "/bin/sh".to_string(), "-c".to_string(), run.command.to_string()]);
    let command = ProcessCommand { command: launcher.to_string(), args, cwd: Some(run.work_dir.to_string()), env, timeout_ms: Some(run.timeout_ms), stdin: None };
    let result = run.process.run(&command).map_err(|message| GatewayError::new("check-cannot-start", message))?;
    // The launcher's own refusal (exit 125, said in its name): nothing started, and nothing ran unconfined.
    if result.exit_code == 125 && result.stderr.starts_with(&format!("{LAUNCHER}:")) {
        return Err(unconfined(format!("the check was not started: {}", first_line(&result.stderr))));
    }
    Ok(result)
}

fn is_dir(path: &str) -> bool {
    std::fs::metadata(path).is_ok_and(|meta| meta.is_dir())
}

/// The programs a command line starts, as far as its words say: the first word of each simple command, when it names
/// an executable file the machine has (a shell builtin, a path in the worktree or an unknown name is left out).
fn programs(command: &str, process: &dyn Process) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for segment in command.split([';', '&', '|', '\n', '(', ')', '`']) {
        let Some(word) = segment.split_whitespace().find(|word| !word.contains('=')) else { continue };
        let word = word.trim_matches(|c| c == '"' || c == '\'');
        let named = !word.is_empty() && word.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-')) && process.resolve(word).is_some();
        let absolute = word.starts_with('/') && std::fs::metadata(word).is_ok_and(|meta| meta.is_file());
        if (named || absolute) && !found.iter().any(|known| known == word) {
            found.push(word.to_string());
        }
    }
    found
}
