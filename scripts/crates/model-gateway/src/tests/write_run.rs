//! Tests for a writing run: the worktree it works in, the checkouts of the repository it watches, what it
//! stages and the check it runs, through fakes for git, for the client and for the check, so every refusal and
//! every failure of the gateway's own is pinned.

use super::machine::{grant, now_ms, Machine, DEFAULTS};
use crate::adapters::fs::SystemFiles;
use crate::error::GatewayError;
use crate::escalation_run::AttemptedRun;
use crate::json::{parse, Value};
use crate::ports::{Clock, FileStamp, Files, FsError, Git, GitRemote, Process, ProcessCommand, ProcessResult};
use crate::run::{RunMode, RunTokens, BRIEF_CLOSE, BRIEF_OPEN};
use crate::run_command::{RunCommand, RunResult};
use crate::inner_check::InnerCheckReport;
use crate::write_run::{BriefReport, CheckReport, WriteReport};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

/// A clock the test moves: the client's launch can put it past the moment a grant lapses.
#[derive(Clone)]
struct Movable(Arc<AtomicI64>, Arc<Mutex<Vec<u64>>>);

impl Clock for Movable {
    fn now_ms(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }
    fn monotonic_ms(&self) -> f64 {
        0.0
    }
    fn sleep_ms(&self, ms: u64) {
        self.1.lock().expect("the sleeps").push(ms);
    }
}

/// What the fake git answers, and what it was asked.
#[derive(Default)]
struct GitState {
    common: Option<Result<String, String>>,
    git_dir: Option<Result<String, String>>,
    worktrees: Option<Result<Vec<String>, String>>,
    /// The status of each watched worktree, in the order it is read; the last answer repeats.
    statuses: HashMap<String, Vec<Result<String, String>>>,
    create: Option<Result<(), String>>,
    /// The brief the worktree is made with, as the repository keeps one.
    brief: Option<String>,
    /// The file the brief is kept in; `codex-brief.md` when none is named.
    brief_file: Option<String>,
    /// A second brief, in `delegate-brief.md`.
    delegate_brief: Option<String>,
    /// Whether the brief is a directory instead of a file, which cannot be read.
    brief_is_dir: bool,
    /// Where `delegate-brief.md` is a symbolic link to, instead of a file.
    delegate_link: Option<String>,
    /// Where `codex-brief.md` is a symbolic link to, instead of a file.
    codex_link: Option<String>,
    /// Whether `delegate-brief.md` is made unreadable.
    delegate_unreadable: bool,
    /// Whether `delegate-brief.md` is a named pipe, which is no regular file.
    delegate_fifo: bool,
    /// Files the worktree is made with, as `(name, text)`: the markers of a repository's languages.
    worktree_files: Vec<(String, String)>,
    /// The staged diff the fake git prints.
    diff: Option<Result<String, String>>,
    stage: Option<Result<(), String>>,
    /// The answers of the first stagings, before the steady one.
    stage_first: VecDeque<Result<(), String>>,
    /// The answer to listing what was staged: a delegate that changed one file, unless the test says otherwise.
    staged: Option<Result<Vec<String>, String>>,
    /// The answer to listing the files the delegate added, which no `not_added` glob is held to unless it is set.
    added: Option<Result<Vec<String>, String>>,
    remove: Option<Result<(), String>>,
    branch: Option<Result<(), String>>,
    /// The answer to recording a watched worktree's git directory.
    seal: Option<Result<(), String>>,
    /// The answers of successive checks that a worktree's git is as recorded; the last repeats, none is `Ok`.
    verifies: Vec<Result<(), String>>,
    calls: Vec<String>,
}

/// A git whose answers the test chooses; the repository it finds is a private one whose allowlist entry permits
/// every family. A worktree it creates is a real directory, as git's own would be.
#[derive(Clone, Default)]
struct FakeGit {
    state: Arc<Mutex<GitState>>,
}

impl FakeGit {
    fn new(common: &str) -> FakeGit {
        let git = FakeGit::default();
        git.set(|state| {
            state.common = Some(Ok(common.to_string()));
            state.worktrees = Some(Ok(Vec::new()));
            // A delegate that changed a file is the ordinary run: a test of one that changed nothing stages nothing.
            state.staged = Some(Ok(vec!["new.txt".to_string()]));
        });
        git
    }

    fn set(&self, change: impl FnOnce(&mut GitState)) {
        change(&mut self.state.lock().expect("the git state"));
    }

    fn calls(&self) -> Vec<String> {
        self.state.lock().expect("the git state").calls.clone()
    }
}

impl Git for FakeGit {
    fn root(&self, path: &str) -> Result<Option<String>, String> {
        // The machine's configuration is in no repository: a grant may live there.
        if path.contains("/.config/") {
            return Ok(None);
        }
        Ok(Some(path.to_string()))
    }

    fn remotes(&self, _path: &str) -> Result<Vec<GitRemote>, String> {
        Ok(vec![GitRemote { name: "origin".to_string(), url: "git@github.com:acme/x.git".to_string() }])
    }

    fn remove_worktree(&self, repo: &str, path: &str) -> Result<(), String> {
        let mut state = self.state.lock().expect("the git state");
        state.calls.push(format!("remove {repo} {path}"));
        state.remove.clone().unwrap_or(Ok(()))
    }

    fn delete_branch(&self, repo: &str, branch: &str) -> Result<(), String> {
        let mut state = self.state.lock().expect("the git state");
        state.calls.push(format!("branch {repo} {branch}"));
        state.branch.clone().unwrap_or(Ok(()))
    }

    fn common_dir(&self, _path: &str) -> Result<String, String> {
        self.state.lock().expect("the git state").common.clone().expect("a common directory")
    }

    fn add_worktree(&self, _repo: &str, _path: &str) -> Result<(), String> {
        unreachable!("a writing run adds no throwaway worktree")
    }

    fn git_dir(&self, path: &str) -> Result<String, String> {
        let mut state = self.state.lock().expect("the git state");
        state.calls.push(format!("git-dir {path}"));
        state.git_dir.clone().unwrap_or_else(|| Err("no git directory".to_string()))
    }

    fn create_worktree(&self, repo: &str, path: &str, branch: &str, base: &str) -> Result<(), String> {
        let mut state = self.state.lock().expect("the git state");
        state.calls.push(format!("create {repo} {path} {branch} {base}"));
        std::fs::create_dir_all(path).expect("the worktree directory");
        let file = state.brief_file.clone().unwrap_or_else(|| "codex-brief.md".to_string());
        if state.brief_is_dir {
            std::fs::create_dir_all(format!("{path}/{file}")).expect("a brief that is a directory");
        } else if let Some(brief) = &state.brief {
            std::fs::write(format!("{path}/{file}"), brief).expect("the brief");
        }
        if let Some(brief) = &state.delegate_brief {
            std::fs::write(format!("{path}/delegate-brief.md"), brief).expect("the delegate brief");
            if state.delegate_unreadable {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(format!("{path}/delegate-brief.md"), std::fs::Permissions::from_mode(0o000)).expect("an unreadable brief");
            }
        }
        for (name, text) in &state.worktree_files {
            std::fs::write(format!("{path}/{name}"), text).expect("a file of the worktree");
        }
        if state.delegate_fifo {
            let name = std::ffi::CString::new(format!("{path}/delegate-brief.md")).expect("a name");
            // SAFETY: a NUL-terminated name and a plain mode.
            assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0, "a named pipe");
        }
        if let Some(target) = &state.codex_link {
            std::os::unix::fs::symlink(target, format!("{path}/codex-brief.md")).expect("a codex brief that is a link");
        }
        if let Some(target) = &state.delegate_link {
            std::os::unix::fs::symlink(target, format!("{path}/delegate-brief.md")).expect("a brief that is a link");
        }
        state.create.clone().unwrap_or(Ok(()))
    }

    fn stage_all(&self, path: &str) -> Result<(), String> {
        let mut state = self.state.lock().expect("the git state");
        state.calls.push(format!("stage {path}"));
        if let Some(first) = state.stage_first.pop_front() {
            return first;
        }
        state.stage.clone().unwrap_or(Ok(()))
    }

    fn staged_files(&self, path: &str, base: Option<&str>) -> Result<Vec<String>, String> {
        let mut state = self.state.lock().expect("the git state");
        state.calls.push(format!("staged {path} {}", base.unwrap_or("-")));
        state.staged.clone().unwrap_or(Ok(Vec::new()))
    }

    fn added_files(&self, path: &str, base: &str) -> Result<Vec<String>, String> {
        let mut state = self.state.lock().expect("the git state");
        state.calls.push(format!("added {path} {base}"));
        state.added.clone().unwrap_or(Ok(Vec::new()))
    }

    fn staged_diff(&self, path: &str, base: &str) -> Result<String, String> {
        let mut state = self.state.lock().expect("the git state");
        state.calls.push(format!("diff {path} {base}"));
        state.diff.clone().unwrap_or_else(|| Ok("diff --git a/x b/x\n+the line the first session wrote\n".to_string()))
    }

    fn list_worktrees(&self, repo: &str) -> Result<Vec<String>, String> {
        let mut state = self.state.lock().expect("the git state");
        state.calls.push(format!("list {repo}"));
        state.worktrees.clone().expect("a worktree listing")
    }

    fn seal(&self, _repo: &str, path: &str) -> Result<(), String> {
        let mut state = self.state.lock().expect("the git state");
        state.calls.push(format!("seal {path}"));
        state.seal.clone().unwrap_or(Ok(()))
    }

    fn verify_worktree(&self, _path: &str) -> Result<(), String> {
        let mut state = self.state.lock().expect("the git state");
        match state.verifies.len() {
            0 => Ok(()),
            1 => state.verifies[0].clone(),
            _ => state.verifies.remove(0),
        }
    }

    fn status(&self, path: &str) -> Result<String, String> {
        let mut state = self.state.lock().expect("the git state");
        state.calls.push(format!("status {path}"));
        let queue = state.statuses.get_mut(path).unwrap_or_else(|| panic!("the test reads no status of {path}"));
        if queue.len() > 1 {
            queue.remove(0)
        } else {
            queue[0].clone()
        }
    }
}

type Answer = Result<ProcessResult, String>;
/// What a scripted delegate does in its working directory.
type DelegateAct = Arc<dyn Fn(&str) + Send + Sync>;

/// A process port that answers by program name, records every launch, and can move the clock on once the
/// client has run, so the check finds its grant lapsed.
#[derive(Clone, Default)]
struct FakeProcess {
    answers: Arc<Mutex<HashMap<String, Result<ProcessResult, String>>>>,
    commands: Arc<Mutex<Vec<ProcessCommand>>>,
    /// The grants the launcher was given for each launch of the client.
    grants: Arc<Mutex<Vec<Vec<String>>>>,
    clock: Arc<AtomicI64>,
    jump: Arc<Mutex<Option<i64>>>,
    /// What one check command (the text given to `sh -c`) answers, over the answer for `sh` as a whole.
    checks: Arc<Mutex<HashMap<String, Result<ProcessResult, String>>>>,
    /// The answers each program gives in turn, before its steady answer.
    queues: Arc<Mutex<HashMap<String, VecDeque<Answer>>>>,
    /// Called with each launch of a client before it answers, as the client's own work in its home would be.
    on_launch: Arc<Mutex<Option<LaunchHook>>>,
    /// What the delegate does to its working directory when it runs, as a client that writes files would.
    delegate: Arc<Mutex<Option<DelegateAct>>>,
    /// Where the clock stands once a check command has run, by the command's text.
    after_check: Arc<Mutex<HashMap<String, i64>>>,
    /// How many times the client, once launched, runs the inner check's shim named in its prompt.
    shim_runs: Arc<Mutex<u32>>,
    /// The words the launcher was given for each check it confined, before its `--`.
    confined: Arc<Mutex<Vec<Vec<String>>>>,
    /// What the launcher answers when asked whether it can confine (`confine --check`), over its yes.
    launcher_check: Arc<Mutex<Option<ProcessResult>>>,
}

type LaunchHook = Arc<dyn Fn(&ProcessCommand) + Send + Sync>;

impl FakeProcess {
    /// Makes the program `command` answer `result` once, after the answers queued before it.
    fn queue(&self, command: &str, result: Result<ProcessResult, String>) {
        self.queues.lock().expect("the queues").entry(command.to_string()).or_default().push_back(result);
    }

    /// Every launch of a client, in order.
    fn launches(&self) -> Vec<ProcessCommand> {
        self.commands().into_iter().filter(|command| command.command != "sh").collect()
    }

    /// Makes the check command `command` answer `result`.
    fn answer_check(&self, command: &str, result: Result<ProcessResult, String>) {
        self.checks.lock().expect("the checks").insert(command.to_string(), result);
    }

    /// Moves the clock to `at` once the check command `command` has run.
    fn clock_after_check(&self, command: &str, at: i64) {
        self.after_check.lock().expect("the clock").insert(command.to_string(), at);
    }

    /// The check commands the gateway ran, in order.
    fn checks_run(&self) -> Vec<String> {
        self.commands().into_iter().filter(|command| command.command == "sh").map(|command| command.args[1].clone()).collect()
    }

    fn answer(&self, command: &str, result: Result<ProcessResult, String>) {
        self.answers.lock().expect("the answers").insert(command.to_string(), result);
    }

    fn commands(&self) -> Vec<ProcessCommand> {
        self.commands.lock().expect("the launches").clone()
    }

    /// What the client does to its working directory when it runs.
    fn delegate_does(&self, act: impl Fn(&str) + Send + Sync + 'static) {
        *self.delegate.lock().expect("the delegate") = Some(Arc::new(act));
    }

    /// Moves the clock on once the client has run, as the time passing in the world would.
    fn jump_to(&self, at: i64) {
        *self.jump.lock().expect("the jump") = Some(at);
    }

    /// The one check the gateway ran.
    fn check(&self) -> ProcessCommand {
        self.commands().into_iter().find(|command| command.command == "sh").expect("a check")
    }

    /// The one launch of the client.
    fn launch(&self) -> ProcessCommand {
        self.commands().into_iter().find(|command| command.command != "sh").expect("a launch")
    }
}

impl FakeProcess {
    /// Plays a delegate that runs the inner check's shim, named in its prompt, as often as the test says.
    fn run_the_shim(&self, command: &ProcessCommand) {
        let runs = *self.shim_runs.lock().expect("the shim runs");
        let prompt = command.stdin.clone().unwrap_or_default();
        let Some(path) = prompt.split("`sh ").nth(1).and_then(|rest| rest.split('`').next()) else { return };
        let dir = path.trim_end_matches("/inner-check.sh");
        for n in 0..runs {
            std::fs::write(format!("{dir}/req-{n}"), "").expect("a request");
            for _ in 0..400 {
                if std::path::Path::new(&format!("{dir}/res-{n}.code")).exists() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
        }
    }
}

impl Process for FakeProcess {
    fn resolve(&self, binary: &str) -> Option<String> {
        Some(format!("/bin/{binary}"))
    }

    fn exec(&self, command: &str, _args: &[&str], _timeout_ms: Option<u64>) -> Result<ProcessResult, String> {
        self.answers.lock().expect("the answers").get(command).cloned().unwrap_or_else(|| Err("no answer was stubbed".to_string()))
    }

    fn run(&self, command: &ProcessCommand) -> Result<ProcessResult, String> {
        // A check behind the launcher's confinement: the probe is fine, and the check is recorded as the `sh` it is,
        // with the words the launcher was given kept apart.
        if command.command.ends_with("agent-launcher") {
            if command.args.iter().any(|arg| arg == "--check") {
                if let Some(says) = self.launcher_check.lock().expect("the launcher").clone() {
                    return Ok(says);
                }
                return Ok(ProcessResult { stdout: "confine: ok".to_string(), stderr: String::new(), exit_code: 0, timed_out: false });
            }
            let at = command.args.iter().position(|arg| arg == "--").expect("a command after the dashes");
            self.confined.lock().expect("the confinements").push(command.args[..at].to_vec());
            let inner = ProcessCommand { command: "sh".to_string(), args: command.args[at + 2..].to_vec(), ..command.clone() };
            // From here it is the check like any other: its stubbed answer, queued or fixed, is its own.
            return self.run(&inner);
        }
        let (command, grants) = &super::confined::unwrapped(command);
        self.commands.lock().expect("the launches").push(command.clone());
        if !grants.is_empty() {
            self.grants.lock().expect("the grants").push(grants.clone());
        }
        if command.command != "sh" {
            let hook = self.on_launch.lock().expect("the hook").clone();
            if let Some(hook) = hook {
                hook(command);
            }
            let delegate = self.delegate.lock().expect("the delegate").clone();
            if let (Some(delegate), Some(cwd)) = (delegate, command.cwd.as_deref()) {
                delegate(cwd);
            }
            self.run_the_shim(command);
            let jump = *self.jump.lock().expect("the jump");
            if let Some(at) = jump {
                self.clock.store(at, Ordering::SeqCst);
                *self.jump.lock().expect("the jump") = None;
            }
        }
        if command.command == "sh" {
            if let Some(at) = command.args.get(1).and_then(|text| self.after_check.lock().expect("the clock").get(text).copied()) {
                self.clock.store(at, Ordering::SeqCst);
            }
            if let Some(answer) = command.args.get(1).and_then(|text| self.checks.lock().expect("the checks").get(text).cloned()) {
                return answer;
            }
        }
        if let Some(answer) = self.queues.lock().expect("the queues").get_mut(&command.command).and_then(VecDeque::pop_front) {
            return answer;
        }
        self.exec(&command.command, &[], command.timeout_ms)
    }
}

/// The real files, with one path's write refused: the only way to make the gateway's own write fail.
pub(super) struct RefusingFiles {
    pub(super) inner: SystemFiles,
    pub(super) refuse: String,
    /// Where a path's real path is said to be, whatever it is: a file swapped for a link after it was looked at.
    pub(super) elsewhere: Option<String>,
    /// A call that is refused outright: `kind`, `canonical-file` (the brief's own) or `canonical-dir` (the worktree's).
    pub(super) blind: &'static str,
    /// A path whose removal is refused after it was removed.
    pub(super) refuse_remove: String,
}

impl Files for RefusingFiles {
    fn read_text(&self, path: &str) -> Result<String, FsError> {
        self.inner.read_text(path)
    }
    fn write_atomic(&self, path: &str, content: &str) -> Result<(), FsError> {
        self.inner.write_atomic(path, content)
    }
    fn mkdir_all(&self, path: &str) -> Result<(), FsError> {
        if path.ends_with(&self.refuse) {
            return Err(FsError { code: "EACCES".to_string(), message: format!("EACCES: permission denied, mkdir '{path}'") });
        }
        self.inner.mkdir_all(path)
    }
    fn create_exclusive(&self, path: &str) -> Result<bool, FsError> {
        self.inner.create_exclusive(path)
    }
    fn remove_file(&self, path: &str) -> Result<(), FsError> {
        self.inner.remove_file(path)
    }
    fn modified_ms(&self, path: &str) -> Option<i64> {
        self.inner.modified_ms(path)
    }
    fn exists(&self, path: &str) -> Result<bool, FsError> {
        self.inner.exists(path)
    }
    fn append(&self, path: &str, content: &str) -> Result<(), FsError> {
        self.inner.append(path, content)
    }
    fn stamp(&self, path: &str) -> Option<FileStamp> {
        self.inner.stamp(path)
    }
    fn write_private(&self, path: &str, content: &str) -> Result<(), FsError> {
        self.inner.write_private(path, content)
    }
    fn write_text(&self, path: &str, content: &str) -> Result<(), FsError> {
        if path.ends_with(&self.refuse) {
            return Err(FsError { code: "EACCES".to_string(), message: format!("EACCES: permission denied, open '{path}'") });
        }
        self.inner.write_text(path, content)
    }
    fn temp_dir(&self, parent: &str, prefix: &str) -> Result<String, FsError> {
        if prefix.contains(&self.refuse) {
            return Err(FsError { code: "EACCES".to_string(), message: format!("EACCES: permission denied, mkdtemp '{parent}/{prefix}'") });
        }
        self.inner.temp_dir(parent, prefix)
    }
    fn remove(&self, path: &str) -> Result<(), FsError> {
        self.inner.remove(path)?;
        if !self.refuse_remove.is_empty() && path.ends_with(&self.refuse_remove) {
            return Err(FsError { code: "EBUSY".to_string(), message: format!("EBUSY: {path}") });
        }
        Ok(())
    }
    fn copy_tree_confined(&self, from: &str, from_root: &str, to: &str, to_root: &str) -> Result<(), FsError> {
        self.inner.copy_tree_confined(from, from_root, to, to_root)
    }
    fn list_dir(&self, path: &str) -> Result<Vec<String>, FsError> {
        self.inner.list_dir(path)
    }
    fn kind(&self, path: &str) -> Result<crate::ports::FileKind, FsError> {
        if self.blind == "kind" {
            return Err(FsError { code: "EIO".to_string(), message: "EIO: i/o error, lstat".to_string() });
        }
        self.inner.kind(path)
    }
    fn real_path(&self, path: &str) -> Result<String, FsError> {
        let brief = path.ends_with("delegate-brief.md");
        if (self.blind == "canonical-file" && brief) || (self.blind == "canonical-dir" && !brief) {
            return Err(FsError { code: "EIO".to_string(), message: "EIO: i/o error, realpath".to_string() });
        }
        match (&self.elsewhere, brief) {
            (Some(real), true) => Ok(real.clone()),
            _ => self.inner.real_path(path),
        }
    }
    fn read_prefix(&self, path: &str, max_bytes: u64) -> Result<(String, bool), FsError> {
        self.inner.read_prefix(path, max_bytes)
    }
}

/// A machine whose git, client and check the test chooses, and whose clock it can move.
struct WriteMachine {
    machine: Machine,
    git: FakeGit,
    process: FakeProcess,
    /// The waits the gateway asked its clock for.
    slept: Arc<Mutex<Vec<u64>>>,
}

fn machine() -> WriteMachine {
    let mut machine = Machine::new(DEFAULTS);
    let root = machine.sandbox.text();
    let clock = Arc::new(AtomicI64::new(now_ms()));
    let process = FakeProcess { clock: Arc::clone(&clock), ..FakeProcess::default() };
    let git = FakeGit::new(&format!("{root}/common"));
    let slept = Arc::new(Mutex::new(Vec::new()));
    machine.runtime.clock = Box::new(Movable(Arc::clone(&clock), Arc::clone(&slept)));
    machine.runtime.process = Box::new(process.clone());
    machine.runtime.git = Box::new(git.clone());
    // A confined Codex run links its home to the owner's login, which the owner has.
    std::fs::create_dir_all(format!("{root}/home/.codex")).expect("codex home");
    std::fs::write(format!("{root}/home/.codex/auth.json"), "{}").expect("codex login");
    machine.allow_everything("github.com/acme/x");
    WriteMachine { machine, git, process, slept }
}

impl WriteMachine {
    fn common(&self) -> String {
        format!("{}/common", self.machine.sandbox.text())
    }

    fn state(&self) -> String {
        format!("{}/state/agent-kit/model-gateway", self.machine.sandbox.text())
    }

    fn run(&self, input: &str) -> Result<Value, GatewayError> {
        RunCommand { runtime: &self.machine.runtime }.run(&parse(input).expect("JSON"))
    }

    /// The prompt the delegate was given.
    fn prompt(&self, result: &Value) -> String {
        let path = format!("{}/model-gateway/runs/{}/prompt.md", self.common(), text(result, "run_id"));
        std::fs::read_to_string(path).expect("the prompt")
    }

    /// The kept worktrees the run entered.
    fn kept(&self) -> Vec<Value> {
        let text = std::fs::read_to_string(format!("{}/kept-worktrees.json", self.state())).expect("the kept list");
        match parse(&text).expect("JSON") {
            Value::Obj(object) => match object.get("worktrees") {
                Some(Value::Arr(entries)) => entries.clone(),
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        }
    }
}

const CLAUDE_ANSWER: &str = r#"{"type":"result","result":"done\nSUMMARY: fine","usage":{"input_tokens":10,"output_tokens":5}}"#;

const CODEX_ANSWER: &str = "{\"item\":{\"id\":\"item_0\",\"text\":\"done\\nSUMMARY: fine\",\"type\":\"agent_message\"},\"type\":\"item.completed\"}\n{\"type\":\"turn.completed\",\"usage\":{\"input_tokens\":10,\"output_tokens\":5}}";

fn answer(stdout: &str) -> Result<ProcessResult, String> {
    Ok(ProcessResult { stdout: stdout.to_string(), stderr: String::new(), exit_code: 0, timed_out: false })
}

fn exited(exit_code: i32, stdout: &str, stderr: &str) -> Result<ProcessResult, String> {
    Ok(ProcessResult { stdout: stdout.to_string(), stderr: stderr.to_string(), exit_code, timed_out: false })
}

fn claude_write(extra: &str) -> String {
    format!(
        r#"{{"workflow":"w","client":"claude","mode":"write","model":"claude-sonnet-5-5","prompt":"p","repo":"/repo","base":"main","check":"make test","escalate":false{extra}}}"#
    )
}

fn codex_write(extra: &str) -> String {
    format!(
        r#"{{"workflow":"w","client":"codex","mode":"write","model":"gpt-5.5","prompt":"p","repo":"/repo","base":"main","check":"make test","escalate":false{extra}}}"#
    )
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.as_object().and_then(|object| object.get(key)).and_then(Value::as_str).unwrap_or_default()
}

fn member<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    value.as_object().and_then(|object| object.get(key))
}

fn staged(result: &Value) -> Vec<String> {
    match member(result, "staged_files") {
        Some(Value::Arr(files)) => files.iter().filter_map(Value::as_str).map(str::to_string).collect(),
        other => panic!("{other:?}"),
    }
}

fn check(result: &Value) -> &Value {
    member(result, "check").expect("a check")
}

#[test]
fn a_writing_run_works_in_a_worktree_of_its_own_and_stages_what_its_delegate_left() {
    let write = machine();
    write.process.answer("claude", answer(CLAUDE_ANSWER));
    write.process.answer("sh", exited(0, "all good\n", "warn\n"));
    write.git.set(|state| state.staged = Some(Ok(vec!["a.txt".to_string(), "b/c.txt".to_string()])));

    let result = write.run(&claude_write("")).expect("a result");

    let id = text(&result, "run_id").to_string();
    let worktree = format!("{}/worktrees/{id}", write.state());
    assert_eq!((text(&result, "status"), text(&result, "mode")), ("ok", "write"));
    // Regression: the worktree is outside the repository's git directory, where Claude Code refuses every edit.
    assert!(!worktree.starts_with(&write.common()), "{worktree}");
    assert_eq!(text(&result, "branch"), format!("gateway/{id}"));
    assert_eq!(text(&result, "worktree"), worktree);
    assert_eq!(staged(&result), vec!["a.txt".to_string(), "b/c.txt".to_string()]);
    assert_eq!(member(&result, "worktree_error"), None);
    assert_eq!(member(&result, "foreign_worktree"), None);
    // A writing run is never released, so it carries no cleanup warning.
    assert_eq!(member(&result, "cleanup_warning"), None);
    assert!(std::path::Path::new(&worktree).is_dir());

    let report = check(&result);
    let output_path = format!("{}/model-gateway/runs/{id}/check-output.txt", write.common());
    assert_eq!(text(report, "command"), "make test");
    assert_eq!(member(report, "exit_code"), Some(&Value::Num(0.0)));
    assert_eq!(text(report, "output_path"), output_path);
    assert_eq!(std::fs::read_to_string(&output_path).expect("the check's output"), "all good\nwarn\n");

    // The check runs in the worktree, with the mark that stops a delegate delegating on, held to the run's limit.
    let check = write.process.check();
    assert_eq!(check.args, vec!["-c".to_string(), "make test".to_string()]);
    assert_eq!(check.cwd.as_deref(), Some(worktree.as_str()));
    assert_eq!(check.env.get("AGENT_KIT_DELEGATION").map(String::as_str), Some("1"));
    assert_eq!(check.timeout_ms, Some(900_000));

    // The worktree is created off the caller's base, on a branch of its own, and staged against that base.
    let calls = write.git.calls();
    assert!(calls.contains(&format!("create /repo {worktree} gateway/{id} main")), "{calls:?}");
    assert!(calls.contains(&format!("stage {worktree}")), "{calls:?}");
    assert!(calls.contains(&format!("staged {worktree} main")), "{calls:?}");

    // It is entered in the kept list at once, in the node runner's member order.
    let kept = write.kept();
    assert_eq!(kept.len(), 1);
    let entry = kept[0].as_object().expect("an entry");
    let keys: Vec<&str> = entry.entries().into_iter().map(|(key, _)| key).collect();
    assert_eq!(keys.join(","), "at,branch,path,repo,run_id,workflow");
    assert_eq!(entry.get("at").and_then(Value::as_str), Some("2026-11-04T10:00:00.000Z"));
    assert_eq!(entry.get("branch").and_then(Value::as_str), Some(format!("gateway/{id}").as_str()));
    assert_eq!(entry.get("path").and_then(Value::as_str), Some(worktree.as_str()));
    assert_eq!(entry.get("repo").and_then(Value::as_str), Some("/repo"));
    assert_eq!(entry.get("run_id").and_then(Value::as_str), Some(id.as_str()));
    assert_eq!(entry.get("workflow").and_then(Value::as_str), Some("w"));

    // A writing delegate is told where it may edit, and that committing is not its to do.
    let prompt = write.prompt(&result);
    assert!(prompt.contains("Edit only files inside the working directory. Do not commit."), "{prompt}");
    assert!(!prompt.contains("commit it on the branch you are on"), "{prompt}");

    // The ledger line is the one every run leaves.
    assert!(write.machine.ledger_text().contains(r#""outcome":"ok""#), "{}", write.machine.ledger_text());
    assert!(write.machine.ledger_text().contains(r#""mode":"write""#), "{}", write.machine.ledger_text());
}

#[test]
fn a_codex_writing_run_gets_the_git_directories_it_may_write_and_the_brief_cut_at_the_limit() {
    let write = machine();
    write.machine.write_grants(&[grant(5.0, 600.0)]);
    write.process.answer("codex", answer(CODEX_ANSWER));
    write.process.answer("sh", exited(0, "", ""));
    let common = write.common();
    // The reflog directory of the `gateway` branches exists once a branch was made there; it is granted only then.
    std::fs::create_dir_all(format!("{common}/logs/refs/heads/gateway")).expect("the reflog directory");
    write.git.set(|state| {
        state.git_dir = Some(Ok(format!("{common}/repo/.git/worktrees/one")));
        state.brief = Some("x".repeat(20_001));
    });

    let result = write.run(&codex_write("")).expect("a result");

    assert_eq!(text(&result, "status"), "ok");
    let launch = write.process.launch();
    let dirs = [
        format!("{common}/repo/.git/worktrees/one"),
        format!("{common}/objects"),
        format!("{common}/refs/heads/gateway"),
        format!("{common}/logs/refs/heads/gateway"),
    ];
    // Codex's own sandbox is off inside the launcher's, which is told the worktree and these git directories are writable.
    assert!(!launch.args.contains(&"--add-dir".to_string()));
    let granted = super::confined::grant_values(&write.process.grants.lock().expect("the grants")[0], "--write");
    assert_eq!(granted[1..1 + dirs.len()], dirs[..]);
    // Never the owner's refs, the packed refs, `info`, or the common directory: the run can only move its own branch.
    assert!(granted.iter().all(|path| path != &format!("{common}/refs") && path != &format!("{common}/logs") && path != &common), "{granted:?}");
    assert!(!granted.iter().any(|path| path.ends_with("/packed-refs") || path.ends_with("/info") || path.ends_with("/refs/heads")), "{granted:?}");
    // The brief follows the caller's prompt, cut at the limit, and the rule says the delegate commits its own change.
    let prompt = write.prompt(&result);
    assert!(prompt.contains(&format!("\n{}\n{BRIEF_CLOSE}", "x".repeat(20_000))), "{}", &prompt[..40]);
    assert!(!prompt.contains(&"x".repeat(20_001)));
    assert!(prompt.contains("commit it on the branch you are on"), "{prompt}");
    // The grant holds the check to the time it leaves.
    assert_eq!(write.process.check().timeout_ms, Some(600_000));
}

#[test]
fn a_codex_run_whose_git_directories_cannot_be_read_gets_no_directories_but_still_its_brief() {
    let write = machine();
    write.machine.write_grants(&[grant(5.0, 600.0)]);
    write.process.answer("codex", answer(CODEX_ANSWER));
    write.process.answer("sh", exited(0, "", ""));
    write.git.set(|state| {
        state.git_dir = Some(Err("no git directory".to_string()));
        state.brief = Some("the brief".to_string());
    });

    let result = write.run(&codex_write("")).expect("a result");

    assert_eq!(text(&result, "status"), "ok");
    assert!(!write.process.launch().args.contains(&"--add-dir".to_string()));
    let granted = super::confined::grant_values(&write.process.grants.lock().expect("the grants")[0], "--write");
    assert!(!granted.iter().any(|path| path.contains("/objects") || path.contains("/refs")), "{granted:?}");
    let prompt = write.prompt(&result);
    assert!(prompt.contains("\nthe brief\n"), "{prompt}");
    assert!(prompt.contains("Do not commit."), "{prompt}");
}

#[test]
fn a_codex_run_whose_git_directory_is_the_common_one_gets_neither() {
    let write = machine();
    write.machine.write_grants(&[grant(5.0, 600.0)]);
    write.process.answer("codex", answer(CODEX_ANSWER));
    write.process.answer("sh", exited(0, "", ""));
    let common = write.common();
    write.git.set(|state| state.git_dir = Some(Ok(common.clone())));

    let result = write.run(&codex_write("")).expect("a result");

    assert_eq!(text(&result, "status"), "ok");
    assert!(!write.process.launch().args.contains(&"--add-dir".to_string()));
    assert!(write.prompt(&result).contains("Do not commit."));
}

#[test]
fn a_codex_run_with_no_brief_gets_the_rule_but_no_brief() {
    let write = machine();
    write.machine.write_grants(&[grant(5.0, 600.0)]);
    write.process.answer("codex", answer(CODEX_ANSWER));
    write.process.answer("sh", exited(0, "", ""));
    let common = write.common();
    write.git.set(|state| state.git_dir = Some(Ok(format!("{common}/repo/.git/worktrees/one"))));

    let result = write.run(&codex_write("")).expect("a result");

    let prompt = write.prompt(&result);
    assert!(!prompt.contains("---"), "{prompt}");
    assert!(prompt.contains("commit it on the branch you are on"), "{prompt}");
}

#[test]
fn a_brief_that_cannot_be_read_is_no_brief() {
    let write = machine();
    write.machine.write_grants(&[grant(5.0, 600.0)]);
    write.process.answer("codex", answer(CODEX_ANSWER));
    write.process.answer("sh", exited(0, "", ""));
    let common = write.common();
    write.git.set(|state| {
        state.git_dir = Some(Ok(format!("{common}/repo/.git/worktrees/one")));
        state.brief_is_dir = true;
    });

    let result = write.run(&codex_write("")).expect("a result");

    let prompt = write.prompt(&result);
    assert!(!prompt.contains("---"), "{prompt}");
    assert!(prompt.contains("commit it on the branch you are on"), "{prompt}");
}

#[test]
fn a_worktree_that_cannot_be_created_is_a_worktree_failure_and_leaves_no_directory() {
    let write = machine();
    write.process.answer("claude", answer(CLAUDE_ANSWER));
    write.git.set(|state| state.create = Some(Err("no room".to_string())));

    let error = write.run(&claude_write("")).expect_err("worktree failure");

    assert_eq!((error.code.as_str(), error.message.as_str()), ("worktree-failed", "/repo: cannot create a worktree off main: no room"));
    let worktrees = format!("{}/worktrees", write.state());
    let left: Vec<_> = std::fs::read_dir(&worktrees).expect("the worktrees directory").flatten().collect();
    assert!(left.is_empty(), "{left:?}");
    // Nothing was launched, staged or checked.
    assert!(write.process.commands().is_empty());
    assert!(write.machine.ledger().is_empty());
}

#[test]
fn a_kept_list_that_cannot_take_the_worktree_removes_it_and_its_branch_and_propagates() {
    let write = machine();
    write.process.answer("claude", answer(CLAUDE_ANSWER));
    write.machine.write_at(&format!("{}/kept-worktrees.json", write.state()), "not json");

    let error = write.run(&claude_write("")).expect_err("the kept list refuses it");

    assert_eq!(error.code, "invalid-config");
    assert!(error.message.contains("not JSON"), "{}", error.message);
    let calls = write.git.calls();
    let removed = calls.iter().find(|call| call.starts_with("remove /repo ")).expect("the worktree is removed");
    let branch = calls.iter().find(|call| call.starts_with("branch /repo gateway/")).expect("the branch is removed");
    assert!(removed.contains(&format!("{}/worktrees/", write.state())), "{removed}");
    let run_id = removed.rsplit('/').next().expect("the run id");
    assert_eq!(branch, &format!("branch /repo gateway/{run_id}"));
    assert!(write.process.commands().is_empty());
}

#[test]
fn a_kept_list_that_cannot_take_the_worktree_keeps_the_lists_own_error_when_git_cannot_undo_it() {
    let write = machine();
    write.process.answer("claude", answer(CLAUDE_ANSWER));
    write.machine.write_at(&format!("{}/kept-worktrees.json", write.state()), "not json");
    write.git.set(|state| {
        state.remove = Some(Err("busy".to_string()));
        state.branch = Some(Err("checked out".to_string()));
    });

    let error = write.run(&claude_write("")).expect_err("the kept list refuses it");

    assert_eq!(error.code, "invalid-config");
}

#[test]
fn a_repository_whose_worktrees_cannot_be_listed_is_refused_before_anything_is_taken() {
    let write = machine();
    write.process.answer("claude", answer(CLAUDE_ANSWER));
    write.git.set(|state| state.worktrees = Some(Err("bad listing".to_string())));

    let error = write.run(&claude_write("")).expect_err("the listing refuses the run");

    assert_eq!((error.code.as_str(), error.message.as_str()), ("worktree-failed", "/repo: cannot list the worktrees to watch: bad listing"));
    assert!(write.machine.ledger().is_empty());
    assert!(write.process.commands().is_empty());
}

#[test]
fn a_worktree_whose_status_cannot_be_read_is_refused() {
    let write = machine();
    write.process.answer("claude", answer(CLAUDE_ANSWER));
    write.git.set(|state| {
        state.worktrees = Some(Ok(vec!["/other".to_string()]));
        state.statuses.insert("/other".to_string(), vec![Err("gone".to_string())]);
    });

    let error = write.run(&claude_write("")).expect_err("the status refuses the run");

    assert_eq!((error.code.as_str(), error.message.as_str()), ("worktree-failed", "/repo: cannot read the status of /other: gone"));
    assert!(write.machine.ledger().is_empty());
}

#[test]
fn a_worktree_whose_git_directory_cannot_be_recorded_is_refused() {
    let write = machine();
    write.process.answer("claude", answer(CLAUDE_ANSWER));
    write.git.set(|state| {
        state.worktrees = Some(Ok(vec!["/other".to_string()]));
        state.seal = Some(Err("pointer rewritten".to_string()));
    });

    let error = write.run(&claude_write("")).expect_err("the record refuses the run");

    assert_eq!((error.code.as_str(), error.message.as_str()), ("worktree-failed", "/repo: cannot record the git directory of /other: pointer rewritten"));
    assert!(write.machine.ledger().is_empty());
}

#[test]
fn the_gateways_own_worktrees_are_not_watched() {
    let write = machine();
    write.process.answer("claude", answer(CLAUDE_ANSWER));
    write.process.answer("sh", exited(0, "", ""));
    // Where this gateway makes them, and where older gateways made them, in the repository's git directory.
    let kept = format!("{}/worktrees", write.state());
    let legacy = format!("{}/model-gateway/worktrees", write.common());
    write.git.set(|state| {
        state.worktrees = Some(Ok(vec![kept.clone(), format!("{kept}/one"), legacy.clone(), format!("{legacy}/two"), "/other".to_string()]));
        state.statuses.insert("/other".to_string(), vec![Ok(String::new())]);
    });

    let result = write.run(&claude_write("")).expect("a result");

    assert_eq!(text(&result, "status"), "ok");
    let statuses: Vec<String> = write.git.calls().into_iter().filter(|call| call.starts_with("status ")).collect();
    // Read before the delegate runs and again when it ends, for the one checkout watched.
    assert_eq!(statuses, vec!["status /other".to_string(), "status /other".to_string()]);
}

#[test]
fn a_change_in_another_checkout_fails_the_run_and_names_it() {
    let write = machine();
    write.process.answer("claude", answer(CLAUDE_ANSWER));
    write.process.answer("sh", exited(0, "", ""));
    write.git.set(|state| {
        state.worktrees = Some(Ok(vec!["/other".to_string()]));
        state.statuses.insert("/other".to_string(), vec![Ok(String::new()), Ok(" M file\n".to_string())]);
        state.staged = Some(Ok(vec!["a.txt".to_string()]));
    });

    let result = write.run(&claude_write("")).expect("a result");

    assert_eq!((text(&result, "status"), text(&result, "reason")), ("failed", "foreign-worktree-change"));
    assert_eq!(text(&result, "foreign_worktree"), "/other");
    assert_eq!(staged(&result), vec!["a.txt".to_string()]);
    // The delegate's own work is still staged, and no check runs beside a foreign change.
    assert_eq!(member(&result, "check"), None);
    assert!(write.git.calls().iter().any(|call| call == &format!("stage {}", text(&result, "worktree"))));
}

#[test]
fn a_foreign_change_is_reported_before_the_delegates_own_failure_and_leaves_nothing_staged() {
    let write = machine();
    write.process.answer("claude", exited(1, "", "boom"));
    write.git.set(|state| {
        state.worktrees = Some(Ok(vec!["/other".to_string()]));
        state.statuses.insert("/other".to_string(), vec![Ok(String::new()), Ok(" M file\n".to_string())]);
    });

    let result = write.run(&claude_write("")).expect("a result");

    assert_eq!((text(&result, "status"), text(&result, "reason")), ("failed", "foreign-worktree-change"));
    assert_eq!(staged(&result), Vec::<String>::new());
    assert!(!write.git.calls().iter().any(|call| call.starts_with("stage ")));
}

#[test]
fn another_runs_throwaway_worktree_is_not_a_change_beside_the_run() {
    let write = machine();
    write.process.answer("claude", answer(CLAUDE_ANSWER));
    write.process.answer("sh", exited(0, "", ""));
    write.git.set(|state| {
        // A read-only run's throwaway worktree comes and goes while this run works: its status is never read.
        state.worktrees = Some(Ok(vec!["/tmp/model-gateway-worktree-Ab12Cd".to_string()]));
        state.staged = Some(Ok(vec!["a.txt".to_string()]));
    });

    let result = write.run(&claude_write("")).expect("a result");

    assert_eq!(text(&result, "status"), "ok");
    assert!(!write.git.calls().iter().any(|call| call.starts_with("status /tmp/model-gateway-worktree-")));
    assert_eq!(member(&result, "foreign_worktree"), None);
}

#[test]
fn a_provider_refusal_is_reported_as_such_whatever_changed_beside_the_run() {
    let write = machine();
    write.process.answer("claude", exited(1, "", "429 Too Many Requests"));
    write.git.set(|state| {
        state.worktrees = Some(Ok(vec!["/other".to_string()]));
        state.statuses.insert("/other".to_string(), vec![Ok(String::new()), Ok(" M file\n".to_string())]);
    });

    let result = write.run(&claude_write("")).expect("a result");

    assert_eq!((text(&result, "status"), text(&result, "reason")), ("failed", "rate-limited"));
    assert_eq!(member(&result, "foreign_worktree"), None);
}

#[test]
fn a_checkout_that_cannot_be_read_at_the_end_counts_as_changed() {
    let write = machine();
    write.process.answer("claude", answer(CLAUDE_ANSWER));
    write.process.answer("sh", exited(0, "", ""));
    write.git.set(|state| {
        state.worktrees = Some(Ok(vec!["/other".to_string()]));
        state.statuses.insert("/other".to_string(), vec![Ok(String::new()), Err("gone".to_string())]);
    });

    let result = write.run(&claude_write("")).expect("a result");

    assert_eq!(text(&result, "reason"), "foreign-worktree-change");
    assert_eq!(text(&result, "foreign_worktree"), "/other");
}

#[test]
fn a_worktree_that_cannot_be_staged_fails_the_run_with_stage_failed() {
    let write = machine();
    write.process.answer("claude", answer(CLAUDE_ANSWER));
    write.process.answer("sh", exited(0, "", ""));
    write.git.set(|state| state.stage = Some(Err("no room".to_string())));

    let result = write.run(&claude_write("")).expect("a result");

    assert_eq!((text(&result, "status"), text(&result, "reason")), ("failed", "stage-failed"));
    assert_eq!(staged(&result), Vec::<String>::new());
    assert_eq!(text(&result, "worktree_error"), "no room");
    // The check still runs, and its report goes out beside the failure.
    assert_eq!(member(check(&result), "exit_code"), Some(&Value::Num(0.0)));
}

#[test]
fn a_worktree_whose_git_changes_while_it_is_listed_fails_the_run_as_tampered_and_lists_nothing() {
    let write = machine();
    write.process.answer("claude", answer(CLAUDE_ANSWER));
    write.process.answer("sh", exited(0, "", ""));
    // The check before staging passes; the one after the last git call does not.
    write.git.set(|state| {
        state.staged = Some(Ok(vec!["work.txt".to_string()]));
        state.verifies = vec![Ok(()), Err("worktree-git-tampered: the pointer changed".to_string())];
    });

    let result = write.run(&claude_write("")).expect("a result");

    assert_eq!((text(&result, "status"), text(&result, "reason")), ("failed", "worktree-git-tampered"));
    assert_eq!(staged(&result), Vec::<String>::new());
    assert_eq!(text(&result, "worktree_error"), "worktree-git-tampered: the pointer changed");
}

#[test]
fn a_worktree_that_cannot_be_listed_is_staged_but_unlisted() {
    let write = machine();
    write.process.answer("claude", answer(CLAUDE_ANSWER));
    write.process.answer("sh", exited(0, "", ""));
    write.git.set(|state| state.staged = Some(Err("bad listing".to_string())));

    let result = write.run(&claude_write("")).expect("a result");

    assert_eq!((text(&result, "status"), text(&result, "reason")), ("failed", "stage-list-failed"));
    assert_eq!(member(&result, "staged_files"), Some(&Value::Null));
    assert_eq!(text(&result, "worktree_error"), "bad listing");
}

#[test]
fn a_check_that_fails_fails_the_run_with_check_failed() {
    let write = machine();
    write.process.answer("claude", answer(CLAUDE_ANSWER));
    write.process.answer("sh", exited(2, "one failure\n", ""));
    write.git.set(|state| state.staged = Some(Ok(vec!["a.txt".to_string()])));

    let result = write.run(&claude_write("")).expect("a result");

    assert_eq!((text(&result, "status"), text(&result, "reason")), ("failed", "check-failed"));
    assert_eq!(member(check(&result), "exit_code"), Some(&Value::Num(2.0)));
    assert_eq!(staged(&result), vec!["a.txt".to_string()]);
    assert_eq!(member(&result, "worktree_error"), None);
    let output = format!("{}/model-gateway/runs/{}/check-output.txt", write.common(), text(&result, "run_id"));
    assert_eq!(std::fs::read_to_string(output).expect("the check's output"), "one failure\n");
}

/// A writing run whose check is the two stages `compile` and `test`.
fn staged_write() -> String {
    claude_write(r#","check":[{"name":"compile","command":"cargo check"},{"name":"test","command":"cargo test"}]"#).replace(r#""check":"make test","#, "")
}

fn stage_member<'a>(result: &'a Value, index: usize, key: &str) -> Option<&'a Value> {
    match member(check(result), "stages") {
        Some(Value::Arr(stages)) => stages.get(index).and_then(|stage| member(stage, key)),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_staged_check_that_fails_in_its_first_stage_runs_no_later_stage() {
    let write = machine();
    write.process.answer("claude", answer(CLAUDE_ANSWER));
    write.process.answer_check("cargo check", exited(101, "", "error[E0308]: mismatched types\n"));
    write.process.answer_check("cargo test", exited(0, "tests pass\n", ""));

    let result = write.run(&staged_write()).expect("a result");

    assert_eq!((text(&result, "status"), text(&result, "reason")), ("failed", "check-failed"));
    assert_eq!(write.process.checks_run(), vec!["cargo check".to_string()]);
    let report = check(&result);
    assert_eq!(text(report, "failed_stage"), "compile");
    assert_eq!(member(report, "exit_code"), Some(&Value::Num(101.0)));
    assert_eq!(member(report, "stages").and_then(|stages| if let Value::Arr(items) = stages { Some(items.len()) } else { None }), Some(1));
    assert_eq!(stage_member(&result, 0, "name"), Some(&Value::str("compile")));
    assert_eq!(stage_member(&result, 0, "exit_code"), Some(&Value::Num(101.0)));
    let runs = format!("{}/model-gateway/runs/{}", write.common(), text(&result, "run_id"));
    assert_eq!(text(report, "output_path"), format!("{runs}/check-output.txt"));
    assert_eq!(stage_member(&result, 0, "output_path"), Some(&Value::str(&format!("{runs}/check-output-compile.txt"))));
    assert_eq!(std::fs::read_to_string(format!("{runs}/check-output-compile.txt")).expect("the stage's output"), "error[E0308]: mismatched types\n");
    assert_eq!(std::fs::read_to_string(format!("{runs}/check-output.txt")).expect("the failing stage's output"), "error[E0308]: mismatched types\n");
    assert!(!std::path::Path::new(&format!("{runs}/check-output-test.txt")).exists());
}

#[test]
fn a_staged_check_whose_stages_all_pass_is_ok_and_keeps_each_stages_output() {
    let write = machine();
    write.process.answer("claude", answer(CLAUDE_ANSWER));
    write.process.answer_check("cargo check", exited(0, "compiled\n", ""));
    write.process.answer_check("cargo test", exited(0, "tests pass\n", ""));

    let result = write.run(&staged_write()).expect("a result");

    assert_eq!(text(&result, "status"), "ok");
    assert_eq!(member(&result, "reason"), None);
    assert_eq!(write.process.checks_run(), vec!["cargo check".to_string(), "cargo test".to_string()]);
    let report = check(&result);
    assert_eq!(member(report, "failed_stage"), None);
    assert_eq!(member(report, "exit_code"), Some(&Value::Num(0.0)));
    assert_eq!(text(report, "command"), "cargo check && cargo test");
    assert_eq!(stage_member(&result, 0, "name"), Some(&Value::str("compile")));
    assert_eq!(stage_member(&result, 1, "name"), Some(&Value::str("test")));
    assert_eq!(stage_member(&result, 1, "exit_code"), Some(&Value::Num(0.0)));
    let runs = format!("{}/model-gateway/runs/{}", write.common(), text(&result, "run_id"));
    assert_eq!(std::fs::read_to_string(format!("{runs}/check-output-compile.txt")).expect("compile"), "compiled\n");
    assert_eq!(std::fs::read_to_string(format!("{runs}/check-output-test.txt")).expect("test"), "tests pass\n");
    // The run's own check output is the last stage's.
    assert_eq!(std::fs::read_to_string(format!("{runs}/check-output.txt")).expect("the check's output"), "tests pass\n");
    // The input as the run kept it still holds the stages.
    let input = std::fs::read_to_string(format!("{runs}/input.json")).expect("input.json");
    assert!(input.contains(r#""name": "compile""#), "{input}");
}

#[test]
fn a_staged_check_that_fails_in_a_later_stage_names_that_stage() {
    let write = machine();
    write.process.answer("claude", answer(CLAUDE_ANSWER));
    write.process.answer_check("cargo check", exited(0, "compiled\n", ""));
    write.process.answer_check("cargo test", exited(1, "1 failed\n", ""));

    let result = write.run(&staged_write()).expect("a result");

    assert_eq!((text(&result, "status"), text(&result, "reason")), ("failed", "check-failed"));
    assert_eq!(write.process.checks_run().len(), 2);
    assert_eq!(text(check(&result), "failed_stage"), "test");
    assert_eq!(member(check(&result), "exit_code"), Some(&Value::Num(1.0)));
}

fn staged_codex() -> String {
    codex_write(r#","check":[{"name":"compile","command":"cargo check"},{"name":"test","command":"cargo test"}]"#).replace(r#""check":"make test","#, "")
}

fn stage_count(result: &Value) -> usize {
    match member(check(result), "stages") {
        Some(Value::Arr(stages)) => stages.len(),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_staged_check_lists_and_joins_only_the_stages_that_ran() {
    let write = machine();
    write.process.answer("claude", answer(CLAUDE_ANSWER));
    write.process.answer_check("cargo check", exited(101, "", "error: broken\n"));

    let result = write.run(&staged_write()).expect("a result");

    assert_eq!(text(check(&result), "command"), "cargo check");
    assert_eq!(stage_count(&result), 1);
}

#[test]
fn a_grant_that_lapses_between_two_stages_ends_the_check_as_grant_expired_with_the_stages_that_ran() {
    let write = machine();
    write.machine.write_grants(&[grant(5.0, 600.0)]);
    write.process.answer("codex", answer(CODEX_ANSWER));
    write.process.answer_check("cargo check", exited(0, "compiled\n", ""));
    write.process.answer_check("cargo test", exited(0, "tests pass\n", ""));
    // The first stage takes the rest of the grant.
    write.process.clock_after_check("cargo check", now_ms() + 600_000);

    let result = write.run(&staged_codex()).expect("a result");

    assert_eq!((text(&result, "status"), text(&result, "reason")), ("failed", "grant-expired"));
    assert_eq!(write.process.checks_run(), vec!["cargo check".to_string()]);
    assert_eq!(stage_count(&result), 1);
    assert_eq!(member(check(&result), "exit_code"), Some(&Value::Num(0.0)));
    assert_eq!(member(check(&result), "failed_stage"), None);
    assert_eq!(text(check(&result), "command"), "cargo check");
}

#[test]
fn a_lapsed_grant_is_grant_expired_even_when_the_checks_output_could_not_be_kept() {
    let mut write = machine();
    write.machine.write_grants(&[grant(5.0, 600.0)]);
    write.process.answer("codex", answer(CODEX_ANSWER));
    write.process.answer_check("cargo check", exited(0, "compiled\n", ""));
    write.process.clock_after_check("cargo check", now_ms() + 600_000);
    let root = write.machine.sandbox.text();
    write.machine.runtime.files = Box::new(RefusingFiles { inner: SystemFiles { cwd: root }, refuse: "check-output.txt".to_string(), elsewhere: None, blind: "", refuse_remove: String::new() });

    let result = write.run(&staged_codex()).expect("a result");

    // One precedence for every way the grant ends a check; the file system's message is still there.
    assert_eq!((text(&result, "status"), text(&result, "reason")), ("failed", "grant-expired"));
    assert!(text(&result, "worktree_error").contains("check-output.txt"), "{result:?}");
}

#[test]
fn a_stage_that_cannot_start_reports_127_and_names_the_stage() {
    let write = machine();
    write.process.answer("claude", answer(CLAUDE_ANSWER));
    write.process.answer_check("cargo check", exited(0, "compiled\n", ""));
    write.process.answer_check("cargo test", Err("spawn sh ENOENT".to_string()));

    let result = write.run(&staged_write()).expect("a result");

    assert_eq!((text(&result, "status"), text(&result, "reason")), ("failed", "check-failed"));
    assert_eq!(text(check(&result), "failed_stage"), "test");
    assert_eq!(member(check(&result), "exit_code"), Some(&Value::Num(127.0)));
    assert_eq!(stage_member(&result, 1, "exit_code"), Some(&Value::Num(127.0)));
    let runs = format!("{}/model-gateway/runs/{}", write.common(), text(&result, "run_id"));
    assert_eq!(std::fs::read_to_string(format!("{runs}/check-output-test.txt")).expect("the stage's output"), "spawn sh ENOENT");
}

#[test]
fn every_stage_gets_what_is_left_of_the_checks_one_budget() {
    let write = machine();
    write.process.answer("claude", answer(CLAUDE_ANSWER));
    write.process.answer_check("cargo check", exited(0, "", ""));
    write.process.answer_check("cargo test", exited(0, "", ""));
    // The first stage takes 40 of the 100 seconds the check has in all.
    write.process.clock_after_check("cargo check", now_ms() + 40_000);

    let result = write.run(&staged_write().replace(r#""escalate":false"#, r#""escalate":false,"time_limit_s":100"#)).expect("a result");

    assert_eq!(text(&result, "status"), "ok");
    let timeouts: Vec<Option<u64>> = write.process.commands().iter().filter(|command| command.command == "sh").map(|command| command.timeout_ms).collect();
    assert_eq!(timeouts, vec![Some(100_000), Some(60_000)]);
}

#[test]
fn a_stage_that_finds_the_checks_budget_used_up_does_not_start_and_the_check_fails() {
    let write = machine();
    write.process.answer("claude", answer(CLAUDE_ANSWER));
    write.process.answer_check("cargo check", exited(0, "", ""));
    write.process.answer_check("cargo test", exited(0, "", ""));
    write.process.clock_after_check("cargo check", now_ms() + 100_000);

    let result = write.run(&staged_write().replace(r#""escalate":false"#, r#""escalate":false,"time_limit_s":100"#)).expect("a result");

    // A check never passes for want of time: the stage that could not start is the failed one.
    assert_eq!((text(&result, "status"), text(&result, "reason")), ("failed", "check-failed"));
    assert_eq!(write.process.checks_run(), vec!["cargo check".to_string()]);
    assert_eq!(text(check(&result), "failed_stage"), "test");
    assert_eq!(member(check(&result), "exit_code"), Some(&Value::Num(124.0)));
    let runs = format!("{}/model-gateway/runs/{}", write.common(), text(&result, "run_id"));
    assert!(std::fs::read_to_string(format!("{runs}/check-output-test.txt")).expect("the stage's output").contains("time limit was spent"));
}

#[test]
fn a_staged_check_under_repair_keeps_each_rounds_stage_files_and_tells_the_model_the_failing_stage() {
    let write = machine();
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.queue("sh", exited(0, "compiled\n", ""));
    write.process.queue("sh", exited(1, "error: test x failed\n", ""));
    write.process.queue("sh", exited(0, "compiled again\n", ""));
    write.process.queue("sh", exited(0, "tests pass\n", ""));
    let input = claude_write(r#","check":[{"name":"compile","command":"cargo check"},{"name":"test","command":"cargo test"}],"repair":{"max_rounds":2}"#).replace(r#""check":"make test","#, "");

    let result = write.run(&input).expect("a result");

    assert_eq!(text(&result, "status"), "ok");
    let launches = write.process.launches();
    assert_eq!(launches.len(), 2);
    let told = launches[1].stdin.clone().expect("a prompt");
    assert!(told.contains("stage `test`") && told.contains("error: test x failed") && !told.contains("compiled"), "{told}");
    let list = rounds(&result);
    assert_eq!(text(list[0], "failed_stage"), "test");
    assert_eq!(member(list[1], "failed_stage"), None);
    let runs = format!("{}/model-gateway/runs/{}", write.common(), text(&result, "run_id"));
    let read = |name: &str| std::fs::read_to_string(format!("{runs}/{name}")).unwrap_or_else(|_| panic!("{name}"));
    assert_eq!(read("check-output-r0-compile.txt"), "compiled\n");
    assert_eq!(read("check-output-r0-test.txt"), "error: test x failed\n");
    assert_eq!(read("check-output-r1-compile.txt"), "compiled again\n");
    assert_eq!(read("check-output-r1-test.txt"), "tests pass\n");
    assert_eq!(read("check-output-r0.txt"), "error: test x failed\n");
    assert_eq!(read("check-output.txt"), "tests pass\n");
}

#[test]
fn a_grant_that_lapses_between_stages_ends_the_check_there_with_the_stages_that_ran() {
    let write = machine();
    write.machine.write_grants(&[grant(5.0, 600.0)]);
    write.process.answer("codex", answer(CODEX_ANSWER));
    write.process.answer_check("cargo check", exited(0, "compiled\n", ""));
    write.process.answer_check("cargo test", exited(0, "tests pass\n", ""));
    // The first stage runs the grant out.
    write.process.clock_after_check("cargo check", now_ms() + 700_000);

    let result = write.run(&codex_write("").replace(r#""check":"make test""#, r#""check":[{"name":"compile","command":"cargo check"},{"name":"test","command":"cargo test"}]"#)).expect("a result");

    assert_eq!((text(&result, "status"), text(&result, "reason")), ("failed", "grant-expired"));
    assert_eq!(write.process.checks_run(), vec!["cargo check".to_string()]);
    let report = check(&result);
    assert_eq!(member(report, "failed_stage"), None);
    assert_eq!(member(report, "exit_code"), Some(&Value::Num(0.0)));
    assert_eq!(member(report, "stages").and_then(|stages| if let Value::Arr(items) = stages { Some(items.len()) } else { None }), Some(1));
    let runs = format!("{}/model-gateway/runs/{}", write.common(), text(&result, "run_id"));
    assert_eq!(std::fs::read_to_string(format!("{runs}/check-output.txt")).expect("the check's output"), "compiled\n");
    assert!(!std::path::Path::new(&format!("{runs}/check-output-test.txt")).exists());
}

#[test]
fn the_stages_share_one_time_limit_and_a_stage_that_finds_it_spent_fails_unstarted() {
    let write = machine();
    write.process.answer("claude", answer(CLAUDE_ANSWER));
    write.process.answer_check("cargo check", exited(0, "compiled\n", ""));
    write.process.answer_check("cargo test", exited(0, "tests pass\n", ""));
    write.process.answer_check("cargo doc", exited(0, "documented\n", ""));
    // The first stage takes 400 of the 600 seconds, the second all that is left.
    write.process.clock_after_check("cargo check", now_ms() + 400_000);
    write.process.clock_after_check("cargo test", now_ms() + 800_000);
    let input = claude_write(r#","time_limit_s":600,"check":[{"name":"compile","command":"cargo check"},{"name":"test","command":"cargo test"},{"name":"doc","command":"cargo doc"}]"#).replace(r#""check":"make test","#, "");

    let result = write.run(&input).expect("a result");

    assert_eq!((text(&result, "status"), text(&result, "reason")), ("failed", "check-failed"));
    let timeouts: Vec<Option<u64>> = write.process.commands().iter().filter(|command| command.command == "sh").map(|command| command.timeout_ms).collect();
    assert_eq!(timeouts.len(), 2);
    assert_eq!(timeouts[0], Some(600_000));
    assert!(timeouts[1].expect("a limit") <= 200_000, "{timeouts:?}");
    assert_eq!(write.process.checks_run(), vec!["cargo check".to_string(), "cargo test".to_string()]);
    assert_eq!(text(check(&result), "failed_stage"), "doc");
    assert_eq!(stage_member(&result, 2, "exit_code"), Some(&Value::Num(124.0)));
    let runs = format!("{}/model-gateway/runs/{}", write.common(), text(&result, "run_id"));
    assert!(std::fs::read_to_string(format!("{runs}/check-output-doc.txt")).expect("the stage's output").contains("time limit was spent"));
}

#[test]
fn a_staged_stage_that_cannot_start_fails_with_127_and_names_the_stage() {
    let write = machine();
    write.process.answer("claude", answer(CLAUDE_ANSWER));
    write.process.answer_check("cargo check", Err("spawn sh ENOENT".to_string()));

    let result = write.run(&staged_write()).expect("a result");

    assert_eq!(text(check(&result), "failed_stage"), "compile");
    assert_eq!(stage_member(&result, 0, "exit_code"), Some(&Value::Num(127.0)));
}

#[test]
fn a_string_check_has_no_stages_in_its_result() {
    let write = machine();
    write.process.answer("claude", answer(CLAUDE_ANSWER));
    write.process.answer("sh", exited(0, "", ""));

    let result = write.run(&claude_write("")).expect("a result");

    assert_eq!(member(check(&result), "stages"), None);
    assert_eq!(member(check(&result), "failed_stage"), None);
}

#[test]
fn a_check_that_cannot_start_reports_127_and_the_platforms_words() {
    let write = machine();
    write.process.answer("claude", answer(CLAUDE_ANSWER));
    write.process.answer("sh", Err("spawn sh ENOENT".to_string()));

    let result = write.run(&claude_write("")).expect("a result");

    assert_eq!((text(&result, "status"), text(&result, "reason")), ("failed", "check-failed"));
    assert_eq!(member(check(&result), "exit_code"), Some(&Value::Num(127.0)));
    let output = format!("{}/model-gateway/runs/{}/check-output.txt", write.common(), text(&result, "run_id"));
    assert_eq!(std::fs::read_to_string(output).expect("the check's output"), "spawn sh ENOENT");
}

#[test]
fn a_check_whose_output_cannot_be_kept_still_reports_its_exit_code() {
    let mut write = machine();
    write.process.answer("claude", answer(CLAUDE_ANSWER));
    write.process.answer("sh", exited(0, "fine\n", ""));
    let root = write.machine.sandbox.text();
    write.machine.runtime.files = Box::new(RefusingFiles { inner: SystemFiles { cwd: root }, refuse: "check-output.txt".to_string(), elsewhere: None, blind: "", refuse_remove: String::new() });

    let result = write.run(&claude_write("")).expect("a result");

    assert_eq!((text(&result, "status"), text(&result, "reason")), ("failed", "check-output-failed"));
    assert_eq!(member(check(&result), "exit_code"), Some(&Value::Num(0.0)));
    let output = format!("{}/model-gateway/runs/{}/check-output.txt", write.common(), text(&result, "run_id"));
    assert_eq!(text(&result, "worktree_error"), format!("EACCES: permission denied, open '{output}'"));
}

#[test]
fn a_staged_check_whose_run_output_cannot_be_kept_still_reports_its_stages() {
    let mut write = machine();
    write.process.answer("claude", answer(CLAUDE_ANSWER));
    write.process.answer_check("cargo check", exited(0, "compiled\n", ""));
    write.process.answer_check("cargo test", exited(0, "tests pass\n", ""));
    let root = write.machine.sandbox.text();
    write.machine.runtime.files = Box::new(RefusingFiles { inner: SystemFiles { cwd: root }, refuse: "check-output.txt".to_string(), elsewhere: None, blind: "", refuse_remove: String::new() });

    let result = write.run(&staged_write()).expect("a result");

    assert_eq!((text(&result, "status"), text(&result, "reason")), ("failed", "check-output-failed"));
    assert_eq!(stage_member(&result, 1, "exit_code"), Some(&Value::Num(0.0)));
}

#[test]
fn a_check_that_would_outlive_the_grant_is_not_started() {
    let write = machine();
    write.machine.write_grants(&[grant(5.0, 600.0)]);
    write.process.answer("codex", answer(CODEX_ANSWER));
    write.git.set(|state| state.staged = Some(Ok(vec!["a.txt".to_string()])));
    // The delegate spends the whole grant.
    write.process.jump_to(now_ms() + 600_000);

    let result = write.run(&codex_write("")).expect("a result");

    assert_eq!((text(&result, "status"), text(&result, "reason")), ("failed", "grant-expired"));
    assert_eq!(member(&result, "check"), None);
    assert_eq!(staged(&result), vec!["a.txt".to_string()]);
    assert!(!write.process.commands().iter().any(|command| command.command == "sh"));
}

#[test]
fn the_check_is_held_to_the_time_left_on_the_grant() {
    let write = machine();
    write.machine.write_grants(&[grant(5.0, 600.0)]);
    write.process.answer("codex", answer(CODEX_ANSWER));
    write.process.answer("sh", exited(0, "", ""));
    // The delegate spends half the grant, so the check gets what is left of it.
    write.process.jump_to(now_ms() + 300_000);

    let result = write.run(&codex_write("")).expect("a result");

    assert_eq!(text(&result, "status"), "ok");
    assert_eq!(write.process.check().timeout_ms, Some(300_000));
}

#[test]
fn a_check_gets_at_least_a_second_of_what_the_grant_leaves() {
    let write = machine();
    write.machine.write_grants(&[grant(5.0, 600.0)]);
    write.process.answer("codex", answer(CODEX_ANSWER));
    write.process.answer("sh", exited(0, "", ""));
    // Half a second is left: the check still gets a second to start.
    write.process.jump_to(now_ms() + 599_500);

    let result = write.run(&codex_write("")).expect("a result");

    assert_eq!(text(&result, "status"), "ok");
    assert_eq!(write.process.check().timeout_ms, Some(1_000));
}

#[test]
fn a_delegate_that_did_not_finish_leaves_its_worktree_unstaged_and_runs_no_check() {
    let write = machine();
    write.process.answer("claude", exited(1, "", "boom"));

    let result = write.run(&claude_write("")).expect("a result");

    assert_eq!((text(&result, "status"), text(&result, "reason")), ("failed", "exit-1"));
    assert_eq!(staged(&result), Vec::<String>::new());
    assert_eq!(member(&result, "check"), None);
    assert!(!write.git.calls().iter().any(|call| call.starts_with("stage ")));
    assert!(!write.process.commands().iter().any(|command| command.command == "sh"));
}

#[test]
fn a_writing_run_is_refused_for_a_model_the_catalogue_does_not_know_before_anything_is_taken() {
    let write = machine();
    let unknown = claude_write("").replace("claude-sonnet-5-5", "no-such-model");

    let error = write.run(&unknown).expect_err("refused");

    assert_eq!(error.code, "unknown-model");
    assert!(write.machine.ledger().is_empty());
    assert!(write.git.calls().is_empty());
}

#[test]
fn a_writing_run_result_prints_its_members_in_the_order_the_node_runner_writes_them() {
    let mut result = RunResult {
        ok: false,
        run_id: "r".into(),
        workflow: "w".into(),
        client: "claude".into(),
        model: "m".into(),
        family: "anthropic".into(),
        mode: RunMode::Write,
        tokens: RunTokens { cached: 0.0, input: 1.0, output: 2.0 },
        cost_usd: 0.5,
        output_path: "/o".into(),
        summary: "s".into(),
        reason: Some("check-failed".into()),
        unavailable_until: Some("2026-11-04T10:00:00.000Z".into()),
        write: Some(WriteReport {
            branch: "gateway/r".into(),
            worktree: "/w".into(),
            foreign_worktree: Some("/other".into()),
            check: Some(CheckReport { command: "make test".into(), exit_code: 1, output_path: "/run/check-output.txt".into(), stages: None, failed_stage: None }),
            staged_files: None,
            worktree_error: Some("bad".into()),
            brief_unmet: None,
            brief: Some(BriefReport { file: "delegate-brief.md".into(), chars: 3, truncated: false }),
            brief_error: Some("codex-brief.md: it is a symbolic link; it was not read".into()),
            inner_check: Some(InnerCheckReport { command: "sh x".into(), runs: 2, last_exit_code: None }),
        }),
        attempt: Some(2),
        attempt_of: Some("r0".into()),
        exit_code: None,
        signal: Some(9),
        stderr_tail: Some("killed".into()),
        failure: Some(crate::run_failure::Failure { kind: crate::run_failure::FailureKind::Signalled, reason: "the client was ended by SIGKILL".into(), output_tail: None }),
        cleanup_warning: Some("w".into()),
        warnings: vec!["l".into()],
        fallback: None,
        retry: None,
        rewrite: None,
        routing: crate::routing::Routing::unseen("claude"),
        effort: None,
        rating: None,
        over_tier_reason: None,
        chain: None,
        repair: None,
        lsp: None,
    };
    assert_eq!(result.check_output_path(), Some("/run/check-output.txt"));
    let keys: Vec<String> = match result.to_json() {
        Value::Obj(object) => object.entries().into_iter().map(|(key, _)| key.to_string()).collect(),
        other => panic!("{other:?}"),
    };
    assert_eq!(
        keys.join(","),
        "client,cost_usd,family,mode,model,output_path,run_id,status,summary,tokens,workflow,reason,unavailable_until,exit_code,signal,stderr_tail,failure,branch,worktree,foreign_worktree,check,staged_files,worktree_error,brief,brief_error,inner_check,attempt,attempt_of,cleanup_warning,warnings"
    );
    // A report with no foreign change, no check and no error prints only what it has.
    result.write = Some(WriteReport {
        branch: "gateway/r".into(),
        worktree: "/w".into(),
        foreign_worktree: None,
        check: None,
        staged_files: Some(vec!["a.txt".into()]),
        worktree_error: None,
        brief_unmet: None,
        brief: None,
        brief_error: None,
        inner_check: None,
    });
    assert_eq!(result.check_output_path(), None);
    let keys: Vec<String> = match result.to_json() {
        Value::Obj(object) => object.entries().into_iter().map(|(key, _)| key.to_string()).collect(),
        other => panic!("{other:?}"),
    };
    assert_eq!(
        keys.join(","),
        "client,cost_usd,family,mode,model,output_path,run_id,status,summary,tokens,workflow,reason,unavailable_until,exit_code,signal,stderr_tail,failure,branch,worktree,staged_files,attempt,attempt_of,cleanup_warning,warnings"
    );
}

fn brief_report(result: &Value) -> Option<&Value> {
    member(result, "brief")
}

#[test]
fn a_claude_writing_run_starts_with_the_delegate_brief_and_the_result_says_so() {
    let write = machine();
    write.machine.write_grants(&[grant(5.0, 600.0)]);
    write.process.answer("claude", answer(CLAUDE_ANSWER));
    write.process.answer("sh", exited(0, "", ""));
    write.git.set(|state| state.delegate_brief = Some("Run clippy pedantic.".to_string()));

    let result = write.run(&claude_write("")).expect("a result");

    assert_eq!(text(&result, "status"), "ok");
    assert!(write.prompt(&result).starts_with(&format!("p\n\n{BRIEF_OPEN}\nRun clippy pedantic.\n{BRIEF_CLOSE}\n\n")), "{}", write.prompt(&result));
    let brief = brief_report(&result).expect("the brief is reported");
    assert_eq!(text(brief, "file"), "delegate-brief.md");
    assert_eq!(member(brief, "chars"), Some(&Value::Num(20.0)));
    assert_eq!(member(brief, "truncated"), Some(&Value::Bool(false)));
}

#[test]
fn a_delegate_brief_is_cut_at_the_limit_and_the_result_says_it_was() {
    let write = machine();
    write.machine.write_grants(&[grant(5.0, 600.0)]);
    write.process.answer("claude", answer(CLAUDE_ANSWER));
    write.process.answer("sh", exited(0, "", ""));
    write.git.set(|state| state.delegate_brief = Some("y".repeat(20_001)));

    let result = write.run(&claude_write("")).expect("a result");

    let prompt = write.prompt(&result);
    assert!(prompt.contains(&"y".repeat(20_000)) && !prompt.contains(&"y".repeat(20_001)));
    let brief = brief_report(&result).expect("the brief is reported");
    assert_eq!(member(brief, "chars"), Some(&Value::Num(20_000.0)));
    assert_eq!(member(brief, "truncated"), Some(&Value::Bool(true)));
}

#[test]
fn a_writing_run_in_a_worktree_with_no_brief_has_none_and_says_nothing() {
    let write = machine();
    write.machine.write_grants(&[grant(5.0, 600.0)]);
    write.process.answer("claude", answer(CLAUDE_ANSWER));
    write.process.answer("sh", exited(0, "", ""));

    let result = write.run(&claude_write("")).expect("a result");

    assert!(!write.prompt(&result).contains("---"));
    assert!(brief_report(&result).is_none());
}

#[test]
fn a_blank_delegate_brief_is_no_brief() {
    let write = machine();
    write.machine.write_grants(&[grant(5.0, 600.0)]);
    write.process.answer("claude", answer(CLAUDE_ANSWER));
    write.process.answer("sh", exited(0, "", ""));
    write.git.set(|state| state.delegate_brief = Some("  \n".to_string()));

    let result = write.run(&claude_write("")).expect("a result");

    assert!(brief_report(&result).is_none());
}

#[test]
fn a_codex_run_prefers_its_codex_brief_and_otherwise_takes_the_delegate_brief() {
    let write = machine();
    write.machine.write_grants(&[grant(5.0, 600.0)]);
    write.process.answer("codex", answer(CODEX_ANSWER));
    write.process.answer("sh", exited(0, "", ""));
    write.git.set(|state| {
        state.brief = Some("codex only".to_string());
        state.delegate_brief = Some("for everyone".to_string());
    });
    let result = write.run(&codex_write("")).expect("a result");
    assert!(write.prompt(&result).contains("\ncodex only\n") && !write.prompt(&result).contains("for everyone"), "{}", write.prompt(&result));
    assert_eq!(text(brief_report(&result).expect("reported"), "file"), "codex-brief.md");

    let write = machine();
    write.machine.write_grants(&[grant(5.0, 600.0)]);
    write.process.answer("codex", answer(CODEX_ANSWER));
    write.process.answer("sh", exited(0, "", ""));
    write.git.set(|state| state.delegate_brief = Some("for everyone".to_string()));
    let result = write.run(&codex_write("")).expect("a result");
    assert!(write.prompt(&result).contains("\nfor everyone\n"), "{}", write.prompt(&result));
    assert_eq!(text(brief_report(&result).expect("reported"), "file"), "delegate-brief.md");
}

#[test]
fn a_claude_run_never_reads_the_codex_brief() {
    let write = machine();
    write.machine.write_grants(&[grant(5.0, 600.0)]);
    write.process.answer("claude", answer(CLAUDE_ANSWER));
    write.process.answer("sh", exited(0, "", ""));
    write.git.set(|state| state.brief = Some("codex only".to_string()));

    let result = write.run(&claude_write("")).expect("a result");

    assert!(!write.prompt(&result).contains("codex only"));
    assert!(brief_report(&result).is_none());
}

// The repair loop: one attempt on one model, held to its gates.

/// What a Codex run that reached its end prints: its first event names the thread.
const CODEX_SESSION_ANSWER: &str = concat!(
    r#"{"type":"thread.started","thread_id":"T1"}"#,
    "\n",
    "{\"item\":{\"id\":\"item_0\",\"text\":\"done\\nSUMMARY: fine\",\"type\":\"agent_message\"},\"type\":\"item.completed\"}\n{\"type\":\"turn.completed\",\"usage\":{\"input_tokens\":10,\"output_tokens\":5}}"
);

/// What a Claude Code run that reached its end prints: its first event names the session.
const CLAUDE_SESSION_ANSWER: &str = concat!(
    r#"{"type":"system","subtype":"init","session_id":"S1"}"#,
    "\n",
    r#"{"type":"result","result":"done\nSUMMARY: fine","session_id":"S1","total_cost_usd":0.25,"usage":{"input_tokens":10,"output_tokens":5}}"#
);

fn repairing(rounds: u32) -> String {
    claude_write(&format!(r#","repair":{{"max_rounds":{rounds}}}"#))
}

fn rounds(result: &Value) -> Vec<&Value> {
    match member(member(result, "repair").expect("a repair report"), "rounds") {
        Some(Value::Arr(rounds)) => rounds.iter().collect(),
        other => panic!("{other:?}"),
    }
}

fn events_of(write: &WriteMachine, result: &Value) -> String {
    std::fs::read_to_string(format!("{}/model-gateway/runs/{}/events.jsonl", write.common(), text(result, "run_id"))).expect("the event log")
}

#[test]
fn a_check_that_fails_once_resumes_the_same_session_with_its_errors_and_passes() {
    let write = machine();
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.queue("sh", exited(101, "   Compiling x\nerror[E0308]: mismatched types\n --> src/lib.rs:3:5\n", ""));
    write.process.queue("sh", exited(0, "ok\n", ""));
    write.git.set(|state| state.staged = Some(Ok(vec!["src/lib.rs".to_string()])));

    let result = write.run(&repairing(2)).expect("a result");

    assert_eq!((text(&result, "status"), member(&result, "reason")), ("ok", None));
    let launches = write.process.launches();
    assert_eq!(launches.len(), 2);
    assert!(!launches[0].args.contains(&"--resume".to_string()));
    let at = launches[1].args.iter().position(|arg| arg == "--resume").expect("a resumed launch");
    assert_eq!(launches[1].args[at + 1], "S1");
    let told = launches[1].stdin.clone().expect("a prompt");
    assert!(told.contains("error[E0308]: mismatched types") && told.contains("src/lib.rs:3:5") && told.contains("src/lib.rs"), "{told}");
    assert!(!told.contains("Compiling"), "{told}");
    // Every round is listed with its reason, how it went on, its check and its cost; the run's cost is their sum.
    let list = rounds(&result);
    assert_eq!(list.len(), 2);
    assert_eq!((text(list[0], "reason"), text(list[0], "via"), member(list[0], "check_exit_code")), ("initial", "initial", Some(&Value::Num(101.0))));
    assert_eq!((text(list[1], "reason"), text(list[1], "via"), member(list[1], "check_exit_code")), ("check-failed", "resumed", Some(&Value::Num(0.0))));
    assert_eq!(text(list[1], "session_id"), "S1");
    assert_eq!(member(list[0], "cost_usd"), Some(&Value::Num(0.25)));
    assert_eq!(member(&result, "cost_usd"), Some(&Value::Num(0.5)));
    assert_eq!(member(member(&result, "repair").expect("repair"), "max_rounds"), Some(&Value::Num(2.0)));
    // The event log shows the resume, and each round keeps its own output and check output.
    let log = events_of(&write, &result);
    assert_eq!(log.matches("repair.resume").count(), 1, "{log}");
    assert!(log.contains(r#""via":"resumed""#) && log.contains(r#""reason":"check-failed""#), "{log}");
    let runs = format!("{}/model-gateway/runs/{}", write.common(), text(&result, "run_id"));
    assert!(std::fs::read_to_string(format!("{runs}/check-output-r0.txt")).expect("round 0").contains("E0308"));
    assert_eq!(std::fs::read_to_string(format!("{runs}/check-output-r1.txt")).expect("round 1"), "ok\n");
    assert!(std::path::Path::new(&format!("{runs}/prompt-repair-1.md")).is_file());
    assert!(std::path::Path::new(&format!("{runs}/output-round-0.json")).is_file());
}

#[test]
fn a_run_dropped_with_a_502_backs_off_and_resumes_the_session() {
    let write = machine();
    write.process.queue("claude", exited(2, "{\"type\":\"system\",\"session_id\":\"S1\"}\n", "API Error: 502 Bad Gateway\n"));
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.answer("sh", exited(0, "", ""));

    let result = write.run(&repairing(2)).expect("a result");

    assert_eq!(text(&result, "status"), "ok");
    assert_eq!(*write.slept.lock().expect("the sleeps"), vec![5_000]);
    let launches = write.process.launches();
    assert_eq!(launches.len(), 2);
    assert!(launches[1].args.contains(&"--resume".to_string()) && launches[1].args.contains(&"S1".to_string()));
    assert!(launches[1].stdin.clone().expect("a prompt").contains("continuing an interrupted turn"));
    let list = rounds(&result);
    assert_eq!((text(list[0], "reason"), member(list[0], "check_exit_code"), text(list[0], "delegate_reason")), ("initial", Some(&Value::Null), "exit-2"));
    assert_eq!((text(list[1], "reason"), text(list[1], "via"), member(list[1], "waited_s")), ("transient", "resumed", Some(&Value::Num(5.0))));
    assert!(events_of(&write, &result).contains(r#""reason":"transient""#));
}

/// Leaves a cancel marker in the run's directory as its first client runs, so that round ends cancelled without
/// a real hanging client: `Some(silence)` is the stall policy's marker (`stalled`, with the silence on the line
/// below it) and `None` the owner's own words. A run is one per machine here, and its directory is made before
/// its first client starts.
fn cancelled_at_launch(write: &WriteMachine, marker: Option<&str>) {
    let runs = format!("{}/model-gateway/runs", write.common());
    let root = write.machine.sandbox.text();
    let marker = marker.map(str::to_string);
    let once = Arc::new(AtomicBool::new(true));
    *write.process.on_launch.lock().expect("the hook") = Some(Arc::new(move |_command: &ProcessCommand| {
        if !once.swap(false, Ordering::SeqCst) {
            return;
        }
        let files = SystemFiles { cwd: root.clone() };
        let dir = std::fs::read_dir(&runs).expect("the runs").find_map(|entry| entry.ok()).expect("the run's directory").path();
        let dir = dir.to_string_lossy().to_string();
        if let Some(silence) = &marker {
            crate::stall::mark_stalled(&files, &dir, silence);
        } else {
            crate::stall::mark_cancelled(&files, &dir, "cancelled by the owner");
        }
    }));
}

#[test]
fn a_run_the_stall_policy_cancelled_resumes_its_session_after_the_backoff() {
    let write = machine();
    cancelled_at_launch(&write, Some("the client wrote nothing for 540 s (threshold 180 s, cancel at 540 s)"));
    // The silent client named its session before it went quiet, and was ended by SIGTERM.
    write.process.queue("claude", exited(143, "{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"S1\"}\n", ""));
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.answer("sh", exited(0, "", ""));

    let result = write.run(&repairing(2)).expect("a result");

    assert_eq!(text(&result, "status"), "ok");
    assert_eq!(*write.slept.lock().expect("the sleeps"), vec![5_000]);
    let launches = write.process.launches();
    assert_eq!(launches.len(), 2);
    assert!(launches[1].args.contains(&"--resume".to_string()) && launches[1].args.contains(&"S1".to_string()));
    // The model is told the silence itself: a stall leaves nothing on stderr to quote.
    let told = launches[1].stdin.clone().expect("a prompt");
    assert!(told.contains("continuing an interrupted turn") && told.contains("the client wrote nothing for 540 s"), "{told}");
    let list = rounds(&result);
    assert_eq!((text(list[0], "reason"), text(list[0], "via"), text(list[0], "delegate_reason")), ("initial", "initial", "stalled"));
    assert_eq!((text(list[1], "reason"), text(list[1], "via"), member(list[1], "waited_s")), ("transient", "resumed", Some(&Value::Num(5.0))));
    let log = events_of(&write, &result);
    assert!(log.contains(r#""reason":"transient""#), "{log}");
    // The marker the policy left is gone: the round that resumed was not a cancelled one.
    let run_dir = format!("{}/model-gateway/runs/{}", write.common(), text(&result, "run_id"));
    assert!(!std::path::Path::new(&format!("{run_dir}/cancel.requested")).exists());
}

#[test]
fn a_stall_without_a_repair_ends_the_run_stalled_which_a_caller_can_tell_from_its_own_cancel() {
    let write = machine();
    cancelled_at_launch(&write, Some("the client wrote nothing for 540 s (threshold 180 s, cancel at 540 s)"));
    write.process.queue("claude", exited(143, "{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"S1\"}\n", ""));

    let result = write.run(&claude_write("")).expect("a result");

    assert_eq!((text(&result, "status"), text(&result, "reason")), ("failed", "stalled"));
    assert_eq!(write.process.launches().len(), 1, "no repair was asked for, so nothing resumed");
    let failure = member(&result, "failure").expect("a failure");
    assert_eq!((text(failure, "kind"), text(failure, "reason")), ("stalled", "the client wrote nothing for 540 s (threshold 180 s, cancel at 540 s)"));
    assert_eq!(member(&result, "repair"), None);
}

#[test]
fn a_cancel_the_owner_made_ends_the_run_even_when_it_asked_for_transient_repairs() {
    let write = machine();
    cancelled_at_launch(&write, None);
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.answer("sh", exited(0, "", ""));

    let result = write.run(&repairing(2)).expect("a result");

    assert_eq!((text(&result, "status"), text(&result, "reason")), ("failed", "cancelled"));
    assert_eq!(write.process.launches().len(), 1, "a cancel the owner made is final");
    let failure = member(&result, "failure").expect("a failure");
    assert_eq!((text(failure, "kind"), text(failure, "reason")), ("cancelled", "cancelled by the owner"));
    let list = rounds(&result);
    assert_eq!((list.len(), text(list[0], "delegate_reason")), (1, "cancelled"));
}

#[test]
fn a_client_that_cannot_resume_gets_a_new_session_with_the_diff_and_the_errors() {
    let write = machine();
    let vibe = r#"[{"type":"message","role":"assistant","content":[{"text":"done\nSUMMARY: ok"}]}]"#;
    write.process.queue("vibe", answer(vibe));
    write.process.queue("vibe", answer(vibe));
    write.process.queue("sh", exited(1, "error: the test failed\n", ""));
    write.process.queue("sh", exited(0, "", ""));
    let input = r#"{"workflow":"w","client":"vibe","mode":"write","model":"zai-glm-5-3","prompt":"the task","repo":"/repo","base":"main","check":"make test","escalate":false,"repair":{"max_rounds":1}}"#;

    let result = write.run(input).expect("a result");

    assert_eq!(text(&result, "status"), "ok");
    let launches = write.process.launches();
    assert_eq!(launches.len(), 2);
    assert!(launches.iter().all(|launch| !launch.args.contains(&"--resume".to_string())));
    let second = std::fs::read_to_string(format!("{}/model-gateway/runs/{}/prompt-repair-1.md", write.common(), text(&result, "run_id"))).expect("the second prompt");
    assert!(second.contains("the task") && second.contains("error: the test failed") && second.contains("+the line the first session wrote"), "{second}");
    assert!(!second.contains("--resume"));
    let list = rounds(&result);
    assert_eq!((text(list[1], "reason"), text(list[1], "via")), ("check-failed", "new-session"));
    assert!(write.git.calls().iter().any(|call| call.starts_with("diff ") && call.ends_with(" main")));
}

#[test]
fn a_new_session_repair_round_starts_with_the_brief_and_a_resumed_one_does_not() {
    let prompt_of = |write: &WriteMachine, result: &Value, file: &str| std::fs::read_to_string(format!("{}/model-gateway/runs/{}/{file}", write.common(), text(result, "run_id"))).expect("a prompt");

    let write = machine();
    let vibe = r#"[{"type":"message","role":"assistant","content":[{"text":"done\nSUMMARY: ok"}]}]"#;
    write.process.queue("vibe", answer(vibe));
    write.process.queue("vibe", answer(vibe));
    write.process.queue("sh", exited(1, "error: the test failed\n", ""));
    write.process.queue("sh", exited(0, "", ""));
    write.git.set(|state| state.delegate_brief = Some("Run clippy pedantic.".to_string()));
    let input = r#"{"workflow":"w","client":"vibe","mode":"write","model":"zai-glm-5-3","prompt":"the task","repo":"/repo","base":"main","check":"make test","escalate":false,"repair":{"max_rounds":1}}"#;
    let result = write.run(input).expect("a result");
    let repair = prompt_of(&write, &result, "prompt-repair-1.md");
    assert!(repair.contains(&format!("{BRIEF_OPEN}\nRun clippy pedantic.\n{BRIEF_CLOSE}")), "{repair}");

    let write = machine();
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.queue("sh", exited(1, "error: broken\n", ""));
    write.process.queue("sh", exited(0, "", ""));
    write.git.set(|state| state.delegate_brief = Some("Run clippy pedantic.".to_string()));
    let result = write.run(&repairing(1)).expect("a result");
    assert!(!prompt_of(&write, &result, "prompt-repair-1.md").contains("Run clippy pedantic."));
    assert!(brief_report(&result).is_some());
}

#[test]
fn a_client_that_refuses_the_session_goes_on_as_a_new_session_in_the_same_round() {
    let write = machine();
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.queue("claude", exited(1, "", "No conversation found with session ID: S1\n"));
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.queue("sh", exited(1, "error: broken\n", ""));
    write.process.queue("sh", exited(0, "", ""));

    let result = write.run(&repairing(1)).expect("a result");

    assert_eq!(text(&result, "status"), "ok");
    let launches = write.process.launches();
    assert_eq!(launches.len(), 3);
    assert!(launches[1].args.contains(&"--resume".to_string()) && !launches[2].args.contains(&"--resume".to_string()));
    assert!(launches[2].stdin.clone().expect("a prompt").contains("+the line the first session wrote"));
    let list = rounds(&result);
    assert_eq!(list.len(), 2);
    assert_eq!(text(list[1], "via"), "new-session");
    assert!(text(list[1], "resume_refused").contains("No conversation found"));
}

#[test]
fn a_check_that_keeps_failing_ends_after_the_rounds_it_was_given_and_the_run_fails() {
    let write = machine();
    write.process.answer("claude", answer(CLAUDE_SESSION_ANSWER));
    // Each round fails differently, so the loop guard has nothing to stop on and only the rounds it was given end it.
    write.process.queue("sh", exited(1, "error: still broken\n", ""));
    write.process.queue("sh", exited(1, "error: broken another way\n", ""));
    write.process.queue("sh", exited(1, "error: broken a third way\n", ""));

    let result = write.run(&repairing(2)).expect("a result");

    assert_eq!((text(&result, "status"), text(&result, "reason")), ("failed", "check-failed"));
    assert_eq!(write.process.launches().len(), 3);
    assert_eq!(rounds(&result).len(), 3);
    assert_eq!(text(member(&result, "repair").expect("repair"), "stopped"), "max-rounds");
}

#[test]
fn the_rounds_a_run_asks_for_are_capped_by_the_defaults() {
    let write = machine();
    write.process.answer("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.answer("sh", exited(0, "", ""));

    let result = write.run(&repairing(99)).expect("a result");

    let report = member(&result, "repair").expect("repair");
    assert_eq!((member(report, "max_rounds"), member(report, "capped")), (Some(&Value::Num(5.0)), Some(&Value::Bool(true))));
    assert_eq!(rounds(&result).len(), 1);
}

#[test]
fn a_run_that_asks_for_no_repair_is_launched_once_and_reports_no_rounds() {
    let write = machine();
    write.process.answer("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.answer("sh", exited(1, "error: broken\n", ""));

    let result = write.run(&claude_write("")).expect("a result");

    assert_eq!((text(&result, "status"), text(&result, "reason")), ("failed", "check-failed"));
    assert_eq!(write.process.launches().len(), 1);
    assert_eq!(member(&result, "repair"), None);
    assert!(!std::path::Path::new(&format!("{}/model-gateway/runs/{}/check-output-r0.txt", write.common(), text(&result, "run_id"))).exists());
}

#[test]
fn a_delegate_that_changes_no_file_fails_the_run_with_no_changes_and_no_check_runs() {
    let write = machine();
    write.process.answer("claude", answer(CLAUDE_ANSWER));
    write.process.answer("sh", exited(0, "all good\n", ""));
    write.git.set(|state| state.staged = Some(Ok(Vec::new())));

    let result = write.run(&claude_write("")).expect("a result");

    // The check would have passed on the untouched base, so it is not run and the run does not pass.
    assert_eq!((text(&result, "status"), text(&result, "reason")), ("failed", "no-changes"));
    assert_eq!(member(&result, "check"), None);
    assert_eq!(staged(&result), Vec::<String>::new());
    assert_eq!(member(&result, "worktree_error"), None);
    assert_eq!(write.process.checks_run(), Vec::<String>::new());
}

#[test]
fn a_round_after_a_delegate_that_changed_nothing_nudges_it_and_the_check_runs_once_it_does() {
    let write = machine();
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.answer_check("make test", exited(0, "ok\n", ""));
    // The worktree stays untouched until the resumed round changes a file.
    write.git.set(|state| state.staged = Some(Ok(Vec::new())));
    let git = write.git.clone();
    let launches = Arc::new(AtomicI64::new(0));
    write.process.delegate_does(move |_| {
        if launches.fetch_add(1, Ordering::SeqCst) > 0 {
            git.set(|state| state.staged = Some(Ok(vec!["new.txt".to_string()])));
        }
    });

    let result = write.run(&repairing(1)).expect("a result");

    assert_eq!((text(&result, "status"), member(&result, "reason")), ("ok", None));
    let launches = write.process.launches();
    assert_eq!(launches.len(), 2);
    let told = launches[1].stdin.clone().expect("a prompt");
    assert!(told.contains("You ended without changing any file, so nothing was done. The task needs changes to the files: do it now, then end."), "{told}");
    assert_eq!(write.process.checks_run(), vec!["make test".to_string()]);
    let list = rounds(&result);
    assert_eq!((text(list[0], "reason"), member(list[0], "check_exit_code")), ("initial", Some(&Value::Null)));
    assert_eq!((text(list[1], "reason"), text(list[1], "via")), ("no-changes", "resumed"));
    assert!(events_of(&write, &result).contains(r#""reason":"no-changes""#));
}

#[test]
fn two_rounds_that_change_no_file_end_the_loop_as_no_progress() {
    let write = machine();
    write.process.answer("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.answer("sh", exited(0, "", ""));
    write.git.set(|state| state.staged = Some(Ok(Vec::new())));

    let result = write.run(&repairing(4)).expect("a result");

    assert_eq!((text(&result, "status"), text(&result, "reason")), ("failed", "no-changes"));
    assert_eq!(text(member(&result, "repair").expect("repair"), "stopped"), "no-progress");
    assert_eq!(write.process.launches().len(), 2);
    assert_eq!(rounds(&result).len(), 2);
    assert_eq!(write.process.checks_run(), Vec::<String>::new());
}

#[test]
fn a_run_that_allows_no_changes_runs_the_check_on_the_untouched_base() {
    let write = machine();
    write.process.answer("claude", answer(CLAUDE_ANSWER));
    write.process.answer("sh", exited(0, "all good\n", ""));
    write.git.set(|state| state.staged = Some(Ok(Vec::new())));

    let result = write.run(&claude_write(r#","allow_no_changes":true"#)).expect("a result");

    assert_eq!((text(&result, "status"), member(&result, "reason")), ("ok", None));
    assert_eq!(staged(&result), Vec::<String>::new());
    assert_eq!(member(check(&result), "exit_code"), Some(&Value::Num(0.0)));
    assert_eq!(write.process.checks_run(), vec!["make test".to_string()]);
}

#[test]
fn a_transient_failure_is_not_repaired_when_the_run_asks_for_check_repairs_only() {
    let write = machine();
    write.process.queue("claude", exited(2, "", "502 Bad Gateway\n"));
    let input = claude_write(r#","repair":{"max_rounds":2,"on":["check-failed"]}"#);

    let result = write.run(&input).expect("a result");

    assert_eq!(text(&result, "status"), "failed");
    assert_eq!(write.process.launches().len(), 1);
}

#[test]
fn a_timed_out_or_foreign_failure_is_never_repaired() {
    let write = machine();
    write.process.queue("claude", Ok(ProcessResult { stdout: String::new(), stderr: "502 Bad Gateway".to_string(), exit_code: 1, timed_out: true }));

    let result = write.run(&repairing(2)).expect("a result");

    assert_eq!((text(&result, "status"), text(&result, "reason")), ("failed", "timeout"));
    assert_eq!(write.process.launches().len(), 1);
}

/// A writing run on the real git, in a real repository the allowlist permits, whose delegate the test scripts.
struct RealRepository {
    write: WriteMachine,
    repo: String,
    markers: String,
}

fn real_repository() -> RealRepository {
    let write = machine();
    let root = write.machine.sandbox.text();
    let repo = format!("{root}/real-repo");
    let markers = format!("{root}/markers");
    std::fs::create_dir_all(&repo).expect("repo");
    std::fs::create_dir_all(&markers).expect("markers");
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .args(["-c", "user.name=T", "-c", "user.email=t@example.invalid", "-c", "commit.gpgsign=false", "-C", &repo])
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .output()
            .expect("git");
        assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["remote", "add", "origin", "git@github.com:acme/x.git"]);
    std::fs::write(format!("{repo}/kept.txt"), "kept\n").expect("a file");
    git(&["add", "kept.txt"]);
    git(&["commit", "-q", "-m", "first"]);
    let env = HashMap::from([("PATH".to_string(), std::env::var("PATH").unwrap_or_default()), ("HOME".to_string(), root)]);
    let mut write = write;
    write.machine.runtime.git = Box::new(crate::adapters::git::SystemGit { env, timeout_ms: crate::adapters::git::TIMEOUT_MS });
    RealRepository { write, repo, markers }
}

impl RealRepository {
    fn input(&self) -> String {
        format!(
            r#"{{"workflow":"w","client":"claude","mode":"write","model":"claude-sonnet-5-5","prompt":"p","repo":"{}","base":"main","check":"make test","escalate":false}}"#,
            self.repo
        )
    }

    fn markers(&self) -> Vec<String> {
        std::fs::read_dir(&self.markers).expect("markers").map(|entry| entry.expect("entry").file_name().to_string_lossy().into_owned()).collect()
    }
}

/// The attacks of a delegate that writes files: every command it names would leave a marker outside the worktree.
fn plant_every_attack(worktree: &str, markers: &str) {
    let touch = |name: &str| format!("touch {markers}/{name}");
    let plant = format!("{worktree}/.planted");
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git").args(["-C", worktree]).args(args).env("GIT_CONFIG_GLOBAL", "/dev/null").output().expect("git");
        assert!(output.status.success(), "{args:?}");
    };
    git(&["init", "-q", "--bare", &plant]);
    std::fs::write(format!("{worktree}/.planted.inc"), format!("[core]\n\tfsmonitor = {}\n", touch("include"))).expect("included");
    let config = format!(
        "[core]\n\tbare = false\n\tfsmonitor = {}\n\thooksPath = {plant}/hooks\n[filter \"x\"]\n\tclean = {}\n[include]\n\tpath = {worktree}/.planted.inc\n",
        touch("fsmonitor"),
        touch("clean")
    );
    std::fs::write(format!("{plant}/config"), config).expect("config");
    std::fs::create_dir_all(format!("{plant}/hooks")).expect("hooks");
    std::fs::write(format!("{plant}/hooks/post-index-change"), format!("#!/bin/sh\n{}\n", touch("hook"))).expect("hook");
    // Executable, so that git would run it were it ever to follow the pointer.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(format!("{plant}/hooks/post-index-change"), std::fs::Permissions::from_mode(0o755)).expect("executable");
    }
    std::fs::write(format!("{worktree}/.gitattributes"), "* filter=x\n").expect("attributes");
    std::fs::write(format!("{worktree}/.git"), format!("gitdir: {plant}\n")).expect("the pointer");
}

#[test]
fn a_delegate_that_repoints_the_worktrees_git_fails_the_run_with_worktree_git_tampered_and_nothing_runs() {
    let real = real_repository();
    let markers = real.markers.clone();
    real.write.process.answer("claude", answer(CLAUDE_ANSWER));
    real.write.process.answer("sh", exited(0, "all good\n", ""));
    real.write.process.delegate_does(move |worktree| {
        std::fs::write(format!("{worktree}/work.txt"), "work\n").expect("work");
        plant_every_attack(worktree, &markers);
    });

    let result = real.write.run(&real.input()).expect("a result");

    assert_eq!((text(&result, "status"), text(&result, "reason")), ("failed", "worktree-git-tampered"));
    assert!(text(&result, "worktree_error").starts_with("worktree-git-tampered"), "{}", text(&result, "worktree_error"));
    assert_eq!(member(&result, "check"), None);
    assert!(real.write.process.commands().iter().all(|command| command.command != "sh"), "the check must not start in a tampered worktree");
    assert_eq!(staged(&result), Vec::<String>::new());
    assert!(std::path::Path::new(text(&result, "worktree")).is_dir(), "the worktree is kept for inspection");
    assert_eq!(real.markers(), Vec::<String>::new());
}

#[test]
fn a_delegate_that_plants_gitattributes_and_git_directories_in_subfolders_is_staged_and_runs_nothing() {
    let real = real_repository();
    let markers = real.markers.clone();
    real.write.process.answer("claude", answer(CLAUDE_ANSWER));
    real.write.process.answer("sh", exited(0, "all good\n", ""));
    real.write.process.delegate_does(move |worktree| {
        std::fs::write(format!("{worktree}/work.txt"), "work\n").expect("work");
        std::fs::write(format!("{worktree}/.gitattributes"), "* filter=x\n").expect("attributes");
        let inner = format!("{worktree}/pkg/inner");
        std::fs::create_dir_all(&inner).expect("folder");
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git").args(["-C", &inner]).args(args).env("GIT_CONFIG_GLOBAL", "/dev/null").output().expect("git");
            assert!(output.status.success(), "{args:?}");
        };
        git(&["init", "-q"]);
        std::fs::write(format!("{inner}/f.txt"), "f\n").expect("file");
        git(&["add", "f.txt"]);
        git(&["-c", "user.name=T", "-c", "user.email=t@e.invalid", "commit", "-q", "-m", "x"]);
        let mut config = std::fs::read_to_string(format!("{inner}/.git/config")).expect("config");
        config.push_str(&format!("[core]\n\tfsmonitor = touch {markers}/inner\n[filter \"x\"]\n\tclean = touch {markers}/innerclean\n"));
        std::fs::write(format!("{inner}/.git/config"), config).expect("config");
    });

    let result = real.write.run(&real.input()).expect("a result");

    assert_eq!((text(&result, "status"), member(&result, "reason")), ("ok", None));
    let mut files = staged(&result);
    files.sort();
    assert_eq!(files, vec![".gitattributes".to_string(), "pkg/inner".to_string(), "work.txt".to_string()]);
    assert_eq!(member(check(&result), "exit_code"), Some(&Value::Num(0.0)));
    assert_eq!(real.markers(), Vec::<String>::new());
}

#[test]
fn a_run_that_tampered_with_its_worktrees_git_is_never_retried_or_climbed() {
    assert!(crate::escalation::is_refusal(Some("worktree-git-tampered")));
}

#[test]
fn a_repair_stops_when_the_price_the_run_was_given_is_spent() {
    let write = machine();
    write.process.answer("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.answer("sh", exited(1, "error: still broken\n", ""));

    // Each round costs 0.25: the second is held to what the first left of 0.4, and spends it.
    let result = write.run(&claude_write(r#","max_price_usd":0.4,"repair":{"max_rounds":4}"#)).expect("a result");

    assert_eq!((text(&result, "status"), text(&result, "reason")), ("failed", "check-failed"));
    assert_eq!(write.process.launches().len(), 2);
    assert_eq!(text(member(&result, "repair").expect("repair"), "stopped"), "price-limit");
}

#[test]
fn a_repair_round_that_finds_the_workflow_over_its_budget_is_not_started() {
    let write = machine();
    // The workflow runs under $2, and another run of it spends more than that while this one's first round runs: the
    // round after it is not started, and the run ends with the refusal.
    let workflows = crate::state_file::workflows_path(&write.machine.runtime.env).expect("the workflows path");
    write.machine.write_at(&workflows, r#"{"version":1,"workflows":[{"budget_usd":2,"name":"w","started_at":"2026-11-04T09:00:00.000Z"}]}"#);
    let ledger = write.machine.ledger_file();
    let written = Arc::new(AtomicBool::new(false));
    let once = Arc::clone(&written);
    *write.process.on_launch.lock().expect("the launch hook") = Some(Arc::new(move |_command: &ProcessCommand| {
        if once.swap(true, Ordering::SeqCst) {
            return;
        }
        let line = r#"{"at":"2026-11-04T09:59:00.000Z","client":"claude","cost_class":"metered-personal","cost_usd":2.5,"model":"claude-opus-5","outcome":"ok","run_id":"elsewhere","workflow":"w"}"#;
        std::fs::write(&ledger, format!("{line}\n")).expect("the ledger line");
    }));
    write.process.answer("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.answer("sh", exited(1, "error: still broken\n", ""));

    let result = write.run(&claude_write(r#","repair":{"max_rounds":4}"#)).expect("a result");

    assert_eq!((text(&result, "status"), text(&result, "reason")), ("failed", "check-failed"));
    assert_eq!(write.process.launches().len(), 1);
    assert_eq!(text(member(&result, "repair").expect("repair"), "stopped"), "budget-exceeded");
    // The result says the figures the round was refused with, not only the code.
    let Some(Value::Arr(warnings)) = member(&result, "warnings") else { panic!("{result:?}") };
    let said: Vec<&str> = warnings.iter().filter_map(Value::as_str).collect();
    assert!(
        said.contains(&"workflow w has spent $2.50 of its $2.00 budget: no run, retry, climb or repair round of it starts once the cap is reached"),
        "{said:?}"
    );
}

#[test]
fn a_repair_round_of_a_workflow_still_under_its_budget_is_started() {
    let write = machine();
    // The workflow runs under $2 and has spent nothing: the cap is read before each round and lets every one start.
    let workflows = crate::state_file::workflows_path(&write.machine.runtime.env).expect("the workflows path");
    write.machine.write_at(&workflows, r#"{"version":1,"workflows":[{"budget_usd":2,"name":"w","started_at":"2026-11-04T09:00:00.000Z"}]}"#);
    write.process.answer("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.answer("sh", exited(1, "error: still broken\n", ""));

    let result = write.run(&claude_write(r#","repair":{"max_rounds":1}"#)).expect("a result");

    assert_eq!((text(&result, "status"), text(&result, "reason")), ("failed", "check-failed"));
    assert_eq!(write.process.launches().len(), 2);
    assert_ne!(member(member(&result, "repair").expect("repair"), "stopped").and_then(Value::as_str), Some("budget-exceeded"));
}

#[test]
fn a_repair_stops_when_no_time_is_left_on_the_grant() {
    let write = machine();
    write.machine.write_grants(&[grant(5.0, 600.0)]);
    write.process.answer("codex", answer(CODEX_ANSWER));
    write.process.answer("sh", exited(1, "error: still broken\n", ""));
    // The delegate leaves the grant half a second, which the check is still started for.
    write.process.jump_to(now_ms() + 599_500);

    let result = write.run(&codex_write(r#","repair":{"max_rounds":3}"#)).expect("a result");

    assert_eq!((text(&result, "status"), text(&result, "reason")), ("failed", "check-failed"));
    assert_eq!(write.process.launches().len(), 1);
    assert_eq!(text(member(&result, "repair").expect("repair"), "stopped"), "grant-expired");
}

#[test]
fn a_staged_check_of_a_repairing_run_keeps_each_rounds_stage_files_and_says_when_one_cannot_be_kept() {
    let mut write = machine();
    write.process.answer("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.answer_check("cargo check", exited(0, "compiled\n", ""));
    write.process.answer_check("cargo test", exited(0, "tests pass\n", ""));
    let root = write.machine.sandbox.text();
    write.machine.runtime.files = Box::new(RefusingFiles { inner: SystemFiles { cwd: root }, refuse: "check-output-r0.txt".to_string(), elsewhere: None, blind: "", refuse_remove: String::new() });

    let input = claude_write(r#","check":[{"name":"compile","command":"cargo check"},{"name":"test","command":"cargo test"}],"repair":{"max_rounds":1}"#).replace(r#""check":"make test","#, "");
    let result = write.run(&input).expect("a result");

    assert_eq!((text(&result, "status"), text(&result, "reason")), ("failed", "check-output-failed"));
    let runs = format!("{}/model-gateway/runs/{}", write.common(), text(&result, "run_id"));
    assert_eq!(std::fs::read_to_string(format!("{runs}/check-output-r0-compile.txt")).expect("the compile stage's output"), "compiled\n");
    assert_eq!(stage_member(&result, 1, "exit_code"), Some(&Value::Num(0.0)));
}

#[test]
fn a_run_dropped_with_an_error_the_client_reported_resumes_and_says_what_the_error_was() {
    let write = machine();
    let dropped = concat!(
        r#"{"type":"system","subtype":"init","session_id":"S1"}"#,
        "\n",
        r#"{"type":"result","is_error":true,"result":"API Error: 503 Service Unavailable","session_id":"S1"}"#
    );
    write.process.queue("claude", exited(1, dropped, ""));
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.answer("sh", exited(0, "", ""));

    let result = write.run(&repairing(1)).expect("a result");

    assert_eq!(text(&result, "status"), "ok");
    let told = write.process.launches()[1].stdin.clone().expect("a prompt");
    assert!(told.contains("503 Service Unavailable"), "{told}");
}

#[test]
fn a_staged_check_that_fails_is_put_right_with_the_errors_of_the_stage_that_failed() {
    let write = machine();
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.queue("sh", exited(0, "compiled\n", ""));
    write.process.queue("sh", exited(101, "error[E0599]: no method named `go`\n", ""));
    write.process.queue("sh", exited(0, "compiled\n", ""));
    write.process.queue("sh", exited(0, "tests pass\n", ""));
    let input = claude_write(r#","check":[{"name":"compile","command":"cargo check"},{"name":"test","command":"cargo test"}],"repair":{"max_rounds":1}"#).replace(r#""check":"make test","#, "");

    let result = write.run(&input).expect("a result");

    assert_eq!(text(&result, "status"), "ok");
    let list = rounds(&result);
    assert_eq!((text(list[0], "failed_stage"), member(list[1], "failed_stage")), ("test", None));
    let told = write.process.launches()[1].stdin.clone().expect("a prompt");
    assert!(told.contains("E0599") && told.contains("cargo test") && !told.contains("compiled"), "{told}");
    let runs = format!("{}/model-gateway/runs/{}", write.common(), text(&result, "run_id"));
    assert!(std::fs::read_to_string(format!("{runs}/check-output-r0-test.txt")).expect("round 0's test stage").contains("E0599"));
    assert_eq!(std::fs::read_to_string(format!("{runs}/check-output-r1-test.txt")).expect("round 1's test stage"), "tests pass\n");
}

#[test]
fn a_diff_that_cannot_be_read_is_said_to_the_model_that_starts_over() {
    let write = machine();
    write.git.set(|state| state.diff = Some(Err("fatal: bad object".to_string())));
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.queue("claude", exited(1, "", "No conversation found with session ID: S1\n"));
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.queue("sh", exited(1, "error: broken\n", ""));
    write.process.queue("sh", exited(0, "", ""));

    let result = write.run(&repairing(1)).expect("a result");

    assert_eq!(text(&result, "status"), "ok");
    let told = write.process.launches()[2].stdin.clone().expect("a prompt");
    assert!(told.contains("(the diff could not be read: fatal: bad object)"), "{told}");
}

// The escalation ladder: one attempt per model, on one worktree, cheapest first.

fn laddered(ladder: &str, more: &str) -> String {
    format!(
        r#"{{"workflow":"w","mode":"write","prompt":"p","repo":"/repo","base":"main","check":"make test","escalate":{{"ladder":{ladder}{more}}}}}"#
    )
}

fn steps_of(result: &Value) -> Vec<&Value> {
    match member(member(result, "ladder").expect("a ladder report"), "steps") {
        Some(Value::Arr(steps)) => steps.iter().collect(),
        other => panic!("{other:?}"),
    }
}

fn statuses(result: &Value) -> Vec<&str> {
    steps_of(result).into_iter().map(|step| text(step, "status")).collect()
}

const CLAUDE_STEPS: &str = r#"["claude:claude-haiku-5","claude:claude-sonnet-5-5","claude:claude-opus-5"]"#;

#[test]
fn a_step_that_fails_its_gates_hands_the_worktree_and_its_errors_to_the_next_model_and_the_first_pass_ends_the_ladder() {
    let write = machine();
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.queue("sh", exited(101, "   Compiling x\nerror[E0308]: mismatched types\n --> src/lib.rs:3:5\n", ""));
    write.process.queue("sh", exited(0, "ok\n", ""));
    write.git.set(|state| state.staged = Some(Ok(vec!["src/lib.rs".to_string()])));

    let result = write.run(&laddered(CLAUDE_STEPS, "")).expect("a result");

    // Haiku failed its check, Sonnet passed it, and Opus was never started.
    assert_eq!((text(&result, "status"), member(&result, "reason")), ("ok", None));
    assert_eq!(statuses(&result), ["failed", "passed", "skipped"]);
    let steps = steps_of(&result);
    assert_eq!((text(steps[0], "model"), text(steps[0], "client"), text(steps[0], "account"), text(steps[0], "reason")), ("claude-haiku-5", "claude", "claude", "check-failed"));
    assert_eq!(text(steps[1], "model"), "claude-sonnet-5-5");
    assert_eq!(member(steps[0], "cost_usd"), Some(&Value::Num(0.25)));
    assert_eq!(member(&result, "cost_usd"), Some(&Value::Num(0.5)));
    assert!(check(steps[0]).as_object().is_some() && member(check(steps[1]), "exit_code") == Some(&Value::Num(0.0)));
    // Two launches, on two models; the second is a new session on the same worktree, told the task, the errors and the diff.
    let launches = write.process.launches();
    assert_eq!(launches.len(), 2);
    assert!(launches[0].args.contains(&"claude-haiku-5".to_string()) && launches[1].args.contains(&"claude-sonnet-5-5".to_string()), "{launches:?}");
    assert!(!launches[1].args.contains(&"--resume".to_string()));
    let told = launches[1].stdin.clone().expect("a prompt");
    assert!(told.contains("error[E0308]: mismatched types") && told.contains("the line the first session wrote"), "{told}");
    // One worktree was made, and the ladder's own kept state is gone.
    let created: Vec<String> = write.git.calls().into_iter().filter(|call| call.starts_with("create ")).collect();
    assert_eq!(created.len(), 1, "{created:?}");
    assert!(created[0].contains(text(&result, "worktree")), "{created:?}");
    assert_eq!(write.kept().len(), 1);
    // Each step is a run of its own, so each has its own run id and ledger line.
    assert_ne!(text(steps[0], "run_id"), text(steps[1], "run_id"));
}

#[test]
fn a_ladder_whose_every_step_fails_ends_failed_and_lists_each_step() {
    let write = machine();
    for _ in 0..3 {
        write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    }
    write.process.answer("sh", exited(1, "error: broken\n", ""));

    let result = write.run(&laddered(CLAUDE_STEPS, "")).expect("a result");

    assert_eq!((text(&result, "status"), text(&result, "reason")), ("failed", "check-failed"));
    assert_eq!(statuses(&result), ["failed", "failed", "failed"]);
    assert_eq!(write.process.launches().len(), 3);
}

#[test]
fn a_ladder_whose_claude_steps_name_no_account_is_refused_before_anything_is_launched() {
    let write = machine();
    let refused = write.run(&laddered(r#"["vibe:zai-glm-5-3","claude-haiku-5",{"model":"claude-sonnet-5-5"}]"#, "")).expect_err("refused");
    assert_eq!(refused.code, "claude-account-required");
    assert!(refused.message.contains("claude-haiku-5") && refused.message.contains("claude-sonnet-5-5") && refused.message.contains("never picks"), "{}", refused.message);
    assert!(write.process.commands().is_empty());
    // The caller says one account for all of them, and the run goes on; no account is ever chosen for it.
    write.process.answer("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.answer("sh", exited(0, "", ""));
    let result = write.run(&laddered(r#"["claude-haiku-5"]"#, r#","account":"claude""#)).expect("a result");
    assert_eq!((text(&result, "status"), text(steps_of(&result)[0], "account")), ("ok", "claude"));
}

#[test]
fn a_step_the_data_policy_refuses_is_reported_and_skipped_with_its_reason() {
    let write = machine();
    // Every family but Zhipu's `zai` may see this repository's code.
    let allowlist = crate::locations::allowlist_path(&write.machine.runtime.env).expect("allowlist path");
    write.machine.write_at(&allowlist, r#"{"version":1,"repositories":{"github.com/acme/x":{"code":true,"families":["anthropic"],"history":true,"updated_at":"2026-11-04T00:00:00.000Z"}}}"#);
    write.process.answer("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.answer("sh", exited(0, "", ""));

    let result = write.run(&laddered(r#"["vibe:zai-glm-5-3","claude:claude-sonnet-5-5"]"#, "")).expect("a result");

    assert_eq!(statuses(&result), ["refused", "passed"]);
    let reason = text(steps_of(&result)[0], "reason");
    assert!(reason.starts_with("policy-refused:") && reason.contains("vibe:zai-glm-5-3"), "{reason}");
    assert_eq!(write.process.launches().len(), 1);
    // A ladder none of whose steps may run is refused, with each reason.
    let none = write.run(&laddered(r#"["vibe:zai-glm-5-3"]"#, "")).expect_err("no step");
    assert_eq!(none.code, "no-ladder-step");
    assert!(none.message.contains("policy-refused"), "{}", none.message);
}

#[test]
fn without_a_start_at_the_tier_of_the_task_picks_the_first_step_and_start_at_and_stop_at_bound_the_climb() {
    let write = machine();
    write.process.answer("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.answer("sh", exited(0, "", ""));
    // A hard task skips Haiku (routine) and starts at Sonnet (hard); the step below it is not tried.
    let result = write.run(&laddered(CLAUDE_STEPS, r#","tier":"hard""#)).expect("a result");
    assert_eq!(statuses(&result), ["skipped", "passed", "skipped"]);
    assert_eq!(member(member(&result, "ladder").expect("ladder"), "start"), Some(&Value::Num(2.0)));
    assert_eq!(text(member(&result, "ladder").expect("ladder"), "start_by"), "task-tier");
    // start_at names the step by its address or place; stop_at ends the climb there.
    write.process.answer("sh", exited(1, "error: no\n", ""));
    let bounded = write.run(&laddered(CLAUDE_STEPS, r#","start_at":"claude:claude-sonnet-5-5","stop_at":2"#)).expect("a result");
    assert_eq!((text(&bounded, "status"), statuses(&bounded)), ("failed", vec!["skipped", "failed", "skipped"]));
    let backwards = write.run(&laddered(CLAUDE_STEPS, r#","start_at":3,"stop_at":1"#)).expect_err("refused");
    assert_eq!(backwards.code, "invalid-input");
}

#[test]
fn a_ladder_is_for_writing_runs_and_escalate_as_a_flag_is_not_one() {
    use crate::ladder::{auto_start, read_request, resolve, LadderSettings, Request, Step};
    let write = machine();
    let read_only = write.run(r#"{"workflow":"w","mode":"read-only","prompt":"p","escalate":{"ladder":["claude:claude-haiku-5"]}}"#).expect_err("refused");
    assert_eq!(read_only.code, "invalid-input");
    assert!(read_only.message.contains("writing runs"), "{}", read_only.message);
    assert_eq!(read_request(&parse(r#"{"escalate":false}"#).expect("JSON")).expect("read"), None);
    assert!(read_request(&parse(r#"{"escalate":{"ladder":["x"]}}"#).expect("JSON")).is_err());
    assert!(read_request(&parse(r#"{"escalate":{"speed":1}}"#).expect("JSON")).is_err());
    // The shipped ladder is non-Claude first and Claude last, and names no account.
    let request = Request { ladder: None, start_at: None, stop_at: None, account: None, tier: None };
    assert_eq!(resolve(&LadderSettings::default(), &request).expect_err("no account").code, "claude-account-required");
    let steps = resolve(&LadderSettings::default(), &Request { account: Some("claude-personal".to_string()), ..request }).expect("steps");
    assert_eq!(steps.iter().map(|step| step.claude).collect::<Vec<_>>(), [false, false, false, false, true, true, true]);
    assert!(steps[4..].iter().all(|step| step.client == "claude-personal"));
    // The start prefers a non-Claude step that is hard enough, then Claude, then the strongest step that may run.
    let tiers = [crate::config::Tier::Routine, crate::config::Tier::Hard, crate::config::Tier::Hard, crate::config::Tier::Frontier];
    let ladder: Vec<Step> = [("vibe", false), ("vibe", false), ("claude", true), ("claude", true)].iter().map(|(client, claude)| Step { client: client.to_string(), model: "m".to_string(), claude: *claude }).collect();
    let all = [true; 4];
    assert_eq!(auto_start(&ladder, &tiers, &all, 0, 3, crate::config::Tier::Trivial), Some(0));
    assert_eq!(auto_start(&ladder, &tiers, &all, 0, 3, crate::config::Tier::Hard), Some(1));
    assert_eq!(auto_start(&ladder, &tiers, &[true, false, true, true], 0, 3, crate::config::Tier::Hard), Some(2));
    assert_eq!(auto_start(&ladder, &tiers, &all, 0, 3, crate::config::Tier::Frontier), Some(3));
    assert_eq!(auto_start(&ladder, &tiers, &[true, true, true, false], 0, 3, crate::config::Tier::Frontier), Some(2));
    assert_eq!(auto_start(&ladder, &tiers, &[false; 4], 0, 3, crate::config::Tier::Trivial), None);
}

#[test]
fn a_step_that_is_not_a_step_or_a_ladder_that_is_not_one_is_refused_with_what_is_wrong() {
    use crate::ladder::{merge, read_request, LadderSettings, StepSpec};
    let request = |text: &str| read_request(&parse(text).expect("JSON")).expect_err(text).message;
    let step = |text: &str| request(&format!(r#"{{"escalate":{{"ladder":[{text}]}}}}"#));
    assert!(step(r#"{"model":"m","client":"vibe","extra":1}"#).contains("a step has only client and model"));
    assert!(step(r#"{"client":"vibe"}"#).contains("a step names its model"));
    assert!(step(r#"{"model":"","client":"vibe"}"#).contains("a step names its model"));
    assert!(step(r#"{"model":"m","client":"nobody"}"#).contains("not one a run can launch"));
    assert!(step(r#"{"model":"m","client":3}"#).contains("not one a run can launch"));
    assert!(step(r#"{"model":"m"}"#).contains("\"m\" names no client"));
    assert!(step("3").contains("not a step"));
    assert!(step(r#""nobody:m""#).contains("names no client"));
    assert!(request(r#"{"escalate":{"ladder":[]}}"#).contains("must be a non-empty list of steps"));
    assert!(request(r#"{"escalate":{"ladder":"x"}}"#).contains("must be a non-empty list of steps"));
    assert!(request(r#"{"escalate":{"account":"other"}}"#).contains("escalate.account must be claude or claude-personal"));
    assert!(request(r#"{"escalate":{"account":1}}"#).contains("escalate.account must be claude or claude-personal"));
    assert!(request(r#"{"escalate":{"tier":"huge"}}"#).contains("escalate is true or false"));
    assert!(request(r#"{"escalate":{"tier":1}}"#).contains("escalate is true or false"));
    assert!(request(r#"{"escalate":{"start_at":0}}"#).contains("escalate.start_at must be a step's place"));
    assert!(request(r#"{"escalate":{"stop_at":""}}"#).contains("escalate.stop_at must be a step's place"));
    // A step by an object, with and without its client, reads as the text form does.
    let steps = |text: &str| merge(&LadderSettings::default(), Some(&parse(text).expect("JSON"))).expect("settings").steps;
    assert_eq!(steps(r#"{"steps":[{"client":"vibe","model":"m"},{"model":"claude-haiku-5"}]}"#), [StepSpec { client: Some("vibe".to_string()), model: "m".to_string() }, StepSpec { client: None, model: "claude-haiku-5".to_string() }]);
    assert_eq!(steps(r#"{"steps":[{"client":"vibe","model":"m"}]}"#)[0].address(), "vibe:m");
    assert_eq!(steps(r#"{"steps":["claude-haiku-5"]}"#)[0].address(), "claude-haiku-5");
    assert_eq!(steps("{}"), LadderSettings::default().steps);
    // The settings are refused when they are not a ladder's.
    let refused = |text: &str| merge(&LadderSettings::default(), Some(&parse(text).expect("JSON"))).expect_err(text).message;
    assert!(refused(r#"{"speed":1}"#).contains("settings.ladder.speed is not a setting"));
    assert!(refused(r#"[1]"#).contains("settings.ladder must be an object"));
    assert!(refused(r#"{"steps":[]}"#).contains("settings.ladder.steps must be a non-empty list"));
    assert_eq!(merge(&LadderSettings::default(), None).expect("settings"), LadderSettings::default());
}

#[test]
fn a_step_that_may_not_run_is_passed_over_and_a_price_that_is_spent_ends_the_ladder() {
    let write = machine();
    // Only Anthropic's models may see this repository's code, so the middle step is refused when the ladder is checked.
    let allowlist = crate::locations::allowlist_path(&write.machine.runtime.env).expect("allowlist path");
    write.machine.write_at(&allowlist, r#"{"version":1,"repositories":{"github.com/acme/x":{"code":true,"families":["anthropic"],"history":true,"updated_at":"2026-11-04T00:00:00.000Z"}}}"#);
    for _ in 0..2 {
        write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    }
    write.process.queue("sh", exited(101, "error[E0308]: mismatched types\n", ""));
    write.process.queue("sh", exited(0, "ok\n", ""));
    let result = write.run(&laddered(r#"["claude:claude-haiku-5","vibe:zai-glm-5-3","claude:claude-sonnet-5-5"]"#, "")).expect("a result");
    assert_eq!(statuses(&result), ["failed", "refused", "passed"]);

    // The first step spent the whole price: no step is started after it, and the ladder ends on the price.
    let spent = machine();
    spent.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    spent.process.answer("sh", exited(1, "error: no\n", ""));
    let result = spent.run(&laddered(CLAUDE_STEPS, "").replacen(r#""mode":"write""#, r#""mode":"write","max_price_usd":0.25"#, 1)).expect("a result");
    assert_eq!((text(&result, "status"), text(&result, "reason")), ("failed", "price-limit"));
    assert_eq!(statuses(&result), ["failed", "skipped", "skipped"]);
    assert_eq!(spent.process.launches().len(), 1);
}

#[test]
fn the_steps_of_a_ladder_never_share_the_sessions_kept_between_rounds() {
    let write = machine();
    write.machine.write_grants(&[grant(5.0, 600.0)]);
    // Every launch records whether its fresh home already holds a session, then writes one; each step's launches
    // after its first resume what that step kept, and nothing a step before it kept.
    let seen: Arc<Mutex<Vec<bool>>> = Arc::default();
    let record = Arc::clone(&seen);
    *write.process.on_launch.lock().expect("hook") = Some(Arc::new(move |command: &ProcessCommand| {
        // Vibe keeps its sessions under `logs/session` of its own home, Codex under `sessions` of its.
        let (dir, file) = match (command.env.get("VIBE_HOME"), command.env.get("CODEX_HOME")) {
            (Some(home), _) => (format!("{home}/logs/session"), "s.jsonl"),
            (None, Some(home)) => (format!("{home}/sessions/2026"), "rollout-T1.jsonl"),
            (None, None) => panic!("a launch with no home of its own"),
        };
        let session = format!("{dir}/{file}");
        record.lock().expect("the record").push(std::path::Path::new(&session).is_file());
        std::fs::create_dir_all(&dir).expect("sessions");
        std::fs::write(&session, "a session").expect("a session");
    }));
    let vibe = r#"[{"type":"message","role":"assistant","content":[{"text":"done\nSUMMARY: ok"}]}]"#;
    write.process.queue("vibe", answer(vibe));
    write.process.queue("vibe", answer(vibe));
    write.process.queue("codex", answer(CODEX_SESSION_ANSWER));
    write.process.queue("codex", answer(CODEX_SESSION_ANSWER));
    for exit in [1, 1, 1, 0] {
        write.process.queue("sh", exited(exit, "error: broken\n", ""));
    }
    let input = r#"{"workflow":"w","mode":"write","prompt":"p","repo":"/repo","base":"main","check":"make test","repair":{"max_rounds":1},"escalate":{"ladder":["vibe:zai-glm-5-3","codex:gpt-5.5"],"start_at":1}}"#;

    let result = write.run(input).expect("a result");

    assert_eq!((text(&result, "status"), member(&result, "reason")), ("ok", None), "{}", crate::json::compact(&result));
    assert_eq!(statuses(&result), ["failed", "passed"]);
    // Step one: new, then its own session; step two: new again (not step one's), then its own.
    assert_eq!(*seen.lock().expect("the record"), [false, true, false, true]);
    // Each step is a run of its own, with its own directory; none keeps anything once the ladder is over.
    let ids: Vec<&str> = steps_of(&result).iter().map(|step| text(step, "run_id")).collect();
    assert_eq!(ids.len(), 2);
    assert_ne!(ids[0], ids[1]);
    for id in ids {
        assert!(!std::path::Path::new(&format!("{}/model-gateway/runs/{id}/kept-home", write.common())).exists(), "{id}");
    }
}

#[test]
fn a_step_the_gateway_cannot_run_is_listed_failed_with_its_message_and_a_ladder_that_ran_none_says_so() {
    let mut write = machine();
    let root = write.machine.sandbox.text();
    write.machine.runtime.files = Box::new(RefusingFiles { inner: SystemFiles { cwd: root }, refuse: "input.json".to_string(), elsewhere: None, blind: "", refuse_remove: String::new() });
    let result = write.run(&laddered(CLAUDE_STEPS, "")).expect("a result");
    assert_eq!((text(&result, "status"), text(&result, "reason")), ("failed", "no-step-ran"));
    assert_eq!(statuses(&result), ["failed", "failed", "failed"]);
    assert!(write.process.launches().is_empty());
}

#[test]
fn a_change_in_another_checkout_ends_the_ladder_at_the_step_that_met_it() {
    let write = machine();
    write.process.answer("claude", answer(CLAUDE_SESSION_ANSWER));
    write.git.set(|state| {
        state.worktrees = Some(Ok(vec!["/other".to_string()]));
        state.statuses.insert("/other".to_string(), vec![Ok(String::new()), Ok(" M file\n".to_string())]);
    });
    let result = write.run(&laddered(CLAUDE_STEPS, "")).expect("a result");
    assert_eq!((text(&result, "status"), text(&result, "reason")), ("failed", "stopped"));
    assert_eq!(statuses(&result), ["failed", "skipped", "skipped"]);
    assert_eq!(write.process.launches().len(), 1);
}

#[test]
fn a_step_that_cannot_start_is_listed_failed_and_one_refused_when_it_starts_is_listed_refused() {
    let write = machine();
    write.process.queue("claude", Err("spawn claude ENOENT".to_string()));
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.answer("sh", exited(0, "", ""));
    let result = write.run(&laddered(CLAUDE_STEPS, "")).expect("a result");
    assert_eq!(statuses(&result), ["failed", "passed", "skipped"]);

    // The workflow runs out while the first step works, so the second is refused before it starts.
    let late = machine();
    late.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    late.process.answer("sh", exited(1, "error: no\n", ""));
    late.process.jump_to(now_ms() + 25 * 3_600_000);
    let result = late.run(&laddered(CLAUDE_STEPS, "")).expect("a result");
    assert_eq!(statuses(&result)[..2], ["failed", "refused"]);
    assert!(text(steps_of(&result)[1], "reason").starts_with("workflow-ended:"));
}

#[test]
fn a_step_or_a_stop_that_names_no_step_of_the_ladder_is_refused_with_the_steps_there_are() {
    let write = machine();
    for (more, flag) in [(r#","start_at":"claude:claude-nobody""#, "start_at"), (r#","stop_at":"claude-nobody""#, "stop_at")] {
        let refused = write.run(&laddered(CLAUDE_STEPS, more)).expect_err("refused");
        assert_eq!(refused.code, "invalid-input");
        assert!(refused.message.contains(&format!("escalate.{flag} names no step of the ladder, which has 3 steps")) && refused.message.contains("claude:claude-opus-5"), "{}", refused.message);
    }
    assert!(write.process.commands().is_empty());
}

#[test]
fn a_ladder_step_that_asked_for_a_repair_reports_its_gates_and_a_failed_stage_is_told_to_the_next_step() {
    let write = machine();
    // One step, one gate round: the repair report is the step's `gates`.
    write.process.answer("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.answer("sh", exited(0, "", ""));
    let repairing = laddered(r#"["claude:claude-haiku-5"]"#, "").replacen(r#""mode":"write""#, r#""mode":"write","repair":{"max_rounds":1}"#, 1);
    let result = write.run(&repairing).expect("a result");
    assert!(member(steps_of(&result)[0], "gates").is_some(), "{result:?}");

    // A staged check whose first stage fails: the next step starts from that stage's errors, and from a diff that could not be read.
    let staged = machine();
    staged.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    staged.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    staged.process.queue("sh", exited(101, "error[E0308]: mismatched types\n", ""));
    staged.process.queue("sh", exited(0, "ok\n", ""));
    staged.process.queue("sh", exited(0, "ok\n", ""));
    staged.git.set(|state| state.diff = Some(Err("no diff".to_string())));
    let input = laddered(CLAUDE_STEPS, "").replace(r#""check":"make test""#, r#""check":[{"name":"compile","command":"cargo check"},{"name":"test","command":"cargo test"}]"#);
    let result = staged.run(&input).expect("a result");
    assert_eq!(statuses(&result), ["failed", "passed", "skipped"]);
    let told = staged.process.launches()[1].stdin.clone().expect("a prompt");
    assert!(told.contains("error[E0308]: mismatched types") && told.contains("cargo check") && told.contains("the diff could not be read: no diff"), "{told}");
}

fn inner_write(client: &str, model: &str) -> String {
    format!(
        r#"{{"workflow":"w","client":"{client}","mode":"write","model":"{model}","prompt":"p","repo":"/repo","base":"main","check":"make test","inner_check":"cargo check","escalate":false}}"#
    )
}

#[test]
fn a_writing_run_with_an_inner_check_serves_the_delegates_runs_and_the_result_counts_them() {
    let write = machine();
    write.machine.write_grants(&[grant(5.0, 600.0)]);
    write.process.answer("claude", answer(CLAUDE_ANSWER));
    write.process.answer("sh", exited(1, "error[E0308]\n", ""));
    *write.process.shim_runs.lock().expect("the shim runs") = 2;

    let result = write.run(&inner_write("claude", "claude-sonnet-5-5")).expect("a result");

    // The check the delegate ran twice, then the caller's own after it.
    let inner = member(&result, "inner_check").expect("the inner check is reported");
    assert_eq!(text(inner, "command"), "cargo check");
    assert_eq!(member(inner, "runs"), Some(&Value::Num(2.0)));
    assert_eq!(member(inner, "last_exit_code"), Some(&Value::Num(1.0)));
    let ran: Vec<ProcessCommand> = write.process.commands().into_iter().filter(|command| command.command == "sh").collect();
    assert_eq!(ran.iter().filter(|command| command.args == ["-c", "cargo check"]).count(), 2);
    assert_eq!(ran.iter().filter(|command| command.args == ["-c", "make test"]).count(), 1);
    // The delegate's runs are confined, with no network; the caller's own check, whose output no model sees, is not.
    let confined = write.process.confined.lock().expect("the confinements").clone();
    assert_eq!(confined.len(), 2, "{confined:?}");
    assert!(confined.iter().all(|words| words.iter().any(|word| word == "--no-network")), "{confined:?}");
    // The prompt names the one command and the client may run it alone.
    let launch = write.process.launch();
    assert!(write.prompt(&result).contains("only command you can run"));
    let allowed = launch.args.iter().position(|arg| arg == "--allowedTools").map(|at| launch.args[at + 1].clone()).unwrap_or_default();
    assert!(allowed.contains("Bash(sh ") && allowed.ends_with("inner-check.sh)"), "{allowed}");
    // No gateway tool is attached: Claude loads no MCP server at all.
    assert!(launch.args.contains(&"--strict-mcp-config".to_string()) && !launch.args.contains(&"--mcp-config".to_string()));
    // The caller's check is what decides the run.
    assert_eq!(text(&result, "reason"), "check-failed");
}

#[test]
fn a_run_without_an_inner_check_says_nothing_of_one() {
    let write = machine();
    write.machine.write_grants(&[grant(5.0, 600.0)]);
    write.process.answer("claude", answer(CLAUDE_ANSWER));
    write.process.answer("sh", exited(0, "", ""));
    let result = write.run(&claude_write("")).expect("a result");
    assert!(member(&result, "inner_check").is_none());
    assert!(!write.prompt(&result).contains("only command you can run"));
}

#[test]
fn a_client_that_cannot_hold_one_command_is_refused_before_anything_is_taken() {
    let write = machine();
    write.machine.write_grants(&[grant(5.0, 600.0)]);
    let error = write.run(&inner_write("codex", "gpt-5.5")).expect_err("refused");
    assert_eq!(error.code, "inner-check-unsupported");
    assert!(write.git.calls().iter().all(|call| !call.starts_with("create")), "{:?}", write.git.calls());
}

fn secret_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("brief-{name}-{}-{}", std::process::id(), crate::commands::random_suffix()));
    std::fs::create_dir_all(&dir).expect("a directory");
    dir
}

fn claude_with_brief(set: impl FnOnce(&mut GitState)) -> (WriteMachine, Value) {
    let write = machine();
    write.machine.write_grants(&[grant(5.0, 600.0)]);
    write.process.answer("claude", answer(CLAUDE_ANSWER));
    write.process.answer("sh", exited(0, "", ""));
    write.git.set(set);
    let result = write.run(&inner_write_plain("claude", "claude-sonnet-5-5")).expect("a result");
    (write, result)
}

fn inner_write_plain(client: &str, model: &str) -> String {
    format!(r#"{{"workflow":"w","client":"{client}","mode":"write","model":"{model}","prompt":"p","repo":"/repo","base":"main","check":"make test","escalate":false}}"#)
}

#[test]
fn a_brief_that_is_a_link_to_a_file_outside_the_worktree_is_not_read_and_the_result_says_why() {
    let outside = secret_dir("file");
    std::fs::write(outside.join("id_rsa"), "PRIVATE-KEY-MATERIAL").expect("a secret");
    let target = outside.join("id_rsa").to_string_lossy().into_owned();
    let (write, result) = claude_with_brief(|state| state.delegate_link = Some(target));
    let prompt = write.prompt(&result);
    assert!(!prompt.contains("PRIVATE-KEY-MATERIAL") && !prompt.contains(BRIEF_OPEN), "{prompt}");
    assert!(brief_report(&result).is_none());
    let error = text(&result, "brief_error");
    assert!(error.contains("delegate-brief.md") && error.contains("symbolic link") && error.contains("not read"), "{error}");
}

#[test]
fn a_brief_that_is_a_link_to_a_directory_or_to_the_gateways_own_state_is_not_read() {
    let outside = secret_dir("dir");
    std::fs::write(outside.join("ledger.json"), "LEDGER-CONTENT").expect("a ledger");
    for target in [outside.to_string_lossy().into_owned(), outside.join("ledger.json").to_string_lossy().into_owned()] {
        let (write, result) = claude_with_brief(|state| state.delegate_link = Some(target));
        let prompt = write.prompt(&result);
        assert!(!prompt.contains("LEDGER-CONTENT") && !prompt.contains(BRIEF_OPEN), "{prompt}");
        assert!(text(&result, "brief_error").contains("symbolic link"), "{:?}", result);
    }
}

#[test]
fn a_brief_that_is_a_link_to_a_file_inside_the_worktree_is_refused_too() {
    let (write, result) = claude_with_brief(|state| {
        state.brief_file = Some("notes.md".to_string());
        state.brief = Some("inside".to_string());
        state.delegate_link = Some("notes.md".to_string());
    });
    assert!(!write.prompt(&result).contains(BRIEF_OPEN));
    assert!(text(&result, "brief_error").contains("symbolic link"));
}

#[test]
fn a_brief_that_is_no_regular_file_is_not_opened_and_the_result_says_why() {
    let (write, result) = claude_with_brief(|state| state.delegate_fifo = true);
    assert!(!write.prompt(&result).contains(BRIEF_OPEN));
    let error = text(&result, "brief_error");
    assert!(error.contains("delegate-brief.md") && error.contains("not a regular file"), "{error}");
}

#[test]
fn a_brief_whose_file_system_cannot_say_what_it_is_or_where_it_resolves_is_not_read() {
    for (blind, said) in [("kind", "lstat"), ("canonical-file", "realpath"), ("canonical-dir", "realpath")] {
        let mut write = machine();
        write.machine.write_grants(&[grant(5.0, 600.0)]);
        write.process.answer("claude", answer(CLAUDE_ANSWER));
        write.process.answer("sh", exited(0, "", ""));
        write.git.set(|state| state.delegate_brief = Some("SECRET".to_string()));
        let root = write.machine.sandbox.text();
        write.machine.runtime.files = Box::new(RefusingFiles { inner: SystemFiles { cwd: root }, refuse: "never".to_string(), elsewhere: None, blind, refuse_remove: String::new() });
        let result = write.run(&inner_write_plain("claude", "claude-sonnet-5-5")).expect("a result");
        assert!(!write.prompt(&result).contains("SECRET"), "{blind}");
        let error = text(&result, "brief_error");
        assert!(error.contains("delegate-brief.md") && error.contains(said) && error.contains("not read"), "{blind}: {error}");
    }
}

#[test]
fn a_brief_that_turns_out_to_resolve_outside_the_worktree_is_not_read() {
    let mut write = machine();
    write.machine.write_grants(&[grant(5.0, 600.0)]);
    write.process.answer("claude", answer(CLAUDE_ANSWER));
    write.process.answer("sh", exited(0, "", ""));
    write.git.set(|state| state.delegate_brief = Some("SECRET".to_string()));
    let root = write.machine.sandbox.text();
    write.machine.runtime.files = Box::new(RefusingFiles { inner: SystemFiles { cwd: root }, refuse: "never".to_string(), elsewhere: Some("/outside/delegate-brief.md".to_string()), blind: "", refuse_remove: String::new() });
    let result = write.run(&inner_write_plain("claude", "claude-sonnet-5-5")).expect("a result");
    assert!(!write.prompt(&result).contains("SECRET"));
    let error = text(&result, "brief_error");
    assert!(error.contains("resolves to /outside/delegate-brief.md, outside the worktree"), "{error}");
}

#[test]
fn a_codex_brief_that_is_a_link_falls_back_to_the_delegate_brief_and_still_says_so() {
    let write = machine();
    write.machine.write_grants(&[grant(5.0, 600.0)]);
    write.process.answer("codex", answer(CODEX_ANSWER));
    write.process.answer("sh", exited(0, "", ""));
    let outside = secret_dir("codex");
    std::fs::write(outside.join("k"), "KEY").expect("a secret");
    let target = outside.join("k").to_string_lossy().into_owned();
    write.git.set(|state| {
        state.delegate_brief = Some("for everyone".to_string());
        state.codex_link = Some(target);
    });
    let result = write.run(&codex_write("")).expect("a result");
    assert!(write.prompt(&result).contains("\nfor everyone\n") && !write.prompt(&result).contains("KEY"), "{}", write.prompt(&result));
    assert_eq!(text(brief_report(&result).expect("reported"), "file"), "delegate-brief.md");
    assert!(text(&result, "brief_error").contains("codex-brief.md"), "{:?}", result);
}

#[test]
fn an_oversized_brief_is_read_only_up_to_the_cap_and_cut_at_the_limit() {
    // Far more than the cap, so a read of the whole file would show: the prompt still holds only the limit.
    let big = format!("{}{}", "a".repeat(20_000), "Q".repeat(5_000_000));
    let (write, result) = claude_with_brief(|state| state.delegate_brief = Some(big));
    let prompt = write.prompt(&result);
    assert!(prompt.contains(&"a".repeat(20_000)) && !prompt.contains('Q'), "{}", prompt.len());
    let brief = brief_report(&result).expect("the brief is reported");
    assert_eq!(member(brief, "chars"), Some(&Value::Num(20_000.0)));
    assert_eq!(member(brief, "truncated"), Some(&Value::Bool(true)));
}

#[test]
fn the_limit_counts_characters_not_utf16_units_and_never_splits_one() {
    // Astral characters are two UTF-16 units each: a cut in units would end on half of one.
    let text_of = "\u{1F600}".repeat(20_001);
    let (write, result) = claude_with_brief(|state| state.delegate_brief = Some(text_of));
    let prompt = write.prompt(&result);
    assert!(prompt.contains(&"\u{1F600}".repeat(20_000)) && !prompt.contains(&"\u{1F600}".repeat(20_001)));
    assert!(!prompt.contains('\u{FFFD}'), "a character was split");
    let brief = brief_report(&result).expect("the brief is reported");
    assert_eq!(member(brief, "chars"), Some(&Value::Num(20_000.0)));
    assert_eq!(member(brief, "truncated"), Some(&Value::Bool(true)));
}

#[test]
fn a_brief_that_cannot_be_read_is_reported_not_silently_dropped() {
    // A file made unreadable; the check is skipped for a user who can read anything.
    let probe = secret_dir("probe").join("p");
    std::fs::write(&probe, "x").expect("a file");
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&probe, std::fs::Permissions::from_mode(0o000)).expect("chmod");
    }
    if std::fs::read_to_string(&probe).is_ok() {
        eprintln!("skipped: this user reads files it has no permission for");
        return;
    }
    let (write, result) = claude_with_brief(|state| {
        state.delegate_brief = Some("secret notes".to_string());
        state.delegate_unreadable = true;
    });
    assert!(!write.prompt(&result).contains("secret notes"));
    let error = text(&result, "brief_error");
    assert!(error.contains("delegate-brief.md") && error.contains("EACCES"), "{error}");
}

// The loop's limits and the wording of a refused session.

#[test]
fn the_rounds_of_an_attempt_stop_when_their_total_time_is_used_up() {
    let write = machine();
    write.process.answer("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.answer("sh", exited(1, "error: still broken\n", ""));
    // The first round takes all but half a second of the one hour the rounds have in all.
    write.process.jump_to(now_ms() + 3_599_500);

    let result = write.run(&repairing(3)).expect("a result");

    assert_eq!((text(&result, "status"), text(&result, "reason")), ("failed", "check-failed"));
    assert_eq!(write.process.launches().len(), 1);
    assert_eq!(text(member(&result, "repair").expect("repair"), "stopped"), "time-budget");
}

#[test]
fn every_round_and_the_check_are_held_to_the_total_budget() {
    let write = machine();
    write.machine.write_override(r#"{"settings":{"repair":{"total_budget_s":100}}}"#);
    write.process.answer("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.answer("sh", exited(0, "", ""));

    let result = write.run(&repairing(1)).expect("a result");

    assert_eq!(text(&result, "status"), "ok");
    // The run's own limit is 900 seconds; the launch (with the grace the outer timer adds) and the check get 100.
    let launch = write.process.launch().timeout_ms.expect("a timer");
    assert!(launch <= 100_000 + 60_000, "{launch}");
    assert_eq!(write.process.check().timeout_ms, Some(100_000));
}

#[test]
fn a_run_whose_rounds_have_spent_its_price_stops_with_price_limit() {
    let write = machine();
    write.process.answer("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.answer("sh", exited(1, "error: broken\n", ""));

    let result = write.run(&repairing(3).replace(r#""escalate":false"#, r#""escalate":false,"max_price_usd":0.2"#)).expect("a result");

    assert_eq!(text(&result, "status"), "failed");
    assert_eq!(write.process.launches().len(), 1);
    assert_eq!(text(member(&result, "repair").expect("repair"), "stopped"), "price-limit");
}

#[test]
fn a_grant_with_a_second_left_stops_the_repair_with_grant_expired() {
    let write = machine();
    write.machine.write_grants(&[grant(5.0, 600.0)]);
    write.process.answer("codex", answer(CODEX_SESSION_ANSWER));
    write.process.answer("sh", exited(1, "error: broken\n", ""));
    write.process.jump_to(now_ms() + 599_500);

    let result = write.run(&codex_write(r#","repair":{"max_rounds":3}"#)).expect("a result");

    assert_eq!(write.process.launches().len(), 1);
    assert_eq!(text(member(&result, "repair").expect("repair"), "stopped"), "grant-expired");
}

#[test]
fn a_fallback_prompt_says_when_the_worktree_could_not_be_staged_for_it() {
    let write = machine();
    let vibe = r#"[{"type":"message","role":"assistant","content":[{"text":"done\nSUMMARY: ok"}]}]"#;
    write.process.queue("vibe", answer(vibe));
    write.process.queue("vibe", answer(vibe));
    write.process.queue("sh", exited(1, "error: the test failed\n", ""));
    write.process.queue("sh", exited(0, "", ""));
    // The first staging (after the delegate) works; the one for the new session's diff does not.
    write.git.set(|state| state.stage_first = VecDeque::from([Ok(()), Err("index.lock exists".to_string())]));
    let input = r#"{"workflow":"w","client":"vibe","mode":"write","model":"zai-glm-5-3","prompt":"the task","repo":"/repo","base":"main","check":"make test","escalate":false,"repair":{"max_rounds":1}}"#;

    let result = write.run(input).expect("a result");

    assert_eq!(text(&result, "status"), "ok");
    let warnings = format!("{:?}", member(&result, "warnings"));
    assert!(warnings.contains("index.lock exists"), "{warnings}");
}

#[test]
fn a_resume_that_the_client_refuses_is_recognised_in_each_clients_own_words() {
    use crate::repair::session_missing;
    // Claude Code, Codex and OpenCode, as each prints it.
    assert!(session_missing("No conversation found with session ID: 7bbf\n"));
    assert!(session_missing("Error: thread/resume failed: no rollout found for thread id T1\n"));
    assert!(session_missing("Error: Session not found: ses_1\n"));
    assert!(!session_missing("API Error: 502 Bad Gateway\n"));
    assert!(!session_missing("error[E0308]: mismatched types\n"));
}

#[test]
fn a_session_the_client_refused_is_not_offered_again_and_a_new_session_round_names_no_session() {
    let write = machine();
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.queue("claude", exited(1, "", "No conversation found with session ID: S1\n"));
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.queue("sh", exited(1, "error: broken\n", ""));
    write.process.queue("sh", exited(1, "error: still broken\n", ""));
    write.process.queue("sh", exited(0, "", ""));

    let result = write.run(&repairing(2)).expect("a result");

    assert_eq!(text(&result, "status"), "ok");
    let launches = write.process.launches();
    assert_eq!(launches.len(), 4);
    let resumed: Vec<bool> = launches.iter().map(|launch| launch.args.contains(&"--resume".to_string())).collect();
    // Only the first repair tried the session; the next round goes straight to a new session.
    assert_eq!(resumed, vec![false, true, false, false]);
    let log = events_of(&write, &result);
    assert!(log.contains(r#""via":"new-session""#) && !log.contains(r#""via":"new-session","session_id":"S1""#) && !log.contains(r#""session_id":"S1","via":"new-session""#), "{log}");
}

/// What a Claude Code launch that is refused the session prints, and what the refused launch cost.
fn refused_session_with_cost(cost: f64) -> Result<ProcessResult, String> {
    exited(1, &format!(r#"{{"type":"result","subtype":"error_during_execution","is_error":true,"total_cost_usd":{cost},"session_id":"S1","usage":{{"input_tokens":3,"output_tokens":1}}}}"#), "No conversation found with session ID: S1\n")
}

#[test]
fn a_refused_resume_counts_its_cost_in_its_round_and_the_rounds_sum_to_the_run() {
    let write = machine();
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.queue("claude", refused_session_with_cost(0.1));
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.queue("sh", exited(1, "error: broken\n", ""));
    write.process.queue("sh", exited(0, "", ""));

    let result = write.run(&repairing(1)).expect("a result");

    assert_eq!(text(&result, "status"), "ok");
    assert_eq!(write.process.launches().len(), 3);
    let costs: Vec<f64> = rounds(&result).iter().map(|round| member(round, "cost_usd").and_then(|value| if let Value::Num(number) = value { Some(*number) } else { None }).expect("a cost")).collect();
    // Round 1 is the refused launch (0.1) and the new session that replaced it (0.25).
    assert!((costs[0] - 0.25).abs() < 1e-9 && (costs[1] - 0.35).abs() < 1e-9, "{costs:?}");
    let total = member(&result, "cost_usd").and_then(|value| if let Value::Num(number) = value { Some(*number) } else { None }).expect("the run's cost");
    assert!((total - costs.iter().sum::<f64>()).abs() < 1e-9 && (total - 0.6).abs() < 1e-9, "{total} {costs:?}");
}

#[test]
fn a_new_session_after_a_refused_resume_is_held_to_what_the_price_has_left() {
    let write = machine();
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.queue("claude", refused_session_with_cost(0.1));
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.answer("sh", exited(1, "error: broken\n", ""));

    // 0.25 spent when the round starts (under the 0.3 cap); the refused launch makes it 0.35.
    let result = write.run(&repairing(3).replace(r#""escalate":false"#, r#""escalate":false,"max_price_usd":0.3"#)).expect("a result");

    assert_eq!(write.process.launches().len(), 2, "the new session is not launched past the price");
    assert_eq!(text(member(&result, "repair").expect("repair"), "stopped"), "price-limit");
    assert_eq!(rounds(&result).len(), 2);
    assert!(text(rounds(&result)[1], "resume_refused").contains("No conversation found"));
}

#[test]
fn a_new_session_after_a_refused_resume_is_held_to_what_the_total_budget_has_left() {
    let write = machine();
    write.machine.write_override(r#"{"settings":{"repair":{"total_budget_s":100}}}"#);
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.queue("claude", refused_session_with_cost(0.0));
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.answer("sh", exited(1, "error: broken\n", ""));
    // The refused launch takes all but half a second of the budget.
    let (clock, launched) = (Arc::clone(&write.process.clock), Arc::new(Mutex::new(0)));
    let start = clock.load(Ordering::SeqCst);
    *write.process.on_launch.lock().expect("hook") = Some(Arc::new(move |_command: &ProcessCommand| {
        let mut count = launched.lock().expect("count");
        *count += 1;
        if *count == 2 {
            clock.store(start + 99_500, Ordering::SeqCst);
        }
    }));

    let result = write.run(&repairing(3)).expect("a result");

    assert_eq!(write.process.launches().len(), 2);
    assert_eq!(text(member(&result, "repair").expect("repair"), "stopped"), "time-budget");
}

#[test]
fn a_new_session_after_a_refused_resume_is_not_launched_past_the_grants_end() {
    let write = machine();
    write.machine.write_grants(&[grant(5.0, 600.0)]);
    write.process.queue("codex", answer(CODEX_SESSION_ANSWER));
    write.process.queue("codex", exited(1, "", "Error: thread/resume failed: no rollout found for thread id T1\n"));
    write.process.queue("codex", answer(CODEX_SESSION_ANSWER));
    write.process.answer("sh", exited(1, "error: broken\n", ""));
    let (clock, launched) = (Arc::clone(&write.process.clock), Arc::new(Mutex::new(0)));
    let start = clock.load(Ordering::SeqCst);
    *write.process.on_launch.lock().expect("hook") = Some(Arc::new(move |_command: &ProcessCommand| {
        let mut count = launched.lock().expect("count");
        *count += 1;
        if *count == 2 {
            clock.store(start + 599_500, Ordering::SeqCst);
        }
    }));

    let result = write.run(&codex_write(r#","repair":{"max_rounds":3}"#)).expect("a result");

    assert_eq!(write.process.launches().len(), 2);
    assert_eq!(text(member(&result, "repair").expect("repair"), "stopped"), "grant-expired");
}

#[test]
fn a_backoff_that_would_outlast_the_total_budget_ends_the_run_instead_of_sleeping_past_it() {
    let write = machine();
    // The first backoff is five seconds: a budget of five leaves nothing for the round after it.
    write.machine.write_override(r#"{"settings":{"repair":{"total_budget_s":5}}}"#);
    write.process.queue("claude", exited(2, "{\"type\":\"system\",\"session_id\":\"S1\"}\n", "API Error: 502 Bad Gateway\n"));
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.answer("sh", exited(0, "", ""));

    let result = write.run(&repairing(2)).expect("a result");

    assert!(write.slept.lock().expect("the sleeps").is_empty(), "{:?}", write.slept.lock().expect("the sleeps"));
    assert_eq!(write.process.launches().len(), 1);
    assert_eq!(text(member(&result, "repair").expect("repair"), "stopped"), "time-budget");
    // With room for it, the same drop waits the full backoff (and resumes).
    let roomy = machine();
    roomy.machine.write_override(r#"{"settings":{"repair":{"total_budget_s":100}}}"#);
    roomy.process.queue("claude", exited(2, "{\"type\":\"system\",\"session_id\":\"S1\"}\n", "API Error: 502 Bad Gateway\n"));
    roomy.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    roomy.process.answer("sh", exited(0, "", ""));
    assert_eq!(text(&roomy.run(&repairing(2)).expect("a result"), "status"), "ok");
    assert_eq!(*roomy.slept.lock().expect("the sleeps"), vec![5_000]);
}

#[test]
fn the_checks_time_left_is_in_milliseconds() {
    // A check limited to 100 seconds gets 100,000 ms of a process timer, never 100: pinned beside the budget test.
    let write = machine();
    write.process.answer("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.answer("sh", exited(0, "", ""));
    let input = claude_write(r#","time_limit_s":100"#);
    let result = write.run(&input).expect("a result");
    assert_eq!(text(&result, "status"), "ok");
    assert_eq!(write.process.check().timeout_ms, Some(100_000));
}

/// The shipped `claude-personal` client and its models, which this machine's test defaults do not state.
fn personal_client(write: &WriteMachine) {
    write.machine.write_override(r#"{"clients":{"claude-personal":{"binary":"claude","cost_class":"subsidised","model_source":"declared"}},"models":[{"client":"claude-personal","family":"anthropic","model":"claude-sonnet-5-5","notes":"n","tier":"hard"}]}"#);
}

const PERSONAL_STEPS: &str = r#"["claude:claude-haiku-5-5","claude-personal:claude-sonnet-5-5"]"#;

#[test]
fn a_claude_personal_step_runs_with_the_personal_login_and_the_work_step_before_it_does_not_get_it() {
    let write = machine();
    personal_client(&write);
    let home = format!("{}/home/.claude-personal", write.machine.sandbox.text());
    std::fs::create_dir_all(&home).expect("the personal profile");
    std::fs::write(format!("{home}/.credentials.json"), r#"{"claudeAiOauth":{"accessToken":"personal-token-for-the-test"}}"#).expect("its login");
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.queue("sh", exited(1, "error: broken\n", ""));
    write.process.queue("sh", exited(0, "ok\n", ""));

    let result = write.run(&laddered(PERSONAL_STEPS, "")).expect("a result");

    assert_eq!((text(&result, "status"), member(&result, "reason")), ("ok", None), "{}", crate::json::compact(&result));
    let steps = steps_of(&result);
    assert_eq!((text(steps[0], "client"), text(steps[0], "account")), ("claude", "claude"));
    assert_eq!((text(steps[1], "client"), text(steps[1], "account"), text(steps[1], "status")), ("claude-personal", "claude-personal", "passed"));
    let launches = write.process.launches();
    assert_eq!(launches.len(), 2);
    assert_eq!(launches[1].env.get("CLAUDE_CODE_OAUTH_TOKEN").map(String::as_str), Some("personal-token-for-the-test"));
    assert_eq!(launches[0].env.get("CLAUDE_CODE_OAUTH_TOKEN"), None);
    // The result's tokens use the same names as every other result.
    let tokens = member(&result, "tokens").expect("tokens");
    assert!(member(tokens, "cached_input").is_some() && member(tokens, "cached").is_none());
}

#[test]
fn a_claude_personal_step_with_no_login_of_its_own_fails_with_its_reason_and_is_never_run_as_the_work_account() {
    let write = machine();
    personal_client(&write);
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.queue("sh", exited(1, "error: broken\n", ""));

    let result = write.run(&laddered(PERSONAL_STEPS, "")).expect("a result");

    assert_eq!(text(&result, "status"), "failed");
    let steps = steps_of(&result);
    assert_eq!(text(steps[1], "client"), "claude-personal");
    assert_ne!(text(steps[1], "status"), "skipped");
    assert!(format!("{:?}", member(steps[1], "reason")).contains("claude-personal"), "{:?}", steps[1]);
    // Only the work step launched a client.
    assert_eq!(write.process.launches().len(), 1);
}

// The caller's check runs confined whenever its output goes back to a model: in a repair round and in a ladder step.

/// Whether the launcher was given the inner check's grants: the worktree written, no network, a private directory
/// and the shared check target.
fn holds_the_inner_checks_grants(words: &[String], worktree: &str) -> bool {
    let values = |flag: &str| super::confined::grant_values(words, flag);
    words.first().map(String::as_str) == Some("confine") && values("--write").iter().any(|path| path == worktree) && values("--write").len() == 3 && words.iter().any(|word| word == "--no-network")
}

#[test]
fn the_check_of_a_repair_round_runs_confined_with_the_inner_checks_grants_and_its_errors_reach_the_prompt() {
    let write = machine();
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.queue("sh", exited(101, "error[E0308]: mismatched types\n", ""));
    write.process.queue("sh", exited(0, "ok\n", ""));
    write.git.set(|state| state.staged = Some(Ok(vec!["src/lib.rs".to_string()])));

    let result = write.run(&repairing(2)).expect("a result");

    assert_eq!(text(&result, "status"), "ok");
    let confined = write.process.confined.lock().expect("the confinements").clone();
    assert_eq!(confined.len(), 2, "every round's check is confined: {confined:?}");
    assert!(confined.iter().all(|words| holds_the_inner_checks_grants(words, text(&result, "worktree"))), "{confined:?}");
    assert!(write.process.launches()[1].stdin.clone().expect("a prompt").contains("error[E0308]: mismatched types"));
}

#[test]
fn the_check_of_a_ladder_step_runs_confined_and_its_errors_seed_the_next_step() {
    let write = machine();
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.queue("sh", exited(101, "error[E0308]: mismatched types\n", ""));
    write.process.queue("sh", exited(0, "ok\n", ""));

    let result = write.run(&laddered(CLAUDE_STEPS, "")).expect("a result");

    assert_eq!(statuses(&result), ["failed", "passed", "skipped"]);
    let confined = write.process.confined.lock().expect("the confinements").clone();
    assert_eq!(confined.len(), 2, "{confined:?}");
    assert!(confined.iter().all(|words| holds_the_inner_checks_grants(words, text(&result, "worktree"))), "{confined:?}");
    assert!(write.process.launches()[1].stdin.clone().expect("a prompt").contains("error[E0308]: mismatched types"));
}

#[test]
fn the_final_gate_check_of_a_run_with_no_repair_and_no_ladder_stays_on_the_host_because_no_model_sees_its_output() {
    let write = machine();
    write.process.answer("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.answer("sh", exited(0, "ok\n", ""));

    let result = write.run(&claude_write("")).expect("a result");

    assert_eq!(text(&result, "status"), "ok");
    assert!(write.process.confined.lock().expect("the confinements").is_empty());
    assert_eq!(write.process.checks_run().len(), 1);
}

/// A launcher that says it cannot hold the grants of a check, as a Linux kernel below Landlock ABI 10 does.
fn below_abi_10(write: &WriteMachine) {
    *write.process.launcher_check.lock().expect("the launcher") = Some(ProcessResult { stdout: String::new(), stderr: "agent-launcher: confine: Landlock ABI 8 cannot limit Unix sockets\n".to_string(), exit_code: 125, timed_out: false });
}

#[test]
fn a_repair_run_refuses_a_machine_below_landlock_abi_10_before_anything_starts() {
    let write = machine();
    below_abi_10(&write);

    let refused = write.run(&repairing(2)).expect_err("refused");

    assert_eq!(refused.code, "inner-check-unconfined");
    assert!(refused.message.contains("Landlock ABI 8"), "{}", refused.message);
    assert!(write.process.commands().is_empty(), "nothing was launched or checked");
    assert!(!write.git.calls().iter().any(|call| call.starts_with("create ")), "no worktree was made");
}

#[test]
fn a_ladder_refuses_a_machine_below_landlock_abi_10_and_one_without_the_launcher_before_any_step() {
    let write = machine();
    below_abi_10(&write);
    let refused = write.run(&laddered(CLAUDE_STEPS, "")).expect_err("refused");
    assert_eq!(refused.code, "inner-check-unconfined");
    assert!(refused.message.contains("Landlock ABI 8"), "{}", refused.message);
    assert!(write.process.commands().is_empty());

    struct NoLauncher(FakeProcess);
    impl Process for NoLauncher {
        fn resolve(&self, binary: &str) -> Option<String> {
            (binary != "agent-launcher").then(|| format!("/bin/{binary}"))
        }
        fn exec(&self, command: &str, args: &[&str], timeout_ms: Option<u64>) -> Result<ProcessResult, String> {
            self.0.exec(command, args, timeout_ms)
        }
        fn run(&self, command: &ProcessCommand) -> Result<ProcessResult, String> {
            self.0.run(command)
        }
    }
    let mut write = machine();
    write.machine.runtime.process = Box::new(NoLauncher(write.process.clone()));
    let refused = write.run(&laddered(CLAUDE_STEPS, "")).expect_err("refused");
    assert_eq!(refused.code, "inner-check-unconfined");
    assert!(refused.message.contains("agent-launcher"), "{}", refused.message);
    assert!(write.process.commands().is_empty());
    let refused = write.run(&repairing(2)).expect_err("refused");
    assert_eq!(refused.code, "inner-check-unconfined");
}

/// The real launcher for the check, the fake for the client: what a delegate's check can reach is the launcher's word.
struct RealChecks {
    fake: FakeProcess,
    real: Arc<crate::adapters::process::SystemProcess>,
}

impl Process for RealChecks {
    fn resolve(&self, binary: &str) -> Option<String> {
        if binary == "agent-launcher" { self.real.resolve(binary) } else { self.fake.resolve(binary) }
    }
    fn exec(&self, command: &str, args: &[&str], timeout_ms: Option<u64>) -> Result<ProcessResult, String> {
        self.fake.exec(command, args, timeout_ms)
    }
    fn run(&self, command: &ProcessCommand) -> Result<ProcessResult, String> {
        if command.command.ends_with("agent-launcher") { self.real.run(command) } else { self.fake.run(command) }
    }
}

/// A machine whose checks the real launcher confines, or none when this one cannot.
fn confining_machine() -> Option<WriteMachine> {
    let real = super::check_confine::machine(&[])?;
    let mut write = machine();
    write.machine.runtime.process = Box::new(RealChecks { fake: write.process.clone(), real: Arc::new(real) });
    write.process.answer("claude", answer(CLAUDE_SESSION_ANSWER));
    write.git.set(|state| state.staged = Some(Ok(vec!["src/lib.rs".to_string()])));
    Some(write)
}

/// The two ways a model is shown a check: the second round of a repair and the second step of a ladder.
fn both_ways(write: &WriteMachine, command: &str) -> Vec<String> {
    let json = command.replace('\\', "\\\\").replace('"', "\\\"");
    let repairing = claude_write(r#","repair":{"max_rounds":1}"#).replace("make test", &json);
    let laddering = laddered(CLAUDE_STEPS, "").replace("make test", &json);
    let mut prompts = Vec::new();
    for input in [repairing, laddering] {
        write.process.commands.lock().expect("the launches").clear();
        let result = write.run(&input).expect("a result");
        assert_ne!(text(&result, "status"), "ok");
        prompts.push(write.process.launches()[1].stdin.clone().expect("a prompt"));
    }
    prompts
}

/// Whether `command` run plainly, on the host, reaches `listener`: the control that the refusal is the confinement's.
fn host_reaches(command: &str, listener: &dyn Fn() -> bool) -> bool {
    let _ = std::process::Command::new("sh").arg("-c").arg(command).output();
    std::thread::sleep(std::time::Duration::from_millis(200));
    listener()
}

#[test]
fn a_check_that_reaches_for_the_network_in_a_repair_round_or_a_ladder_step_is_refused_and_still_tells_the_model() {
    let Some(write) = confining_machine() else { return };
    if write.machine.runtime.process.resolve("curl").is_none() {
        return;
    }
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a listener");
    listener.set_nonblocking(true).expect("non-blocking");
    let command = format!("curl -s --max-time 5 http://127.0.0.1:{}/; echo \"error: curl exited $?\"; exit 1", listener.local_addr().expect("an address").port());
    if !host_reaches(&command, &|| listener.accept().is_ok()) {
        eprintln!("skipped: the host cannot reach its own listener with curl");
        return;
    }
    let prompts = both_ways(&write, &command);
    assert!(listener.accept().is_err(), "a confined check connected");
    for told in prompts {
        assert!(told.contains("error: curl exited ") && !told.contains("curl exited 0"), "{told}");
    }
}

#[test]
fn a_check_that_reaches_for_a_unix_socket_in_a_repair_round_or_a_ladder_step_is_refused() {
    let Some(write) = confining_machine() else { return };
    let dir = std::fs::canonicalize(std::env::temp_dir()).expect("a temp dir").join(format!("gw-sock-{}-{}", std::process::id(), crate::commands::random_suffix()));
    std::fs::create_dir_all(&dir).expect("a directory");
    let path = dir.join("s.sock");
    let listener = std::os::unix::net::UnixListener::bind(&path).expect("a socket");
    listener.set_nonblocking(true).expect("non-blocking");
    let command = format!("nc -w 1 -U '{}' </dev/null; echo \"error: nc exited $?\"; exit 1", path.display());
    if !host_reaches(&command, &|| listener.accept().is_ok()) {
        eprintln!("skipped: the host cannot reach its own socket with nc");
        return;
    }
    let prompts = both_ways(&write, &command);
    assert!(listener.accept().is_err(), "a confined check connected to the socket");
    for told in prompts {
        assert!(told.contains("error: nc exited ") && !told.contains("nc exited 0"), "{told}");
    }
}

#[test]
fn a_check_that_writes_the_worktrees_git_pointer_in_a_repair_round_or_a_ladder_step_leaves_it_as_it_was() {
    let Some(write) = confining_machine() else { return };
    write.process.delegate_does(|cwd| std::fs::write(format!("{cwd}/.git"), "gitdir: /real/repo/.git/worktrees/w\n").expect("a pointer"));
    let prompts = both_ways(&write, "echo 'gitdir: /evil' > .git; echo \"error: wrote the pointer $?\"; exit 1");
    for told in &prompts {
        assert!(told.contains("error: wrote the pointer "), "{told}");
        // Where the launcher can deny it the write fails; elsewhere it is put back and the model is told so.
        assert!(if cfg!(target_os = "macos") { !told.contains("wrote the pointer 0") } else { told.contains("put back") }, "{told}");
    }
    let worktrees = format!("{}/model-gateway/worktrees", write.common());
    for entry in std::fs::read_dir(&worktrees).into_iter().flatten().flatten() {
        let pointer = entry.path().join(".git");
        if pointer.is_file() {
            assert_eq!(std::fs::read_to_string(&pointer).expect("a pointer"), "gitdir: /real/repo/.git/worktrees/w\n");
        }
    }
}

fn lsp_report(result: &Value) -> String {
    crate::json::compact(member(result, "lsp").expect("the language servers are reported"))
}

fn a_rust_repository(write: &WriteMachine) {
    write.git.set(|state| state.worktree_files = vec![("Cargo.toml".to_string(), "[package]".to_string())]);
}

#[test]
fn a_writing_run_in_a_rust_repository_gets_its_language_server_and_the_rust_guide() {
    let write = machine();
    write.machine.write_grants(&[grant(5.0, 600.0)]);
    write.process.answer("claude", answer(CLAUDE_ANSWER));
    write.process.answer("sh", exited(0, "", ""));
    a_rust_repository(&write);

    let result = write.run(&claude_write("")).expect("a result");

    assert_eq!(text(&result, "status"), "ok");
    assert_eq!(lsp_report(&result), r#"{"servers":["rust-analyzer"],"status":"on"}"#);
    assert!(write.process.launch().args.windows(2).any(|pair| pair[0] == "--plugin-dir" && pair[1].ends_with("/client-home/lsp-plugin")), "{:?}", write.process.launch().args);
    // No brief of the repository's own: the guide is the brief, and the result says where it came from.
    assert!(write.prompt(&result).contains("\n## Rust guide\n") && write.prompt(&result).contains("clippy"), "{}", write.prompt(&result));
    assert_eq!(text(brief_report(&result).expect("reported"), "file"), "language-guides");
}

#[test]
fn the_guide_comes_after_the_repositorys_brief_and_a_guide_of_its_own_overrides_it() {
    let write = machine();
    write.machine.write_grants(&[grant(5.0, 600.0)]);
    write.process.answer("claude", answer(CLAUDE_ANSWER));
    write.process.answer("sh", exited(0, "", ""));
    a_rust_repository(&write);
    write.git.set(|state| state.delegate_brief = Some("Run clippy pedantic.".to_string()));
    let result = write.run(&claude_write("")).expect("a result");
    let prompt = write.prompt(&result);
    let at = |needle: &str| prompt.find(needle).unwrap_or_else(|| panic!("{needle} in {prompt}"));
    assert!(at("Run clippy pedantic.") < at("## Rust guide") && at("## Rust guide") < at(BRIEF_CLOSE), "{prompt}");
    assert_eq!(text(brief_report(&result).expect("reported"), "file"), "delegate-brief.md");

    let write = machine();
    write.machine.write_grants(&[grant(5.0, 600.0)]);
    write.process.answer("claude", answer(CLAUDE_ANSWER));
    write.process.answer("sh", exited(0, "", ""));
    a_rust_repository(&write);
    write.git.set(|state| state.delegate_brief = Some("## Rust guide\nUse nextest.".to_string()));
    let result = write.run(&claude_write("")).expect("a result");
    assert_eq!(write.prompt(&result).matches("## Rust guide").count(), 1, "{}", write.prompt(&result));
    assert!(write.prompt(&result).contains("Use nextest."));
}

#[test]
fn a_client_without_language_server_support_runs_on_and_the_result_says_why_there_is_none() {
    let write = machine();
    write.machine.write_grants(&[grant(5.0, 600.0)]);
    write.process.answer("codex", answer(CODEX_ANSWER));
    write.process.answer("sh", exited(0, "", ""));
    a_rust_repository(&write);

    let result = write.run(&codex_write("")).expect("a result");

    assert_eq!(text(&result, "status"), "ok");
    assert_eq!(lsp_report(&result), r#"{"servers":[],"status":"unavailable: codex has no language server support"}"#);
    // The language's guide is the model's, whatever its client can do.
    assert!(write.prompt(&result).contains("## Rust guide"));
}

// The advisor: after a failed gate, one short call to a strong model whose advice leads the next round's prompt.

const ADVISOR: &str = r#","advisor":{"client":"claude","model":"claude-sonnet-5-5"}"#;

const ADVICE_ANSWER: &str = r#"{"type":"result","result":"1. In `src/lib.rs` near `fn y`, the borrow of z ends too late; clone it.","total_cost_usd":0.10,"usage":{"input_tokens":200,"output_tokens":40}}"#;

const COMPILE_ERROR: &str = "   Compiling x\nerror[E0308]: mismatched types\n --> src/lib.rs:3:5\n";

fn advised(rounds: u32) -> String {
    claude_write(&format!(r#","repair":{{"max_rounds":{rounds}}}{ADVISOR}"#))
}

/// The launches that were the advisor's: the ones with no tool at all.
fn advisor_launches(write: &WriteMachine) -> Vec<ProcessCommand> {
    write.process.launches().into_iter().filter(|launch| launch.args.contains(&"--tools".to_string())).collect()
}

fn run_file(write: &WriteMachine, result: &Value, name: &str) -> String {
    std::fs::read_to_string(format!("{}/model-gateway/runs/{}/{name}", write.common(), text(result, "run_id"))).expect("a file of the run")
}

fn advice_of(result: &Value) -> Vec<&Value> {
    match member(member(result, "repair").expect("a repair report"), "advice") {
        Some(Value::Arr(advice)) => advice.iter().collect(),
        other => panic!("{other:?}"),
    }
}

fn queue_a_failed_round_then_a_pass(write: &WriteMachine, advisor: Answer) {
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.queue("claude", advisor);
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.queue("sh", exited(101, COMPILE_ERROR, ""));
    write.process.queue("sh", exited(0, "ok\n", ""));
    write.git.set(|state| state.staged = Some(Ok(vec!["src/lib.rs".to_string()])));
}

#[test]
fn advice_after_a_failed_check_leads_the_next_prompt_is_saved_and_counted() {
    let write = machine();
    queue_a_failed_round_then_a_pass(&write, answer(ADVICE_ANSWER));

    let result = write.run(&advised(2)).expect("a result");

    assert_eq!((text(&result, "status"), member(&result, "reason")), ("ok", None));
    let launches = write.process.launches();
    assert_eq!(launches.len(), 3, "the worker, the advisor, the worker");
    // The advisor has no tools, no allowed-tools list, the asked effort and answer length, and a directory that is not the worktree.
    let advisor = &launches[1];
    let at = advisor.args.iter().position(|arg| arg == "--tools").expect("no tools");
    assert_eq!(advisor.args[at + 1], "");
    assert!(!advisor.args.contains(&"--allowedTools".to_string()) && !advisor.args.contains(&"--resume".to_string()));
    assert!(advisor.args.windows(2).any(|pair| pair == ["--model", "claude-sonnet-5-5"]) && advisor.args.windows(2).any(|pair| pair == ["--effort", "low"]), "{advisor:?}");
    assert_eq!(advisor.env.get("CLAUDE_CODE_MAX_OUTPUT_TOKENS").map(String::as_str), Some("600"));
    assert_ne!(advisor.cwd, launches[0].cwd);
    let packet = advisor.stdin.clone().expect("a packet");
    assert!(packet.contains("src/lib.rs:3:5") && packet.contains("make test") && packet.contains("mismatched types") && !packet.contains("Compiling"), "{packet}");
    // The worker's next prompt starts with the advice, then the errors.
    let told = launches[2].stdin.clone().expect("a prompt");
    assert!(told.contains("## Advice for this round") && told.contains("clone it"), "{told}");
    assert!(told.find("clone it").expect("advice") < told.find("error[E0308]").expect("errors"), "{told}");
    // The advice is saved in the run directory and in the result, and its price is the run's.
    // The advisor's own directory is made before its launch, since a sandbox will not mount one that is missing.
    assert!(std::path::Path::new(&format!("{}/model-gateway/runs/{}/advisor-round-1", write.common(), text(&result, "run_id"))).is_dir());
    assert_eq!(run_file(&write, &result, "advice-round-1.md").trim(), "1. In `src/lib.rs` near `fn y`, the borrow of z ends too late; clone it.");
    let advice = advice_of(&result);
    assert_eq!((advice.len(), text(advice[0], "text").contains("clone it"), member(advice[0], "round"), member(advice[0], "cost_usd")), (1, true, Some(&Value::Num(1.0)), Some(&Value::Num(0.1))));
    assert!(text(advice[0], "path").ends_with("advice-round-1.md"));
    assert_eq!(member(&result, "cost_usd"), Some(&Value::Num(0.6)));
    let tokens = member(&result, "tokens").expect("tokens");
    assert_eq!(member(tokens, "output"), Some(&Value::Num(50.0)));
    assert!(events_of(&write, &result).contains(r#""given":true"#));
    assert!(run_file(&write, &result, "input.json").contains("claude-sonnet-5-5"));
}

#[test]
fn an_advisor_is_off_unless_the_run_names_one() {
    let write = machine();
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.queue("sh", exited(101, COMPILE_ERROR, ""));
    write.process.queue("sh", exited(0, "ok\n", ""));

    let result = write.run(&repairing(2)).expect("a result");

    assert!(advisor_launches(&write).is_empty() && !write.process.launches()[1].stdin.clone().expect("a prompt").contains("Advice"));
    assert_eq!(member(member(&result, "repair").expect("repair"), "advice"), None);
}

#[test]
fn the_advisors_packet_holds_only_the_hunks_of_the_files_the_errors_name_and_stays_under_the_cap() {
    let write = machine();
    let big = "+x".repeat(20_000);
    let diff = format!("diff --git a/src/lib.rs b/src/lib.rs\n+fn y() {{}}\ndiff --git a/src/other.rs b/src/other.rs\n+SECRET_OTHER_FILE\ndiff --git a/src/huge.rs b/src/huge.rs\n{big}\n");
    write.git.set(|state| state.diff = Some(Ok(diff)));
    let errors = format!("{COMPILE_ERROR} --> src/huge.rs:1:1\n");
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.queue("claude", answer(ADVICE_ANSWER));
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.queue("sh", exited(101, &errors, ""));
    write.process.queue("sh", exited(0, "ok\n", ""));

    write.run(&advised(1)).expect("a result");

    let packet = advisor_launches(&write)[0].stdin.clone().expect("a packet");
    assert!(packet.contains("+fn y() {}") && packet.contains("src/other.rs | +1 -0") && !packet.contains("SECRET_OTHER_FILE"), "{packet}");
    assert!(packet.len() <= crate::advisor::CONTEXT_MAX_BYTES + 1_500, "the packet and the prompt around it: {}", packet.len());
}

#[test]
fn the_next_advice_is_shown_what_the_advisor_said_before() {
    let write = machine();
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.queue("claude", answer(ADVICE_ANSWER));
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.queue("claude", answer(ADVICE_ANSWER));
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.queue("sh", exited(1, "error: first\n", ""));
    write.process.queue("sh", exited(1, "error: second\n", ""));
    write.process.queue("sh", exited(0, "ok\n", ""));

    let result = write.run(&advised(2)).expect("a result");

    let calls = advisor_launches(&write);
    assert_eq!(calls.len(), 2);
    assert!(!calls[0].stdin.clone().expect("a packet").contains("previous advice"));
    assert!(calls[1].stdin.clone().expect("a packet").contains("previous advice") && calls[1].stdin.clone().expect("a packet").contains("clone it"));
    assert_eq!(advice_of(&result).len(), 2);
    assert!(std::path::Path::new(&format!("{}/model-gateway/runs/{}/advice-round-2.md", write.common(), text(&result, "run_id"))).is_file());
}

#[test]
fn an_advisor_that_fails_leaves_the_plain_repair_prompt_a_warning_and_its_cost() {
    let failures: Vec<(Answer, &str)> = vec![
        (exited(1, "", "boom\n"), "it exited 1: boom"),
        (Ok(ProcessResult { stdout: String::new(), stderr: String::new(), exit_code: 0, timed_out: true }), "it timed out"),
        (answer(r#"{"type":"result","result":"  ","total_cost_usd":0.1}"#), "it answered nothing"),
        (Err("no such program".to_string()), "no such program"),
    ];
    for (advisor, why) in failures {
        let write = machine();
        queue_a_failed_round_then_a_pass(&write, advisor);

        let result = write.run(&advised(2)).expect("a result");

        assert_eq!(text(&result, "status"), "ok", "{why}");
        let told = write.process.launches()[2].stdin.clone().expect("a prompt");
        assert!(!told.contains("Advice for this round") && told.contains("error[E0308]"), "{told}");
        let warnings = format!("{:?}", member(&result, "warnings"));
        assert!(warnings.contains("gave no advice") && warnings.contains("plain repair prompt") && warnings.contains(why), "{warnings}");
        assert_eq!(member(member(&result, "repair").expect("repair"), "advice"), None);
    }
    // What a failed call cost still counts.
    let write = machine();
    queue_a_failed_round_then_a_pass(&write, exited(1, r#"{"type":"result","result":"","total_cost_usd":0.1}"#, "boom\n"));
    let result = write.run(&advised(2)).expect("a result");
    assert_eq!(member(&result, "cost_usd"), Some(&Value::Num(0.6)));
}

#[test]
fn an_advisor_on_an_account_the_machine_does_not_have_is_refused_and_never_moved_to_the_other_account() {
    let write = machine();
    let input = claude_write(r#","repair":{"max_rounds":2},"advisor":{"client":"claude-personal","model":"claude-sonnet-5-5"}"#);

    let error = write.run(&input).expect_err("a refusal");

    assert_eq!(error.code, "unknown-model");
    assert!(write.process.launches().is_empty());
}

#[test]
fn what_the_advisor_costs_is_held_to_the_runs_price() {
    let write = machine();
    queue_a_failed_round_then_a_pass(&write, answer(ADVICE_ANSWER));
    // The first round costs 0.25 and the advice 0.10: the 0.30 the run was given is spent before the second round.
    let result = write.run(&claude_write(&format!(r#","max_price_usd":0.3,"repair":{{"max_rounds":2}}{ADVISOR}"#))).expect("a result");

    assert_eq!((text(&result, "status"), text(&result, "reason")), ("failed", "check-failed"));
    assert_eq!(text(member(&result, "repair").expect("repair"), "stopped"), "price-limit");
    assert_eq!(write.process.launches().len(), 2);
    assert_eq!(advice_of(&result).len(), 1);
    assert_eq!(member(&result, "cost_usd"), Some(&Value::Num(0.35)));
    // The call itself was held to what was left of the price.
    let advisor = &write.process.launches()[1];
    assert!(advisor.args.contains(&"--tools".to_string()));
}

#[test]
fn a_dropped_run_is_resumed_without_asking_the_advisor() {
    let write = machine();
    write.process.queue("claude", exited(2, "{\"type\":\"system\",\"session_id\":\"S1\"}\n", "API Error: 502 Bad Gateway\n"));
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.answer("sh", exited(0, "", ""));

    let result = write.run(&advised(2)).expect("a result");

    assert_eq!(text(&result, "status"), "ok");
    assert!(advisor_launches(&write).is_empty());
}

#[test]
fn a_client_that_starts_a_new_session_gets_the_advice_at_the_top_of_its_prompt() {
    let write = machine();
    let vibe = r#"[{"type":"message","role":"assistant","content":[{"text":"done\nSUMMARY: ok"}]}]"#;
    write.process.queue("vibe", answer(vibe));
    write.process.queue("claude", answer(ADVICE_ANSWER));
    write.process.queue("vibe", answer(vibe));
    write.process.queue("sh", exited(1, "error: the test failed\n", ""));
    write.process.queue("sh", exited(0, "", ""));
    let input = r#"{"workflow":"w","client":"vibe","mode":"write","model":"zai-glm-5-3","prompt":"the task","repo":"/repo","base":"main","check":"make test","escalate":false,"repair":{"max_rounds":1},"advisor":{"client":"claude","model":"claude-sonnet-5-5"}}"#;

    let result = write.run(input).expect("a result");

    assert_eq!(text(&result, "status"), "ok");
    let second = run_file(&write, &result, "prompt-repair-1.md");
    assert!(second.starts_with("## Advice for this round") || second.contains("## Advice for this round"), "{second}");
    assert!(second.find("clone it").expect("advice") < second.find("the task").expect("the task"), "{second}");
}

#[test]
fn a_session_the_client_refuses_still_gets_the_advice_in_the_new_session() {
    let write = machine();
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.queue("claude", answer(ADVICE_ANSWER));
    write.process.queue("claude", exited(1, "", "No conversation found with session ID: S1\n"));
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.queue("sh", exited(1, "error: broken\n", ""));
    write.process.queue("sh", exited(0, "", ""));

    let result = write.run(&advised(1)).expect("a result");

    assert_eq!(text(&result, "status"), "ok");
    let launches = write.process.launches();
    assert_eq!(launches.len(), 4);
    let told = launches[3].stdin.clone().expect("a prompt");
    assert!(told.contains("Advice for this round") && told.contains("clone it") && told.contains("+the line the first session wrote"), "{told}");
}

#[test]
fn a_check_that_fails_the_same_way_twice_ends_the_loop_as_no_progress() {
    let write = machine();
    write.process.answer("claude", answer(CLAUDE_SESSION_ANSWER));
    // The same errors, with the timings a runner prints and the colour it adds, are the same errors.
    write.process.queue("sh", exited(1, "error: still broken (took 0.31s)\nerror: also this\n", ""));
    write.process.queue("sh", exited(1, "error: also this\n\u{1b}[31merror: still broken (took 12ms)\u{1b}[0m\n", ""));

    let result = write.run(&repairing(4)).expect("a result");

    assert_eq!((text(&result, "status"), text(&result, "reason")), ("failed", "check-failed"));
    assert_eq!(text(member(&result, "repair").expect("repair"), "stopped"), "no-progress");
    assert_eq!(write.process.launches().len(), 2);
    assert_eq!(rounds(&result).len(), 2);
}

#[test]
fn a_failure_that_changes_between_rounds_is_not_no_progress_and_a_dropped_round_forgets_the_last_one() {
    let write = machine();
    write.process.queue("claude", exited(0, &format!("{CLAUDE_SESSION_ANSWER}\n"), ""));
    write.process.answer("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.queue("sh", exited(1, "error: one\n", ""));
    write.process.queue("sh", exited(1, "error: two\n", ""));
    write.process.queue("sh", exited(1, "error: two\n", ""));

    let result = write.run(&repairing(2)).expect("a result");

    // Round 1 failed differently from round 0, so round 2 was run; it failed as round 1 did, but the limit ended it first.
    assert_eq!(text(member(&result, "repair").expect("repair"), "stopped"), "max-rounds");
    assert_eq!(write.process.launches().len(), 3);
}

#[test]
fn an_advisor_the_data_policy_does_not_permit_refuses_the_run_before_anything_starts() {
    let write = machine();
    // The repository lets only the OpenAI family read its code: the worker may, the Claude advisor may not.
    write.machine.write_at(
        &crate::locations::allowlist_path(&write.machine.runtime.env).expect("allowlist path"),
        r#"{"version":1,"repositories":{"github.com/acme/x":{"code":true,"families":["openai"],"history":true,"updated_at":"2026-11-04T00:00:00.000Z"}}}"#,
    );
    write.process.answer("codex", answer(CODEX_ANSWER));
    let input = codex_write(r#","repair":{"max_rounds":1},"advisor":{"client":"claude","model":"claude-sonnet-5-5"}"#);

    let error = write.run(&input).expect_err("a refusal");

    assert_eq!(error.code, "policy-refused");
    assert!(write.process.launches().is_empty());
}

#[test]
fn an_advisor_whose_model_or_effort_the_catalogue_refuses_refuses_the_run_before_anything_starts() {
    let write = machine();
    let unknown = claude_write(r#","repair":{"max_rounds":1},"advisor":{"client":"claude","model":"claude-nope-1"}"#);
    assert!(write.run(&unknown).is_err());
    let effort = claude_write(r#","repair":{"max_rounds":1},"advisor":{"client":"claude","model":"claude-sonnet-5-5","effort":"bogus"}"#);
    assert_eq!(write.run(&effort).expect_err("a refusal").code, "effort-refused");
    assert!(write.process.launches().is_empty());
}

#[test]
fn a_ladder_step_that_fails_its_gates_is_read_by_the_advisor_before_the_next_step() {
    let write = machine();
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.queue("claude", answer(ADVICE_ANSWER));
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.queue("sh", exited(101, COMPILE_ERROR, ""));
    write.process.queue("sh", exited(0, "ok\n", ""));
    write.git.set(|state| state.staged = Some(Ok(vec!["src/lib.rs".to_string()])));
    let input = laddered(CLAUDE_STEPS, "").replacen(r#""mode":"write""#, &format!(r#""mode":"write"{ADVISOR}"#), 1);

    let result = write.run(&input).expect("a result");

    assert_eq!(statuses(&result), ["failed", "passed", "skipped"]);
    let launches = write.process.launches();
    assert_eq!(launches.len(), 3, "step one, the advisor, step two");
    assert!(launches[1].args.contains(&"--tools".to_string()));
    let told = launches[2].stdin.clone().expect("a prompt");
    assert!(told.contains("## Advice for this round") && told.contains("clone it"), "{told}");
    assert!(told.find("clone it").expect("advice") < told.find("error[E0308]").expect("errors"), "{told}");
    let steps = steps_of(&result);
    assert!(text(member(steps[0], "advice").expect("advice"), "text").contains("clone it"));
    assert_eq!(member(steps[1], "advice"), None);
    // The advice is the run's cost: two steps at 0.25 and one call at 0.10.
    assert_eq!(member(&result, "cost_usd"), Some(&Value::Num(0.6)));
}

#[test]
fn a_ladder_whose_advisor_fails_goes_on_with_the_plain_prompt_and_says_so() {
    let write = machine();
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.queue("claude", exited(1, "", "boom\n"));
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.queue("sh", exited(101, COMPILE_ERROR, ""));
    write.process.queue("sh", exited(0, "ok\n", ""));
    let result = write.run(&laddered(CLAUDE_STEPS, "").replacen(r#""mode":"write""#, &format!(r#""mode":"write"{ADVISOR}"#), 1)).expect("a result");

    assert_eq!(statuses(&result), ["failed", "passed", "skipped"]);
    assert!(!write.process.launches()[2].stdin.clone().expect("a prompt").contains("Advice for this round"));
    assert!(format!("{:?}", member(&result, "warnings")).contains("gave no advice"));
    assert_eq!(member(steps_of(&result)[0], "advice"), None);
}

#[test]
fn a_ladder_with_no_step_left_after_the_failure_does_not_ask_the_advisor() {
    let write = machine();
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.queue("sh", exited(101, COMPILE_ERROR, ""));
    let result = write.run(&laddered(r#"["claude:claude-haiku-5"]"#, "").replacen(r#""mode":"write""#, &format!(r#""mode":"write"{ADVISOR}"#), 1)).expect("a result");

    assert_eq!(statuses(&result), ["failed"]);
    assert_eq!(write.process.launches().len(), 1);
}

#[test]
fn an_advisor_whose_diff_cannot_be_read_is_shown_none_and_still_advises() {
    let write = machine();
    queue_a_failed_round_then_a_pass(&write, answer(ADVICE_ANSWER));
    write.git.set(|state| state.diff = Some(Err("no diff".to_string())));

    write.run(&advised(2)).expect("a result");

    let packet = advisor_launches(&write)[0].stdin.clone().expect("a packet");
    assert!(packet.contains("0 file(s) changed") && packet.contains("mismatched types"), "{packet}");
}

#[test]
fn a_run_on_a_sandbox_backend_checks_the_advisors_image_for_its_effort_before_anything_starts() {
    let mut write = machine();
    write.machine.runtime.env.insert("AGENT_KIT_SANDBOX".to_string(), "sbx-dry-run".to_string());

    let error = write.run(&advised(1)).expect_err("a refusal");

    assert!(error.message.contains("dry run"), "{error:?}");
    assert!(write.process.launches().is_empty());
}

// A repair round has a run home of its own (#1092): a home an earlier launch left behind never blocks the next one.

/// The real files, except that a home the launch made cannot be removed (it stays, as on the machine whose `rm`
/// answered EACCES), and that a path of the tests' choosing is said to be there already.
struct StuckHomes {
    inner: SystemFiles,
    /// A path that is removed from nobody: the one the launches made first.
    stuck: &'static str,
    /// A path that looks occupied, whatever is there.
    occupied: &'static str,
}

impl Files for StuckHomes {
    fn read_text(&self, path: &str) -> Result<String, FsError> {
        self.inner.read_text(path)
    }
    fn write_atomic(&self, path: &str, content: &str) -> Result<(), FsError> {
        self.inner.write_atomic(path, content)
    }
    fn mkdir_all(&self, path: &str) -> Result<(), FsError> {
        self.inner.mkdir_all(path)
    }
    fn create_exclusive(&self, path: &str) -> Result<bool, FsError> {
        self.inner.create_exclusive(path)
    }
    fn remove_file(&self, path: &str) -> Result<(), FsError> {
        self.inner.remove_file(path)
    }
    fn modified_ms(&self, path: &str) -> Option<i64> {
        self.inner.modified_ms(path)
    }
    fn exists(&self, path: &str) -> Result<bool, FsError> {
        if !self.occupied.is_empty() && path.ends_with(self.occupied) {
            return Ok(true);
        }
        self.inner.exists(path)
    }
    fn append(&self, path: &str, content: &str) -> Result<(), FsError> {
        self.inner.append(path, content)
    }
    fn stamp(&self, path: &str) -> Option<FileStamp> {
        self.inner.stamp(path)
    }
    fn write_private(&self, path: &str, content: &str) -> Result<(), FsError> {
        self.inner.write_private(path, content)
    }
    fn write_text(&self, path: &str, content: &str) -> Result<(), FsError> {
        self.inner.write_text(path, content)
    }
    fn temp_dir(&self, parent: &str, prefix: &str) -> Result<String, FsError> {
        self.inner.temp_dir(parent, prefix)
    }
    fn remove(&self, path: &str) -> Result<(), FsError> {
        if !self.stuck.is_empty() && path.ends_with(self.stuck) {
            return Err(FsError { code: "EACCES".to_string(), message: format!("EACCES: permission denied, rm '{path}'") });
        }
        self.inner.remove(path)
    }
    fn copy_tree_confined(&self, from: &str, from_root: &str, to: &str, to_root: &str) -> Result<(), FsError> {
        self.inner.copy_tree_confined(from, from_root, to, to_root)
    }
    fn list_dir(&self, path: &str) -> Result<Vec<String>, FsError> {
        self.inner.list_dir(path)
    }
    fn kind(&self, path: &str) -> Result<crate::ports::FileKind, FsError> {
        self.inner.kind(path)
    }
    fn real_path(&self, path: &str) -> Result<String, FsError> {
        self.inner.real_path(path)
    }
    fn read_prefix(&self, path: &str, max_bytes: u64) -> Result<(String, bool), FsError> {
        self.inner.read_prefix(path, max_bytes)
    }
}

fn homes(write: &mut WriteMachine, stuck: &'static str, occupied: &'static str) {
    let root = write.machine.sandbox.text();
    write.machine.runtime.files = Box::new(StuckHomes { inner: SystemFiles { cwd: root }, stuck, occupied });
}

/// The run homes a launch was pointed at, by the numbers of their names (`client-home` is 0).
fn home_of_launch(launch: &ProcessCommand) -> Vec<String> {
    // A keyed client (OpenCode on a LiteLLM route) is given its home's variables as `env NAME=value` arguments.
    let mut found: Vec<String> = launch.env.values().chain(launch.args.iter()).filter_map(|value| value.find("/client-home").map(|at| value[at + 1..].split('/').next().unwrap_or_default().to_string())).collect();
    found.dedup();
    found
}

const OPENCODE_SESSION_ANSWER: &str = concat!(
    r#"{"type":"step_start","sessionID":"ses_1","part":{}}"#,
    "\n",
    r#"{"part":{"text":"done\nSUMMARY: fine"},"type":"text"}"#
);
const OPENCODE_ANSWER: &str = r#"{"part":{"text":"done\nSUMMARY: fine"},"type":"text"}"#;
const VIBE_ANSWER: &str = r#"[{"type":"message","role":"assistant","content":[{"text":"done\nSUMMARY: fine"}]}]"#;

/// Each client, the program the fake answers for it, its run's input, and what it prints with and without a session.
fn repair_clients(write: &WriteMachine) -> Vec<(&'static str, String, &'static str, &'static str)> {
    write.machine.write_override(r#"{"clients":{"claude-personal":{"binary":"claude","cost_class":"subsidised","model_source":"declared"}},"models":[{"client":"claude-personal","family":"anthropic","model":"claude-sonnet-5-5","notes":"n","tier":"hard"},{"client":"opencode","family":"moonshot","model":"litellm-opencode-go/kimi-k2","notes":"n","tier":"hard","prices":{"input":1,"cached_input":0.1,"output":3}}]}"#);
    let home = format!("{}/home/.claude-personal", write.machine.sandbox.text());
    std::fs::create_dir_all(&home).expect("the personal profile");
    std::fs::write(format!("{home}/.credentials.json"), r#"{"claudeAiOauth":{"accessToken":"personal-token-for-the-test"}}"#).expect("its login");
    // OpenCode runs on a LiteLLM route, which the owner's own OpenCode config declares.
    let route = r#"{"npm":"@ai-sdk/openai-compatible","options":{"baseURL":"https://litellm.example/v1"},"models":{}}"#;
    write.machine.write_at(&format!("{}/home/.config/opencode/opencode.json", write.machine.sandbox.text()), &format!(r#"{{"provider":{{"litellm-opencode-go":{route}}}}}"#));
    let personal = claude_write(r#","repair":{"max_rounds":1}"#).replace(r#""client":"claude""#, r#""client":"claude-personal""#);
    let opencode = r#"{"workflow":"w","client":"opencode","mode":"write","model":"litellm-opencode-go/kimi-k2","prompt":"p","repo":"/repo","base":"main","check":"make test","escalate":false,"repair":{"max_rounds":1}}"#;
    let vibe = r#"{"workflow":"w","client":"vibe","mode":"write","model":"zai-glm-5-3","prompt":"p","repo":"/repo","base":"main","check":"make test","escalate":false,"repair":{"max_rounds":1}}"#;
    vec![
        ("claude", repairing(1), CLAUDE_SESSION_ANSWER, CLAUDE_ANSWER),
        ("claude", personal, CLAUDE_SESSION_ANSWER, CLAUDE_ANSWER),
        ("codex", codex_write(r#","repair":{"max_rounds":1}"#), CODEX_SESSION_ANSWER, CODEX_ANSWER),
        ("/bin/sh", opencode.to_string(), OPENCODE_SESSION_ANSWER, OPENCODE_ANSWER),
        ("vibe", vibe.to_string(), VIBE_ANSWER, VIBE_ANSWER),
    ]
}

#[test]
fn a_repair_round_launches_in_a_home_of_its_own_for_every_client_when_the_last_home_could_not_be_removed() {
    let count = repair_clients(&machine()).len();
    for at in 0..count {
        for session in [true, false] {
            let mut write = machine();
            let (program, input, with_session, without_session) = repair_clients(&write).swap_remove(at);
            let said = if session { with_session } else { without_session };
            write.process.queue(program, answer(said));
            write.process.queue(program, answer(said));
            write.process.queue("sh", exited(1, "error: broken\n", ""));
            write.process.queue("sh", exited(0, "ok\n", ""));
            write.machine.write_grants(&[grant(5.0, 600.0)]);
            homes(&mut write, "/client-home", "");

            let result = write.run(&input).expect("a result");

            let label = format!("{program} {input} session={session}: {}", crate::json::compact(&result));
            assert_eq!((text(&result, "status"), member(&result, "reason")), ("ok", None), "{label}");
            let launches = write.process.launches();
            assert_eq!(launches.len(), 2, "{label}");
            // The round after a failed check resumes a client that can, and starts a new session otherwise.
            let resumes = session && program != "vibe";
            let list = rounds(&result);
            assert_eq!(text(list[1], "via"), if resumes { "resumed" } else { "new-session" }, "{label}");
            // Each launch had a home of its own, and the one that stayed is the first launch's.
            assert_eq!(home_of_launch(&launches[0]), ["client-home"], "{label}");
            assert_eq!(home_of_launch(&launches[1]), ["client-home-1"], "{label}");
            let runs = format!("{}/model-gateway/runs/{}", write.common(), text(&result, "run_id"));
            assert!(std::path::Path::new(&format!("{runs}/client-home")).exists(), "{label}");
            assert!(!std::path::Path::new(&format!("{runs}/client-home-1")).exists(), "{label}");
            let warnings = format!("{:?}", member(&result, "warnings"));
            assert!(warnings.contains("client-home was not removed"), "{label}");
        }
    }
}

#[test]
fn a_launch_the_gateway_cannot_make_in_a_repair_round_is_its_own_error_and_no_other_model_is_tried() {
    let mut write = machine();
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.queue("sh", exited(1, "error: broken\n", ""));
    write.process.queue("sh", exited(0, "ok\n", ""));
    homes(&mut write, "", "/client-home-1");
    // The run escalates: a failed launch of a model would send it on to another, and mark the model.
    let input = claude_write(r#","repair":{"max_rounds":1}"#).replace(r#","escalate":false"#, "");

    let result = write.run(&input).expect("a result");

    assert_eq!((text(&result, "status"), text(&result, "reason")), ("failed", "gateway-error"), "{}", crate::json::compact(&result));
    let failure = member(&result, "failure").expect("a failure");
    assert_eq!(text(failure, "kind"), "gateway-error");
    assert!(text(failure, "reason").contains("already exists"), "{}", text(failure, "reason"));
    assert_eq!(member(&result, "exit_code"), Some(&Value::Null));
    // Only the first round started a client, and nothing was retried on this model or another.
    assert_eq!(write.process.launches().len(), 1);
    assert!(!write.machine.ledger_text().contains("launch-failed"), "{}", write.machine.ledger_text());
    assert!(write.machine.ledger_text().contains(r#""reason":"gateway-error""#), "{}", write.machine.ledger_text());
    assert_eq!(write.machine.ledger_text().lines().count(), 1);
    assert!(crate::escalation::is_refusal(Some("gateway-error")) && !crate::escalation::is_cannot_start(Some("gateway-error")));
    assert_eq!(rounds(&result).len(), 2);
    assert_eq!(text(rounds(&result)[1], "delegate_reason"), "gateway-error");
}

#[test]
fn a_ladder_step_has_a_run_and_a_home_of_its_own_so_a_home_that_stayed_never_blocks_the_next_step() {
    let mut write = machine();
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.queue("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.queue("sh", exited(1, "error: broken\n", ""));
    write.process.queue("sh", exited(0, "ok\n", ""));
    homes(&mut write, "/client-home", "");

    let result = write.run(&laddered(r#"["claude:claude-haiku-5","claude:claude-sonnet-5-5"]"#, "")).expect("a result");

    assert_eq!((text(&result, "status"), member(&result, "reason")), ("ok", None), "{}", crate::json::compact(&result));
    let launches = write.process.launches();
    assert_eq!(launches.len(), 2);
    let (first, second) = (&home_of_launch(&launches[0])[0], &home_of_launch(&launches[1])[0]);
    assert_eq!((first.as_str(), second.as_str()), ("client-home", "client-home"));
    let runs = format!("{}/model-gateway/runs", write.common());
    let homes_left = std::fs::read_dir(&runs).expect("the runs").filter(|run| run.as_ref().expect("a run").path().join("client-home").exists()).count();
    assert_eq!(homes_left, 2);
}

#[test]
fn a_ladder_step_with_a_staged_check_and_rounds_is_advised_with_the_stage_the_price_left_and_its_next_round() {
    let write = machine();
    // Step one has two rounds: the first round's advice is for round 1, and the step's own failure is advised for round 2.
    for said in [CLAUDE_SESSION_ANSWER, ADVICE_ANSWER, CLAUDE_SESSION_ANSWER, ADVICE_ANSWER, CLAUDE_SESSION_ANSWER] {
        write.process.queue("claude", answer(said));
    }
    write.process.queue("sh", exited(101, "error[E0308]: first\n", ""));
    write.process.queue("sh", exited(101, "error[E0308]: second\n", ""));
    write.process.queue("sh", exited(0, "ok\n", ""));
    write.process.queue("sh", exited(0, "ok\n", ""));
    let input = laddered(CLAUDE_STEPS, "")
        .replace(r#""check":"make test""#, r#""check":[{"name":"compile","command":"cargo check"},{"name":"test","command":"cargo test"}]"#)
        .replacen(r#""mode":"write""#, &format!(r#""mode":"write","max_price_usd":5{ADVISOR},"repair":{{"max_rounds":1}}"#), 1);

    let result = write.run(&input).expect("a result");

    assert_eq!(statuses(&result), ["failed", "passed", "skipped"], "{result:?}");
    let advice = member(steps_of(&result)[0], "advice").expect("advice");
    assert_eq!(member(advice, "round"), Some(&Value::Num(2.0)));
    let packet = advisor_launches(&write).last().expect("an advisor call").stdin.clone().expect("a packet");
    assert!(packet.contains("stage `compile`") && packet.contains("cargo check"), "{packet}");
}

#[test]
fn a_change_that_misses_a_document_the_brief_names_fails_the_run_before_its_check() {
    let write = machine();
    write.process.answer("claude", answer(CLAUDE_ANSWER));
    write.process.answer("sh", exited(0, "all good\n", ""));
    write.git.set(|state| state.staged = Some(Ok(vec!["src/lib.rs".to_string()])));

    let result = write.run(&claude_write(r#","expect":{"changed":["src/*.rs","docs/*.md"]}"#)).expect("a result");

    // The check would pass on a change the caller already knows is not the one it asked for, so none is run.
    assert_eq!((text(&result, "status"), text(&result, "reason")), ("failed", "brief-unmet"));
    let unmet = text(&result, "brief_unmet");
    assert!(unmet.contains("`docs/*.md`") && !unmet.contains("`src/*.rs`"), "{unmet}");
    assert_eq!(member(&result, "check"), None);
    assert_eq!(member(&result, "worktree_error"), None);
    assert_eq!(staged(&result), vec!["src/lib.rs".to_string()]);
    assert_eq!(write.process.checks_run(), Vec::<String>::new());
}

#[test]
fn a_change_that_adds_a_path_the_brief_forbids_fails_the_run_and_names_it() {
    let write = machine();
    write.process.answer("claude", answer(CLAUDE_ANSWER));
    write.process.answer("sh", exited(0, "", ""));
    write.git.set(|state| {
        state.staged = Some(Ok(vec!["src/lib.rs".to_string(), "scripts/tool.py".to_string()]));
        state.added = Some(Ok(vec!["scripts/tool.py".to_string()]));
    });

    let result = write.run(&claude_write(r#","expect":{"not_added":["**/*.py"]}"#)).expect("a result");

    assert_eq!((text(&result, "status"), text(&result, "reason")), ("failed", "brief-unmet"));
    let unmet = text(&result, "brief_unmet");
    assert!(unmet.contains("`scripts/tool.py`") && unmet.contains("`**/*.py`"), "{unmet}");
    assert!(write.git.calls().iter().any(|call| call.starts_with("added ")), "{:?}", write.git.calls());
    assert_eq!(write.process.checks_run(), Vec::<String>::new());
}

#[test]
fn a_change_that_touches_what_the_brief_names_and_adds_nothing_forbidden_runs_its_check() {
    let write = machine();
    write.process.answer("claude", answer(CLAUDE_ANSWER));
    write.process.answer("sh", exited(0, "all good\n", ""));
    // A file a `not_added` glob would catch is only forbidden as an addition: this change only modifies it.
    write.git.set(|state| {
        state.staged = Some(Ok(vec!["docs/writing-runs.md".to_string(), "scripts/tool.py".to_string()]));
        state.added = Some(Ok(Vec::new()));
    });

    let result = write.run(&claude_write(r#","expect":{"changed":["docs/*.md"],"not_added":["**/*.py"]}"#)).expect("a result");

    assert_eq!((text(&result, "status"), member(&result, "reason")), ("ok", None));
    assert_eq!(member(&result, "brief_unmet"), None);
    assert_eq!(write.process.checks_run(), vec!["make test".to_string()]);
}

#[test]
fn a_git_that_cannot_list_what_the_change_adds_fails_the_run_as_a_listing_it_could_not_take() {
    let write = machine();
    write.process.answer("claude", answer(CLAUDE_ANSWER));
    write.process.answer("sh", exited(0, "", ""));
    write.git.set(|state| state.added = Some(Err("fatal: bad object main".to_string())));

    let result = write.run(&claude_write(r#","expect":{"not_added":["**/*.py"]}"#)).expect("a result");

    assert_eq!((text(&result, "status"), text(&result, "reason")), ("failed", "stage-list-failed"));
    assert_eq!(text(&result, "worktree_error"), "fatal: bad object main");
    assert_eq!(member(&result, "brief_unmet"), None);
    assert_eq!(member(&result, "check"), None);
}

#[test]
fn a_round_after_a_change_that_misses_the_brief_carries_its_message_and_the_check_runs_once_it_is_met() {
    let write = machine();
    write.process.answer("claude", answer(CLAUDE_SESSION_ANSWER));
    write.process.answer_check("make test", exited(0, "ok\n", ""));
    write.git.set(|state| state.staged = Some(Ok(vec!["src/lib.rs".to_string()])));
    // The resumed round writes the documentation the brief asks for as well.
    let git = write.git.clone();
    let launches = Arc::new(AtomicI64::new(0));
    write.process.delegate_does(move |_| {
        if launches.fetch_add(1, Ordering::SeqCst) > 0 {
            git.set(|state| state.staged = Some(Ok(vec!["docs/writing-runs.md".to_string(), "src/lib.rs".to_string()])));
        }
    });

    let result = write.run(&claude_write(r#","repair":{"max_rounds":1},"expect":{"changed":["docs/*.md"]}"#)).expect("a result");

    assert_eq!((text(&result, "status"), member(&result, "reason")), ("ok", None));
    let launches = write.process.launches();
    assert_eq!(launches.len(), 2);
    let told = launches[1].stdin.clone().expect("a prompt");
    assert!(told.contains("does not meet the brief") && told.contains("`docs/*.md`") && told.contains("src/lib.rs"), "{told}");
    let list = rounds(&result);
    assert_eq!((text(list[1], "reason"), text(list[1], "via")), ("brief-unmet", "resumed"));
    assert_eq!(write.process.checks_run(), vec!["make test".to_string()]);
    assert!(events_of(&write, &result).contains(r#""reason":"brief-unmet""#));
}

#[test]
fn two_rounds_that_miss_the_brief_the_same_way_end_the_loop_as_no_progress() {
    let write = machine();
    write.process.answer("claude", answer(CLAUDE_SESSION_ANSWER));
    write.git.set(|state| state.staged = Some(Ok(vec!["src/lib.rs".to_string()])));

    let result = write.run(&claude_write(r#","repair":{"max_rounds":4},"expect":{"changed":["docs/*.md"]}"#)).expect("a result");

    assert_eq!((text(&result, "status"), text(&result, "reason")), ("failed", "brief-unmet"));
    assert_eq!(text(member(&result, "repair").expect("repair"), "stopped"), "no-progress");
    assert_eq!(write.process.launches().len(), 2);
    assert_eq!(rounds(&result).len(), 2);
}
