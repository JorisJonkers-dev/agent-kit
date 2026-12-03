//! The interactive launcher: the arguments it takes, the workspace it starts in, the sandbox it makes or reuses, the
//! seed it hands over, and the refusals that come before any of that.

use super::sandbox::{answer, healthy, Fixed};
use crate::git_remote::{identify_repository, RepositoryIdentity};
use crate::network::Reach;
use crate::ports::{Git, GitRemote, LockTimings, Process, ProcessCommand, ProcessResult, Runtime};
use crate::sandbox::SANDBOX_VARIABLE;
use crate::shell::{parse, sandbox_name, seed_dir, workspace, run, Seed, ShellArgs, ShellClient, NO_TERMINAL, SANDBOX_HOME, USAGE};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

const HOME: &str = "/home/me";
/// The state directory `XDG_STATE_HOME` names.
const STATE: &str = "/state/agent-kit/model-gateway";
/// The workspace every test stands in.
const WS: &str = "/work/app";
const DIGEST: &str = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn strings(words: &[&str]) -> Vec<String> {
    words.iter().map(|word| (*word).to_string()).collect()
}

fn image(repo: &str) -> String {
    format!("docker.io/sbx/{repo}@{DIGEST}")
}

fn env() -> HashMap<String, String> {
    HashMap::from([
        ("HOME".to_string(), HOME.to_string()),
        ("XDG_STATE_HOME".to_string(), "/state".to_string()),
        ("USER".to_string(), "me".to_string()),
        (SANDBOX_VARIABLE.to_string(), "sbx".to_string()),
    ])
}

/// A process that records every call, answers through one closure, and attaches on `attach` alone.
/// How the fake answers one call: the program and its arguments, to a result or a failure to start.
type Answer = Arc<dyn Fn(&str, &[&str]) -> Result<ProcessResult, String> + Send + Sync>;

#[derive(Clone)]
struct Fake {
    calls: Arc<Mutex<Vec<String>>>,
    stdins: Arc<Mutex<Vec<String>>>,
    attached: Arc<Mutex<Vec<String>>>,
    exit: Arc<Mutex<Result<i32, String>>>,
    answer: Answer,
}

impl Fake {
    fn new(answer: impl Fn(&str, &[&str]) -> Result<ProcessResult, String> + Send + Sync + 'static) -> Fake {
        Fake { calls: Arc::default(), stdins: Arc::default(), attached: Arc::default(), exit: Arc::new(Mutex::new(Ok(0))), answer: Arc::new(answer) }
    }

    /// The client's session exits with `code`.
    fn exiting(self, code: i32) -> Fake {
        *self.exit.lock().expect("the exit") = Ok(code);
        self
    }

    /// The client's session cannot be attached at all.
    fn refusing_to_attach(self, reason: &str) -> Fake {
        *self.exit.lock().expect("the exit") = Err(reason.to_string());
        self
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().expect("calls").clone()
    }

    fn stdins(&self) -> Vec<String> {
        self.stdins.lock().expect("stdins").clone()
    }

    fn attached(&self) -> Vec<String> {
        self.attached.lock().expect("attached").clone()
    }

    fn call_with(&self, start: &str) -> String {
        let calls = self.calls();
        calls.iter().find(|call| call.starts_with(start)).unwrap_or_else(|| panic!("no {start} call in {calls:?}")).clone()
    }
}

impl Process for Fake {
    fn resolve(&self, _binary: &str) -> Option<String> {
        None
    }

    fn exec(&self, command: &str, args: &[&str], _timeout_ms: Option<u64>) -> Result<ProcessResult, String> {
        self.calls.lock().expect("calls").push(format!("{command} {}", args.join(" ")));
        (*self.answer)(command, args)
    }

    fn run(&self, command: &ProcessCommand) -> Result<ProcessResult, String> {
        let args: Vec<&str> = command.args.iter().map(String::as_str).collect();
        self.calls.lock().expect("calls").push(format!("{} {}", command.command, args.join(" ")));
        self.stdins.lock().expect("stdins").push(command.stdin.clone().unwrap_or_default());
        (*self.answer)(&command.command, &args)
    }

    fn attach(&self, command: &ProcessCommand) -> Result<i32, String> {
        let args: Vec<&str> = command.args.iter().map(String::as_str).collect();
        self.attached.lock().expect("attached").push(format!("{} {}", command.command, args.join(" ")));
        self.exit.lock().expect("the exit").clone()
    }
}

/// A git that knows one repository, or none, and can fail at each question.
struct FakeGit {
    root: Result<Option<String>, String>,
    remotes: Result<Vec<GitRemote>, String>,
    git_dir: Result<String, String>,
    common_dir: Result<String, String>,
}

impl FakeGit {
    /// A repository rooted at `root`, its own git directory under it, with `remotes`.
    fn at(root: &str, remotes: &[(&str, &str)]) -> FakeGit {
        let git = format!("{root}/.git");
        FakeGit {
            root: Ok(Some(root.to_string())),
            remotes: Ok(remotes.iter().map(|(name, url)| GitRemote { name: (*name).to_string(), url: (*url).to_string() }).collect()),
            git_dir: Ok(git.clone()),
            common_dir: Ok(git),
        }
    }

    /// A path in no repository.
    fn none() -> FakeGit {
        FakeGit { root: Ok(None), remotes: Ok(Vec::new()), git_dir: Err("not a repository".to_string()), common_dir: Err("not a repository".to_string()) }
    }
}

impl Git for FakeGit {
    fn root(&self, _path: &str) -> Result<Option<String>, String> {
        self.root.clone()
    }
    fn remotes(&self, _path: &str) -> Result<Vec<GitRemote>, String> {
        self.remotes.clone()
    }
    fn git_dir(&self, _path: &str) -> Result<String, String> {
        self.git_dir.clone()
    }
    fn common_dir(&self, _path: &str) -> Result<String, String> {
        self.common_dir.clone()
    }
    fn remove_worktree(&self, _repo: &str, _path: &str) -> Result<(), String> {
        unreachable!("the shell removes no worktree")
    }
    fn delete_branch(&self, _repo: &str, _branch: &str) -> Result<(), String> {
        unreachable!("the shell deletes no branch")
    }
    fn add_worktree(&self, _repo: &str, _path: &str) -> Result<(), String> {
        unreachable!("the shell adds no worktree")
    }
    fn create_worktree(&self, _repo: &str, _path: &str, _branch: &str, _base: &str) -> Result<(), String> {
        unreachable!("the shell creates no worktree")
    }
    fn stage_all(&self, _path: &str) -> Result<(), String> {
        unreachable!("the shell stages nothing")
    }

    fn added_files(&self, _path: &str, _base: &str) -> Result<Vec<String>, String> {
        unreachable!("the test adds no file")
    }

    fn staged_files(&self, _path: &str, _base: Option<&str>) -> Result<Vec<String>, String> {
        unreachable!("the shell lists nothing")
    }
    fn staged_diff(&self, _path: &str, _base: &str) -> Result<String, String> {
        unreachable!("the shell prints no diff")
    }
    fn list_worktrees(&self, _repo: &str) -> Result<Vec<String>, String> {
        unreachable!("the shell lists no worktree")
    }
    fn status(&self, _path: &str) -> Result<String, String> {
        unreachable!("the shell reads no status")
    }
}

/// A machine the session runs on: the process and files the caller keeps, and the environment it reads.
fn runtime(env: HashMap<String, String>, fake: &Fake, disk: &super::sandbox::Disk) -> Runtime {
    runtime_with(env, fake, disk, FakeGit::none())
}

fn runtime_with(env: HashMap<String, String>, fake: &Fake, disk: &super::sandbox::Disk, git: FakeGit) -> Runtime {
    Runtime {
        clock: Box::new(Fixed),
        files: Box::new(disk.clone()),
        lock: LockTimings::default(),
        process: Box::new(fake.clone()),
        git: Box::new(git),
        env,
        defaults: String::new(),
        defaults_path: "defaults.json".to_string(),
        routing: crate::SHIPPED_ROUTING.to_string(),
    }
}

/// A file system whose command line stands in the workspace, which the workspace is when none is named.
fn at_work() -> super::sandbox::Disk {
    super::sandbox::Disk { cwd: Some(WS.to_string()), dirs: vec![WS.to_string()], ..super::sandbox::Disk::default() }
}

/// One line of a session, run on a terminal: its status, and what it said on stderr.
fn shell(words: &[&str], runtime: &Runtime) -> (i32, String) {
    let mut err: Vec<u8> = Vec::new();
    let code = run(&strings(words), runtime, true, &mut err);
    (code, String::from_utf8(err).expect("text"))
}

/// The path of a session's env file, which only its own process names.
fn env_file(name: &str) -> String {
    format!("{STATE}/shell/{name}/env-{}", std::process::id())
}

/// Every `sbx` call succeeds, and the client prints `ok`: the answers a session needs when nothing is wrong.
fn all_well(_command: &str, args: &[&str]) -> Result<ProcessResult, String> {
    healthy(args)
}

/// `security` answers the work account's login; every other program succeeds.
fn with_work_login(command: &str, args: &[&str]) -> Result<ProcessResult, String> {
    if command == "/usr/bin/security" && args.first() == Some(&"find-generic-password") {
        return answer(r#"{"claudeAiOauth":{"accessToken":"work-secret"}}"#, "", 0);
    }
    healthy(args)
}

#[test]
fn a_sandbox_is_named_for_its_family_and_the_workspaces_real_path() {
    let hash = &crate::sha256::sha256_hex(WS.as_bytes())[..12];
    assert_eq!(sandbox_name(ShellClient::Claude, WS), format!("ak-claude-{hash}"));
    assert_eq!(sandbox_name(ShellClient::ClaudePersonal, WS), format!("ak-claude-personal-{hash}"));
    assert_eq!(sandbox_name(ShellClient::Codex, WS), format!("ak-codex-{hash}"));
    // The Vibe pair shares one sandbox, so one Vibe home.
    assert_eq!(sandbox_name(ShellClient::Vibe, WS), sandbox_name(ShellClient::VibeStudy, WS));
    assert!(sandbox_name(ShellClient::VibeStudy, WS).starts_with("ak-vibe-"));
    // One workspace keeps its name; another gets another; and no orphan pruning touches either.
    assert_ne!(sandbox_name(ShellClient::Claude, WS), sandbox_name(ShellClient::Claude, "/work/other"));
    assert!(!sandbox_name(ShellClient::Claude, WS).starts_with("mg-"));
    assert_eq!(seed_dir(STATE, "ak-claude-1"), format!("{STATE}/shell/ak-claude-1/seed"));
}

#[test]
fn the_arguments_split_our_flags_the_workspace_and_the_clients_own_words() {
    let is_dir = |path: &str| path == WS;
    let defaults = parse(&strings(&["claude"]), &is_dir).expect("a client on its own");
    assert_eq!(defaults, ShellArgs { client: ShellClient::Claude, new: false, reach: Reach::Packages, allow: Vec::new(), path: None, passthrough: Vec::new() });
    let parsed = parse(&strings(&["codex", "--new", "--net", "proxy-only", "--allow", "a.example", "--allow", "b.example:8443", WS, "--", "--model", "gpt-5.5"]), &is_dir).expect("every flag");
    assert_eq!((parsed.client, parsed.new, parsed.reach), (ShellClient::Codex, true, Reach::ProxyOnly));
    assert_eq!(parsed.allow, strings(&["a.example", "b.example:8443"]));
    assert_eq!(parsed.path.as_deref(), Some(WS));
    assert_eq!(parsed.passthrough, strings(&["--model", "gpt-5.5"]));
    // A word that is no directory starts the client's own arguments, and so does `--`.
    let own = parse(&strings(&["claude", "--model", "opus", WS]), &is_dir).expect("the client's own words");
    assert_eq!(own.path, None);
    assert_eq!(own.passthrough, strings(&["--model", "opus", WS]));
    let separated = parse(&strings(&["vibe", "--"]), &is_dir).expect("a bare separator");
    assert!(separated.passthrough.is_empty());
    // Every launcher's name is its client's.
    for name in ShellClient::NAMES {
        assert_eq!(ShellClient::parse(name).map(|client| client.as_str()), Some(name));
    }
    assert_eq!(ShellClient::parse("nonesuch"), None);
}

#[test]
fn a_name_that_is_no_launcher_and_a_flag_without_its_value_are_refused() {
    let is_dir = |_: &str| false;
    let refused = |words: &[&str]| parse(&strings(words), &is_dir).expect_err("a refusal");
    assert!(refused(&[]).starts_with(USAGE), "{}", refused(&[]));
    assert!(refused(&[]).contains("it takes a client (claude, claude-personal, codex, opencode, vibe, vibe-study, hermes)"), "{}", refused(&[]));
    // The two clients the shell never runs are refused by name, with the reason each one has none.
    assert!(refused(&["agy"]).contains("agy: no sandbox can run Antigravity"), "{}", refused(&["agy"]));
    assert!(refused(&["vibe-private"]).contains("the Private Memory token must never sit in a sandbox with network reach"), "{}", refused(&["vibe-private"]));
    assert!(refused(&["gpt"]).contains("gpt names no client of the shell; it runs claude, claude-personal"), "{}", refused(&["gpt"]));
    assert!(refused(&["claude", "--net"]).contains("--net takes a reach"));
    assert!(refused(&["claude", "--net", "web"]).contains("web is not a network reach; use packages or proxy-only"));
    // A session is never handed the open web.
    assert!(refused(&["claude", "--net", "open-web"]).contains("a session's reach is at most packages: the launchers do not open the web"));
    assert!(refused(&["claude", "--allow"]).contains("--allow takes a host"));
}

#[test]
fn a_workspace_is_its_repository_root_with_the_git_paths_a_commit_needs() {
    let disk = at_work();
    let git = FakeGit::at(WS, &[("origin", "git@github.com:JorisJonkers-dev/agent-kit.git")]);
    let found = workspace(&disk, &git, &env(), None).expect("the caller's own directory");
    assert_eq!(found.path, WS);
    assert_eq!(found.home, HOME);
    assert_eq!(found.git_reads, [format!("{WS}/.git/hooks"), format!("{WS}/.git/config")]);
    assert!(found.git_writes.is_empty(), "the workspace's own git directory is inside it");
    assert!(matches!(found.identity, RepositoryIdentity::Identified { .. }));
    assert_eq!(found.identity, identify_repository(&git.remotes(WS).expect("the remotes")));
    // A directory inside the repository is still the repository's root that is written.
    let sub = format!("{WS}/sub");
    assert_eq!(workspace(&disk, &git, &env(), Some(&sub)).expect("a subdirectory").path, WS);
    // A linked worktree writes the common git directory, where its commits put objects and refs, and reads the
    // hooks and config the host would run.
    let worktree = FakeGit { git_dir: Ok("/repo/.git/worktrees/w".to_string()), common_dir: Ok("/repo/.git".to_string()), ..FakeGit::at("/repo/w", &[]) };
    let found = workspace(&disk, &worktree, &env(), Some(WS)).expect("a linked worktree");
    assert_eq!(found.path, "/repo/w");
    assert_eq!(found.git_reads, ["/repo/.git/hooks", "/repo/.git/config"]);
    assert_eq!(found.git_writes, ["/repo/.git"]);
    // Outside any repository there are no git paths at all.
    let found = workspace(&disk, &FakeGit::none(), &env(), Some(WS)).expect("no repository");
    assert!(found.git_reads.is_empty() && found.git_writes.is_empty());
    assert_eq!(found.identity, RepositoryIdentity::NoRemote);
}

#[test]
fn a_workspace_that_cannot_be_resolved_or_whose_git_fails_is_refused() {
    let disk = at_work();
    let git = FakeGit::at(WS, &[]);
    let missing = super::sandbox::Disk::default();
    assert!(workspace(&missing, &git, &env(), Some("app")).expect_err("it cannot be resolved").contains("the workspace app is not a directory that exists"));
    let failing = FakeGit { root: Err("fatal: bad repository".to_string()), ..FakeGit::none() };
    assert!(workspace(&disk, &failing, &env(), Some(WS)).expect_err("no root").contains(&format!("git did not say where the repository of {WS} is (fatal: bad repository)")));
    let failing = FakeGit { remotes: Err("fatal: no remotes".to_string()), ..FakeGit::at(WS, &[]) };
    assert!(workspace(&disk, &failing, &env(), Some(WS)).expect_err("no remotes").contains(&format!("the remotes of {WS} cannot be read (fatal: no remotes)")));
    let failing = FakeGit { git_dir: Err("fatal: no git dir".to_string()), ..FakeGit::at(WS, &[]) };
    assert!(workspace(&disk, &failing, &env(), Some(WS)).expect_err("no git directory").contains(&format!("the git directory of {WS} cannot be read (fatal: no git dir)")));
    let failing = FakeGit { common_dir: Err("fatal: no common dir".to_string()), ..FakeGit::at(WS, &[]) };
    assert!(workspace(&disk, &failing, &env(), Some(WS)).expect_err("no common directory").contains(&format!("the common git directory of {WS} cannot be read (fatal: no common dir)")));
}

#[test]
fn a_home_and_a_repository_root_that_cannot_be_resolved_are_used_as_they_were_written() {
    // A relative path no working directory is known for cannot be resolved: the home is taken as the owner wrote it
    // rather than dropped, and a root git names that way is the workspace as it stands.
    let disk = super::sandbox::Disk::default();
    let mut written = env();
    written.insert("HOME".to_string(), "me".to_string());
    let found = workspace(&disk, &FakeGit::none(), &written, Some(WS)).expect("a home that cannot be resolved");
    assert_eq!(found.home, "me");
    let found = workspace(&disk, &FakeGit::at("repo", &[]), &env(), Some(WS)).expect("a root that cannot be resolved");
    assert_eq!(found.path, "repo");
    assert_eq!(found.git_reads, ["/repo/.git/hooks".to_string(), "/repo/.git/config".to_string()]);
}

#[test]
fn no_session_starts_in_the_owners_home_or_where_a_client_keeps_its_logins() {
    let disk = at_work();
    let none = FakeGit::none();
    let refused = |path: &str| workspace(&disk, &none, &env(), Some(path)).expect_err("a refusal");
    assert!(refused(HOME).contains(&format!("the workspace is the owner's home ({HOME})")), "{}", refused(HOME));
    assert!(refused("/").contains("holds the owner's home"), "{}", refused("/"));
    for (path, place) in [
        (format!("{HOME}/.claude/projects"), format!("{HOME}/.claude")),
        (format!("{HOME}/.claude-personal"), format!("{HOME}/.claude")),
        (format!("{HOME}/.vibe-study"), format!("{HOME}/.vibe")),
        (format!("{HOME}/.codex/sessions"), format!("{HOME}/.codex")),
        (format!("{HOME}/.config/opencode"), format!("{HOME}/.config")),
    ] {
        let message = refused(&path);
        assert!(message.contains(&format!("the workspace {path} is inside {place}")), "{message}");
    }
    // A name that merely begins with one of those is a directory of its own, and so is a neighbour of the home.
    assert!(workspace(&disk, &none, &env(), Some(&format!("{HOME}/.configkit"))).is_ok());
    assert!(workspace(&disk, &none, &env(), Some("/home/me5")).is_ok());
    assert!(workspace(&disk, &none, &env(), Some("/work/.claudex")).is_ok());
    // With no home there is nothing to be inside of.
    assert!(workspace(&disk, &none, &HashMap::new(), Some(HOME)).is_ok());
}

#[test]
fn a_launcher_without_a_terminal_or_not_ready_is_refused_before_sbx_is_asked_anything() {
    let disk = at_work();
    let fake = Fake::new(all_well);
    let machine = runtime(env(), &fake, &disk);
    let mut err: Vec<u8> = Vec::new();
    assert_eq!(run(&strings(&["claude"]), &machine, false, &mut err), 1);
    let said = String::from_utf8(err).expect("text");
    assert!(said.contains(NO_TERMINAL), "{said}");
    assert!(fake.calls().is_empty(), "{:?}", fake.calls());
    // The one client a later slice adds is refused by name, and nothing is asked of sbx for it.
    let (code, said) = shell(&["hermes"], &machine);
    assert_eq!(code, 1);
    assert!(said.contains("hermes: its interactive launcher is not there yet; use `model-gateway run`"), "{said}");
    assert!(fake.calls().is_empty(), "{:?}", fake.calls());
    // No client at all is the usage, not a launch.
    let (code, said) = shell(&[], &machine);
    assert_eq!(code, 1);
    assert!(said.starts_with(&format!("model-gateway shell: {USAGE}")), "{said}");
    assert!(fake.attached().is_empty());
}

#[test]
fn the_personal_launchers_never_reach_the_employers_repositories_and_the_work_ones_do() {
    let disk = at_work();
    let nedap = FakeGit::at(WS, &[("origin", "git@github.com:nedap/isep.git")]);
    let fake = Fake::new(all_well);
    let machine = runtime_with(env(), &fake, &disk, nedap);
    let (code, said) = shell(&["claude-personal"], &machine);
    assert_eq!(code, 1);
    assert!(said.contains("claude-personal: this workspace is the employer's (its remote origin is nedap)"), "{said}");
    assert!(said.contains("use `model-gateway shell claude` or `model-gateway shell codex`"), "{said}");
    assert!(fake.calls().is_empty(), "nothing is read or made: {:?}", fake.calls());
    // Every personal launcher refuses it, not only Claude Code's: OpenCode's and the Vibe pair's too.
    for client in ["opencode", "vibe", "vibe-study"] {
        let fake = Fake::new(all_well);
        let (code, said) = shell(&[client], &runtime_with(env(), &fake, &disk, FakeGit::at(WS, &[("origin", "git@github.com:nedap/isep.git")])));
        assert_eq!(code, 1, "{client}");
        assert!(said.contains(&format!("{client}: this workspace is the employer's (its remote origin is nedap)")), "{said}");
        assert!(fake.calls().is_empty(), "{client}: {:?}", fake.calls());
    }

    // NedapISEP is the employer's too, whatever the remote is called, and so is a checkout in its own directory.
    let checkout = format!("{HOME}/Projects/nedap/app");
    let isep = format!("{HOME}/Projects/NedapISEP/app");
    for (git, given) in [
        (FakeGit::at(WS, &[("upstream", "https://github.com/NedapISEP/isep.git")]), None),
        (FakeGit::none(), Some(checkout.as_str())),
        (FakeGit::none(), Some(isep.as_str())),
    ] {
        let mut words = vec!["claude-personal"];
        words.extend(given);
        let fake = Fake::new(all_well);
        let disk = super::sandbox::Disk { dirs: given.map(str::to_string).into_iter().collect(), ..at_work() };
        let (code, said) = shell(&words, &runtime_with(env(), &fake, &disk, git));
        assert_eq!(code, 1, "{words:?}");
        assert!(said.contains("claude-personal: this workspace is the employer's"), "{said}");
        assert!(fake.calls().is_empty(), "{:?}", fake.calls());
    }

    // The work account's launchers do reach the employer's repository: the sandbox is made.
    let employed = at_work();
    employed.files.lock().expect("files").insert(format!("{HOME}/.codex/auth.json"), CODEX_LOGIN.to_string());
    let fake = Fake::new(all_well);
    let machine = runtime_with(env(), &fake, &employed, FakeGit::at(WS, &[("origin", "git@github.com:nedap/isep.git")]));
    assert_eq!(shell(&["codex"], &machine).0, 0);
    assert!(fake.call_with("sbx create ").contains(&format!("--name {}", sandbox_name(ShellClient::Codex, WS))));
}

#[test]
fn a_repository_that_is_no_employers_is_read_past_by_a_personal_launcher() {
    // A remote whose owner no employer rule names is not the employer's: the session goes on to its own login, and
    // the work account's is never reached for.
    let elsewhere = FakeGit::at(WS, &[("origin", "https://github.com/joris/app.git")]);
    let fake = Fake::new(all_well);
    let (code, said) = shell(&["claude-personal"], &runtime_with(env(), &fake, &at_work(), elsewhere));
    assert_eq!(code, 1);
    assert!(said.contains("claude-personal: the personal profile has no login of its own"), "{said}");
    assert!(!said.contains("is the employer's"), "{said}");
}

#[test]
fn a_machine_without_a_working_sbx_is_refused_with_the_install_and_reads_no_login() {
    let disk = at_work();
    for (answer_with, expected) in [
        (Fake::new(|command: &str, args: &[&str]| if command == "sbx" && args.first() == Some(&"version") { Err("sbx: executable file not found".to_string()) } else { healthy(args) }), "sbx is not usable (sbx: executable file not found); install it with"),
        (Fake::new(|command: &str, args: &[&str]| if command == "sbx" && args.first() == Some(&"version") { answer("", "not signed in", 1) } else { healthy(args) }), "sbx is not usable (sbx version exited 1); install it with"),
    ] {
        let (code, said) = shell(&["claude"], &runtime(env(), &answer_with, &disk));
        assert_eq!(code, 1);
        assert!(said.contains(expected), "{said}");
        assert!(said.contains("brew trust docker/tap && brew install docker/tap/sbx, then sign in with sbx login"), "{said}");
        assert_eq!(answer_with.calls(), ["sbx version"], "nothing else is asked of sbx");
    }
    // A machine that cannot list its sandboxes makes none, and says the install too.
    let unlistable = Fake::new(|command: &str, args: &[&str]| if command == "sbx" && args.first() == Some(&"ls") { answer("", "not signed in", 1) } else { healthy(args) });
    let (code, said) = shell(&["claude"], &runtime(env(), &unlistable, &disk));
    assert_eq!(code, 1);
    assert!(said.contains("sbx ls -q exited 1 (not signed in), so the sandboxes of this machine cannot be listed; install and sign in with"), "{said}");
    assert!(!unlistable.calls().iter().any(|call| call.starts_with("sbx create")));
    let unrun = Fake::new(|command: &str, args: &[&str]| if command == "sbx" && args.first() == Some(&"ls") { Err("no such command".to_string()) } else { healthy(args) });
    assert!(shell(&["claude"], &runtime(env(), &unrun, &disk)).1.contains("sbx ls -q did not run (no such command)"));
}

#[test]
fn a_dry_run_is_the_plan_alone_and_the_host_backend_runs_nothing() {
    let disk = at_work();
    let fake = Fake::new(with_work_login);
    let mut dry = env();
    dry.insert(SANDBOX_VARIABLE.to_string(), "sbx-dry-run".to_string());
    let (code, said) = shell(&["claude", "--net", "proxy-only"], &runtime_with(dry, &fake, &disk, FakeGit::at(WS, &[])));
    assert_eq!(code, 1);
    let name = sandbox_name(ShellClient::Claude, WS);
    assert!(said.contains(&format!("claude: not started ({SANDBOX_VARIABLE}=sbx-dry-run)")), "{said}");
    assert!(said.contains(&format!("the sandbox {name} would mount {WS}, {}:ro, {WS}/.git/hooks:ro, {WS}/.git/config:ro", seed_dir(STATE, &name))), "{said}");
    assert!(said.contains("and reach proxy-only at api.anthropic.com:443"), "{said}");
    assert!(fake.calls().is_empty(), "a dry run asks sbx nothing: {:?}", fake.calls());
    // The host backend of a test build is no sandbox at all.
    let mut host = env();
    host.insert(SANDBOX_VARIABLE.to_string(), "host".to_string());
    let (code, said) = shell(&["claude"], &runtime(host, &fake, &disk));
    assert_eq!(code, 1);
    assert!(said.contains("a session runs in Docker Sandboxes only, and AGENT_KIT_SANDBOX=host names no sandbox; unset it"), "{said}");
    assert!(fake.calls().is_empty());
}

#[test]
fn a_session_in_a_linked_worktree_mounts_the_common_git_directory_written() {
    // A linked worktree's commits put their objects and refs in the common directory, so it is mounted written while
    // the hooks and config the host would run stay read-only.
    let worktree = FakeGit { git_dir: Ok("/repo/.git/worktrees/w".to_string()), common_dir: Ok("/repo/.git".to_string()), ..FakeGit::at("/repo/w", &[]) };
    let mut dry = env();
    dry.insert(SANDBOX_VARIABLE.to_string(), "sbx-dry-run".to_string());
    let fake = Fake::new(all_well);
    let (code, said) = shell(&["claude"], &runtime_with(dry, &fake, &at_work(), worktree));
    assert_eq!(code, 1);
    let name = sandbox_name(ShellClient::Claude, "/repo/w");
    assert!(said.contains(&format!("would mount /repo/w, {}:ro, /repo/.git/hooks:ro, /repo/.git/config:ro, /repo/.git", seed_dir(STATE, &name))), "{said}");
    assert!(fake.calls().is_empty(), "a dry run asks sbx nothing: {:?}", fake.calls());
}

#[test]
fn a_machine_with_no_state_directory_and_a_backend_no_one_knows_is_refused_before_sbx_is_asked() {
    let disk = at_work();
    let fake = Fake::new(all_well);
    let mut homeless = env();
    homeless.remove("HOME");
    homeless.remove("XDG_STATE_HOME");
    let (code, said) = shell(&["claude"], &runtime(homeless, &fake, &disk));
    assert_eq!(code, 1);
    assert!(said.contains("model-gateway shell: required environment variable is missing: HOME"), "{said}");
    assert!(fake.calls().is_empty(), "{:?}", fake.calls());
    let mut unknown = env();
    unknown.insert(SANDBOX_VARIABLE.to_string(), "vm".to_string());
    let (code, said) = shell(&["claude"], &runtime(unknown, &fake, &disk));
    assert_eq!(code, 1);
    assert!(said.contains("model-gateway shell: AGENT_KIT_SANDBOX=vm names no sandbox backend; use sbx (the default) or sbx-dry-run"), "{said}");
    assert!(fake.calls().is_empty(), "{:?}", fake.calls());
}

/// The `auth.json` the owner's Codex keeps, and the one a session refreshed.
const CODEX_LOGIN: &str = r#"{"tokens":{"access_token":"old-token"},"last_refresh":"2026-11-01T00:00:00Z"}"#;
const CODEX_REFRESHED: &str = r#"{"tokens":{"access_token":"new-token"},"last_refresh":"2026-12-03T00:00:00Z"}"#;

#[test]
fn a_claude_session_creates_its_sandbox_allows_its_hosts_and_attaches_to_the_terminal() {
    let disk = at_work();
    let mut env = env();
    env.insert("PACKAGES_PROXY_TOKEN".to_string(), "proxy-key".to_string());
    env.insert("TERM".to_string(), "xterm-256color".to_string());
    env.insert("COLORTERM".to_string(), String::new());
    let fake = Fake::new(with_work_login);
    let (code, said) = shell(&["claude", "--", "--model", "opus"], &runtime_with(env, &fake, &disk, FakeGit::at(WS, &[])));
    assert_eq!(code, 0, "{said}");
    let name = sandbox_name(ShellClient::Claude, WS);
    let seed = seed_dir(STATE, &name);
    let calls = fake.calls();
    // Created from the client's own image, the workspace written first and the seed and git files read-only.
    assert_eq!(
        fake.call_with("sbx create "),
        format!("sbx create --name {name} --no-input --pull missing -t {} shell {WS} {seed}:ro {WS}/.git/hooks:ro {WS}/.git/config:ro", image("claude-image"))
    );
    // The proxy key is the sandbox's own secret, on stdin, and no argument holds it.
    assert!(calls.iter().any(|call| call.starts_with(&format!("sbx secret set-custom --sandbox {name} --host packages.jorisjonkers.dev --placeholder "))), "{calls:?}");
    assert!(fake.stdins().contains(&"proxy-key".to_string()));
    assert!(calls.iter().all(|call| !call.contains("proxy-key") && !call.contains("work-secret")), "{calls:?}");
    // Its reach is the client's own host and the package proxy.
    assert!(calls.iter().any(|call| call.starts_with(&format!("sbx policy allow network --sandbox {name} api.anthropic.com:443,packages.jorisjonkers.dev:443,"))), "{calls:?}");
    // The seed is copied onto the sandbox's own disk by the sandbox itself.
    assert!(calls.iter().any(|call| call == &format!("sbx exec {name} sh -c mkdir -p {SANDBOX_HOME} && cp -R \"$1\"/. {SANDBOX_HOME}/ sh {seed}")), "{calls:?}");
    // The session is the client's own, on this terminal, with the bypass its sandbox makes safe.
    assert_eq!(fake.attached(), [format!("sbx exec -i -t -w {WS} --env-file {} {name} claude --dangerously-skip-permissions --model opus", env_file(&name))]);
    // Its login is in that file, alone, with the terminal's own variables.
    let written = disk.files.lock().expect("files").get(&env_file(&name)).cloned().expect("the env file");
    assert!(written.lines().any(|line| line == "CLAUDE_CODE_OAUTH_TOKEN=work-secret"), "{written}");
    assert!(written.lines().any(|line| line == "TERM=xterm-256color"), "{written}");
    assert!(!written.contains("COLORTERM"), "{written}");
    assert!(written.contains("GOPROXY=https://packages:mgpk-"), "{written}");
    assert!(calls.iter().any(|call| call.starts_with("/usr/bin/security find-generic-password -s Claude Code-credentials -a me -w")), "{calls:?}");
    // The env file goes after the session, and the sandbox stays for the next one.
    assert!(disk.removed.lock().expect("removed").contains(&env_file(&name)), "the env file is removed");
    assert!(!calls.iter().any(|call| call.starts_with("sbx rm")), "the sandbox is kept: {calls:?}");
    let record = disk.files.lock().expect("files").get(&format!("{STATE}/shell/{name}/launch.json")).cloned().expect("the record");
    assert!(record.contains("\"reach\": \"network reach packages"), "{record}");
    assert!(record.contains(&format!("\"{seed}:ro\"")), "{record}");
}

#[test]
fn a_second_session_reuses_the_sandbox_and_a_changed_reach_is_refused_until_it_is_remade() {
    let disk = at_work();
    let name = sandbox_name(ShellClient::Claude, WS);
    let there: Arc<Mutex<Vec<String>>> = Arc::default();
    let listing = there.clone();
    let fake = Fake::new(move |command: &str, args: &[&str]| {
        if command == "sbx" && args.first() == Some(&"ls") {
            return answer(&format!("{}\n", listing.lock().expect("the listing").join("\n")), "", 0);
        }
        with_work_login(command, args)
    });
    let mut env = env();
    env.insert("PACKAGES_PROXY_TOKEN".to_string(), "proxy-key".to_string());
    let machine = runtime_with(env, &fake, &disk, FakeGit::at(WS, &[]));
    let narrow = ["claude", "--net", "proxy-only"];
    assert_eq!(shell(&narrow, &machine).0, 0, "the first session makes it");
    there.lock().expect("the listing").push(name.clone());
    let before = fake.calls().len();
    assert_eq!(shell(&narrow, &machine).0, 0, "the second reuses it");
    let again = fake.calls()[before..].to_vec();
    assert!(!again.iter().any(|call| call.starts_with("sbx create")), "{again:?}");
    // A sandbox keeps its rules across sessions, so they are put back for each one.
    assert!(again.iter().any(|call| call.ends_with("api.anthropic.com:443,packages.jorisjonkers.dev:443")), "{again:?}");
    assert!(again.iter().any(|call| call.starts_with(&format!("sbx policy deny network --sandbox {name} "))), "{again:?}");
    assert!(again.iter().any(|call| call.starts_with(&format!("sbx secret set-custom --sandbox {name} "))), "{again:?}");
    assert_eq!(fake.attached().len(), 2);
    // A reach that is not the one it was made with is refused rather than run under the old rules.
    let (code, said) = shell(&["claude", "--net", "packages"], &machine);
    assert_eq!(code, 1);
    assert!(said.contains(&format!("the sandbox {name} was made with other rules (mounts {WS},")), "{said}");
    assert!(said.contains("use --new to remake it"), "{said}");
    // `--new` removes it first, and makes it again.
    let before = fake.calls().len();
    assert_eq!(shell(&["claude", "--new", "--net", "packages"], &machine).0, 0);
    let remade = fake.calls()[before..].to_vec();
    let removed = remade.iter().position(|call| *call == format!("sbx rm --force {name}")).expect("the removal");
    let created = remade.iter().position(|call| call.starts_with("sbx create ")).expect("the create");
    assert!(removed < created, "{remade:?}");
}

#[test]
fn a_second_session_of_a_machine_with_no_global_allow_to_deny_and_no_key_to_store_puts_back_the_reach_alone() {
    let disk = at_work();
    let name = sandbox_name(ShellClient::Claude, WS);
    let there: Arc<Mutex<Vec<String>>> = Arc::default();
    let listing = there.clone();
    // A machine whose global policy allows nothing, and whose package proxy holds no key.
    let fake = Fake::new(move |command: &str, args: &[&str]| {
        if command == "sbx" && args.starts_with(&["ls"]) {
            return answer(&format!("{}\n", listing.lock().expect("the listing").join("\n")), "", 0);
        }
        if command == "sbx" && args.starts_with(&["policy", "ls"]) {
            return answer(r#"{"rules":[]}"#, "", 0);
        }
        with_work_login(command, args)
    });
    let machine = runtime_with(env(), &fake, &disk, FakeGit::at(WS, &[]));
    assert_eq!(shell(&["claude"], &machine).0, 0, "the first session makes it");
    there.lock().expect("the listing").push(name.clone());
    let before = fake.calls().len();
    assert_eq!(shell(&["claude"], &machine).0, 0, "the second reuses it");
    let again = fake.calls()[before..].to_vec();
    assert!(!again.iter().any(|call| call.starts_with("sbx create")), "it is not made again: {again:?}");
    // Its reach is allowed again, and nothing else: there is no global allow to deny and no key to store.
    assert!(again.iter().any(|call| call.starts_with(&format!("sbx policy allow network --sandbox {name} "))), "{again:?}");
    assert!(!again.iter().any(|call| call.starts_with("sbx policy deny network")), "{again:?}");
    assert!(!again.iter().any(|call| call.starts_with("sbx secret set-custom")), "{again:?}");
}

#[test]
fn a_sandbox_whose_record_is_missing_or_unreadable_is_refused_rather_than_reused() {
    let name = sandbox_name(ShellClient::Claude, WS);
    let record = format!("{STATE}/shell/{name}/launch.json");
    for (files, expected) in [
        (String::new(), format!("the sandbox {name} is there but its record {record} cannot be read (ENOENT: {record}); use --new to remake it")),
        ("not json".to_string(), format!("the sandbox {name} is there but its record {record} does not parse")),
        (r#"{"allow":[]}"#.to_string(), format!("the sandbox {name} is there but its record {record} holds no mounts, hosts and reach")),
        (r#"{"mounts":"/work/app","allow":[],"reach":"network reach packages"}"#.to_string(), format!("the sandbox {name} is there but its record {record} holds no mounts, hosts and reach")),
    ] {
        let disk = at_work();
        if !files.is_empty() {
            disk.files.lock().expect("files").insert(record.clone(), files);
        }
        let listing = name.clone();
        let fake = Fake::new(move |_: &str, args: &[&str]| if args.first() == Some(&"ls") { answer(&format!("{listing}\n"), "", 0) } else { healthy(args) });
        let (code, said) = shell(&["claude"], &runtime(env(), &fake, &disk));
        assert_eq!(code, 1);
        assert!(said.contains(&expected), "{said}");
        assert!(!fake.calls().iter().any(|call| call.starts_with("sbx create")), "{:?}", fake.calls());
        assert!(fake.attached().is_empty());
    }
}

#[test]
fn a_create_that_fails_removes_what_it_named_and_says_why() {
    let disk = at_work();
    let name = sandbox_name(ShellClient::Claude, WS);
    let fake = Fake::new(|command: &str, args: &[&str]| if command == "sbx" && args.first() == Some(&"create") { answer("", "no room for a microVM", 1) } else { with_work_login(command, args) });
    let (code, said) = shell(&["claude"], &runtime(env(), &fake, &disk));
    assert_eq!(code, 1);
    assert!(said.contains(&format!("sbx create exited 1: no room for a microVM; the sandbox {name} was removed")), "{said}");
    let calls = fake.calls();
    assert_eq!(calls.last().map(String::as_str), Some(format!("sbx rm --force {name}").as_str()));
    assert!(!calls.iter().any(|call| call.starts_with("sbx policy allow") || call.starts_with("sbx exec")), "{calls:?}");
    assert!(fake.attached().is_empty());
    assert!(!disk.files.lock().expect("files").contains_key(&format!("{STATE}/shell/{name}/launch.json")), "a refused sandbox writes no record");
}

#[test]
fn a_record_that_cannot_be_written_removes_the_sandbox_it_was_made_for() {
    let name = sandbox_name(ShellClient::Claude, WS);
    let record = format!("{STATE}/shell/{name}/launch.json");
    let disk = super::sandbox::Disk { refuses: vec![record.clone()], ..at_work() };
    let fake = Fake::new(with_work_login);
    let (code, said) = shell(&["claude"], &runtime(env(), &fake, &disk));
    assert_eq!(code, 1);
    assert!(said.contains(&format!("the record {record} was not written (EACCES: {record}); the sandbox {name} was removed")), "{said}");
    assert_eq!(fake.calls().last().map(String::as_str), Some(format!("sbx rm --force {name}").as_str()));
}

#[test]
fn the_sessions_env_file_is_written_outside_every_mount_and_goes_whatever_happens() {
    let name = sandbox_name(ShellClient::Claude, WS);
    let file = env_file(&name);
    // Refused: the session never reaches the client, and the sandbox it made stays for the next one.
    let disk = super::sandbox::Disk { refuses: vec![file.clone()], ..at_work() };
    let fake = Fake::new(with_work_login);
    let (code, said) = shell(&["claude"], &runtime(env(), &fake, &disk));
    assert_eq!(code, 1);
    assert!(said.contains(&format!("the sandbox's env file was not written: EACCES: {file}")), "{said}");
    assert!(fake.attached().is_empty());
    assert!(fake.calls().iter().all(|call| !call.starts_with("sbx exec -i")), "{:?}", fake.calls());
    // A session that could not start says so, with what went wrong around it beside it, and its sandbox stays.
    let records = crate::sbx_images::records_path(&env()).expect("the records path");
    let warned = at_work();
    warned.files.lock().expect("files").insert(records, "not json".to_string());
    let fake = Fake::new(with_work_login).refusing_to_attach("sbx: no such sandbox");
    let (code, said) = shell(&["claude"], &runtime(env(), &fake, &warned));
    assert_eq!(code, 1);
    assert!(said.contains("sbx: no such sandbox"), "{said}");
    assert!(said.contains("sbx-images.json cannot be read"), "{said}");
    // A refusal on its own is the whole line, and the env file goes with it.
    let disk = at_work();
    let fake = Fake::new(with_work_login).refusing_to_attach("sbx: no such sandbox");
    let (code, said) = shell(&["claude"], &runtime(env(), &fake, &disk));
    assert_eq!(code, 1);
    assert_eq!(said, "model-gateway shell: sbx: no such sandbox\n");
    assert!(disk.removed.lock().expect("removed").contains(&file), "the env file goes");
    assert!(!fake.calls().iter().any(|call| call.starts_with("sbx rm")), "the sandbox is kept");
    // The client's own status is the session's.
    let fake = Fake::new(with_work_login).exiting(3);
    assert_eq!(shell(&["claude"], &runtime(env(), &fake, &at_work())).0, 3);
}

#[test]
fn a_seed_that_cannot_be_copied_in_refuses_the_session_before_the_client_starts() {
    let disk = at_work();
    let name = sandbox_name(ShellClient::Claude, WS);
    let fake = Fake::new(|command: &str, args: &[&str]| if command == "sbx" && args.get(3) == Some(&"-c") { answer("", "no such directory", 1) } else { with_work_login(command, args) });
    let (code, said) = shell(&["claude"], &runtime(env(), &fake, &disk));
    assert_eq!(code, 1);
    assert!(said.contains("sbx exec exited 1: no such directory"), "{said}");
    assert!(fake.attached().is_empty(), "{:?}", fake.calls());
    assert!(fake.call_with("sbx create ").contains(&name));
}

#[test]
fn a_seed_that_cannot_be_remade_or_made_refuses_the_session_before_the_sandbox_is() {
    // The seed is made new for every session: one that is neither removed nor made stops it, and nothing is created.
    let name = sandbox_name(ShellClient::Claude, WS);
    let seed = seed_dir(STATE, &name);
    for (disk, expected) in [
        (super::sandbox::Disk { refuses_remove: vec![seed.clone()], ..at_work() }, format!("the seed {seed} could not be remade (EBUSY: {seed})")),
        (super::sandbox::Disk { refuses_mkdir: vec![seed.clone()], ..at_work() }, format!("the seed {seed} could not be made (EACCES: {seed})")),
    ] {
        let fake = Fake::new(with_work_login);
        let (code, said) = shell(&["claude"], &runtime(env(), &fake, &disk));
        assert_eq!(code, 1, "{said}");
        assert!(said.contains(&format!("model-gateway shell: {expected}")), "{said}");
        assert!(!fake.calls().iter().any(|call| call.starts_with("sbx create")), "{:?}", fake.calls());
        assert!(fake.attached().is_empty());
    }
}

#[test]
fn a_codex_session_takes_its_login_from_the_seed_and_puts_a_refreshed_one_back() {
    let disk = at_work();
    disk.files.lock().expect("files").insert(format!("{HOME}/.codex/auth.json"), CODEX_LOGIN.to_string());
    let fake = Fake::new(|command: &str, args: &[&str]| if command == "sbx" && args.get(2) == Some(&"cat") { answer(CODEX_REFRESHED, "", 0) } else { healthy(args) });
    let name = sandbox_name(ShellClient::Codex, WS);
    let seed = seed_dir(STATE, &name);
    let (code, said) = shell(&["codex"], &runtime(env(), &fake, &disk));
    assert_eq!(code, 0, "{said}");
    let calls = fake.calls();
    // The login is the seed's copy, and the sandbox's own home is where the client reads it.
    assert!(calls.iter().any(|call| call == &format!("sbx exec {name} cat {SANDBOX_HOME}/auth.json")), "{calls:?}");
    let written = disk.files.lock().expect("files").get(&env_file(&name)).cloned().expect("the env file");
    assert!(written.lines().any(|line| line == "CODEX_HOME=/home/agent/.ak"), "{written}");
    assert!(!written.contains("CLAUDE_CODE_OAUTH_TOKEN"), "{written}");
    assert_eq!(fake.attached(), [format!("sbx exec -i -t -w {WS} --env-file {} {name} codex --dangerously-bypass-approvals-and-sandbox", env_file(&name))]);
    // What the client refreshed went back to the owner's file, and the seed's copy of a login did not stay.
    let owner = disk.files.lock().expect("files").get(format!("{HOME}/.codex/auth.json").as_str()).cloned().expect("the owner's login");
    assert!(owner.contains("new-token") && !owner.contains("old-token"), "{owner}");
    assert!(disk.removed.lock().expect("removed").contains(&format!("{seed}/auth.json")), "the seed's copy goes");
}

#[test]
fn a_codex_session_that_changed_nothing_writes_nothing_and_a_login_that_cannot_be_read_is_a_warning() {
    // The sandbox's copy is the one the seed gave it: the owner's file is left alone.
    let disk = at_work();
    disk.files.lock().expect("files").insert(format!("{HOME}/.codex/auth.json"), CODEX_LOGIN.to_string());
    let fake = Fake::new(|command: &str, args: &[&str]| if command == "sbx" && args.get(2) == Some(&"cat") { answer(CODEX_LOGIN, "", 0) } else { healthy(args) });
    assert_eq!(shell(&["codex"], &runtime(env(), &fake, &disk)).0, 0);
    let owner = disk.files.lock().expect("files").get(format!("{HOME}/.codex/auth.json").as_str()).cloned().expect("the owner's login");
    assert_eq!(owner, CODEX_LOGIN, "the owner's file is what setup wrote");
    // A login that cannot be read back is a warning beside the session, which still ends on the client's status.
    for (reader, expected) in [
        (Fake::new(|command: &str, args: &[&str]| if command == "sbx" && args.get(2) == Some(&"cat") { answer("", "no such sandbox", 1) } else { healthy(args) }), "could not be read back (sbx exec exited 1)"),
        (Fake::new(|command: &str, args: &[&str]| if command == "sbx" && args.get(2) == Some(&"cat") { Err("sbx: gone".to_string()) } else { healthy(args) }), "could not be read back (sbx: gone)"),
    ] {
        let disk = at_work();
        disk.files.lock().expect("files").insert(format!("{HOME}/.codex/auth.json"), CODEX_LOGIN.to_string());
        let (code, said) = shell(&["codex", "--net", "packages"], &runtime(env(), &reader, &disk));
        assert_eq!(code, 0, "{said}");
        assert!(said.contains(&format!("model-gateway shell: the login codex refreshed in the sandbox {expected}")), "{said}");
    }
    // A machine where Codex has never signed in says so.
    let (code, said) = shell(&["codex"], &runtime(env(), &Fake::new(all_well), &at_work()));
    assert_eq!(code, 1);
    assert!(said.contains(&format!("codex: {HOME}/.codex/auth.json is not there; sign in with codex login")), "{said}");
}

#[test]
fn a_refreshed_login_that_cannot_be_written_to_the_seed_is_a_warning_and_changes_nothing() {
    // The seed's copy is where a refreshed login is put before it goes to the owner's file: one that cannot be
    // replaced is said, and the owner's file is left as setup wrote it.
    let name = sandbox_name(ShellClient::Codex, WS);
    let copy = format!("{}/auth.json", seed_dir(STATE, &name));
    let disk = at_work();
    disk.files.lock().expect("files").insert(format!("{HOME}/.codex/auth.json"), CODEX_LOGIN.to_string());
    let sealed = super::sandbox::Disk { refuses_rewrite: vec![copy.clone()], ..disk };
    let fake = Fake::new(|command: &str, args: &[&str]| if command == "sbx" && args.get(2) == Some(&"cat") { answer(CODEX_REFRESHED, "", 0) } else { healthy(args) });
    let (code, said) = shell(&["codex"], &runtime(env(), &fake, &sealed));
    assert_eq!(code, 0, "{said}");
    assert!(said.contains(&format!("model-gateway shell: the login codex refreshed in the sandbox could not be taken out (EACCES: {copy})")), "{said}");
    let owner = sealed.files.lock().expect("files").get(format!("{HOME}/.codex/auth.json").as_str()).cloned().expect("the owner's login");
    assert_eq!(owner, CODEX_LOGIN, "a login that could not be taken out changes nothing");
}

#[test]
fn a_seed_copy_of_the_login_and_an_env_file_that_cannot_be_removed_are_warnings_beside_the_session() {
    // The seed's copy of the login stays, and the session still ends on the client's own status.
    let name = sandbox_name(ShellClient::Codex, WS);
    let copy = format!("{}/auth.json", seed_dir(STATE, &name));
    let disk = at_work();
    disk.files.lock().expect("files").insert(format!("{HOME}/.codex/auth.json"), CODEX_LOGIN.to_string());
    let held = super::sandbox::Disk { refuses_remove: vec![copy.clone()], ..disk };
    let fake = Fake::new(|command: &str, args: &[&str]| if command == "sbx" && args.get(2) == Some(&"cat") { answer(CODEX_LOGIN, "", 0) } else { healthy(args) });
    let (code, said) = shell(&["codex"], &runtime(env(), &fake, &held));
    assert_eq!(code, 0, "{said}");
    assert!(said.contains(&format!("model-gateway shell: the seed's copy of the login {copy} was not removed (EBUSY: {copy})")), "{said}");
    // The session's env file stays too, and says so.
    let name = sandbox_name(ShellClient::Claude, WS);
    let file = env_file(&name);
    let held = super::sandbox::Disk { refuses_remove: vec![file.clone()], ..at_work() };
    let fake = Fake::new(with_work_login);
    let (code, said) = shell(&["claude"], &runtime(env(), &fake, &held));
    assert_eq!(code, 0, "{said}");
    assert!(said.contains(&format!("model-gateway shell: the session's env file {file} was not removed (EBUSY: {file})")), "{said}");
}

#[test]
fn the_personal_account_takes_its_own_login_and_its_overlay_and_never_the_work_ones() {
    let overlay = "{\"permissions\":{\"deny\":[]}}";
    let disk = at_work();
    disk.files.lock().expect("files").insert(format!("{HOME}/.claude-personal/agent-kit-profile.settings.json"), overlay.to_string());
    let personal = crate::claude_accounts::keychain_service(&format!("{HOME}/.claude-personal"));
    let fake = Fake::new(move |command: &str, args: &[&str]| {
        if command == "/usr/bin/security" && args.iter().any(|arg| *arg == personal) {
            return answer(r#"{"claudeAiOauth":{"accessToken":"personal-secret"}}"#, "", 0);
        }
        with_work_login(command, args)
    });
    let mut own_env = env();
    own_env.insert("CLAUDE_CODE_OAUTH_TOKEN".to_string(), "work-env-secret".to_string());
    let name = sandbox_name(ShellClient::ClaudePersonal, WS);
    let (code, said) = shell(&["claude-personal"], &runtime(own_env, &fake, &disk));
    assert_eq!(code, 0, "{said}");
    let written = disk.files.lock().expect("files").get(&env_file(&name)).cloned().expect("the env file");
    assert!(written.lines().any(|line| line == "CLAUDE_CODE_OAUTH_TOKEN=personal-secret"), "{written}");
    assert!(!written.contains("work-secret") && !written.contains("work-env-secret"), "{written}");
    // Its overlay is copied into the seed and named on the command line, and the work item is never even asked for.
    assert_eq!(disk.files.lock().expect("files").get(format!("{}/agent-kit-profile.settings.json", seed_dir(STATE, &name)).as_str()).cloned().as_deref(), Some(overlay));
    assert_eq!(fake.attached(), [format!("sbx exec -i -t -w {WS} --env-file {} {name} claude --dangerously-skip-permissions --settings {SANDBOX_HOME}/agent-kit-profile.settings.json", env_file(&name))]);
    assert!(!fake.calls().iter().any(|call| call.contains("Claude Code-credentials -a me")), "{:?}", fake.calls());
    assert_eq!(fake.calls().iter().filter(|call| call.starts_with("/usr/bin/security")).count(), 1);

    // A profile with no overlay is refused rather than started without the guard it holds.
    let (code, said) = shell(&["claude-personal"], &runtime(env(), &fake, &at_work()));
    assert_eq!(code, 1);
    assert!(said.contains(&format!("claude-personal: {HOME}/.claude-personal/agent-kit-profile.settings.json is not there; re-run agent-kit setup")), "{said}");
    // A profile with no login of its own is refused: the work account's is never used for it.
    let unlogged = at_work();
    unlogged.files.lock().expect("files").insert(format!("{HOME}/.claude-personal/agent-kit-profile.settings.json"), overlay.to_string());
    let (code, said) = shell(&["claude-personal"], &runtime(env(), &Fake::new(|command: &str, args: &[&str]| if command == "/usr/bin/security" { answer("", "not found", 44) } else { healthy(args) }), &unlogged));
    assert_eq!(code, 1);
    assert!(said.contains("claude-personal: the personal profile has no login of its own"), "{said}");
    // An overlay that cannot be copied refuses the session.
    let name = sandbox_name(ShellClient::ClaudePersonal, WS);
    let refusing = super::sandbox::Disk { refuses: vec![format!("{}/agent-kit-profile.settings.json", seed_dir(STATE, &name))], ..unlogged };
    let (code, said) = shell(&["claude-personal"], &runtime(env(), &fake, &refusing));
    assert_eq!(code, 1);
    assert!(said.contains("claude-personal: the profile's overlay could not be copied into"), "{said}");
}

#[test]
fn the_work_account_with_no_login_at_all_is_refused_before_anything_is_made() {
    let disk = at_work();
    let fake = Fake::new(|command: &str, args: &[&str]| if command == "/usr/bin/security" { answer("", "not found", 44) } else { healthy(args) });
    let (code, said) = shell(&["claude"], &runtime(env(), &fake, &disk));
    assert_eq!(code, 1);
    assert!(said.contains("claude: no subscription login was found for the work account; sign in with `claude`"), "{said}");
    assert!(fake.calls().iter().all(|call| !call.starts_with("sbx create")), "{:?}", fake.calls());
    assert!(fake.attached().is_empty());
}

#[test]
fn a_machine_with_no_image_record_and_no_registry_answer_refuses_the_session() {
    let disk = at_work();
    let fake = Fake::new(|command: &str, args: &[&str]| if command == "curl" { answer("", "no route to host", 6) } else { with_work_login(command, args) });
    let (code, said) = shell(&["claude"], &runtime(env(), &fake, &disk));
    assert_eq!(code, 1);
    assert!(said.contains("claude: no sbx image is recorded and the refresh failed (Docker Hub answered exit 6: no route to host); run model-gateway sandbox refresh"), "{said}");
    assert!(fake.attached().is_empty());
}

#[test]
fn the_allowed_hosts_of_a_session_are_the_reach_and_the_ones_it_was_given() {
    let disk = at_work();
    disk.files.lock().expect("files").insert(format!("{HOME}/.codex/auth.json"), CODEX_LOGIN.to_string());
    let fake = Fake::new(all_well);
    assert_eq!(shell(&["codex", "--allow", "docs.example.com", "--allow", "api.example.com:8443"], &runtime(env(), &fake, &disk)).0, 0);
    let allow = fake.call_with("sbx policy allow network");
    assert!(allow.contains(" chatgpt.com:443,api.openai.com:443,auth.openai.com:443,"), "codex reaches its own hosts: {allow}");
    assert!(allow.ends_with("docs.example.com:443,api.example.com:8443"), "the hosts it was given come last: {allow}");
    // A host that is no host name is refused before anything is created.
    let (code, said) = shell(&["codex", "--allow", "**"], &runtime(env(), &Fake::new(all_well), &disk));
    assert_eq!(code, 1);
    assert!(said.contains("is not a host name"), "{said}");
}

#[test]
fn a_later_launch_of_the_same_workspace_finds_its_sandbox_by_name_alone() {
    // Two workspaces of one client are two sandboxes, and the seed of a session sits under its own name.
    let name = sandbox_name(ShellClient::Claude, WS);
    assert_eq!(seed_dir(STATE, &name), format!("{STATE}/shell/{name}/seed"));
    assert_ne!(name, sandbox_name(ShellClient::Claude, "/work/app2"));
    // A session of another client in the same workspace does not share it.
    assert_ne!(name, sandbox_name(ShellClient::Codex, WS));
    assert_ne!(name, sandbox_name(ShellClient::ClaudePersonal, WS));
}

#[test]
fn a_session_of_a_launcher_that_carries_no_login_of_its_own_reads_the_keychain_once() {
    // Codex signs in from its copy of `auth.json`, so no keychain item is asked for it at all.
    let disk = at_work();
    disk.files.lock().expect("files").insert(format!("{HOME}/.codex/auth.json"), CODEX_LOGIN.to_string());
    let fake = Fake::new(all_well);
    assert_eq!(shell(&["codex"], &runtime(env(), &fake, &disk)).0, 0);
    assert!(!fake.calls().iter().any(|call| call.starts_with("/usr/bin/security")), "{:?}", fake.calls());
    // The seed of the work account holds nothing of the owner's: its state is the sandbox's.
    assert_eq!(Seed::default(), Seed { env: Vec::new(), login: None, args: Vec::new(), model: None });
    assert_eq!(Seed::default().login, None);
}

#[test]
fn the_command_line_takes_a_shell_session_before_the_json_commands() {
    // `shell` is read before the JSON command line, so the gateway itself asks whether it has a terminal: with no
    // client at all the answer is the usage, whatever that terminal turns out to be.
    let machine = runtime(env(), &Fake::new(all_well), &at_work());
    let mut out: Vec<u8> = Vec::new();
    let mut err: Vec<u8> = Vec::new();
    let code = crate::run_with(["shell"].iter().map(|word| (*word).to_string()), &machine, &mut out, &mut err);
    assert_eq!(code, 1);
    assert!(String::from_utf8(err).expect("text").starts_with(&format!("model-gateway shell: {USAGE}")));
    assert!(out.is_empty(), "a session prints nothing of its own on stdout");
}

#[test]
fn a_shell_session_reads_no_key_from_the_secret_store() {
    let refused = crate::shell::no_key("OPENCODE_KEY").expect_err("no key is read");
    assert_eq!(refused.code, "sandbox-unsupported");
    assert!(refused.message.contains("OPENCODE_KEY"), "{}", refused.message);
}

/// The owner's OpenCode config: its default model on the LiteLLM Go route, and that provider.
const OPENCODE_OWNER: &str = r#"{"model":"litellm-opencode-go/glm-5.3","provider":{"litellm-opencode-go":{"npm":"@ai-sdk/openai-compatible","options":{"apiKey":"{env:LITELLM_OPENCODE_KEY}","baseURL":"https://litellm.example/v1"},"models":{"glm-5.3":{"name":"glm"},"other":{}}}}}"#;

/// The owner's Vibe config: one model on Mistral's own provider, which needs no base URL.
const VIBE_OWNER: &str = "active_model = \"mistral-medium\"\n\n[[models]]\nname = \"mistral-medium\"\nprovider = \"mistral\"\nalias = \"mistral-medium\"\n";

/// The owner's Vibe config with a LiteLLM route on this machine's loopback proxy.
const VIBE_ROUTE: &str = "[[providers]]\nname = \"litellm-opencode-go\"\napi_base = \"http://localhost:4000/v1\"\napi_key_env_var = \"LITELLM_OPENCODE_KEY\"\nbackend = \"generic\"\n\n[[models]]\nname = \"glm-5.3\"\nprovider = \"litellm-opencode-go\"\nalias = \"litellm-opencode-go/glm-5.3\"\n";

/// A disk with the owner's OpenCode config.
fn with_opencode(config: &str) -> super::sandbox::Disk {
    let disk = at_work();
    disk.files.lock().expect("files").insert(format!("{HOME}/.config/opencode/opencode.json"), config.to_string());
    disk
}

/// A disk with the owner's Vibe home.
fn with_vibe(config: &str) -> super::sandbox::Disk {
    let disk = at_work();
    disk.files.lock().expect("files").insert(format!("{HOME}/.vibe/config.toml"), config.to_string());
    disk
}

/// A machine whose keychain holds Vibe's key.
fn with_vibe_login(command: &str, args: &[&str]) -> Result<ProcessResult, String> {
    if command == "/usr/bin/security" && args.first() == Some(&"find-generic-password") {
        return answer("vibe-secret", "", 0);
    }
    healthy(args)
}

#[test]
fn an_opencode_session_runs_a_go_model_on_the_litellm_route_with_its_own_key_and_config() {
    let disk = with_opencode(OPENCODE_OWNER);
    let fake = Fake::new(|command: &str, args: &[&str]| {
        if command == "agent-kit-secret" && args.first() == Some(&"get") && args.get(1) == Some(&"LITELLM_OPENCODE_KEY") {
            return answer("route-key\n", "", 0);
        }
        healthy(args)
    });
    let name = sandbox_name(ShellClient::Opencode, WS);
    let seed = seed_dir(STATE, &name);
    // The owner's own `opencode-go/<id>` is run on the LiteLLM route, exactly as a gateway run rewrites it.
    let (code, said) = shell(&["opencode", "--model", "opencode-go/glm-5.3", "--verbose"], &runtime_with(env(), &fake, &disk, FakeGit::at(WS, &[])));
    assert_eq!(code, 0, "{said}");
    assert_eq!(
        fake.call_with("sbx create "),
        format!("sbx create --name {name} --no-input --pull missing -t {} shell {WS} {seed}:ro {WS}/.git/hooks:ro {WS}/.git/config:ro", image("opencode-image"))
    );
    // Its config is the sandbox's own, allowing every action, with the one provider its model names and nothing that
    // would let the owner's own servers in.
    let config = disk.files.lock().expect("files").get(&format!("{seed}/opencode.json")).cloned().expect("the session's config");
    assert!(config.contains(r#""action": "*""#), "{config}");
    assert!(config.contains(r#""*": "allow""#), "{config}");
    assert!(config.contains(r#""litellm-opencode-go""#), "{config}");
    assert!(config.contains(r#""baseURL": "https://litellm.example/v1""#), "{config}");
    assert!(!config.contains(r#""mcp""#), "{config}");
    // The key is the route's, in the env file alone, and the sandbox reaches the proxy the route names.
    let written = disk.files.lock().expect("files").get(&env_file(&name)).cloned().expect("the env file");
    assert!(written.lines().any(|line| line == "LITELLM_OPENCODE_KEY=route-key"), "{written}");
    assert!(written.lines().any(|line| line == "OPENCODE_CONFIG=/home/agent/.ak/opencode.json"), "{written}");
    assert!(written.lines().any(|line| line == "OPENCODE_DISABLE_PROJECT_CONFIG=1"), "{written}");
    assert!(written.lines().any(|line| line == "XDG_DATA_HOME=/home/agent/.ak/.local/share"), "{written}");
    assert!(!written.contains("OPENCODE_DB"), "{written}");
    assert!(fake.calls().iter().any(|call| call == "agent-kit-secret get LITELLM_OPENCODE_KEY"), "{:?}", fake.calls());
    assert!(fake.calls().iter().all(|call| !call.contains("route-key")), "{:?}", fake.calls());
    assert!(fake.call_with("sbx policy allow network").contains("litellm.example:443"), "{:?}", fake.calls());
    // It starts with no approval flag at all: the config it copied in is the boundary.
    assert_eq!(
        fake.attached(),
        [format!("sbx exec -i -t -w {WS} --env-file {} {name} opencode --model litellm-opencode-go/glm-5.3 --verbose", env_file(&name))]
    );
}

#[test]
fn an_opencode_session_takes_the_owners_default_model_and_refuses_every_other_provider() {
    // With no `--model` the owner's config decides, wherever XDG_CONFIG_HOME points, and its `-m` spelling is the
    // same model.
    let disk = with_opencode(OPENCODE_OWNER);
    let fake = Fake::new(all_well);
    let mut xdg = env();
    xdg.insert("XDG_CONFIG_HOME".to_string(), format!("{HOME}/.config"));
    assert_eq!(shell(&["opencode"], &runtime_with(xdg, &fake, &disk, FakeGit::at(WS, &[]))).0, 0);
    let name = sandbox_name(ShellClient::Opencode, WS);
    assert!(fake.attached().last().expect("the session").ends_with(&format!("{name} opencode --model litellm-opencode-go/glm-5.3")), "{:?}", fake.attached());
    let fake = Fake::new(all_well);
    assert_eq!(shell(&["opencode", "-m", "litellm-opencode-go/glm-5.3"], &runtime(env(), &fake, &disk)).0, 0);
    assert!(fake.attached().last().expect("the session").ends_with(&format!("{name} opencode --model litellm-opencode-go/glm-5.3")), "{:?}", fake.attached());

    // OpenCode's own pay-per-token models, a model with no provider and an unreadable config are refused with
    // nothing asked of sbx.
    let unreadable = format!("opencode: {HOME}/.config/opencode/opencode.json cannot be read");
    for (disk, model, expected) in [
        (with_opencode(OPENCODE_OWNER), Some("opencode/big-pickle"), "opencode/big-pickle is not a model a session runs".to_string()),
        (with_opencode(OPENCODE_OWNER), Some("glm-5.3"), "glm-5.3 is not a model a session runs".to_string()),
        (at_work(), None, unreadable.clone()),
        (with_opencode(r#"{"provider":{}}"#), None, "names no default model; name one with --model".to_string()),
    ] {
        let fake = Fake::new(all_well);
        let mut words = vec!["opencode"];
        if let Some(model) = model {
            words.extend(["--model", model]);
        }
        let (code, said) = shell(&words, &runtime_with(env(), &fake, &disk, FakeGit::at(WS, &[])));
        assert_eq!(code, 1, "{words:?}");
        assert!(said.contains(expected.as_str()), "{words:?}: {said}");
        assert!(fake.calls().is_empty(), "{words:?}: {:?}", fake.calls());
    }

    // A LiteLLM route the owner's config does not declare, a key the secret store does not hold and a config the
    // seed could not keep are refused too.
    let undeclared = Fake::new(all_well);
    let (code, said) = shell(&["opencode", "--model", "litellm-paid/x"], &runtime_with(env(), &undeclared, &disk, FakeGit::at(WS, &[])));
    assert_eq!(code, 1);
    assert!(said.contains(&format!("opencode: {HOME}/.config/opencode/opencode.json has no litellm-paid provider")), "{said}");
    assert!(undeclared.attached().is_empty());
    let keyless = Fake::new(|command: &str, args: &[&str]| if command == "agent-kit-secret" { answer("", "no key", 1) } else { healthy(args) });
    let (code, said) = shell(&["opencode", "--model", "litellm-opencode-go/glm-5.3"], &runtime_with(env(), &keyless, &disk, FakeGit::at(WS, &[])));
    assert_eq!(code, 1);
    assert!(said.contains("opencode: the key LITELLM_OPENCODE_KEY could not be read from the secret store"), "{said}");
    let name = sandbox_name(ShellClient::Opencode, WS);
    let refused = super::sandbox::Disk { refuses: vec![format!("{}/opencode.json", seed_dir(STATE, &name))], ..with_opencode(OPENCODE_OWNER) };
    let (code, said) = shell(&["opencode"], &runtime(env(), &Fake::new(all_well), &refused));
    assert_eq!(code, 1);
    assert!(said.contains("opencode: cannot write the session's config"), "{said}");
}

#[test]
fn an_opencode_free_model_needs_no_key_and_reaches_only_zen() {
    let disk = with_opencode(OPENCODE_OWNER);
    let fake = Fake::new(all_well);
    let name = sandbox_name(ShellClient::Opencode, WS);
    let seed = seed_dir(STATE, &name);
    assert_eq!(shell(&["opencode", "--model", "opencode/big-pickle-free"], &runtime_with(env(), &fake, &disk, FakeGit::at(WS, &[]))).0, 0);
    // Nothing is read from the secret store, and the owner's database is never named.
    assert!(!fake.calls().iter().any(|call| call.starts_with("agent-kit-secret")), "{:?}", fake.calls());
    let written = disk.files.lock().expect("files").get(&env_file(&name)).cloned().expect("the env file");
    assert!(!written.contains("LITELLM_"), "{written}");
    assert!(!written.contains("OPENCODE_DB"), "{written}");
    // The config declares no provider, and the sandbox reaches OpenCode's own service alone.
    let config = disk.files.lock().expect("files").get(&format!("{seed}/opencode.json")).cloned().expect("the session's config");
    assert!(!config.contains(r#""provider""#), "{config}");
    assert!(fake.call_with("sbx policy allow network").contains("opencode.ai:443"), "{:?}", fake.calls());
}

#[test]
fn the_vibe_pair_shares_its_home_and_each_launcher_hands_in_its_own_key() {
    let disk = with_vibe(VIBE_OWNER);
    let fake = Fake::new(with_vibe_login);
    let name = sandbox_name(ShellClient::Vibe, WS);
    assert_eq!(shell(&["vibe"], &runtime_with(env(), &fake, &disk, FakeGit::at(WS, &[]))).0, 0);
    let written = disk.files.lock().expect("files").get(&env_file(&name)).cloned().expect("the env file");
    assert!(written.lines().any(|line| line == "MISTRAL_API_KEY=vibe-secret"), "{written}");
    assert!(written.lines().any(|line| line == "VIBE_HOME=/home/agent/.ak/vibe"), "{written}");
    assert!(written.lines().any(|line| line == "VIBE_ENABLE_MCP=false"), "{written}");
    // The owner's own config is the session's, at the sandbox's copy of it, and Mistral's host is the reach.
    let seed = seed_dir(STATE, &name);
    assert_eq!(disk.files.lock().expect("files").get(&format!("{seed}/vibe/config.toml")).cloned().as_deref(), Some(VIBE_OWNER));
    assert!(fake.call_with("sbx policy allow network").contains("api.mistral.ai:443"), "{:?}", fake.calls());
    // Vibe 3.1 decides by its approval policy, which a session sets to auto-approve.
    assert_eq!(fake.attached(), [format!("sbx exec -i -t -w {WS} --env-file {} {name} vibe --approval-policy auto-approve", env_file(&name))]);

    // The Study account's launcher runs the same sandbox and home, with its own key as MISTRAL_API_KEY and never the
    // personal one.
    let study = Fake::new(|command: &str, args: &[&str]| {
        if command == "agent-kit-secret" && args.first() == Some(&"get") && args.get(1) == Some(&"MISTRAL_STUDY_API_KEY") {
            return answer("study-key\n", "", 0);
        }
        if command == "/usr/bin/security" {
            return answer("", "not found", 44);
        }
        healthy(args)
    });
    assert_eq!(sandbox_name(ShellClient::VibeStudy, WS), name);
    assert_eq!(shell(&["vibe-study"], &runtime_with(env(), &study, &disk, FakeGit::at(WS, &[]))).0, 0);
    let written = disk.files.lock().expect("files").get(&env_file(&name)).cloned().expect("the env file");
    assert!(written.lines().any(|line| line == "MISTRAL_API_KEY=study-key"), "{written}");
    assert!(!written.contains("vibe-secret") && !written.contains("MISTRAL_STUDY_API_KEY"), "{written}");
    assert!(!study.calls().iter().any(|call| call.starts_with("/usr/bin/security")), "{:?}", study.calls());
    assert_eq!(study.attached(), [format!("sbx exec -i -t -w {WS} --env-file {} {name} vibe --approval-policy auto-approve", env_file(&name))]);
}

#[test]
fn a_vibe_session_takes_its_hosts_from_its_config_and_rewrites_a_loopback_route() {
    let disk = with_vibe(VIBE_ROUTE);
    let fake = Fake::new(with_vibe_login);
    let name = sandbox_name(ShellClient::Vibe, WS);
    let seed = seed_dir(STATE, &name);
    assert_eq!(shell(&["vibe", "--model", "litellm-opencode-go/glm-5.3"], &runtime_with(env(), &fake, &disk, FakeGit::at(WS, &[]))).0, 0);
    let allow = fake.call_with("sbx policy allow network");
    assert!(allow.contains("host.docker.internal:4000,localhost:4000"), "{allow}");
    assert!(fake.attached().last().expect("the session").ends_with(&format!("{name} vibe --approval-policy auto-approve --model litellm-opencode-go/glm-5.3")), "{:?}", fake.attached());
    // The seed's copy names the host the sandbox reaches, so the proxy the owner runs is found.
    let config = disk.files.lock().expect("files").get(&format!("{seed}/vibe/config.toml")).cloned().expect("the session's config");
    assert!(config.contains("api_base = \"http://host.docker.internal:4000/v1\""), "{config}");
    // A config that cannot be rewritten refuses the session rather than pointing the client at its own loopback.
    let refusing = super::sandbox::Disk { refuse_rewrite: true, ..with_vibe(VIBE_ROUTE) };
    let (code, said) = shell(&["vibe"], &runtime(env(), &Fake::new(with_vibe_login), &refusing));
    assert_eq!(code, 1);
    assert!(said.contains(&format!("vibe: the session's config {seed}/vibe/config.toml could not be rewritten for the sandbox")), "{said}");
}

#[test]
fn a_vibe_session_without_a_config_or_a_keychain_login_is_refused() {
    // No config in the owner's home: the session's Vibe home has none to copy, so nothing names a provider.
    let fake = Fake::new(with_vibe_login);
    let (code, said) = shell(&["vibe"], &runtime_with(env(), &fake, &at_work(), FakeGit::at(WS, &[])));
    assert_eq!(code, 1);
    assert!(said.contains(&format!("vibe: the session's config {}/vibe/config.toml cannot be read", seed_dir(STATE, &sandbox_name(ShellClient::Vibe, WS)))), "{said}");
    assert!(fake.attached().is_empty());
    // A keychain with no Vibe item hands in nothing, and the session is refused rather than started to ask for itself.
    let keyless = Fake::new(|command: &str, args: &[&str]| if command == "/usr/bin/security" { answer("", "not found", 44) } else { healthy(args) });
    let (code, said) = shell(&["vibe"], &runtime(env(), &keyless, &with_vibe(VIBE_OWNER)));
    assert_eq!(code, 1);
    assert!(said.contains("vibe: no login was found: a session takes Vibe's key from the keychain, which holds none; sign in with `vibe` first"), "{said}");
    assert!(keyless.attached().is_empty());
    // A Study key that cannot be read names the sign-in that mints it.
    let readless = Fake::new(|command: &str, args: &[&str]| if command == "agent-kit-secret" { answer("", "no key", 1) } else { healthy(args) });
    let (code, said) = shell(&["vibe-study"], &runtime(env(), &readless, &with_vibe(VIBE_OWNER)));
    assert_eq!(code, 1);
    assert!(said.contains("vibe-study: the key MISTRAL_STUDY_API_KEY could not be read from the secret store; sign in with `vibe-study --login`"), "{said}");
    assert!(readless.attached().is_empty());
}
