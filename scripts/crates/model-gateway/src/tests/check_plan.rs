//! The confined check with no real launcher: the grants it asks the launcher for, and what it does around the
//! launcher (a refusal, a launcher that cannot start, the worktree's `.git` pointer). These run on every machine,
//! whether or not it can confine.

use super::write_run::RefusingFiles;
use crate::adapters::fs::SystemFiles;
use crate::check_confine::{confined_check, plan, programs, CheckRun, UNCONFINED};
use crate::ports::{Process, ProcessCommand, ProcessResult};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;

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
        (crate::check_confine::RUN_VARIABLE.to_string(), "/opt/a::/opt/b".to_string()),
        (crate::check_confine::READ_VARIABLE.to_string(), "/opt/c".to_string()),
    ]);
    let files = SystemFiles { cwd: "/".to_string() };
    let process = Scripted::passing();
    let run = CheckRun { files: &files, process: &process, env: &env, temp: &text(&root), command: "cargo test", work_dir: &text(&work), timeout_ms: 1_000, confine: true };

    let planned = plan(&run, &text(&private), &[&text(&tools), "/no/such/tools"], true).expect("a plan");

    let pointer = text(&work.join(".git"));
    for (flag, path) in [
        ("--write", text(&work)),
        ("--run", text(&work)),
        ("--write", text(&private)),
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
    assert_eq!(planned.env.get("RUSTUP_HOME"), Some(&text(&home.join(".rustup"))));
    assert_eq!(planned.env.get("CARGO_NET_OFFLINE").map(String::as_str), Some("true"));
    // The caches are linked into the check's own cargo home, so cargo finds them there.
    let linked = std::fs::read_link(private.join("cargo-home/registry")).expect("a link to the registry");
    assert_eq!(linked, home.join(".cargo/registry"));

    // Where the launcher cannot deny a file, the pointer is not named; with no home, nothing of one is granted.
    let bare = HashMap::new();
    let run = CheckRun { env: &bare, ..run };
    let planned = plan(&run, &text(&private), &[], false).expect("a plan");
    assert!(!planned.grants.iter().any(|grant| grant == "--deny-write" || grant == "--home" || grant == "--read"), "{:?}", planned.grants);
    assert!(!planned.env.contains_key("RUSTUP_HOME"), "{:?}", planned.env);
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
fn a_program_named_by_its_path_is_granted_when_it_is_a_file_and_left_out_when_it_is_not() {
    let process = Scripted::passing();
    assert_eq!(programs("/bin/sh -c true; /no/such/program", &process), vec!["/bin/sh".to_string()]);
}
