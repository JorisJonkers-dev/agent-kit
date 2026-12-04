//! Running a check confined. A check is a command the caller fixed (`cargo check`, `npm test`, `make`), run with
//! `sh -c` in a worktree that a delegate wrote. It therefore runs the delegate's code: a `build.rs`, a procedural
//! macro, a Makefile, a test. Run on the host with the gateway's reach, that code could read `~/.ssh`, the
//! gateway's own state, the keychain, and (when a model is shown the output) hand all of it back. So whenever a
//! check's output goes back to a model, the check runs through `agent-launcher confine` (ADR-0016: Seatbelt on
//! macOS, Landlock on Linux), and runs with no more than this module grants:
//!
//! - **Read and run**: the worktree; the system runtime the launcher always grants (`/usr`, `/bin`, `/System`, ...);
//!   the programs the command names, looked through `env X=1 prog`, `exec`, `command` and `sh -c '...'` to the
//!   real program (`--run-from`, which grants each program's own install and no shared prefix: a program in
//!   `~/.local/bin`, `~/bin` or `$HOME` is the file alone, because the launcher is told the real home with
//!   `--home` while the check itself gets a private one);
//!   the rustup home, the Xcode command line tools (a linker), and the caller's registry and git caches of cargo,
//!   read only. A program behind a version manager's shim is run from the install the shim leads to (`uv`, `jq`,
//!   `actionlint`: that install leads the check's `PATH`, and the shims directory is not granted), and one behind a
//!   rustup proxy as the toolchain's own binary (`check_toolchain`: its `bin` leads the check's `PATH`, inside the
//!   rustup home); a cargo subcommand the command line runs (`cargo llvm-cov` is the program `cargo-llvm-cov`) is
//!   run from where the gateway's `PATH` finds it (a version manager's shims, the caller's cargo `bin`) and from
//!   the install that leads to, both granted run and leading the check's `PATH`; and the caller's cargo
//!   configuration is copied into the check's `CARGO_HOME` (lines that set a `token` left out, never
//!   `credentials.toml`) so a source replacement finds its cached index offline.
//!   A caller adds more with `AGENT_KIT_CHECK_RUN` (programs' install directories) and
//!   `AGENT_KIT_CHECK_READ`, each a `:`-separated list of paths that must exist.
//! - **Write**: the worktree (a `target` directory of its own included), one private temporary directory, made for
//!   the check and removed after it, which is also its `HOME`, `TMPDIR` and `CARGO_HOME`, and the reusable
//!   `<state>/check-target` that every confined check builds in (`CARGO_TARGET_DIR`), so a check does not rebuild
//!   what the last one built. The private directory and the check target are granted `--run` as well as `--write`:
//!   a check writes a program into one of them and runs it (`cargo test` runs the test binaries it built in the
//!   target). The worktree's `.git` pointer file is not writable by the check on macOS (`--deny-write`, a Seatbelt
//!   denial); Landlock cannot carve one file out of a directory grant, so on Linux the pointer is read before the
//!   check and, if the check changed, replaced or removed it, put back after, and the check's output says so.
//! - **Network**: none (`--no-network`): no TCP connect or bind, no UDP (DNS included), no connect to a pathname Unix
//!   socket (the Docker socket, the SSH agent, D-Bus, launchd) and no signal to another process. A check may signal
//!   every process it started, at any depth (`--signal-group`: a shell that stops what it started as a group, and
//!   the gateway's own tests, which start their client in a process group of its own and signal that group), and
//!   nothing else: the gateway starts the check in a group of its own, and a Seatbelt rule that matched the group
//!   alone refused exactly those children. On Linux the launcher holds the network limits only on a kernel whose
//!   Landlock ABI limits all four (ABI 10, Linux 6.12) and refuses below it; on macOS the Seatbelt profile denies
//!   each.
//! - **Environment**: `PATH`, locale and terminal variables, and the few this module sets; no token or key of the
//!   gateway's environment is passed on.
//! - **Not reachable**: the rest of `$HOME` (`~/.ssh`, `~/.config`, `~/.cargo/credentials.toml`), the gateway's
//!   state beyond `<state>/check-target` (the ledger, the workflow file, the run index) and every run directory (the
//!   answer channel is the gateway's to read and write, never the check's), the repository's own git directory beside
//!   the worktree, the login keychain.
//!
//! A machine that cannot hold this (no `agent-launcher`, no Seatbelt, a Landlock kernel older than ABI 10) refuses
//! the check with `inner-check-unconfined` and runs nothing: it never runs it with less. The refusal is the launcher's
//! own `confine --check` of the exact grants, asked before the check starts (never a guess from the check's own exit
//! code and output, which the check could forge); what the launcher then says when the check runs is the check's.
//!
//! A check whose output is not shown to a model (a plain `check` with no repair or ladder) is run as it always
//! was, on the host, by passing `confine: false`.

use crate::check_toolchain;
use crate::error::GatewayError;
use crate::launchers::DELEGATION_MARK;
use crate::ports::{FileKind, Files, Process, ProcessCommand, ProcessResult};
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

/// Whether this machine can hold the confinement a check needs: the launcher is there and says it can apply a
/// profile of its kind (no network, one writable directory). Asked before anything of a run is taken, so a machine
/// that cannot is told before a reservation, a workflow or a worktree is spent on it. `scratch` is any directory
/// that exists; it is only named, nothing runs.
pub fn probe(process: &dyn Process, scratch: &str) -> Result<(), GatewayError> {
    let launcher = launcher(process)?;
    let args: Vec<String> = ["confine", "--check", "--write", scratch, "--no-network"].iter().map(|word| (*word).to_string()).collect();
    verify(process, &launcher, args, scratch, BTreeMap::new())
}

/// Whether this machine can hold the confinement of this very check: the launcher's `confine --check` of every
/// grant the check would get (the worktree, the toolchain, each program its command names), so a grant that cannot
/// be made is a refusal now and not a failure on the delegate's first request.
pub fn probe_check(run: &CheckRun) -> Result<(), GatewayError> {
    let launcher = launcher(run.process)?;
    let private = run.files.temp_dir(run.temp, "model-gateway-check-").map_err(|error| unconfined(format!("cannot make the check's private directory in {}: {}", run.temp, error.message)))?;
    let outcome = plan(run, &private, &DEVELOPER_TOOLS, cfg!(target_os = "macos")).and_then(|plan| verify(run.process, &launcher, plan.arguments(true), run.work_dir, plan.env));
    let _ = run.files.remove(&private);
    outcome
}

/// Runs the launcher's `confine --check` with `args` (which name `--check`) and turns anything but success into
/// `inner-check-unconfined`.
fn verify(process: &dyn Process, launcher: &str, args: Vec<String>, work_dir: &str, env: BTreeMap<String, String>) -> Result<(), GatewayError> {
    let command = ProcessCommand { command: launcher.to_string(), args, cwd: Some(work_dir.to_string()), env, timeout_ms: Some(30_000), stdin: None };
    match process.run(&command) {
        Ok(result) if result.exit_code == 0 => Ok(()),
        Ok(result) => Err(unconfined(format!("this machine cannot confine the check: {}", first_line(&format!("{}{}", result.stderr, result.stdout))))),
        Err(message) => Err(unconfined(format!("cannot start {LAUNCHER} to confine the check: {message}"))),
    }
}

fn first_line(text: &str) -> String {
    text.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or("no reason given").to_string()
}

/// What the launcher is given for one check: its grants and the environment it starts with.
#[derive(Debug)]
pub(crate) struct Plan {
    pub(crate) grants: Vec<String>,
    pub(crate) env: BTreeMap<String, String>,
    command: String,
}

impl Plan {
    /// The launcher's arguments: `confine`, then (for `--check`) that flag, the grants, and (to run) the command.
    fn arguments(&self, check: bool) -> Vec<String> {
        let mut args = vec!["confine".to_string()];
        if check {
            args.push("--check".to_string());
        }
        args.extend(self.grants.iter().cloned());
        if !check {
            args.extend(["--".to_string(), "/bin/sh".to_string(), "-c".to_string(), self.command.clone()]);
        }
        args
    }
}

/// The reusable build directory of a confined check (`<state>/check-target`), made here if it is not there: every
/// check builds in it, so a dependency is built once and not once per run. `None` on a machine whose state directory
/// cannot be named (it has no `HOME`), where the check keeps to its worktree's `target` as it did before.
fn check_target(run: &CheckRun) -> Result<Option<String>, GatewayError> {
    let Ok(target) = crate::locations::check_target_dir(run.env) else {
        return Ok(None);
    };
    run.files.mkdir_all(&target).map_err(|error| unconfined(format!("cannot make {target}: {}", error.message)))?;
    Ok(Some(target))
}

/// What a check is given: the launcher's grants and the environment, for the check in `run` with `private` as its
/// own directory. `tools` are the directories of a linker and the like (read and run when they are there), and
/// `deny_pointer` is whether the launcher can deny one file of a writable directory (it can on macOS only).
pub(crate) fn plan(run: &CheckRun, private: &str, tools: &[&str], deny_pointer: bool) -> Result<Plan, GatewayError> {
    let home = join(&[private, "home"]);
    let tmp = join(&[private, "tmp"]);
    let cargo_home = join(&[private, "cargo-home"]);
    for dir in [&home, &tmp, &cargo_home] {
        run.files.mkdir_all(dir).map_err(|error| unconfined(format!("cannot make {dir}: {}", error.message)))?;
    }
    let mut args: Vec<String> = Vec::new();
    let mut grant = |flag: &str, path: &str| args.extend([flag.to_string(), path.to_string()]);
    grant("--write", run.work_dir);
    // A build script, a test and a procedural macro are programs the worktree holds.
    grant("--run", run.work_dir);
    grant("--write", private);
    // A program the check writes into its own directory (a script in `TMPDIR`, a build script in `CARGO_HOME`) and
    // then runs.
    grant("--run", private);
    // Where every confined check builds, so a dependency is built once and not once per run. It is granted `--run`
    // as well as `--write`: a check runs what it built there (`cargo test` runs the test binaries it made).
    let target = check_target(run)?;
    if let Some(target) = &target {
        grant("--write", target);
        grant("--run", target);
    }
    // The worktree's `.git` pointer is the gateway's, not the check's: where the launcher can deny it, it does.
    let pointer = join(&[run.work_dir, ".git"]);
    if deny_pointer && run.files.kind(&pointer).is_ok_and(|kind| kind == FileKind::File) {
        grant("--deny-write", &pointer);
    }
    let user_home = run.env.get("HOME").filter(|home| !home.is_empty());
    // The check's own HOME is the private directory, so the launcher is told the real one: it is what a program's
    // grant is narrowed against (never `~/.local`, `~/bin` or `$HOME` whole).
    if let Some(real) = user_home {
        grant("--home", real);
    }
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
    // The caller's cargo configuration (`config.toml`, and `config` without the extension), so a source replacement
    // and its registry's cached index are found: copied without a line that sets a `token`, never `credentials.toml`.
    for name in ["config.toml", "config"] {
        let Some(text) = real_cargo.as_deref().and_then(|cargo| std::fs::read_to_string(join(&[cargo, name])).ok()) else { continue };
        let kept: Vec<&str> = text.lines().filter(|line| line.split_once('=').is_none_or(|(key, _)| key.trim() != "token")).collect();
        std::fs::write(join(&[&cargo_home, name]), kept.join("\n") + "\n").map_err(|error| unconfined(format!("cannot copy cargo's {name} into {cargo_home}: {error}")))?;
    }
    for tools in tools.iter().copied().filter(|path| is_dir(path)) {
        grant("--run", tools);
    }
    let (named, subcommands) = walk(run.command, run.process);
    // Where the gateway's PATH finds each program the command names, and each program a cargo subcommand names.
    let programs: Vec<(String, String)> = named.iter().filter_map(|name| Some((name.clone(), if name.starts_with('/') { name.clone() } else { run.process.resolve(name)? }))).collect();
    let found: Vec<(String, String)> = subcommands.into_iter().filter_map(|name| run.process.resolve(&name).map(|at| (name, at))).collect();
    // The directories that lead the check's PATH, in order.
    let mut lead: Vec<String> = Vec::new();
    // A program reached through a shim or a rustup proxy is run as the toolchain's own binary (see `check_toolchain`):
    // its `bin` leads the check's PATH, inside the rustup home granted above, so neither the manager nor rustup is.
    if let Some(rustup) = &rustup_home {
        let cargo_bin = real_cargo.as_deref().map(|cargo| join(&[cargo, "bin"]));
        let wanted = check_toolchain::wanted(run.env.get("RUSTUP_TOOLCHAIN").map(String::as_str), run.work_dir, rustup);
        if let Some(bin) = check_toolchain::bin_dir(&programs, rustup, cargo_bin.as_deref(), wanted.as_deref()) {
            lead.push(bin);
        }
    }
    // A program the command line names behind a version manager's shim (`uv`, `jq`, `actionlint`) is run from the
    // install the shim leads to (see `check_toolchain`): that directory leads the check's PATH and is granted run,
    // and the `shims` directory is not, since the shim resolves to the manager and not to the tool. A cargo
    // subcommand (`cargo llvm-cov`) is the same story one step out: its program (`cargo-llvm-cov`) is looked up by
    // cargo and no word of the command line names it, so the directory the gateway finds it in (a version manager's
    // shims, cargo's own bin) leads the check's PATH and is granted run, and so is the install it leads to, which
    // leads the shims. In both, the directory is granted and not the shim itself: a grant is the path it resolves
    // to, and a shim resolves to the manager.
    for dir in check_toolchain::shim_installs(&programs).into_iter().chain(check_toolchain::subcommand_dirs(&found)) {
        lead.push(dir.clone());
        grant("--run", &dir);
    }
    let mut path = run.env.get("PATH").cloned().unwrap_or_default();
    for dir in lead.into_iter().rev() {
        path = if path.is_empty() { dir } else { format!("{dir}:{path}") };
    }
    for program in &named {
        grant("--run-from", program);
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
    if !path.is_empty() {
        env.insert("PATH".to_string(), path);
    }
    if let Some(rustup) = rustup_home {
        env.insert("RUSTUP_HOME".to_string(), rustup);
    }
    if let Some(target) = target {
        env.insert("CARGO_TARGET_DIR".to_string(), target);
    }
    args.push("--no-network".to_string());
    // A check may stop what it started: as a group (`kill -TERM 0`) and, since the crate's own tests start a client
    // in a group of its own, as the descendants it started at any depth. Nothing outside the check is a descendant.
    args.push("--signal-group".to_string());
    for name in env.keys().filter(|name| !matches!(name.as_str(), "HOME" | "TMPDIR" | "PATH")) {
        args.extend(["--env".to_string(), name.clone()]);
    }
    Ok(Plan { grants: args, env, command: run.command.to_string() })
}

/// The worktree's `.git` pointer as it was before the check, to be put back if the check changed it.
struct Pointer {
    path: String,
    content: Option<String>,
}

impl Pointer {
    /// The pointer of a linked worktree (a regular file); a `.git` that is a directory or is not there is not guarded.
    fn take(files: &dyn Files, work_dir: &str) -> Pointer {
        let path = join(&[work_dir, ".git"]);
        let content = match files.kind(&path) {
            Ok(FileKind::File) => files.read_text(&path).ok(),
            _ => None,
        };
        Pointer { path, content }
    }

    /// Puts the pointer back when the check changed, replaced or removed it, and says so.
    fn restore(&self, files: &dyn Files) -> Option<String> {
        let content = self.content.as_deref()?;
        if files.kind(&self.path) == Ok(FileKind::File) && files.read_text(&self.path).as_deref() == Ok(content) {
            return None;
        }
        let put_back = files.remove(&self.path).and_then(|()| files.write_text(&self.path, content));
        Some(match put_back {
            Ok(()) => "inner check: the check changed the worktree's .git pointer; it was put back".to_string(),
            Err(error) => format!("inner check: the check changed the worktree's .git pointer and it could NOT be put back: {}", error.message),
        })
    }
}

fn confined(run: &CheckRun, launcher: &str, private: &str) -> Result<ProcessResult, GatewayError> {
    let plan = plan(run, private, &DEVELOPER_TOOLS, cfg!(target_os = "macos"))?;
    // The launcher's own word on these exact grants, before the check starts: a refusal is then the launcher's and
    // not something the check could have printed. What the launcher says once the check runs is the check's output.
    verify(run.process, launcher, plan.arguments(true), run.work_dir, plan.env.clone())?;
    let pointer = Pointer::take(run.files, run.work_dir);
    let command = ProcessCommand { command: launcher.to_string(), args: plan.arguments(false), cwd: Some(run.work_dir.to_string()), env: plan.env, timeout_ms: Some(run.timeout_ms), stdin: None };
    let mut result = run.process.run(&command).map_err(|message| GatewayError::new("check-cannot-start", message))?;
    if let Some(note) = pointer.restore(run.files) {
        result.stderr = format!("{}\n{note}\n", result.stderr.trim_end());
    }
    Ok(result)
}

fn is_dir(path: &str) -> bool {
    std::fs::metadata(path).is_ok_and(|meta| meta.is_dir())
}

/// The programs a command line starts and the cargo subcommands it runs, as far as its words say: the first word of
/// each simple command, looking through assignments (`X=1 cargo`), `env X=1 cargo`, `exec`, `command`, `nohup` and
/// `time`, and into the script of `sh -c '...'` (also `bash`, `dash`, `zsh`, `ksh`), when it names an executable
/// file the machine has (a shell builtin, a path in the worktree or an unknown name is left out). A `cargo llvm-cov`
/// names no program of its own: cargo looks the program `cargo-llvm-cov` up on `PATH`, and that is what the second
/// list holds (a builtin such as `cargo test` names none; whether there is a `cargo-<word>` is settled by `resolve`).
pub(crate) fn walk(command: &str, process: &dyn Process) -> (Vec<String>, Vec<String>) {
    let mut found: Vec<String> = Vec::new();
    let mut subcommands: Vec<String> = Vec::new();
    collect(command, process, &mut found, &mut subcommands, 0);
    (found, subcommands)
}

/// How deep `sh -c` inside `sh -c` is followed.
const SHELL_DEPTH: u8 = 3;

fn collect(command: &str, process: &dyn Process, found: &mut Vec<String>, subcommands: &mut Vec<String>, depth: u8) {
    for words in simple_commands(command) {
        let mut rest: &[String] = &words;
        loop {
            while rest.first().is_some_and(|word| is_assignment(word)) {
                rest = &rest[1..];
            }
            let Some(first) = rest.first() else { break };
            match first.rsplit('/').next().unwrap_or(first) {
                "env" | "command" | "exec" | "nohup" | "time" => {
                    add(first, process, found);
                    rest = &rest[1..];
                    while rest.first().is_some_and(|word| word.starts_with('-') || is_assignment(word)) {
                        rest = &rest[1..];
                    }
                }
                "sh" | "bash" | "dash" | "zsh" | "ksh" => {
                    add(first, process, found);
                    let flag = rest.iter().position(|word| word.starts_with('-') && !word.starts_with("--") && word.contains('c'));
                    if let (Some(at), true) = (flag, depth < SHELL_DEPTH) {
                        if let Some(script) = rest.get(at + 1) {
                            collect(script, process, found, subcommands, depth + 1);
                        }
                    }
                    break;
                }
                _ => {
                    add(first, process, found);
                    // `cargo llvm-cov` runs no program called `llvm-cov`: cargo looks up `cargo-llvm-cov` on PATH.
                    if first.rsplit('/').next() == Some("cargo") {
                        if let Some(word) = rest[1..].iter().find(|word| !word.starts_with('-') && !word.starts_with('+')) {
                            let subcommand = format!("cargo-{word}");
                            if !subcommands.contains(&subcommand) {
                                subcommands.push(subcommand);
                            }
                        }
                    }
                    break;
                }
            }
        }
    }
}

/// Adds `word` to `found` when it names an executable file the machine has.
fn add(word: &str, process: &dyn Process, found: &mut Vec<String>) {
    let named = !word.is_empty() && word.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-')) && process.resolve(word).is_some();
    let absolute = word.starts_with('/') && std::fs::metadata(word).is_ok_and(|meta| meta.is_file());
    if (named || absolute) && !found.iter().any(|known| known == word) {
        found.push(word.to_string());
    }
}

/// `NAME=value`: a variable set for the command that follows.
fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| !name.is_empty() && !name.starts_with(|c: char| c.is_ascii_digit()) && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
}

/// The simple commands of a command line, each as its words with the quotes taken off: the line is cut at `;`, `&`,
/// `|`, a newline, a parenthesis and a backquote outside quotes, and a quoted string stays one word.
fn simple_commands(line: &str) -> Vec<Vec<String>> {
    let mut commands: Vec<Vec<String>> = Vec::new();
    let mut words: Vec<String> = Vec::new();
    let mut word = String::new();
    let mut open = false;
    let mut quote: Option<char> = None;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some('"'), '\\') => word.extend(chars.next()),
            (Some(_), c) => word.push(c),
            (None, '\'' | '"') => {
                quote = Some(c);
                open = true;
            }
            (None, '\\') => {
                word.extend(chars.next());
                open = true;
            }
            (None, ';' | '&' | '|' | '\n' | '(' | ')' | '`') => {
                if open {
                    words.push(std::mem::take(&mut word));
                    open = false;
                }
                if !words.is_empty() {
                    commands.push(std::mem::take(&mut words));
                }
            }
            (None, c) if c.is_whitespace() => {
                if open {
                    words.push(std::mem::take(&mut word));
                    open = false;
                }
            }
            (None, c) => {
                word.push(c);
                open = true;
            }
        }
    }
    if open {
        words.push(word);
    }
    if !words.is_empty() {
        commands.push(words);
    }
    commands
}
