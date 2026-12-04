//! The confined check with no real launcher: the grants it asks the launcher for, and what it does around the
//! launcher (a refusal, a launcher that cannot start, the worktree's `.git` pointer). These run on every machine,
//! whether or not it can confine.

use super::write_run::RefusingFiles;
use crate::adapters::fs::SystemFiles;
use crate::check_confine::{confined_check, plan, walk, CheckRun, UNCONFINED};
use crate::ports::{Process, ProcessCommand, ProcessResult};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;

/// The programs a command line starts, as the gateway finds them (see `check_confine::walk`).
fn programs(command: &str, process: &dyn Process) -> Vec<String> {
    walk(command, process).0
}

/// The cargo subcommands a command line runs, as the programs cargo looks them up.
fn subcommands(command: &str, process: &dyn Process) -> Vec<String> {
    walk(command, process).1
}

type Behaviour = Box<dyn Fn(&ProcessCommand) -> Result<ProcessResult, String> + Send + Sync>;

/// A process runner that says what the test chooses to every command, and keeps them.
struct Scripted {
    launcher: bool,
    behaviour: Behaviour,
    seen: Mutex<Vec<ProcessCommand>>,
}

impl Scripted {
    fn new(launcher: bool, behaviour: impl Fn(&ProcessCommand) -> Result<ProcessResult, String> + Send + Sync + 'static) -> Scripted {
        Scripted { launcher, behaviour: Box::new(behaviour), seen: Mutex::new(Vec::new()) }
    }

    fn passing() -> Scripted {
        Scripted::new(true, |_| Ok(done(0)))
    }
}

fn done(exit_code: i32) -> ProcessResult {
    ProcessResult { stdout: "out\n".to_string(), stderr: "err\n".to_string(), exit_code, timed_out: false }
}

impl Process for Scripted {
    fn resolve(&self, binary: &str) -> Option<String> {
        match binary {
            "agent-launcher" => self.launcher.then(|| "/fake/agent-launcher".to_string()),
            "cargo" | "sh" => Some(format!("/fake/{binary}")),
            _ => None,
        }
    }
    fn exec(&self, _command: &str, _args: &[&str], _timeout_ms: Option<u64>) -> Result<ProcessResult, String> {
        Err("no exec here".to_string())
    }
    fn run(&self, command: &ProcessCommand) -> Result<ProcessResult, String> {
        self.seen.lock().expect("the commands").push(command.clone());
        (self.behaviour)(command)
    }
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("check-plan-{name}-{}-{}", std::process::id(), crate::commands::random_suffix()));
    std::fs::create_dir_all(&dir).expect("a scratch directory");
    std::fs::canonicalize(dir).expect("its real path")
}

fn text(path: &std::path::Path) -> String {
    path.to_string_lossy().into_owned()
}

fn holds(grants: &[String], flag: &str, path: &str) -> bool {
    grants.windows(2).any(|pair| pair[0] == flag && pair[1] == path)
}

#[test]
fn the_grants_are_the_worktree_the_toolchain_the_programs_and_what_the_caller_added() {
    let root = scratch("grants");
    let work = root.join("work");
    let home = root.join("home");
    let tools = root.join("tools");
    for dir in [&work, &tools, &home.join(".rustup"), &home.join(".cargo/registry"), &home.join(".cargo/git")] {
        std::fs::create_dir_all(dir).expect("a directory");
    }
    std::fs::write(work.join(".git"), "gitdir: /real/.git/worktrees/w\n").expect("a pointer");
    let private = root.join("private");
    std::fs::create_dir_all(&private).expect("the private directory");
    let env = HashMap::from([
        ("HOME".to_string(), text(&home)),
        ("XDG_STATE_HOME".to_string(), text(&root.join("state"))),
        (crate::check_confine::RUN_VARIABLE.to_string(), "/opt/a::/opt/b".to_string()),
        (crate::check_confine::READ_VARIABLE.to_string(), "/opt/c".to_string()),
    ]);
    let files = SystemFiles { cwd: "/".to_string() };
    let process = Scripted::passing();
    let run = CheckRun { files: &files, process: &process, env: &env, temp: &text(&root), command: "cargo test", work_dir: &text(&work), timeout_ms: 1_000, confine: true };

    let planned = plan(&run, &text(&private), &[&text(&tools), "/no/such/tools"], true).expect("a plan");

    let pointer = text(&work.join(".git"));
    let target = text(&root.join("state/agent-kit/model-gateway/check-target"));
    for (flag, path) in [
        ("--write", text(&work)),
        ("--run", text(&work)),
        ("--write", text(&private)),
        // The check may run a program it wrote into its own directory.
        ("--run", text(&private)),
        // Every confined check builds in the gateway's own target directory, kept between checks, and runs what it
        // built there.
        ("--write", target.clone()),
        ("--run", target.clone()),
        ("--env", "CARGO_TARGET_DIR".to_string()),
        ("--deny-write", pointer),
        ("--home", text(&home)),
        ("--run", text(&home.join(".rustup"))),
        ("--read", text(&home.join(".cargo/registry"))),
        ("--read", text(&home.join(".cargo/git"))),
        ("--run", text(&tools)),
        ("--run-from", "cargo".to_string()),
        ("--run", "/opt/a".to_string()),
        ("--run", "/opt/b".to_string()),
        ("--read", "/opt/c".to_string()),
    ] {
        assert!(holds(&planned.grants, flag, &path), "{flag} {path} is not granted: {:?}", planned.grants);
    }
    assert!(!planned.grants.iter().any(|grant| grant == "/no/such/tools" || grant.is_empty()), "{:?}", planned.grants);
    assert!(planned.grants.contains(&"--no-network".to_string()));
    // The check may stop what it started as a group, and only that group.
    assert!(planned.grants.contains(&"--signal-group".to_string()), "{:?}", planned.grants);
    assert_eq!(planned.env.get("RUSTUP_HOME"), Some(&text(&home.join(".rustup"))));
    assert_eq!(planned.env.get("CARGO_NET_OFFLINE").map(String::as_str), Some("true"));
    assert_eq!(planned.env.get("CARGO_TARGET_DIR"), Some(&target), "{:?}", planned.env);
    assert!(std::path::Path::new(&target).is_dir(), "the target directory is made before the check runs");
    // The caches are linked into the check's own cargo home, so cargo finds them there.
    let linked = std::fs::read_link(private.join("cargo-home/registry")).expect("a link to the registry");
    assert_eq!(linked, home.join(".cargo/registry"));

    // Where the launcher cannot deny a file, the pointer is not named; with no home, nothing of one is granted.
    let bare = HashMap::new();
    let run = CheckRun { env: &bare, ..run };
    let planned = plan(&run, &text(&private), &[], false).expect("a plan");
    assert!(!planned.grants.iter().any(|grant| grant == "--deny-write" || grant == "--home" || grant == "--read"), "{:?}", planned.grants);
    assert!(!planned.env.contains_key("RUSTUP_HOME"), "{:?}", planned.env);
    // No HOME, so no state directory to name: the check gets no target directory of its own, and keeps to its
    // worktree's `target`.
    assert!(!planned.env.contains_key("CARGO_TARGET_DIR"), "{:?}", planned.env);
    assert!(!planned.grants.iter().any(|grant| grant.contains("check-target")), "{:?}", planned.grants);
    assert!(planned.grants.contains(&"--signal-group".to_string()), "{:?}", planned.grants);
}

#[test]
fn a_toolchain_or_cache_named_by_the_environment_is_used_only_where_it_is() {
    let root = scratch("named");
    let work = root.join("work");
    let rustup = root.join("rustup");
    let cargo = root.join("cargo");
    for dir in [&work, &rustup, &cargo.join("git")] {
        std::fs::create_dir_all(dir).expect("a directory");
    }
    let private = root.join("private");
    std::fs::create_dir_all(&private).expect("the private directory");
    let env = HashMap::from([("RUSTUP_HOME".to_string(), text(&rustup)), ("CARGO_HOME".to_string(), text(&cargo))]);
    let files = SystemFiles { cwd: "/".to_string() };
    let process = Scripted::passing();
    let run = CheckRun { files: &files, process: &process, env: &env, temp: &text(&root), command: "true", work_dir: &text(&work), timeout_ms: 1_000, confine: true };

    let planned = plan(&run, &text(&private), &[], false).expect("a plan");

    assert!(holds(&planned.grants, "--run", &text(&rustup)), "{:?}", planned.grants);
    // Only the cache that is there is granted, and a cache that is already linked is not an error.
    assert!(holds(&planned.grants, "--read", &text(&cargo.join("git"))) && !holds(&planned.grants, "--read", &text(&cargo.join("registry"))), "{:?}", planned.grants);
    let second = plan(&run, &text(&private), &[], false).expect("a second plan");
    assert!(!holds(&second.grants, "--read", &text(&cargo.join("git"))), "the link is there already: {:?}", second.grants);
}

fn confined(process: &Scripted, files: &dyn crate::ports::Files, work: &std::path::Path) -> Result<ProcessResult, crate::error::GatewayError> {
    let env = HashMap::new();
    let temp = text(&std::env::temp_dir());
    confined_check(&CheckRun { files, process, env: &env, temp: &temp, command: "make test", work_dir: &text(work), timeout_ms: 1_000, confine: true })
}

/// A launcher that confines nothing: it passes its check, and then does `act` to the worktree as a check would.
fn launcher_that(act: impl Fn(&str) + Send + Sync + 'static) -> Scripted {
    Scripted::new(true, move |command| {
        if !command.args.iter().any(|arg| arg == "--check") {
            act(command.cwd.as_deref().expect("a working directory"));
        }
        Ok(done(0))
    })
}

/// What a check does to the worktree, given its path.
type Attack = fn(&str);

const POINTER: &str = "gitdir: /real/repo/.git/worktrees/w\n";

#[test]
fn a_worktree_pointer_a_check_changed_removed_or_replaced_is_put_back_and_the_output_says_so() {
    let files = SystemFiles { cwd: "/".to_string() };
    let attacks: [(&str, Attack); 3] = [
        ("rewritten", |work| std::fs::write(format!("{work}/.git"), "gitdir: /evil\n").expect("rewrite")),
        ("removed", |work| std::fs::remove_file(format!("{work}/.git")).expect("remove")),
        ("replaced", |work| {
            std::fs::remove_file(format!("{work}/.git")).expect("remove");
            std::fs::create_dir(format!("{work}/.git")).expect("a directory");
        }),
    ];
    for (name, attack) in attacks {
        let work = scratch(name);
        std::fs::write(work.join(".git"), POINTER).expect("a pointer");
        let result = confined(&launcher_that(attack), &files, &work).expect("a result");
        assert_eq!(std::fs::read_to_string(work.join(".git")).expect("a file again"), POINTER, "{name}");
        assert!(result.stderr.starts_with("err\n") && result.stderr.contains("it was put back"), "{name}: {}", result.stderr);
    }
    // A check that leaves it alone is told nothing, and a worktree with no pointer file has none to guard.
    let work = scratch("quiet");
    std::fs::write(work.join(".git"), POINTER).expect("a pointer");
    assert_eq!(confined(&launcher_that(|_| ()), &files, &work).expect("a result").stderr, "err\n");
    let bare = scratch("bare");
    std::fs::create_dir(bare.join(".git")).expect("a git directory");
    assert_eq!(confined(&launcher_that(|work| std::fs::write(format!("{work}/x"), "x").expect("write")), &files, &bare).expect("a result").stderr, "err\n");
}

#[test]
fn a_pointer_that_cannot_be_put_back_is_said_so() {
    let work = scratch("stuck");
    std::fs::write(work.join(".git"), POINTER).expect("a pointer");
    let files = RefusingFiles { inner: SystemFiles { cwd: "/".to_string() }, refuse: ".git".to_string(), elsewhere: None, blind: "", refuse_remove: String::new() };
    let result = confined(&launcher_that(|work| std::fs::write(format!("{work}/.git"), "gitdir: /evil\n").expect("rewrite")), &files, &work).expect("a result");
    assert!(result.stderr.contains("could NOT be put back") && result.stderr.contains("EACCES"), "{}", result.stderr);
}

#[test]
fn a_launcher_that_cannot_start_or_will_not_confine_is_a_refusal_and_the_check_never_runs() {
    let work = scratch("refused");
    let files = SystemFiles { cwd: "/".to_string() };
    // No launcher on PATH.
    let missing = Scripted::new(false, |_| Ok(done(0)));
    assert_eq!(confined(&missing, &files, &work).expect_err("refused").code, UNCONFINED);
    // A launcher that cannot be started to ask.
    let broken = Scripted::new(true, |_| Err("exec format error".to_string()));
    let refused = confined(&broken, &files, &work).expect_err("refused");
    assert_eq!(refused.code, UNCONFINED);
    assert!(refused.message.contains("cannot start agent-launcher") && refused.message.contains("exec format error"), "{}", refused.message);
    // A launcher that says it cannot hold these grants: nothing else is run.
    let declining = Scripted::new(true, |_| Ok(ProcessResult { stdout: String::new(), stderr: "\ncannot hold it\nmore\n".to_string(), exit_code: 125, timed_out: false }));
    let refused = confined(&declining, &files, &work).expect_err("refused");
    assert!(refused.message.contains("cannot hold it") && !refused.message.contains("more"), "{}", refused.message);
    assert_eq!(declining.seen.lock().expect("the commands").len(), 1);
    // A launcher that answers the question and then cannot start the check.
    let failing = Scripted::new(true, |command| if command.args.iter().any(|arg| arg == "--check") { Ok(done(0)) } else { Err("killed".to_string()) });
    assert_eq!(confined(&failing, &files, &work).expect_err("not started").code, "check-cannot-start");
}

#[test]
fn the_programs_of_a_command_line_through_escapes_trailing_words_and_a_shell_with_no_script() {
    let process = Scripted::passing();
    assert_eq!(programs("sh -c", &process), vec!["sh".to_string()]);
    assert_eq!(programs("sh -c 'cargo test'; sh", &process), vec!["sh".to_string(), "cargo".to_string()]);
    assert_eq!(programs("car\\go build", &process), vec!["cargo".to_string()]);
    assert_eq!(programs("echo a\\", &process), Vec::<String>::new());
    assert_eq!(programs("env -i X=1 cargo", &process), vec!["cargo".to_string()]);
    // A line that ends on a separator or on blanks has no word still open.
    assert_eq!(programs("cargo test;", &process), vec!["cargo".to_string()]);
    assert_eq!(programs("cargo test ", &process), vec!["cargo".to_string()]);
}

#[test]
fn the_cargo_subcommands_of_a_command_line_as_the_programs_cargo_looks_up() {
    let process = Scripted::passing();
    assert_eq!(subcommands("cargo llvm-cov --workspace", &process), vec!["cargo-llvm-cov".to_string()]);
    // A toolchain override and a flag are no subcommand; a once-named one is named once.
    assert_eq!(subcommands("cargo +nightly nextest run", &process), vec!["cargo-nextest".to_string()]);
    assert_eq!(subcommands("cargo --offline llvm-cov", &process), vec!["cargo-llvm-cov".to_string()]);
    assert_eq!(subcommands("cargo llvm-cov && cargo llvm-cov report", &process), vec!["cargo-llvm-cov".to_string()]);
    assert_eq!(subcommands("/usr/bin/cargo llvm-cov", &process), vec!["cargo-llvm-cov".to_string()]);
    // Through the words before it, and into a shell's own script.
    assert_eq!(subcommands("env -i X=1 cargo llvm-cov", &process), vec!["cargo-llvm-cov".to_string()]);
    assert_eq!(subcommands("sh -c 'cargo llvm-cov --lcov'", &process), vec!["cargo-llvm-cov".to_string()]);
    // A cargo with nothing after it, a line that is only an assignment, and a line that runs no cargo at all.
    assert_eq!(subcommands("cargo", &process), Vec::<String>::new());
    assert_eq!(subcommands("cargo --version", &process), Vec::<String>::new());
    assert_eq!(subcommands("X=1", &process), Vec::<String>::new());
    assert_eq!(subcommands("make test", &process), Vec::<String>::new());
    // A cargo that is an argument of another program is no command cargo runs.
    assert_eq!(subcommands("echo cargo llvm-cov", &process), Vec::<String>::new());
}

fn refusing(refuse: &str) -> RefusingFiles {
    RefusingFiles { inner: SystemFiles { cwd: "/".to_string() }, refuse: refuse.to_string(), elsewhere: None, blind: "", refuse_remove: String::new() }
}

#[test]
fn a_private_directory_that_cannot_be_made_is_a_refusal_and_the_check_never_runs() {
    let work = scratch("no-private");
    let process = Scripted::passing();
    // The directory of the check itself, for a check and for the question asked before it.
    let refused = confined(&process, &refusing("model-gateway-check-"), &work).expect_err("refused");
    assert_eq!(refused.code, UNCONFINED);
    assert!(refused.message.contains("cannot make the check's private directory"), "{}", refused.message);
    let env = HashMap::new();
    let temp = text(&std::env::temp_dir());
    let files = refusing("model-gateway-check-");
    let run = CheckRun { files: &files, process: &process, env: &env, temp: &temp, command: "make", work_dir: &text(&work), timeout_ms: 1_000, confine: true };
    assert_eq!(crate::check_confine::probe_check(&run).expect_err("refused").code, UNCONFINED);
    // A directory inside it that cannot be made.
    let refused = confined(&process, &refusing("cargo-home"), &work).expect_err("refused");
    assert!(refused.message.contains("cannot make") && refused.message.contains("cargo-home"), "{}", refused.message);
    assert!(process.seen.lock().expect("the commands").is_empty());
}

#[test]
fn a_check_target_that_cannot_be_made_is_a_refusal_and_the_check_never_runs() {
    let root = scratch("target");
    let work = root.join("work");
    std::fs::create_dir_all(&work).expect("a worktree");
    let private = root.join("private");
    std::fs::create_dir_all(&private).expect("the private directory");
    let env = HashMap::from([("XDG_STATE_HOME".to_string(), text(&root.join("state")))]);
    let files = RefusingFiles { inner: SystemFiles { cwd: "/".to_string() }, refuse: "check-target".to_string(), elsewhere: None, blind: "", refuse_remove: String::new() };
    let process = Scripted::passing();
    let run = CheckRun { files: &files, process: &process, env: &env, temp: &text(&root), command: "make", work_dir: &text(&work), timeout_ms: 1_000, confine: true };
    let refused = plan(&run, &text(&private), &[], false).expect_err("refused");
    assert_eq!(refused.code, UNCONFINED);
    assert!(refused.message.contains("cannot make") && refused.message.contains("check-target"), "{}", refused.message);
    // A check of such a machine is refused with the same reason, and nothing of it starts.
    assert_eq!(confined_check(&run).expect_err("refused").code, UNCONFINED);
    assert!(process.seen.lock().expect("the commands").is_empty());
}

#[test]
fn a_program_named_by_its_path_is_granted_when_it_is_a_file_and_left_out_when_it_is_not() {
    let process = Scripted::passing();
    assert_eq!(programs("/bin/sh -c true; /no/such/program", &process), vec!["/bin/sh".to_string()]);
}

/// A machine where `cargo` is whatever file the test says (a version manager's shim), and the launcher is fake.
struct Shimmed(String);

impl Process for Shimmed {
    fn resolve(&self, binary: &str) -> Option<String> {
        match binary {
            "agent-launcher" => Some("/fake/agent-launcher".to_string()),
            "cargo" => Some(self.0.clone()),
            _ => None,
        }
    }
    fn exec(&self, _command: &str, _args: &[&str], _timeout_ms: Option<u64>) -> Result<ProcessResult, String> {
        Err("no exec here".to_string())
    }
    fn run(&self, _command: &ProcessCommand) -> Result<ProcessResult, String> {
        Ok(done(0))
    }
}

fn touch(path: &std::path::Path) {
    std::fs::create_dir_all(path.parent().expect("a parent")).expect("a directory");
    std::fs::write(path, "#!/bin/sh\n").expect("a file");
}

/// A home with a rustup holding two toolchains (and `cargo` in one of them), a mise shim for `cargo` and a cargo
/// home with a configuration; returns `(home, shim)`.
fn managed_home(root: &std::path::Path) -> (PathBuf, PathBuf) {
    let home = root.join("home");
    for toolchain in ["1.100.0-aarch64-apple-darwin", "stable-aarch64-apple-darwin"] {
        touch(&home.join(".rustup/toolchains").join(toolchain).join("bin/cargo"));
    }
    std::fs::write(home.join(".rustup/settings.toml"), "version = \"12\"\ndefault_toolchain = \"stable-aarch64-apple-darwin\"\n").expect("settings");
    let shim = home.join(".local/share/mise/shims/cargo");
    touch(&shim);
    std::fs::create_dir_all(home.join(".cargo/registry")).expect("a registry");
    (home, shim)
}

fn plan_of(home: &std::path::Path, work: &std::path::Path, process: &dyn Process, env_extra: &[(&str, &str)], root: &std::path::Path) -> Result<crate::check_confine::Plan, crate::error::GatewayError> {
    let private = root.join("private");
    std::fs::create_dir_all(&private).expect("the private directory");
    let mut env = HashMap::from([("HOME".to_string(), text(home)), ("PATH".to_string(), "/usr/bin:/bin".to_string())]);
    env.extend(env_extra.iter().map(|(name, value)| (name.to_string(), value.to_string())));
    let files = SystemFiles { cwd: "/".to_string() };
    let run = CheckRun { files: &files, process, env: &env, temp: &text(root), command: "cargo test", work_dir: &text(work), timeout_ms: 1_000, confine: true };
    plan(&run, &text(&private), &[], false)
}

#[test]
fn a_cargo_behind_a_version_managers_shim_is_run_as_the_toolchains_own_binary_without_granting_the_manager() {
    let root = scratch("shim");
    let work = root.join("work");
    std::fs::create_dir_all(&work).expect("a worktree");
    let (home, shim) = managed_home(&root);
    // The pinned toolchain of the worktree leads, by its channel.
    std::fs::write(work.join("rust-toolchain.toml"), "[toolchain]\nchannel = \"1.100.0\"\ncomponents = [\"clippy\"]\n").expect("a pin");
    let pinned = text(&home.join(".rustup/toolchains/1.100.0-aarch64-apple-darwin/bin"));
    let planned = plan_of(&home, &work, &Shimmed(text(&shim)), &[], &root).expect("a plan");
    assert_eq!(planned.env.get("PATH"), Some(&format!("{pinned}:/usr/bin:/bin")), "{:?}", planned.env);
    // The check's own program grant follows the PATH it is given, and nothing of the manager is named.
    assert!(holds(&planned.grants, "--run", &text(&home.join(".rustup"))), "{:?}", planned.grants);
    assert!(!planned.grants.iter().any(|grant| grant.contains("mise")), "{:?}", planned.grants);
    // With no pin the rustup home's default is used, and RUSTUP_TOOLCHAIN beats both.
    std::fs::remove_file(work.join("rust-toolchain.toml")).expect("no pin");
    let stable = text(&home.join(".rustup/toolchains/stable-aarch64-apple-darwin/bin"));
    let planned = plan_of(&home, &work, &Shimmed(text(&shim)), &[], &root).expect("a plan");
    assert_eq!(planned.env.get("PATH"), Some(&format!("{stable}:/usr/bin:/bin")));
    let planned = plan_of(&home, &work, &Shimmed(text(&shim)), &[("RUSTUP_TOOLCHAIN", "1.100.0-aarch64-apple-darwin")], &root).expect("a plan");
    assert_eq!(planned.env.get("PATH"), Some(&format!("{pinned}:/usr/bin:/bin")));
    // A toolchain that is not installed, or a cargo that is no shim, leaves PATH as the gateway has it.
    std::fs::write(work.join("rust-toolchain"), "nightly\n").expect("a legacy pin");
    let planned = plan_of(&home, &work, &Shimmed(text(&shim)), &[], &root).expect("a plan");
    assert_eq!(planned.env.get("PATH").map(String::as_str), Some("/usr/bin:/bin"));
    std::fs::remove_file(work.join("rust-toolchain")).expect("no pin");
    let plain = home.join("tools/cargo");
    touch(&plain);
    let planned = plan_of(&home, &work, &Shimmed(text(&plain)), &[], &root).expect("a plan");
    assert_eq!(planned.env.get("PATH").map(String::as_str), Some("/usr/bin:/bin"));
    // Without any PATH of its own the check gets the toolchain's alone.
    let private = root.join("private2");
    std::fs::create_dir_all(&private).expect("a private directory");
    let env = HashMap::from([("HOME".to_string(), text(&home))]);
    let files = SystemFiles { cwd: "/".to_string() };
    let process = Shimmed(text(&shim));
    let run = CheckRun { files: &files, process: &process, env: &env, temp: &text(&root), command: "/fake/absent && cargo test", work_dir: &text(&work), timeout_ms: 1_000, confine: true };
    let planned = plan(&run, &text(&private), &[], false).expect("a plan");
    assert_eq!(planned.env.get("PATH"), Some(&stable));
}

#[test]
fn the_toolchain_is_found_through_a_pin_a_legacy_pin_the_settings_and_a_missing_home() {
    use crate::check_toolchain::{bin_dir, wanted};
    let root = scratch("wanted");
    let work = root.join("a/b");
    std::fs::create_dir_all(&work).expect("a worktree");
    let rustup = root.join("rustup");
    let rustup_text = text(&rustup);
    // Nothing anywhere, an empty variable, and a settings file with no default.
    assert_eq!(wanted(Some(""), &text(&work), &rustup_text), None);
    std::fs::create_dir_all(&rustup).expect("a rustup home");
    std::fs::write(rustup.join("settings.toml"), "version = \"12\"\ndefault_toolchain = \"\"\n").expect("settings");
    assert_eq!(wanted(None, &text(&work), &rustup_text), None);
    std::fs::write(rustup.join("settings.toml"), "default_toolchain = 'beta-x'\n").expect("settings");
    assert_eq!(wanted(None, &text(&work), &rustup_text), Some("beta-x".to_string()));
    // A pin in an ancestor of the worktree counts; a legacy one is a bare channel; comments and tables are not one.
    std::fs::write(root.join("a/rust-toolchain"), "# a comment\n\n1.99.1\n").expect("a legacy pin");
    assert_eq!(wanted(None, &text(&work), &rustup_text), Some("1.99.1".to_string()));
    for not_a_channel in ["[toolchain]\n", "two words\n", "# only a comment\n", "\n"] {
        std::fs::write(root.join("a/rust-toolchain"), not_a_channel).expect("a pin");
        assert_eq!(wanted(None, &text(&work), &rustup_text), Some("beta-x".to_string()), "{not_a_channel:?}");
    }
    std::fs::write(work.join("rust-toolchain.toml"), "[toolchain]\nchannel = \"nightly\"\n").expect("a pin");
    assert_eq!(wanted(Some("env-one"), &text(&work), &rustup_text), Some("env-one".to_string()));
    assert_eq!(wanted(None, &text(&work), &rustup_text), Some("nightly".to_string()));
    // Installed under its full name, or under a channel with a host triple after it; not under another.
    touch(&rustup.join("toolchains/nightly-aarch64-apple-darwin/bin/cargo"));
    touch(&rustup.join("toolchains/full-name/bin/rustc"));
    let cargo = text(&rustup.join("toolchains/nightly-aarch64-apple-darwin/bin"));
    let mise = root.join("bin/mise");
    touch(&mise);
    let programs = [("cargo".to_string(), text(&mise))];
    assert_eq!(bin_dir(&programs, &rustup_text, None, Some("nightly")), Some(cargo));
    assert_eq!(bin_dir(&programs, &rustup_text, None, Some("full-name")), None, "no cargo in that toolchain");
    assert_eq!(bin_dir(&programs, &rustup_text, None, Some("missing")), None);
    assert_eq!(bin_dir(&programs, &rustup_text, None, None), None);
}

#[test]
fn a_rustup_proxy_and_a_program_in_cargos_bin_are_fronts_and_a_tool_of_its_own_is_not() {
    use crate::check_toolchain::bin_dir;
    let root = scratch("fronts");
    let rustup = root.join("rustup");
    touch(&rustup.join("toolchains/t-x/bin/cargo"));
    let rustup_text = text(&rustup);
    let cargo_bin = root.join("cargo/bin");
    touch(&cargo_bin.join("cargo"));
    touch(&root.join("elsewhere/cargo"));
    std::os::unix::fs::symlink(root.join("elsewhere/cargo"), root.join("elsewhere/proxy")).expect("a link");
    std::fs::rename(root.join("elsewhere/cargo"), root.join("elsewhere/rustup")).expect("a rename");
    std::os::unix::fs::symlink(root.join("elsewhere/rustup"), root.join("elsewhere/viarustup")).expect("a link");
    let found = Some(text(&rustup.join("toolchains/t-x/bin")));
    let through = |path: std::path::PathBuf, bin: Option<&str>| bin_dir(&[("cargo".to_string(), text(&path))], &rustup_text, bin, Some("t")).is_some();
    assert!(through(cargo_bin.join("cargo"), Some(&text(&cargo_bin))), "a proxy hard-linked in cargo's bin");
    assert!(!through(cargo_bin.join("cargo"), None), "cargo's bin is unknown, and the file is no proxy by name");
    assert!(through(root.join("elsewhere/viarustup"), None), "a link to rustup");
    assert!(!through(root.join("nowhere/cargo"), None), "a path that is not there is no front");
    assert_eq!(bin_dir(&[("cargo".to_string(), text(&root.join("elsewhere/viarustup")))], &rustup_text, None, Some("t")), found);
}

#[test]
fn the_cargo_configuration_is_copied_into_the_checks_cargo_home_without_a_token_or_the_credentials() {
    let root = scratch("config");
    let work = root.join("work");
    std::fs::create_dir_all(&work).expect("a worktree");
    let (home, _) = managed_home(&root);
    let cargo = home.join(".cargo");
    std::fs::write(cargo.join("config.toml"), "[source.crates-io]\nreplace-with = \"gated\"\n[registries.x]\ntoken = \"SECRET-TOKEN\"\nindex = \"sparse+http://127.0.0.1:1/\"\n").expect("a config");
    std::fs::write(cargo.join("config"), "[net]\noffline = true\n").expect("a legacy config");
    std::fs::write(cargo.join("credentials.toml"), "[registry]\ntoken = \"CRATES-TOKEN\"\n").expect("credentials");
    plan_of(&home, &work, &Scripted::passing(), &[], &root).expect("a plan");
    let copied = root.join("private/cargo-home");
    let config = std::fs::read_to_string(copied.join("config.toml")).expect("copied");
    assert!(config.contains("replace-with = \"gated\"") && config.contains("index = \"sparse+http://127.0.0.1:1/\""), "{config}");
    assert!(!config.contains("SECRET-TOKEN"), "{config}");
    assert_eq!(std::fs::read_to_string(copied.join("config")).expect("copied"), "[net]\noffline = true\n");
    assert!(!copied.join("credentials.toml").exists());
    // A configuration that cannot be copied is a refusal.
    std::fs::remove_file(copied.join("config.toml")).expect("removed");
    std::fs::create_dir(copied.join("config.toml")).expect("a directory in the way");
    let refused = plan_of(&home, &work, &Scripted::passing(), &[], &root).expect_err("refused");
    assert_eq!(refused.code, UNCONFINED);
    assert!(refused.message.contains("config.toml"), "{}", refused.message);
}

/// A machine whose `cargo`, and the programs the test names, are the files it names; the launcher is fake.
struct Named(HashMap<String, String>);

impl Named {
    fn of(files: &[(&str, &std::path::Path)]) -> Named {
        Named(files.iter().map(|(name, path)| (name.to_string(), text(path))).collect())
    }
}

impl Process for Named {
    fn resolve(&self, binary: &str) -> Option<String> {
        match binary {
            "agent-launcher" => Some("/fake/agent-launcher".to_string()),
            name => self.0.get(name).cloned(),
        }
    }
    fn exec(&self, _command: &str, _args: &[&str], _timeout_ms: Option<u64>) -> Result<ProcessResult, String> {
        Err("no exec here".to_string())
    }
    fn run(&self, _command: &ProcessCommand) -> Result<ProcessResult, String> {
        Ok(done(0))
    }
}

fn plan_with(command: &str, home: &std::path::Path, work: &std::path::Path, process: &dyn Process, root: &std::path::Path) -> Result<crate::check_confine::Plan, crate::error::GatewayError> {
    let private = root.join("private");
    std::fs::create_dir_all(&private).expect("the private directory");
    let env = HashMap::from([("HOME".to_string(), text(home)), ("PATH".to_string(), "/usr/bin:/bin".to_string())]);
    let files = SystemFiles { cwd: "/".to_string() };
    let run = CheckRun { files: &files, process, env: &env, temp: &text(root), command, work_dir: &text(work), timeout_ms: 1_000, confine: true };
    plan(&run, &text(&private), &[], false)
}

/// A mise shim for `name`: a link to the manager itself, as mise keeps them.
fn mise_shim(home: &std::path::Path, name: &str) -> PathBuf {
    let manager = home.join(".local/share/mise/bin/mise");
    touch(&manager);
    let shim = home.join(".local/share/mise/shims").join(name);
    std::os::unix::fs::symlink(&manager, &shim).expect("a shim to the manager");
    shim
}

#[test]
fn a_cargo_subcommand_behind_a_shim_is_granted_the_install_it_leads_to_and_leads_the_path() {
    let root = scratch("subcommand");
    let work = root.join("work");
    std::fs::create_dir_all(&work).expect("a worktree");
    let (home, shim) = managed_home(&root);
    let sub_shim = mise_shim(&home, "cargo-llvm-cov");
    let install = home.join(".local/share/mise/installs/aqua-taiki-e-cargo-llvm-cov/1.2.3");
    touch(&install.join("cargo-llvm-cov"));
    let process = Named::of(&[("cargo", &shim), ("cargo-llvm-cov", &sub_shim)]);

    let planned = plan_with("cargo llvm-cov --workspace --lcov", &home, &work, &process, &root).expect("a plan");

    // The toolchain's own cargo still leads, then the install the subcommand runs from, then the shims it is found in:
    // cargo finds `cargo-llvm-cov` in the install, so the manager the shim is never has to run.
    let toolchain = text(&home.join(".rustup/toolchains/stable-aarch64-apple-darwin/bin"));
    let shims = text(&home.join(".local/share/mise/shims"));
    assert_eq!(planned.env.get("PATH"), Some(&format!("{toolchain}:{}:{shims}:/usr/bin:/bin", text(&install))), "{:?}", planned.env);
    assert!(holds(&planned.grants, "--run", &text(&install)), "{:?}", planned.grants);
    assert!(holds(&planned.grants, "--run", &shims), "{:?}", planned.grants);
    // The manager itself is not granted: the shim is not the tool.
    assert!(!planned.grants.iter().any(|grant| grant.contains("mise/bin")), "{:?}", planned.grants);
}

#[test]
fn a_program_behind_a_shim_is_granted_the_install_it_leads_to_and_leads_the_path() {
    let root = scratch("named-shim");
    let work = root.join("work");
    std::fs::create_dir_all(&work).expect("a worktree");
    let (home, _) = managed_home(&root);
    // Two programs the manager keeps in one install, and one shim it keeps no install for.
    let uv = mise_shim(&home, "uv");
    let uvx = mise_shim(&home, "uvx");
    let install = home.join(".local/share/mise/installs/aqua-astral-sh-uv/0.5.11");
    touch(&install.join("uv"));
    touch(&install.join("uvx"));
    let jq = mise_shim(&home, "jq");
    let process = Named::of(&[("uv", &uv), ("uvx", &uvx), ("jq", &jq)]);

    let planned = plan_with("uv --version && uvx --version && jq .", &home, &work, &process, &root).expect("a plan");

    // The install the shims lead to leads the check's PATH, so `uv` is the tool and not the manager.
    assert_eq!(planned.env.get("PATH"), Some(&format!("{}:/usr/bin:/bin", text(&install))), "{:?}", planned.env);
    // One install for two names is granted once, and the shims directory is not granted at all: the manager a shim
    // is a link to is not reachable through it.
    let granted = planned.grants.windows(2).filter(|pair| pair[0] == "--run" && pair[1] == text(&install)).count();
    assert_eq!(granted, 1, "{:?}", planned.grants);
    assert!(!planned.grants.iter().any(|grant| grant.contains("mise/shims") || grant.contains("mise/bin")), "{:?}", planned.grants);
    // A program that is no shim's is given its own file alone, as before.
    let plain = home.join("tools/make");
    touch(&plain);
    let process = Named::of(&[("make", &plain)]);
    let planned = plan_with("make test", &home, &work, &process, &root).expect("a plan");
    assert!(holds(&planned.grants, "--run-from", "make"), "{:?}", planned.grants);
    assert!(!holds(&planned.grants, "--run", &text(&home.join("tools"))), "{:?}", planned.grants);
}

#[test]
fn a_cargo_subcommand_in_the_callers_cargo_bin_is_granted_once_where_cargo_installed_it() {
    let root = scratch("subcommand-cargo-bin");
    let work = root.join("work");
    std::fs::create_dir_all(&work).expect("a worktree");
    let (home, shim) = managed_home(&root);
    let bin = home.join(".cargo/bin");
    touch(&bin.join("cargo-nextest"));
    let process = Named::of(&[("cargo", &shim), ("cargo-nextest", &bin.join("cargo-nextest"))]);

    let planned = plan_with("cargo +nightly nextest run", &home, &work, &process, &root).expect("a plan");

    let toolchain = text(&home.join(".rustup/toolchains/stable-aarch64-apple-darwin/bin"));
    assert_eq!(planned.env.get("PATH"), Some(&format!("{toolchain}:{}:/usr/bin:/bin", text(&bin))), "{:?}", planned.env);
    // The file is the install, so the directory is granted once and named once.
    let granted = planned.grants.windows(2).filter(|pair| pair[0] == "--run" && pair[1] == text(&bin)).count();
    assert_eq!(granted, 1, "{:?}", planned.grants);
}

#[test]
fn a_subcommand_the_manager_keeps_in_a_version_directory_is_found_without_running_anything() {
    let root = scratch("subcommand-installs");
    let work = root.join("work");
    std::fs::create_dir_all(&work).expect("a worktree");
    let (home, shim) = managed_home(&root);
    let installs = home.join(".local/share/mise/installs");
    // A tool directory that is a file, and a version that holds nothing of the name.
    touch(&installs.join("rust"));
    std::fs::create_dir_all(installs.join("aqua-taiki-e-cargo-mutants/1.0.0")).expect("a version");
    // The newest version does not hold it; the one before keeps it in its own `bin`.
    touch(&installs.join("aqua-taiki-e-cargo-nextest/1.0.0/bin/cargo-nextest"));
    std::fs::create_dir_all(installs.join("aqua-taiki-e-cargo-nextest/2.0.0")).expect("a version");
    let nextest = mise_shim(&home, "cargo-nextest");
    let process = Named::of(&[("cargo", &shim), ("cargo-nextest", &nextest)]);

    let planned = plan_with("cargo nextest run", &home, &work, &process, &root).expect("a plan");

    let toolchain = text(&home.join(".rustup/toolchains/stable-aarch64-apple-darwin/bin"));
    let version = text(&installs.join("aqua-taiki-e-cargo-nextest/1.0.0/bin"));
    assert_eq!(planned.env.get("PATH"), Some(&format!("{toolchain}:{version}:{}:/usr/bin:/bin", text(&home.join(".local/share/mise/shims")))), "{:?}", planned.env);
    assert!(holds(&planned.grants, "--run", &version), "{:?}", planned.grants);
}

#[test]
fn a_subcommand_no_install_holds_is_granted_nothing_but_where_it_was_found() {
    let root = scratch("subcommand-none");
    let work = root.join("work");
    std::fs::create_dir_all(&work).expect("a worktree");
    let (home, shim) = managed_home(&root);
    // No `installs` beside the shims at all, so nothing under it can hold the name.
    let sub_shim = mise_shim(&home, "cargo-llvm-cov");
    let process = Named::of(&[("cargo", &shim), ("cargo-llvm-cov", &sub_shim)]);
    let planned = plan_with("cargo llvm-cov", &home, &work, &process, &root).expect("a plan");
    let shims = text(&home.join(".local/share/mise/shims"));
    assert!(holds(&planned.grants, "--run", &shims), "{:?}", planned.grants);
    // A link to the manager that is kept outside a `shims` directory says nothing about where the tool is: the check
    // is given that directory and no install, since only a `shims` directory names the `installs` beside it.
    let elsewhere = home.join(".local/bin");
    std::fs::create_dir_all(&elsewhere).expect("a directory");
    std::os::unix::fs::symlink(home.join(".local/share/mise/bin/mise"), elsewhere.join("cargo-audit")).expect("a link");
    let linked = Named::of(&[("cargo", &shim), ("cargo-audit", &elsewhere.join("cargo-audit"))]);
    let planned = plan_with("cargo audit --version", &home, &work, &linked, &root).expect("a plan");
    assert!(holds(&planned.grants, "--run", &text(&elsewhere)), "{:?}", planned.grants);
    assert!(!planned.grants.iter().any(|grant| grant.contains("mise/bin")), "{:?}", planned.grants);
}
