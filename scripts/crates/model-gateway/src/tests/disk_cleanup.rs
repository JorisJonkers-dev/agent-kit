//! `worktrees build-output` and the free-space checks. Deletion is only ever tried in temporary repositories made
//! here: real git, a fake `gh`, `lsof` and `df`.

use super::catalog::cli;
use super::scenarios::{FixedClock, Sandbox};
use crate::adapters::fs::SystemFiles;
use crate::adapters::git::{SystemGit, TIMEOUT_MS};
use crate::adapters::process::SystemProcess;
use crate::build_output;
use crate::commands::{self, Command};
use crate::disk_space;
use crate::json::{self, Object, Value};
use crate::ports::{LockTimings, Process, ProcessCommand, ProcessResult, Runtime};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

type Answer = Result<ProcessResult, String>;
type Handler = Box<dyn Fn(&str) -> Answer + Send + Sync>;

fn reply(exit_code: i32, stdout: &str, stderr: &str) -> Answer {
    Ok(ProcessResult { stdout: stdout.to_string(), stderr: stderr.to_string(), exit_code, timed_out: false })
}

const GIB: u64 = 1 << 30;

/// `df -Pk` as it prints a volume with `kib` free.
fn df_line(mount: &str, kib: u64) -> Answer {
    reply(0, &format!("Filesystem 1024-blocks Used Available Capacity Mounted on\n/dev/disk1 999999999 1 {kib} 1% {mount}\n"), "")
}

/// git is the real one; `gh`, `lsof` and `df` answer from the handlers.
struct Fakes {
    real: SystemProcess,
    gh: Handler,
    lsof: Handler,
    df: Handler,
    calls: Mutex<Vec<String>>,
}

impl Process for Fakes {
    fn resolve(&self, _binary: &str) -> Option<String> {
        None
    }
    fn exec(&self, command: &str, args: &[&str], timeout_ms: Option<u64>) -> Answer {
        self.calls.lock().expect("calls").push(format!("{command} {}", args.join(" ")));
        let last = args.last().copied().unwrap_or_default();
        match command {
            "git" => self.real.exec(command, args, timeout_ms),
            "gh" => (self.gh)(last),
            "lsof" => (self.lsof)(last),
            "df" => (self.df)(last),
            other => Err(format!("{other} is not faked")),
        }
    }
    fn run(&self, _command: &ProcessCommand) -> Answer {
        Err("no client runs here".to_string())
    }
}

struct Shared(std::sync::Arc<Fakes>);

impl Process for Shared {
    fn resolve(&self, binary: &str) -> Option<String> {
        self.0.resolve(binary)
    }
    fn exec(&self, command: &str, args: &[&str], timeout_ms: Option<u64>) -> Answer {
        self.0.exec(command, args, timeout_ms)
    }
    fn run(&self, command: &ProcessCommand) -> Answer {
        self.0.run(command)
    }
}

fn git_env(home: &str) -> HashMap<String, String> {
    let path = std::env::var("PATH").unwrap_or_default();
    [("PATH", path.as_str()), ("HOME", home), ("GIT_CONFIG_GLOBAL", "/dev/null"), ("GIT_CONFIG_NOSYSTEM", "1"), ("GIT_AUTHOR_NAME", "t"), ("GIT_AUTHOR_EMAIL", "t@example.com"), ("GIT_COMMITTER_NAME", "t"), ("GIT_COMMITTER_EMAIL", "t@example.com")]
        .into_iter()
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect()
}

fn sh(dir: &Path, program: &str, args: &[&str]) -> String {
    let env = git_env(&dir.to_string_lossy());
    let out = std::process::Command::new(program).args(args).current_dir(dir).env_clear().envs(&env).output().expect("run");
    assert!(out.status.success(), "{program} {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn git(dir: &Path, args: &[&str]) -> String {
    sh(dir, "git", args)
}

/// A temporary home with ~/Projects/Owner/Repo and room for worktrees; nothing outside the sandbox is touched.
struct World {
    sandbox: Sandbox,
    fakes: std::sync::Arc<Fakes>,
    runtime: Runtime,
}

impl World {
    fn new(gh: Handler, lsof: Handler, df: Handler) -> World {
        let sandbox = Sandbox::new();
        let home = format!("{}/home", sandbox.text());
        let repo = PathBuf::from(&home).join("Projects/Owner/Repo");
        std::fs::create_dir_all(&repo).expect("repo");
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("Cargo.toml"), "[package]\n").expect("manifest");
        std::fs::write(repo.join(".gitignore"), "target/\n.venv/\n").expect("ignore");
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "first"]);
        git(&repo, &["remote", "add", "origin", "git@github.com:Owner/Repo.git"]);
        let env = HashMap::from([("HOME".to_string(), home.clone()), ("XDG_STATE_HOME".to_string(), format!("{home}/state")), ("TMPDIR".to_string(), format!("{home}/tmp"))]);
        let fakes = std::sync::Arc::new(Fakes { real: SystemProcess { env: git_env(&home) }, gh, lsof, df, calls: Mutex::new(Vec::new()) });
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("clock").as_millis() as i64;
        let runtime = Runtime {
            clock: Box::new(FixedClock(now)),
            files: Box::new(SystemFiles { cwd: sandbox.text() }),
            lock: LockTimings::default(),
            process: Box::new(Shared(fakes.clone())),
            git: Box::new(SystemGit { env: env.clone(), timeout_ms: TIMEOUT_MS }),
            env,
            defaults: crate::SHIPPED_DEFAULTS.to_string(),
            defaults_path: "defaults.json".to_string(),
            routing: crate::SHIPPED_ROUTING.to_string(),
        };
        World { sandbox, fakes, runtime }
    }

    fn home(&self) -> PathBuf {
        PathBuf::from(self.sandbox.text()).join("home")
    }

    fn projects(&self) -> PathBuf {
        self.home().join("Projects")
    }

    fn repo(&self) -> PathBuf {
        self.projects().join("Owner/Repo")
    }

    /// A linked worktree with an old Cargo `target` directory ignored by git.
    fn worktree(&self, name: &str) -> PathBuf {
        let path = self.projects().join("Owner/worktrees/Repo").join(name);
        git(&self.repo(), &["worktree", "add", "-q", "-b", &format!("feat/{name}"), &path.to_string_lossy()]);
        let target = path.join("target");
        std::fs::create_dir_all(target.join("debug")).expect("target");
        std::fs::write(target.join("CACHEDIR.TAG"), "Signature: 8a477f597d28d172789f06886806bc55\n# made by cargo\n").expect("tag");
        std::fs::write(target.join("debug/app"), vec![0u8; 20_000]).expect("artifact");
        age(&target);
        path
    }

    fn run(&self, delete: bool) -> Vec<(String, String, String)> {
        let mut input = Object::new();
        input.set("delete", Value::Bool(delete));
        let answer = build_output::command(&input, &self.runtime).expect("answer");
        rows(&answer)
    }

    fn calls(&self) -> Vec<String> {
        self.fakes.calls.lock().expect("calls").clone()
    }
}

/// Every file of a tree last written in 2020.
fn age(path: &Path) {
    sh(path, "find", &[".", "-exec", "touch", "-h", "-t", "202001010000", "{}", "+"]);
}

/// `(path relative to the sandbox's home, action, reason)` for each entry.
fn rows(answer: &Value) -> Vec<(String, String, String)> {
    let Some(Value::Arr(entries)) = answer.as_object().and_then(|object| object.get("entries")) else { panic!("entries") };
    entries
        .iter()
        .filter_map(Value::as_object)
        .map(|entry| {
            let text = |key: &str| entry.get(key).and_then(Value::as_str).unwrap_or_default().to_string();
            (text("path"), text("action"), text("reason"))
        })
        .collect()
}

/// A Cargo `target` with a valid tag, old.
fn make_target(dir: &Path) {
    let target = dir.join("target");
    std::fs::create_dir_all(&target).expect("target");
    std::fs::write(target.join("CACHEDIR.TAG"), "Signature: 8a477f597d28d172789f06886806bc55\n").expect("tag");
    age(&target);
}

fn pull(head: &str, merged: bool, base: &str, default: &str) -> String {
    let merged_at = if merged { r#""2026-11-20T10:00:00Z""# } else { "null" };
    format!(r#"[{{"number":7,"merged_at":{merged_at},"head":{{"sha":"{head}"}},"base":{{"ref":"{base}","repo":{{"default_branch":"{default}"}}}}}}]"#)
}

fn never_open() -> Handler {
    Box::new(|_| reply(1, "", ""))
}

fn plenty() -> Handler {
    Box::new(|_| df_line("/", 100 * GIB / 1024))
}

/// A world where the pull request of the sha it is told about is merged.
fn merged_world(heads: &'static Mutex<Vec<String>>) -> World {
    World::new(
        Box::new(move |api| {
            let known = heads.lock().expect("heads").iter().any(|head| api.contains(head.as_str()));
            let answer = heads.lock().expect("heads").iter().find(|head| api.contains(head.as_str())).map(|head| pull(head, true, "main", "main"));
            assert!(known || answer.is_none());
            reply(0, answer.as_deref().unwrap_or("[]"), "")
        }),
        never_open(),
        plenty(),
    )
}

fn head_of(worktree: &Path) -> String {
    git(worktree, &["rev-parse", "HEAD"])
}

fn find<'a>(rows: &'a [(String, String, String)], suffix: &str) -> &'a (String, String, String) {
    rows.iter().find(|row| row.0.ends_with(suffix)).unwrap_or_else(|| panic!("no entry ending {suffix}: {rows:?}"))
}

#[test]
fn a_merged_worktrees_target_is_listed_by_default_and_deleted_only_with_the_flag() {
    static HEADS: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let world = merged_world(&HEADS);
    let wt = world.worktree("merged");
    HEADS.lock().expect("heads").push(head_of(&wt));
    std::fs::write(wt.join("source.rs"), "fn main() {}\n").expect("source");
    git(&wt, &["add", "source.rs"]);
    git(&wt, &["commit", "-q", "-m", "work"]);
    HEADS.lock().expect("heads").push(head_of(&wt));
    // Cargo hard-links artifacts: both names are one file on disk. A second `target` that is no Cargo directory stays.
    std::fs::hard_link(wt.join("target/debug/app"), wt.join("target/debug/app-link")).expect("hard link");
    age(&wt.join("target"));
    std::fs::create_dir_all(wt.join("tools/target")).expect("other target");
    std::fs::write(wt.join("tools/target/data"), "x").expect("data");
    let bare = world.worktree("bare");
    std::fs::remove_dir_all(bare.join("target")).expect("no target here");
    let venv = wt.join(".venv");
    std::fs::create_dir_all(&venv).expect("venv");
    std::fs::write(venv.join("python"), "x").expect("venv file");

    let dry = world.run(false);
    let row = find(&dry, "merged/target");
    assert_eq!((row.1.as_str(), row.2.contains("pull request #7 was merged into main")), ("delete", true), "{dry:?}");
    assert!(wt.join("target/debug/app").exists(), "a dry run deletes nothing");

    let done = world.run(true);
    assert_eq!(find(&done, "merged/target").1, "deleted", "{done:?}");
    assert_eq!(find(&done, "tools/target").1, "keep", "{done:?}");
    assert!(wt.join("tools/target/data").exists() && !done.iter().any(|row| row.0.contains("bare")));
    assert!(!wt.join("target").exists());
    assert!(wt.join("source.rs").exists() && wt.join("Cargo.toml").exists() && venv.join("python").exists(), "only the build output goes");
    assert!(world.repo().join("Cargo.toml").exists());
}

#[test]
fn a_squash_merged_branch_counts_when_the_merged_pull_requests_head_is_the_worktrees_head() {
    static HEADS: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let world = merged_world(&HEADS);
    let wt = world.worktree("squashed");
    std::fs::write(wt.join("a.rs"), "1").expect("file");
    git(&wt, &["add", "a.rs"]);
    git(&wt, &["commit", "-q", "-m", "branch work"]);
    // main moved on with a different commit holding the same change: the branch's HEAD is not on main.
    std::fs::write(world.repo().join("a.rs"), "1").expect("file");
    git(&world.repo(), &["add", "a.rs"]);
    git(&world.repo(), &["commit", "-q", "-m", "squash"]);
    HEADS.lock().expect("heads").push(head_of(&wt));
    assert!(std::process::Command::new("git").current_dir(&wt).args(["merge-base", "--is-ancestor", "HEAD", "main"]).env_clear().envs(git_env("/")).status().expect("git").code() != Some(0));
    assert_eq!(find(&world.run(true), "squashed/target").1, "deleted");
}

#[test]
fn an_unmerged_branch_and_new_commits_after_a_merge_keep_their_build_output() {
    static HEADS: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let world = merged_world(&HEADS);
    let fresh = world.worktree("unmerged");
    let later = world.worktree("later");
    std::fs::write(fresh.join("own.rs"), "3").expect("file");
    git(&fresh, &["add", "own.rs"]);
    git(&fresh, &["commit", "-q", "-m", "own"]);
    HEADS.lock().expect("heads").push(head_of(&later));
    std::fs::write(later.join("more.rs"), "2").expect("file");
    git(&later, &["add", "more.rs"]);
    git(&later, &["commit", "-q", "-m", "after the merge"]);
    let rows = world.run(true);
    assert_eq!(find(&rows, "later/target").1, "keep");
    assert!(find(&rows, "later/target").2.contains("no merged pull request has this HEAD"), "{rows:?}");
    assert_eq!(find(&rows, "unmerged/target").1, "keep");
    assert!(later.join("target").exists() && fresh.join("target").exists());
}

#[test]
fn a_pull_request_that_is_open_or_merged_elsewhere_is_not_a_merge_into_the_default_branch() {
    // (merged, base branch, default branch, and whether the pull request's head is this worktree's HEAD)
    for (merged, base, head_matches) in [(false, "main", true), (true, "feature", true), (true, "main", false)] {
        let world = World::new(
            Box::new(move |api| {
                let sha = api.split('/').nth(4).unwrap_or_default();
                reply(0, &pull(if head_matches { sha } else { "0000" }, merged, base, "main"), "")
            }),
            never_open(),
            plenty(),
        );
        let wt = world.worktree("elsewhere");
        assert_eq!(find(&world.run(true), "elsewhere/target").1, "keep");
        assert!(wt.join("target").exists());
    }
}

#[test]
fn uncommitted_and_untracked_files_and_a_locked_worktree_keep_the_build_output() {
    static HEADS: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let world = merged_world(&HEADS);
    let dirty = world.worktree("dirty");
    let untracked = world.worktree("untracked");
    let locked = world.worktree("locked");
    HEADS.lock().expect("heads").push(head_of(&dirty));
    std::fs::write(dirty.join("Cargo.toml"), "[package]\nname = \"changed\"\n").expect("edit");
    std::fs::write(untracked.join("notes.txt"), "mine").expect("new file");
    git(&world.repo(), &["worktree", "lock", &locked.to_string_lossy()]);
    let rows = world.run(true);
    assert_eq!(find(&rows, "dirty/target").2, "uncommitted or untracked files");
    assert_eq!(find(&rows, "untracked/target").2, "uncommitted or untracked files");
    assert!(find(&rows, "locked/target").2.contains("locked"), "{rows:?}");
    for name in ["dirty", "untracked", "locked"] {
        assert!(world.projects().join("Owner/worktrees/Repo").join(name).join("target/debug/app").exists());
    }
}

#[test]
fn build_output_something_has_open_or_that_cannot_be_checked_is_kept() {
    for (lsof, why) in [
        (Box::new(|_: &str| reply(0, "4242\n", "")) as Handler, "in use: open in the worktree by process 4242"),
        (Box::new(|_: &str| Err("ENOENT".to_string())), "could not check whether the build output is in use (lsof did not run (ENOENT))"),
        (Box::new(|_: &str| reply(2, "", "boom")), "lsof exited 2: boom"),
        (Box::new(|_: &str| Ok(ProcessResult { stdout: String::new(), stderr: String::new(), exit_code: 137, timed_out: true })), "lsof did not answer within 120 s"),
    ] {
        let world = World::new(Box::new(|api| reply(0, &pull(api.split('/').nth(4).unwrap_or_default(), true, "main", "main"), "")), lsof, plenty());
        let wt = world.worktree("busy");
        let rows = world.run(true);
        let row = find(&rows, "busy/target");
        assert_eq!(row.1, "keep", "{rows:?}");
        assert!(row.2.contains(why), "{} vs {why}", row.2);
        assert!(wt.join("target/debug/app").exists());
    }
}

#[test]
fn a_write_in_the_last_minutes_keeps_the_build_output_and_idle_minutes_moves_the_line() {
    static HEADS: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let world = merged_world(&HEADS);
    let wt = world.worktree("recent");
    HEADS.lock().expect("heads").push(head_of(&wt));
    std::fs::write(wt.join("target/debug/fresh"), "now").expect("fresh");
    let rows = world.run(false);
    assert_eq!(find(&rows, "recent/target").2, "written to within the last 10 minutes");
    let mut world = world;
    let now = world.runtime.clock.now_ms();
    world.runtime.clock = Box::new(FixedClock(now + 11 * 60_000));
    assert_eq!(find(&world.run(false), "recent/target").1, "delete");
    let mut input = Object::new();
    input.set("idle_minutes", Value::Num(30.0));
    let rows = self::rows(&build_output::command(&input, &world.runtime).expect("answer"));
    assert_eq!(find(&rows, "recent/target").2, "written to within the last 30 minutes");
}

#[test]
fn symlinks_are_never_followed_and_never_deleted_through() {
    static HEADS: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let world = merged_world(&HEADS);
    let outside = world.home().join("outside");
    std::fs::create_dir_all(&outside).expect("outside");
    std::fs::write(outside.join("precious"), "keep me").expect("precious");
    let linked = world.worktree("linked");
    HEADS.lock().expect("heads").push(head_of(&linked));
    // `target` itself is a symlink to a directory elsewhere.
    std::fs::remove_dir_all(linked.join("target")).expect("remove");
    std::os::unix::fs::symlink(&outside, linked.join("target")).expect("link");
    // A symlink inside a real target points at the outside directory too.
    let inside = world.worktree("inside");
    HEADS.lock().expect("heads").push(head_of(&inside));
    std::os::unix::fs::symlink(&outside, inside.join("target/debug/out")).expect("link");
    age(&inside.join("target"));
    // A worktree directory that is a symlink to a real worktree.
    let real = world.worktree("real");
    std::os::unix::fs::symlink(&real, world.projects().join("Owner/worktrees/Repo/alias")).expect("alias");
    let rows = world.run(true);
    assert_eq!(find(&rows, "linked/target").2, "a symlink, never followed");
    assert_eq!(find(&rows, "inside/target").1, "deleted");
    assert_eq!(find(&rows, "Repo/alias").2, "a symlink in the place of a worktree, never followed");
    assert!(outside.join("precious").exists());
    assert!(linked.join("target").exists() && !inside.join("target").exists());
}

#[test]
fn only_a_cargo_target_ignored_by_git_with_no_tracked_file_is_ever_deleted() {
    static HEADS: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let world = merged_world(&HEADS);
    let tracked = world.worktree("tracked");
    git(&tracked, &["add", "-f", "target/debug/app"]);
    git(&tracked, &["commit", "-q", "-m", "oops, target is tracked"]);
    let plain = world.worktree("plain");
    std::fs::remove_file(plain.join("target/CACHEDIR.TAG")).expect("tag");
    let forged = world.worktree("forged");
    std::fs::write(forged.join("target/CACHEDIR.TAG"), "Signature: something else\n").expect("tag");
    let manifestless = world.worktree("manifestless");
    git(&manifestless, &["rm", "-q", "Cargo.toml"]);
    git(&manifestless, &["commit", "-q", "-m", "no manifest"]);
    let unignored = world.worktree("unignored");
    git(&unignored, &["config", "status.showUntrackedFiles", "no"]);
    std::fs::write(unignored.join(".gitignore"), "").expect("empty ignore");
    git(&unignored, &["add", ".gitignore"]);
    git(&unignored, &["commit", "-q", "-m", "stop ignoring"]);
    for wt in [&tracked, &plain, &forged, &manifestless, &unignored] {
        HEADS.lock().expect("heads").push(head_of(wt));
    }
    // A virtual environment, a Node folder and a shared build folder are not build output this command knows.
    let venv = tracked.join("venv/target");
    std::fs::create_dir_all(&venv).expect("venv target");
    std::fs::write(venv.join("x"), "x").expect("x");
    let cache = world.home().join(".cache/cargo-target");
    std::fs::create_dir_all(cache.join("debug")).expect("cache");
    std::fs::write(cache.join("debug/big"), vec![1u8; 10_000]).expect("big");
    let rows = world.run(true);
    assert_eq!(find(&rows, "tracked/target").2, "holds files git tracks");
    for name in ["plain", "forged", "manifestless"] {
        assert!(find(&rows, &format!("{name}/target")).2.starts_with("not a Cargo target directory"), "{rows:?}");
    }
    assert_eq!(find(&rows, "unignored/target").2, "not ignored by git");
    assert_eq!(find(&rows, "tracked/venv/target").1, "keep");
    let shared = find(&rows, ".cache/cargo-target");
    assert_eq!((shared.1.as_str(), shared.2.as_str()), ("report", "shared build folder: reported, never deleted"));
    assert!(cache.join("debug/big").exists() && venv.join("x").exists() && tracked.join("target/debug/app").exists());
    assert!(rows.iter().all(|row| row.1 != "deleted"), "{rows:?}");
}

#[test]
fn when_the_merge_cannot_be_confirmed_nothing_is_deleted() {
    let cases: Vec<(Handler, &str)> = vec![
        (Box::new(|_| Err("ENOENT".to_string())), "merge not confirmed: gh did not run"),
        (Box::new(|_| reply(1, "", "could not resolve host: api.github.com")), "gh api failed, perhaps offline (could not resolve host"),
        (Box::new(|_| Ok(ProcessResult { stdout: String::new(), stderr: String::new(), exit_code: 1, timed_out: true })), "merge not confirmed: gh did not answer within 30 s"),
        (Box::new(|_| reply(0, "not json", "")), "did not answer with a list"),
        (Box::new(|_| reply(0, "{}", "")), "did not answer with a list"),
    ];
    for (gh, why) in cases {
        let world = World::new(gh, never_open(), plenty());
        let wt = world.worktree("offline");
        let rows = world.run(true);
        assert!(find(&rows, "offline/target").2.contains(why), "{rows:?}");
        assert!(wt.join("target").exists());
    }
}

#[test]
fn a_worktree_git_does_not_vouch_for_and_a_remote_that_is_not_github_are_kept() {
    let world = World::new(Box::new(|_| reply(0, "[]", "")), never_open(), plenty());
    let full_clone = world.projects().join("Owner/worktrees/Repo/clone");
    std::fs::create_dir_all(full_clone.parent().expect("parent")).expect("parent");
    git(&world.repo(), &["clone", "-q", &world.repo().to_string_lossy(), &full_clone.to_string_lossy()]);
    make_target(&full_clone);
    let garbage = world.projects().join("Owner/worktrees/Repo/garbage");
    std::fs::create_dir_all(&garbage).expect("garbage");
    std::fs::write(garbage.join("Cargo.toml"), "[package]\n").expect("manifest");
    make_target(&garbage);
    std::fs::write(garbage.join(".git"), "gitdir: /nowhere\n").expect("fake .git");
    let remote = world.worktree("remote");
    git(&remote, &["remote", "set-url", "origin", "https://example.com/Owner/Repo.git"]);
    let rows = world.run(true);
    assert_eq!(find(&rows, "clone/target").2, "not a linked git worktree (its .git is not a file)");
    assert!(find(&rows, "garbage/target").2.contains("failed (fatal: not a git repository"), "{rows:?}");
    assert!(find(&rows, "remote/target").2.contains("origin is not a GitHub remote"), "{rows:?}");
    assert!(rows.iter().all(|row| row.1 != "deleted"));
}

#[test]
fn a_directory_git_lists_under_another_path_is_not_a_worktree_it_knows() {
    let world = World::new(Box::new(|_| reply(0, "[]", "")), never_open(), plenty());
    let wt = world.worktree("moved");
    let elsewhere = world.projects().join("Owner/worktrees/Repo/copy");
    // A copy of the worktree directory: its .git file still names the original's git directory.
    sh(&wt, "cp", &["-R", &wt.to_string_lossy(), &elsewhere.to_string_lossy()]);
    let rows = world.run(true);
    assert_eq!(find(&rows, "copy/target").1, "keep", "{rows:?}");
    assert!(wt.join("target").exists() && elsewhere.join("target").exists());
}

#[test]
fn a_path_that_changes_between_the_check_and_the_deletion_is_not_deleted() {
    let world_slot: std::sync::Arc<Mutex<Option<PathBuf>>> = std::sync::Arc::new(Mutex::new(None));
    let slot = world_slot.clone();
    let swaps = std::sync::Arc::new(Mutex::new(0u32));
    let counted = swaps.clone();
    // The second time lsof is asked, the first pass has chosen and the second is about to: the target becomes a symlink.
    let lsof: Handler = Box::new(move |_| {
        let mut count = counted.lock().expect("count");
        *count += 1;
        if *count == 2 {
            let wt = slot.lock().expect("slot").clone().expect("worktree");
            let outside = wt.parent().expect("parent").join("outside-of-worktree");
            std::fs::rename(wt.join("target"), &outside).expect("move away");
            std::os::unix::fs::symlink(&outside, wt.join("target")).expect("swap in a link");
        }
        reply(1, "", "")
    });
    let world = World::new(Box::new(|api| reply(0, &pull(api.split('/').nth(4).unwrap_or_default(), true, "main", "main"), "")), lsof, plenty());
    let wt = world.worktree("race");
    *world_slot.lock().expect("slot") = Some(wt.clone());
    let rows = world.run(true);
    let row = find(&rows, "race/target");
    assert_eq!((row.1.as_str(), row.2.as_str()), ("failed", "the path changed or is not what was checked; nothing was deleted"), "{rows:?}");
    assert!(wt.parent().expect("parent").join("outside-of-worktree/debug/app").exists(), "what the link points at is untouched");
    assert_eq!(*swaps.lock().expect("count"), 2);
}

#[test]
fn the_deletion_refuses_a_path_that_is_not_what_was_checked() {
    static HEADS: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let world = merged_world(&HEADS);
    let wt = world.worktree("guarded");
    let other = world.worktree("other");
    let projects = world.projects();
    let outside = world.home().join("outside");
    std::fs::create_dir_all(outside.join("target")).expect("outside");
    let guard = |worktree: &Path, target: &Path| build_output::guard(&projects, worktree, target);
    assert_eq!(guard(&wt, &wt.join("target")), Ok(()));
    let refused = "the path changed or is not what was checked; nothing was deleted";
    // outside its worktree, in another worktree, the worktree itself, and not named target
    assert_eq!(guard(&wt, &other.join("target")), Err("the path is not inside its worktree".to_string()));
    assert_eq!(guard(&wt, &wt), Err(refused.to_string()));
    assert_eq!(guard(&wt, &wt.join("target/debug")), Err(refused.to_string()));
    assert_eq!(guard(&wt, &wt.join("target/../Cargo.toml")), Err(refused.to_string()));
    // a symlink in place of the target, and a symlink above it
    std::fs::rename(wt.join("target"), world.home().join("moved")).expect("move");
    std::os::unix::fs::symlink(outside.join("target"), wt.join("target")).expect("link");
    assert_eq!(guard(&wt, &wt.join("target")), Err(refused.to_string()));
    std::fs::remove_file(wt.join("target")).expect("unlink");
    std::fs::create_dir_all(other.join("src")).expect("src");
    std::os::unix::fs::symlink(&outside, other.join("src/up")).expect("link");
    assert_eq!(guard(&other, &other.join("src/up/target")), Err(refused.to_string()));
    // a worktree outside the layout, and the projects folder itself
    assert!(guard(&projects, &projects.join("target")).is_err());
    assert!(guard(&wt.join("missing"), &wt.join("missing/target")).is_err());
    assert!(outside.join("target").exists());
}

#[test]
fn an_empty_or_root_path_is_refused_by_the_guard() {
    let world = World::new(Box::new(|_| reply(0, "[]", "")), never_open(), plenty());
    let projects = world.projects();
    let root = Path::new("/");
    assert!(build_output::guard(&projects, root, &root.join("target")).is_err());
    assert!(build_output::guard(&projects, Path::new(""), Path::new("")).is_err());
    assert!(build_output::guard(&projects, &projects, &projects).is_err());
    assert!(build_output::guard(Path::new(""), Path::new(""), Path::new("target")).is_err());
}

#[test]
fn the_command_line_lists_prints_a_table_and_validates_its_flags() {
    static HEADS: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let world = merged_world(&HEADS);
    let wt = world.worktree("cli");
    HEADS.lock().expect("heads").push(head_of(&wt));
    let projects = world.projects().to_string_lossy().into_owned();
    let table = cli(&world.runtime, &["worktrees", "build-output"]);
    assert_eq!(table.exit_code, 0, "{}", table.stderr);
    assert!(table.stdout.contains("would delete") && table.stdout.contains("a dry run:") && table.stdout.contains("add --delete"), "{}", table.stdout);
    let as_json = cli(&world.runtime, &["worktrees", "build-output", "--json", "--projects", &projects, "--idle-minutes", "5"]);
    let parsed = json::parse(&as_json.stdout).expect("JSON");
    assert_eq!(parsed.as_object().and_then(|object| object.get("dry_run")), Some(&Value::Bool(true)));
    let deleted = cli(&world.runtime, &["worktrees", "build-output", "--delete"]);
    assert!(deleted.stdout.contains("deleted") && deleted.stdout.contains("freed "), "{}", deleted.stdout);
    assert!(!wt.join("target").exists());
    for bad in [&["worktrees", "build-output", "--nope"][..], &["worktrees", "build-output", "--projects"], &["worktrees", "build-output", "--idle-minutes", "x"], &["disk", "status", "--delete"]] {
        let result = cli(&world.runtime, bad);
        assert_eq!(result.exit_code, 1, "{bad:?}");
    }
    let mut input = Object::new();
    input.set("idle_minutes", Value::str("soon"));
    assert_eq!(build_output::command(&input, &world.runtime).expect_err("refused").code, "invalid-input");
    let no_home = Runtime { env: HashMap::new(), ..super::catalog::sandbox_runtime(&Sandbox::new(), None) };
    assert_eq!(build_output::command(&Object::new(), &no_home).expect_err("no home").code, "unexpected");
    let refused = cli(&no_home, &["worktrees", "build-output"]);
    assert_eq!((refused.exit_code, refused.stdout.contains("\"code\":\"unexpected\"")), (1, true), "{}", refused.stdout);
}

// ----- free space -----

fn space_world(kib: u64) -> World {
    World::new(Box::new(|_| reply(0, "[]", "")), never_open(), Box::new(move |_| df_line("/System/Volumes/Data", kib)))
}

#[test]
fn thresholds_have_documented_defaults_and_the_environment_sets_them() {
    let none = HashMap::new();
    assert_eq!(disk_space::thresholds(&none), (disk_space::Thresholds { warn: 20 * GIB, refuse: 10 * GIB }, Vec::new()));
    let env = HashMap::from([("AGENT_KIT_DISK_WARN_GIB".to_string(), "50".to_string()), ("AGENT_KIT_DISK_REFUSE_GIB".to_string(), "lots".to_string())]);
    let (limits, notes) = disk_space::thresholds(&env);
    assert_eq!(limits, disk_space::Thresholds { warn: 50 * GIB, refuse: 10 * GIB });
    assert_eq!(notes, ["AGENT_KIT_DISK_REFUSE_GIB=lots is not a whole number of GiB; 10 holds"]);
    // A refusal level above the warning level is lowered to it, with a note; with the warning off it stands.
    let above = HashMap::from([("AGENT_KIT_DISK_REFUSE_GIB".to_string(), "30".to_string())]);
    let (limits, notes) = disk_space::thresholds(&above);
    assert_eq!(limits, disk_space::Thresholds { warn: 20 * GIB, refuse: 20 * GIB });
    assert_eq!(notes, ["the refusal level of 30 GiB is above the warning level of 20 GiB; runs are refused from the warning level"]);
    let no_warning = HashMap::from([("AGENT_KIT_DISK_WARN_GIB".to_string(), "0".to_string()), ("AGENT_KIT_DISK_REFUSE_GIB".to_string(), "30".to_string())]);
    assert_eq!(disk_space::thresholds(&no_warning), (disk_space::Thresholds { warn: 0, refuse: 30 * GIB }, Vec::new()));
}

#[test]
fn a_run_below_the_lower_threshold_is_refused_and_below_the_upper_one_only_warns() {
    let kib = |gib: u64| gib * GIB / 1024;
    let low = space_world(kib(2));
    let refused = commands::run(Command::Run, "run", &Object::new(), &low.runtime).expect_err("refused");
    assert_eq!(refused.code, "low-disk-space");
    assert!(refused.message.contains("worktrees build-output") && refused.message.contains("10.0 GiB level at which new runs are refused"), "{}", refused.message);
    let batch = commands::run(Command::Batch, "batch", &Object::new(), &low.runtime).expect_err("refused");
    assert_eq!(batch.code, "low-disk-space");
    // Between the thresholds a run is admitted (and fails later, for the empty input, with some other error).
    let between = space_world(kib(15));
    assert_ne!(commands::run(Command::Run, "run", &Object::new(), &between.runtime).expect_err("empty input").code, "low-disk-space");
    // Setting a threshold to 0 turns it off.
    let mut off = space_world(kib(2));
    off.runtime.env.remove("TMPDIR");
    off.runtime.env.insert("AGENT_KIT_DISK_REFUSE_GIB".to_string(), "0".to_string());
    assert!(disk_space::admit(&Object::new(), &off.runtime).is_ok());
}

#[test]
fn the_repositories_a_run_or_batch_names_are_checked_too() {
    let world = World::new(Box::new(|_| reply(0, "[]", "")), never_open(), Box::new(|path| if path.contains("/work") { df_line("/Volumes/Work", 1024) } else { df_line("/", 100 * GIB / 1024) }));
    std::fs::create_dir_all(world.home().join("work")).expect("work");
    let repo = world.home().join("work").to_string_lossy().into_owned();
    let mut input = Object::new();
    input.set("delegations", Value::Arr(vec![json::object(vec![("repo", Value::str(&repo))]), Value::Num(1.0)]));
    let refused = disk_space::admit(&input, &world.runtime).expect_err("refused");
    assert!(refused.message.contains("/Volumes/Work"), "{}", refused.message);
    let mut single = Object::new();
    single.set("repo", Value::str(&repo));
    assert!(disk_space::admit(&single, &world.runtime).is_err());
    assert!(disk_space::admit(&Object::new(), &world.runtime).is_ok());
}

#[test]
fn a_space_check_that_fails_warns_and_never_blocks() {
    for df in [
        Box::new(|_: &str| Err("ENOENT".to_string())) as Handler,
        Box::new(|_| reply(1, "", "df: nope")),
        Box::new(|_| Ok(ProcessResult { stdout: String::new(), stderr: String::new(), exit_code: 0, timed_out: true })),
        Box::new(|_| reply(0, "", "")),
        Box::new(|_| reply(0, "Filesystem 1024-blocks\nshort line\n", "")),
        Box::new(|_| reply(0, "Filesystem 1024-blocks Used Available Capacity Mounted on\n/dev/x 1 1 many 1% /\n", "")),
    ] {
        let world = World::new(Box::new(|_| reply(0, "[]", "")), never_open(), df);
        assert!(disk_space::admit(&Object::new(), &world.runtime).is_ok());
        let status = disk_space::status(&world.runtime).expect("status");
        let text = disk_space::table(&status);
        assert!(text.contains("warning: free space of") && text.contains("could not be checked") && text.contains("nothing is blocked"), "{text}");
    }
}

#[test]
fn status_cancel_and_the_cleanup_commands_work_when_space_is_low() {
    let world = space_world(1024);
    let state = disk_space::status(&world.runtime).expect("status");
    let text = disk_space::table(&state);
    assert!(text.contains("(/System/Volumes/Data): 0.0 GiB free, low") && text.contains("warning:") && text.contains("worktrees build-output"), "{text}");
    for args in [&["status", "run-1"][..], &["cancel", "run-1"], &["ps"], &["gc", "--dry-run"], &["worktrees", "clean", "--json", r#"{"all": true}"#], &["worktrees", "build-output"]] {
        let result = cli(&world.runtime, args);
        assert!(!result.stdout.contains("low-disk-space") && !result.stderr.contains("low-disk-space"), "{args:?}: {} {}", result.stdout, result.stderr);
    }
    let result = cli(&world.runtime, &["disk", "status", "--json"]);
    assert_eq!(result.exit_code, 0);
    assert!(result.stdout.contains("\"level\": \"low\"") && result.stdout.contains("refuse_bytes"), "{}", result.stdout);
    let plain = cli(&world.runtime, &["disk", "status"]);
    assert!(plain.stdout.contains("free, low"), "{}", plain.stdout);
    let calls = world.calls();
    assert!(calls.iter().any(|call| call.starts_with("df -Pk")), "{calls:?}");
}

#[test]
fn volumes_sharing_a_mount_are_read_once_and_a_missing_directory_is_read_through_its_parent() {
    let world = space_world(100 * GIB / 1024);
    let paths = vec!["/nonexistent/deeper/still".to_string(), "/tmp".to_string()];
    let readings = disk_space::check(world.runtime.process.as_ref(), &disk_space::Thresholds { warn: 20 * GIB, refuse: 10 * GIB }, &paths);
    assert_eq!(readings.len(), 1);
    assert_eq!(readings[0].level, disk_space::Level::Ok);
    assert!(disk_space::warning(&readings[0], &disk_space::Thresholds { warn: 0, refuse: 0 }).is_none());
    let calls = world.calls();
    assert_eq!(calls.iter().filter(|call| call.starts_with("df -Pk /")).count(), 2, "{calls:?}");
    assert_eq!(disk_space::table(&Value::Null), "\n");
    assert_eq!(build_output::table(&Value::Null).lines().count(), 1);
    let nowhere = disk_space::check(world.runtime.process.as_ref(), &disk_space::Thresholds { warn: 0, refuse: 0 }, &[String::new()]);
    assert_eq!(nowhere.len(), 1);
}

#[test]
fn a_target_that_stops_being_deletable_or_vanishes_between_the_two_checks_is_not_deleted() {
    for vanish in [false, true] {
        let counted = std::sync::Arc::new(Mutex::new(0u32));
        let (gh_count, lsof_count) = (counted.clone(), counted.clone());
        let slot: std::sync::Arc<Mutex<Option<PathBuf>>> = std::sync::Arc::new(Mutex::new(None));
        let gone = slot.clone();
        let gh: Handler = Box::new(move |api| {
            let mut count = gh_count.lock().expect("count");
            *count += 1;
            // The first pass finds the pull request merged; the second does not.
            let body = if *count == 1 { pull(api.split('/').nth(4).unwrap_or_default(), true, "main", "main") } else { "[]".to_string() };
            reply(0, &body, "")
        });
        let lsof: Handler = Box::new(move |_| {
            if *lsof_count.lock().expect("count") > 1 {
                return reply(1, "", "");
            }
            let wt = gone.lock().expect("slot").clone().expect("worktree");
            if vanish {
                std::fs::remove_dir_all(wt.join("target")).expect("vanish");
            }
            reply(1, "", "")
        });
        let world = World::new(gh, lsof, plenty());
        let wt = world.worktree("shifting");
        *slot.lock().expect("slot") = Some(wt.clone());
        let rows = world.run(true);
        let row = find(&rows, "shifting/target");
        assert_eq!(row.1, "failed", "{rows:?}");
        assert!(row.2.contains(if vanish { "it is gone" } else { "it changed since the first check" }), "{rows:?}");
        assert_eq!(wt.join("target").exists(), !vanish);
    }
}

#[test]
fn a_refusal_level_above_the_warning_level_refuses_from_the_warning_level() {
    let world = space_world(15 * GIB / 1024);
    let mut world = world;
    world.runtime.env.insert("AGENT_KIT_DISK_REFUSE_GIB".to_string(), "30".to_string());
    let refused = disk_space::admit(&Object::new(), &world.runtime).expect_err("refused at the warning level");
    assert_eq!(refused.code, "low-disk-space");
}

#[test]
fn what_is_moved_aside_before_the_removal_is_checked_and_put_back_when_it_is_not_the_build_output() {
    let sandbox = Sandbox::new();
    let root = PathBuf::from(sandbox.text());
    let outside = root.join("outside");
    std::fs::create_dir_all(&outside).expect("outside");
    std::fs::write(outside.join("precious"), "x").expect("file");
    // a symlink in the place of target: moved, found out, put back; its destination is untouched
    std::os::unix::fs::symlink(&outside, root.join("target")).expect("link");
    let refused = build_output::take_aside(&root.join("target")).expect_err("a link");
    assert!(refused.contains("not the checked build output"), "{refused}");
    assert!(std::fs::symlink_metadata(root.join("target")).expect("restored").is_symlink() && outside.join("precious").exists());
    // a directory without the tag is put back too
    std::fs::remove_file(root.join("target")).expect("unlink");
    std::fs::create_dir_all(root.join("target")).expect("dir");
    assert!(build_output::take_aside(&root.join("target")).is_err() && root.join("target").is_dir());
    // a tagged directory is moved aside; a missing one is an error
    std::fs::write(root.join("target/CACHEDIR.TAG"), "Signature: 8a477f597d28d172789f06886806bc55\n").expect("tag");
    let aside = build_output::take_aside(&root.join("target")).expect("moved");
    assert!(aside.join("CACHEDIR.TAG").exists() && !root.join("target").exists());
    assert!(build_output::take_aside(&root.join("target")).is_err());
}
