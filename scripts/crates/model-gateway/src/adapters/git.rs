//! git, asked for a path's repository root and its remotes, and for the worktrees of it: the ones a writing
//! run watches, the one it works in, and what that worktree has staged. It starts nothing else.
//!
//! Every call runs hardened, and no call runs in a worktree the gateway made by letting git find the repository
//! through the worktree's `.git` pointer, which a delegate can rewrite (issue 1082, `git_seal`). The hardening:
//!
//! - every `GIT_*` variable of the caller is dropped, and git never prompts or takes optional locks;
//! - `core.fsmonitor`, `core.hooksPath`, `core.pager`, `core.sshCommand`, `core.askPass`, `core.editor`,
//!   `diff.external`, `credential.helper` and `protocol.allow` are set at command-line level (`GIT_CONFIG_COUNT`,
//!   the same level as `git -c`), which outranks every config file, so none of the programs a config can name is
//!   started;
//! - in a worktree the gateway made, git gets `--git-dir`, `GIT_COMMON_DIR` and `--work-tree` explicitly from the
//!   record taken at creation, and `--attr-source=<empty tree>`, so no `.gitattributes` in the worktree can pick a
//!   clean, smudge, textconv or diff driver. The owner's own config files (repository, global, system) stay
//!   trusted: a delegate's sandbox does not reach them, and dropping them would change what a run stages
//!   (`core.excludesFile`, `core.autocrlf`). A driver they define is therefore never selected by worktree content.
//!
//! This needs a git with `--attr-source` (2.40 or later); an older git fails the call, which fails the run.

use crate::adapters::git_seal::{self, Sealed};
use crate::ports::{Git, GitRemote};
use std::collections::HashMap;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// How long git may take before the gateway gives up on it.
pub const TIMEOUT_MS: u64 = 10_000;

/// How long git may take to add or remove a worktree.
pub const WORKTREE_TIMEOUT_MS: u64 = 120_000;

/// git in the environment it was given (PATH decides which git).
pub struct SystemGit {
    pub env: HashMap<String, String>,
    pub timeout_ms: u64,
}

/// The config every call gets, as `GIT_CONFIG_COUNT` entries: the same level as `git -c key=value`, which outranks
/// every config file, without a word of it on git's command line (a test double that reads its arguments by
/// position sees the command it was always given).
const HARDENING: [(&str, &str); 11] = [
    ("core.fsmonitor", "false"),
    ("core.hooksPath", "/dev/null"),
    ("core.pager", "cat"),
    ("core.sshCommand", ""),
    ("core.askPass", ""),
    ("core.editor", "true"),
    ("diff.external", ""),
    ("credential.helper", ""),
    ("protocol.allow", "never"),
    ("submodule.recurse", "false"),
    ("diff.ignoreSubmodules", "dirty"),
];

struct Answer {
    exit_code: i32,
    stdout: String,
    stderr: String,
}

impl SystemGit {
    /// Unlocks and prunes the entries an interrupted `worktree add` left: registered `locked initializing` with the
    /// directory gone. They would fail every later `worktree add` of the repository.
    fn clear_stale(&self, repo: &str) -> Result<(), String> {
        let listing = self.run(repo, &["worktree", "list", "--porcelain"])?;
        if listing.exit_code != 0 {
            return Err(words(&listing));
        }
        for path in stale_locked(&listing.stdout) {
            let unlocked = self.run(repo, &["worktree", "unlock", &path])?;
            if unlocked.exit_code != 0 {
                return Err(words(&unlocked));
            }
        }
        let pruned = self.run(repo, &["worktree", "prune"])?;
        if pruned.exit_code == 0 {
            Ok(())
        } else {
            Err(words(&pruned))
        }
    }

    /// The end of a `worktree add`: its answer, and on a failure the entry git may have registered is unlocked and
    /// pruned away with its directory, so a failed creation leaves no worktree behind.
    fn settle_add(&self, repo: &str, path: &str, answer: &Answer) -> Result<(), String> {
        if answer.exit_code == 0 {
            return Ok(());
        }
        let _ = self.run(repo, &["worktree", "unlock", path]);
        let _ = remove_tree(path);
        let _ = self.run(repo, &["worktree", "prune"]);
        Err(words(answer))
    }

    /// Records a worktree git has just made, or removes it again when it cannot be recorded: a worktree whose git
    /// directory is not pinned is one the gateway could not safely run git in.
    fn seal_new(&self, repo: &str, path: &str) -> Result<(), String> {
        if let Err(message) = self.record(path) {
            let _ = self.run_for(repo, &["worktree", "unlock", path], self.timeout_ms);
            let _ = self.run_for(repo, &["worktree", "remove", "--force", path], WORKTREE_TIMEOUT_MS);
            let _ = remove_tree(path);
            let _ = self.run(repo, &["worktree", "prune"]);
            git_seal::forget(path);
            return Err(message);
        }
        Ok(())
    }

    fn run(&self, path: &str, args: &[&str]) -> Result<Answer, String> {
        self.run_for(path, args, self.timeout_ms)
    }

    /// git in `path`. A worktree the gateway recorded is checked and then given to git explicitly; any other path
    /// (a repository the owner named) is found by git the way it always was, hardened.
    fn run_for(&self, path: &str, args: &[&str], timeout_ms: u64) -> Result<Answer, String> {
        match git_seal::lookup(path) {
            Some(sealed) => {
                git_seal::verify(path, &sealed)?;
                self.spawn(path, Some(&sealed), args, timeout_ms)
            }
            None => self.spawn(path, None, args, timeout_ms),
        }
    }

    /// Like `run_for`, for the commands that read or write the worktree's files: a path the gateway did not record
    /// is refused, since git would have to find its repository through a pointer nobody pinned.
    fn run_sealed(&self, path: &str, args: &[&str], timeout_ms: u64) -> Result<Answer, String> {
        if git_seal::lookup(path).is_none() {
            return Err(format!("{path}: the gateway recorded no git directory for it, and runs git only in a worktree it made"));
        }
        self.run_for(path, args, timeout_ms)
    }

    /// Records the worktree at `path` as it is now: its per-worktree git directory, its common directory and what
    /// its `.git` holds. It must be called while nothing but the gateway has written the worktree.
    fn record(&self, path: &str) -> Result<Sealed, String> {
        git_seal::forget(path);
        let git_dir = self.discover(path, &["rev-parse", "--path-format=absolute", "--git-dir"])?;
        let common_dir = self.discover(path, &["rev-parse", "--path-format=absolute", "--git-common-dir"])?;
        let probe = git_seal::record(path, git_dir.clone(), common_dir.clone(), String::new())?;
        let empty_tree = self.discover_sealed(path, &probe, &["hash-object", "-t", "tree", "--stdin"])?;
        git_seal::record(path, git_dir, common_dir, empty_tree)
    }

    fn discover(&self, path: &str, args: &[&str]) -> Result<String, String> {
        let answer = self.spawn(path, None, args, self.timeout_ms)?;
        let text = answer.stdout.trim();
        if answer.exit_code != 0 || text.is_empty() {
            return Err(words(&answer));
        }
        Ok(text.to_string())
    }

    fn discover_sealed(&self, path: &str, sealed: &Sealed, args: &[&str]) -> Result<String, String> {
        let answer = self.spawn(path, Some(sealed), args, self.timeout_ms)?;
        let text = answer.stdout.trim();
        if answer.exit_code != 0 || text.is_empty() {
            return Err(words(&answer));
        }
        Ok(text.to_string())
    }

    fn spawn(&self, path: &str, sealed: Option<&Sealed>, args: &[&str], timeout_ms: u64) -> Result<Answer, String> {
        let mut command = Command::new("git");
        command.arg("-C").arg(path);
        let mut env: HashMap<String, String> = self.env.iter().filter(|(name, _)| !name.starts_with("GIT_")).map(|(name, value)| (name.clone(), value.clone())).collect();
        env.insert("GIT_CONFIG_COUNT".to_string(), HARDENING.len().to_string());
        for (index, (key, value)) in HARDENING.iter().enumerate() {
            env.insert(format!("GIT_CONFIG_KEY_{index}"), (*key).to_string());
            env.insert(format!("GIT_CONFIG_VALUE_{index}"), (*value).to_string());
        }
        env.insert("GIT_TERMINAL_PROMPT".to_string(), "0".to_string());
        env.insert("GIT_OPTIONAL_LOCKS".to_string(), "0".to_string());
        if let Some(sealed) = sealed {
            if !sealed.empty_tree.is_empty() {
                command.arg(format!("--attr-source={}", sealed.empty_tree));
            }
            command.arg(format!("--git-dir={}", sealed.git_dir)).arg(format!("--work-tree={path}"));
            env.insert("GIT_COMMON_DIR".to_string(), sealed.common_dir.clone());
        }
        let mut child = command
            .args(args)
            .env_clear()
            .envs(&env)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| format!("cannot run git: spawn git {}", if error.raw_os_error() == Some(2) { "ENOENT".to_string() } else { error.to_string() }))?;
        let mut out = child.stdout.take().expect("piped stdout");
        let mut err = child.stderr.take().expect("piped stderr");
        let stdout = std::thread::spawn(move || read_all(&mut out));
        let stderr = std::thread::spawn(move || read_all(&mut err));
        let started = Instant::now();
        let status = loop {
            if let Ok(Some(status)) = child.try_wait() {
                break status;
            }
            if started.elapsed() >= Duration::from_millis(timeout_ms) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("git did not answer within {timeout_ms} ms"));
            }
            std::thread::sleep(Duration::from_millis(2));
        };
        Ok(Answer { exit_code: status.code().unwrap_or(-1), stdout: stdout.join().unwrap_or_default(), stderr: stderr.join().unwrap_or_default() })
    }
}

fn read_all(source: &mut impl std::io::Read) -> String {
    let mut bytes = Vec::new();
    let _ = source.read_to_end(&mut bytes);
    String::from_utf8_lossy(&bytes).into_owned()
}

/// git's own words for a failure, or its exit code when it said nothing.
fn words(answer: &Answer) -> String {
    let message = answer.stderr.trim();
    if message.is_empty() {
        format!("git exited {}", answer.exit_code)
    } else {
        message.to_string()
    }
}

impl Git for SystemGit {
    fn root(&self, path: &str) -> Result<Option<String>, String> {
        let answer = self.run(path, &["rev-parse", "--show-toplevel"])?;
        if answer.exit_code == 0 {
            let root = answer.stdout.trim();
            if root.is_empty() {
                return Err("git answered with no repository root".to_string());
            }
            return Ok(Some(root.to_string()));
        }
        if answer.stderr.to_lowercase().contains("not a git repository") {
            return Ok(None);
        }
        Err(words(&answer))
    }

    fn remotes(&self, path: &str) -> Result<Vec<GitRemote>, String> {
        let answer = self.run(path, &["config", "--get-regexp", r"^remote\..*\.url$"])?;
        if answer.exit_code == 1 {
            return Ok(Vec::new());
        }
        if answer.exit_code != 0 {
            return Err(words(&answer));
        }
        Ok(answer.stdout.lines().filter_map(|line| parse_remote_line(line.trim())).collect())
    }

    fn remove_worktree(&self, repo: &str, path: &str) -> Result<(), String> {
        let removed = self.run_for(repo, &["worktree", "remove", "--force", path], WORKTREE_TIMEOUT_MS)?;
        if removed.exit_code == 0 {
            git_seal::forget(path);
            return Ok(());
        }
        // A worktree git still knows but refuses to remove (the repository's own, or a locked one) is never deleted by hand.
        if removed.stderr.contains("main working tree") || removed.stderr.contains("locked working tree") {
            return Err(words(&removed));
        }
        // git no longer knows the worktree (its directory moved, or a lock was left): delete it by hand and prune.
        remove_tree(path)?;
        git_seal::forget(path);
        let pruned = self.run(repo, &["worktree", "prune"])?;
        if pruned.exit_code == 0 {
            Ok(())
        } else {
            Err(words(&pruned))
        }
    }

    fn delete_branch(&self, repo: &str, branch: &str) -> Result<(), String> {
        let answer = self.run(repo, &["branch", "-D", branch])?;
        if answer.exit_code == 0 {
            Ok(())
        } else {
            Err(words(&answer))
        }
    }

    fn exec_path(&self) -> Result<String, String> {
        let answer = self.run("/", &["--exec-path"])?;
        let path = answer.stdout.trim();
        if answer.exit_code != 0 || path.is_empty() {
            return Err(words(&answer));
        }
        Ok(path.to_string())
    }

    fn common_dir(&self, path: &str) -> Result<String, String> {
        if let Some(sealed) = git_seal::lookup(path) {
            git_seal::verify(path, &sealed)?;
            return Ok(sealed.common_dir);
        }
        let answer = self.run(path, &["rev-parse", "--path-format=absolute", "--git-common-dir"])?;
        let common = answer.stdout.trim();
        if answer.exit_code != 0 || common.is_empty() {
            return Err(words(&answer));
        }
        Ok(common.to_string())
    }

    fn add_worktree(&self, repo: &str, path: &str) -> Result<(), String> {
        self.clear_stale(repo)?;
        let answer = self.run_for(repo, &["worktree", "add", "--detach", path, "HEAD"], WORKTREE_TIMEOUT_MS)?;
        self.settle_add(repo, path, &answer)?;
        self.seal_new(repo, path)
    }

    fn git_dir(&self, path: &str) -> Result<String, String> {
        if let Some(sealed) = git_seal::lookup(path) {
            git_seal::verify(path, &sealed)?;
            return Ok(sealed.git_dir);
        }
        let answer = self.run(path, &["rev-parse", "--path-format=absolute", "--git-dir"])?;
        let git_dir = answer.stdout.trim();
        if answer.exit_code != 0 || git_dir.is_empty() {
            return Err(words(&answer));
        }
        Ok(git_dir.to_string())
    }

    fn create_worktree(&self, repo: &str, path: &str, branch: &str, base: &str) -> Result<(), String> {
        self.clear_stale(repo)?;
        let answer = self.run_for(repo, &["worktree", "add", "-b", branch, path, base], WORKTREE_TIMEOUT_MS)?;
        self.settle_add(repo, path, &answer)?;
        self.seal_new(repo, path)
    }

    fn stage_all(&self, path: &str) -> Result<(), String> {
        let answer = self.run_sealed(path, &["add", "-A"], WORKTREE_TIMEOUT_MS)?;
        if answer.exit_code == 0 {
            Ok(())
        } else {
            Err(words(&answer))
        }
    }

    fn staged_files(&self, path: &str, base: Option<&str>) -> Result<Vec<String>, String> {
        let mut args = vec!["diff", "--cached", "--name-only", "-z"];
        if let Some(base) = base {
            args.extend(["--end-of-options", base, "--"]);
        }
        let answer = self.run_sealed(path, &args, self.timeout_ms)?;
        if answer.exit_code != 0 {
            return Err(words(&answer));
        }
        Ok(answer.stdout.split('\0').filter(|name| !name.is_empty()).map(str::to_string).collect())
    }

    fn list_worktrees(&self, repo: &str) -> Result<Vec<String>, String> {
        let answer = self.run(repo, &["worktree", "list", "--porcelain"])?;
        if answer.exit_code != 0 {
            return Err(words(&answer));
        }
        Ok(worktree_blocks(&answer.stdout))
    }

    fn seal(&self, path: &str) -> Result<(), String> {
        self.record(path).map(|_| ())
    }

    fn verify_worktree(&self, path: &str) -> Result<(), String> {
        match git_seal::lookup(path) {
            Some(sealed) => git_seal::verify(path, &sealed),
            None => Ok(()),
        }
    }

    fn status(&self, path: &str) -> Result<String, String> {
        let answer = self.run(path, &["status", "--porcelain", "--ignore-submodules=dirty"])?;
        if answer.exit_code != 0 {
            return Err(words(&answer));
        }
        Ok(answer.stdout)
    }
}

/// The worktrees a porcelain listing names, without the ones git marks `prunable`: a block is opened by its
/// `worktree <path>` line, and a worktree whose directory is gone is skipped rather than handed on to be
/// watched, where its status could not be read.
fn worktree_blocks(listing: &str) -> Vec<String> {
    let mut listed: Vec<(String, bool)> = Vec::new();
    let mut current: Option<(String, bool)> = None;
    for line in listing.split('\n') {
        if let Some(path) = line.strip_prefix("worktree ") {
            if let Some(block) = current.take() {
                listed.push(block);
            }
            current = Some((path.trim().to_string(), false));
        } else if line == "prunable" || line.starts_with("prunable ") {
            if let Some((path, _)) = current.take() {
                current = Some((path, true));
            }
        }
    }
    if let Some(block) = current {
        listed.push(block);
    }
    listed.into_iter().filter(|(_, prunable)| !prunable).map(|(path, _)| path).collect()
}

/// The worktrees a porcelain listing shows locked whose directory is not there any more.
fn stale_locked(listing: &str) -> Vec<String> {
    let mut stale = Vec::new();
    let mut current: Option<String> = None;
    for line in listing.split('\n') {
        if let Some(path) = line.strip_prefix("worktree ") {
            current = Some(path.trim().to_string());
        } else if line == "locked" || line.starts_with("locked ") {
            if let Some(path) = current.take().filter(|path| !std::path::Path::new(path).exists()) {
                stale.push(path);
            }
        }
    }
    stale
}

/// `rm -rf`: a path that is not there is already gone.
fn remove_tree(path: &str) -> Result<(), String> {
    let removed = match std::fs::symlink_metadata(path) {
        Ok(kind) if kind.is_dir() => std::fs::remove_dir_all(path),
        Ok(_) => std::fs::remove_file(path),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    };
    removed.map_err(|error| format!("{path}: cannot remove: {error}"))
}

/// `remote.<name>.url <url>`.
fn parse_remote_line(line: &str) -> Option<GitRemote> {
    let rest = line.strip_prefix("remote.")?;
    let (name_and_key, url) = rest.split_once(char::is_whitespace)?;
    let name = name_and_key.strip_suffix(".url")?;
    let url = url.trim();
    if name.is_empty() || url.is_empty() {
        return None;
    }
    Some(GitRemote { name: name.to_string(), url: url.to_string() })
}
