//! git, asked for a path's repository root and its remotes, and for the worktrees of it: the ones a writing
//! run watches, the one it works in, and what that worktree has staged. It starts nothing else.
//!
//! Every call runs hardened, and no call runs in a worktree by letting git find the repository through the
//! worktree's `.git` pointer, which a delegate can rewrite (issue 1082, `git_seal`). The hardening:
//!
//! - every `GIT_*` variable of the caller is dropped, and git never prompts or takes optional locks;
//! - `core.fsmonitor`, `core.hooksPath`, `core.pager`, `core.sshCommand`, `core.askPass`, `core.editor`,
//!   `core.attributesFile`, `diff.external`, `credential.helper`, `protocol.allow` and every named protocol are set at
//!   command-line level (`GIT_CONFIG_COUNT`, the same level as `git -c`), which outranks every config file, so
//!   none of the programs a config can name is started, and no attribute file the config names is read;
//! - in a worktree the gateway made, git runs against the gateway's own copy of the worktree's git directory
//!   (`--git-dir`, `--work-tree`), whose `commondir` file names the real common directory, so a file a delegate
//!   wrote (`config.worktree`, `info`, a `commondir`, an index) is never one git reads; `--attr-source` is the
//!   empty tree, so no `.gitattributes` in the worktree can pick a clean, smudge, textconv or diff driver, and
//!   the system attributes are off. The owner's own config files (repository, global, system) stay trusted: a
//!   delegate's sandbox does not reach them, and dropping them would change what a run stages
//!   (`core.excludesFile`, `core.autocrlf`). A driver they define is therefore never selected by worktree content;
//! - a path the gateway recorded nothing for is refused by every call that reads or writes a worktree, `status`
//!   included.
//!
//! This needs a git with `--attr-source` (2.40 or later); an older one is refused up front, before a worktree
//! is made, with `git-too-old`.

use crate::adapters::git_seal::{self, Parts, Sealed, TAMPERED, UNRECORDED};
use crate::ports::{Git, GitRemote};
use std::collections::HashMap;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// The git a gateway needs: `--attr-source` appeared in 2.40.
pub const MINIMUM_GIT: (u32, u32) = (2, 40);

/// Starts the message of a refusal because the git on `PATH` is older than `MINIMUM_GIT`.
pub const GIT_TOO_OLD: &str = "git-too-old";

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
pub const HARDENING: [(&str, &str); 19] = [
    ("core.fsmonitor", "false"),
    ("core.hooksPath", "/dev/null"),
    ("core.pager", "cat"),
    ("core.sshCommand", ""),
    ("core.askPass", ""),
    ("core.editor", "true"),
    ("core.attributesFile", "/dev/null"),
    ("core.commitGraph", "false"),
    ("diff.external", ""),
    ("credential.helper", ""),
    ("protocol.allow", "never"),
    ("protocol.file.allow", "never"),
    ("protocol.git.allow", "never"),
    ("protocol.http.allow", "never"),
    ("protocol.https.allow", "never"),
    ("protocol.ssh.allow", "never"),
    ("protocol.ext.allow", "never"),
    ("submodule.recurse", "false"),
    ("diff.ignoreSubmodules", "dirty"),
];

/// How a call is pinned: the git directory it runs against, and the tree standing in for in-tree attributes.
struct Pin<'a> {
    git_dir: &'a str,
    attr_source: Option<&'a str>,
}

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
    fn seal_new(&self, repo: &str, path: &str, base_oid: &str, branch: Option<&str>) -> Result<(), String> {
        if let Err(message) = self.record_made(repo, path, base_oid, branch) {
            let _ = self.run_for_repo(repo, &["worktree", "unlock", path], self.timeout_ms);
            let _ = self.run_for_repo(repo, &["worktree", "remove", "--force", path], WORKTREE_TIMEOUT_MS);
            let _ = remove_tree(path);
            let _ = self.run(repo, &["worktree", "prune"]);
            git_seal::forget(path);
            if let Ok(common) = self.common_of(repo) {
                let _ = remove_tree(&copy_path(&common, path));
            }
            return Err(message);
        }
        Ok(())
    }

    /// git at a repository the owner named, found the way git always found it, hardened. Never for a worktree.
    fn run(&self, path: &str, args: &[&str]) -> Result<Answer, String> {
        self.spawn(path, None, args, self.timeout_ms)
    }

    fn run_for_repo(&self, path: &str, args: &[&str], timeout_ms: u64) -> Result<Answer, String> {
        self.spawn(path, None, args, timeout_ms)
    }

    /// git in a worktree the gateway recorded, pinned to the record and checked before and after: a path it
    /// recorded nothing for is refused, since git would have to find its repository through a pointer nobody
    /// pinned, and a worktree that changed under the call is `worktree-git-tampered`, never an answer.
    fn run_sealed(&self, path: &str, args: &[&str], timeout_ms: u64) -> Result<Answer, String> {
        let Some(sealed) = git_seal::lookup(path) else {
            return Err(unrecorded(path));
        };
        git_seal::verify(path, &sealed)?;
        let answer = self.spawn(path, Some(&sealed), args, timeout_ms)?;
        git_seal::verify(path, &sealed)?;
        Ok(answer)
    }

    /// The repository's common directory, as an absolute canonical path, asked of the repository the owner named.
    fn common_of(&self, repo: &str) -> Result<String, String> {
        let common = self.discover(repo, &["rev-parse", "--path-format=absolute", "--git-common-dir"])?;
        std::fs::canonicalize(&common).map(|path| path.to_string_lossy().into_owned()).map_err(|error| format!("{common}: {error}"))
    }

    /// Refuses a git older than `MINIMUM_GIT`, or one that cannot say its version, before anything is recorded.
    fn check_version(&self) -> Result<(), String> {
        let answer = self.spawn("/", None, &["--version"], self.timeout_ms)?;
        if answer.exit_code != 0 {
            return Err(words(&answer));
        }
        match parse_version(&answer.stdout) {
            Some(version) if version >= MINIMUM_GIT => Ok(()),
            Some((major, minor)) => Err(format!("{GIT_TOO_OLD}: git {major}.{minor} cannot pin a worktree's attributes; the gateway needs git {}.{} or later", MINIMUM_GIT.0, MINIMUM_GIT.1)),
            None => Err(format!("{GIT_TOO_OLD}: cannot read the version of git from {:?}", answer.stdout.trim())),
        }
    }

    /// Records a worktree git has just made: a copy of its git directory in the gateway's own directory, and
    /// everything the delegate could change beside the real one.
    fn record_made(&self, repo: &str, path: &str, base_oid: &str, branch: Option<&str>) -> Result<Sealed, String> {
        self.check_version()?;
        let common = self.common_of(repo)?;
        let real_git_dir = registered_git_dir(&common, path)?;
        let copy = copy_path(&common, path);
        copy_git_dir(&real_git_dir, &common, &copy)?;
        let empty_tree = self.empty_tree(path, &copy)?;
        git_seal::record(
            path,
            Parts { git_dir: copy.clone(), real_git_dir, common_dir: common, empty_tree, base_oid: Some(base_oid.to_string()), branch: branch.map(str::to_string), copy: Some(copy) },
        )
    }

    /// Records a checkout the gateway only watches: its git directory is the one the repository registers for
    /// it, not the one its `.git` names.
    fn record_watched(&self, repo: &str, path: &str) -> Result<Sealed, String> {
        self.check_version()?;
        let common = self.common_of(repo)?;
        let real_git_dir = registered_git_dir(&common, path)?;
        let empty_tree = self.empty_tree(path, &real_git_dir)?;
        git_seal::record(path, Parts { git_dir: real_git_dir.clone(), real_git_dir, common_dir: common, empty_tree, base_oid: None, branch: None, copy: None })
    }

    /// The empty tree's id in the repository's hash.
    fn empty_tree(&self, path: &str, git_dir: &str) -> Result<String, String> {
        let answer = self.spawn_pinned(path, Some(&Pin { git_dir, attr_source: None }), &["hash-object", "-t", "tree", "--stdin"], self.timeout_ms)?;
        let text = answer.stdout.trim();
        if answer.exit_code != 0 || text.is_empty() {
            return Err(words(&answer));
        }
        Ok(text.to_string())
    }

    fn discover(&self, path: &str, args: &[&str]) -> Result<String, String> {
        let answer = self.spawn(path, None, args, self.timeout_ms)?;
        let text = answer.stdout.trim();
        if answer.exit_code != 0 || text.is_empty() {
            return Err(words(&answer));
        }
        Ok(text.to_string())
    }

    /// The commit `rev` names in the repository the owner named, as an object id.
    fn resolve_commit(&self, repo: &str, rev: &str) -> Result<String, String> {
        let spec = format!("{rev}^{{commit}}");
        let answer = self.spawn(repo, None, &["rev-parse", "--verify", "--end-of-options", &spec], self.timeout_ms)?;
        let oid = answer.stdout.trim();
        if answer.exit_code != 0 || oid.is_empty() || !oid.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            // A name git cannot turn into a commit is said as `worktree add` always said it.
            if answer.exit_code != 0 && (answer.stderr.contains("Needed a single revision") || answer.stderr.contains("unknown revision")) {
                return Err(format!("fatal: invalid reference: {rev}"));
            }
            return Err(format!("{rev}: {}", words(&answer)));
        }
        Ok(oid.to_string())
    }

    fn spawn(&self, path: &str, sealed: Option<&Sealed>, args: &[&str], timeout_ms: u64) -> Result<Answer, String> {
        match sealed {
            Some(sealed) => {
                if sealed.empty_tree.is_empty() {
                    return Err(format!("{TAMPERED}: the record of {path} holds no attribute source"));
                }
                self.spawn_pinned(path, Some(&Pin { git_dir: &sealed.git_dir, attr_source: Some(&sealed.empty_tree) }), args, timeout_ms)
            }
            None => self.spawn_pinned(path, None, args, timeout_ms),
        }
    }

    fn spawn_pinned(&self, path: &str, pin: Option<&Pin>, args: &[&str], timeout_ms: u64) -> Result<Answer, String> {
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
        env.insert("GIT_ATTR_NOSYSTEM".to_string(), "1".to_string());
        env.insert("GIT_ALLOW_PROTOCOL".to_string(), "none".to_string());
        env.insert("GIT_NO_REPLACE_OBJECTS".to_string(), "1".to_string());
        if let Some(pin) = pin {
            if let Some(source) = pin.attr_source {
                command.arg(format!("--attr-source={source}"));
            }
            command.arg(format!("--git-dir={}", pin.git_dir)).arg(format!("--work-tree={path}"));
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

fn unrecorded(path: &str) -> String {
    format!("{path}: {UNRECORDED}: the gateway recorded no git directory for it, and runs git only in a worktree it made or sealed")
}

/// `git version 2.54.0 (Apple Git-157)` as `(2, 54)`.
fn parse_version(text: &str) -> Option<(u32, u32)> {
    let number = text.split_whitespace().find(|word| word.starts_with(|c: char| c.is_ascii_digit()))?;
    let mut parts = number.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    Some((major, minor))
}

/// Where the gateway keeps its copy of a worktree's git directory: under the common directory's `model-gateway`
/// folder, which no sandbox grant names (the grants name parts of the common directory, never the whole), one
/// folder per worktree path.
fn copy_path(common: &str, worktree: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in worktree.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    let name = worktree.rsplit('/').find(|part| !part.is_empty()).unwrap_or("worktree");
    format!("{common}/model-gateway/git-seals/{name}-{hash:016x}")
}

/// The per-worktree git directory the repository's own registry holds for the worktree at `path`, which the
/// worktree's `.git` must agree with. Never read from the pointer alone: a pointer a delegate rewrote is refused.
fn registered_git_dir(common: &str, path: &str) -> Result<String, String> {
    let canonical = |text: &str| std::fs::canonicalize(text).map(|found| found.to_string_lossy().into_owned()).map_err(|error| format!("{text}: {error}"));
    let tree = canonical(path)?;
    let dot_git = format!("{path}/.git");
    let kind = std::fs::symlink_metadata(&dot_git).map_err(|error| format!("{dot_git}: {error}"))?;
    if kind.is_dir() {
        let own = canonical(&dot_git)?;
        return if own == common { Ok(own) } else { Err(format!("{dot_git} is a directory that is not the repository's own ({common})")) };
    }
    let git_seal::FileState::Text(pointer) = git_seal::read_state(&dot_git) else {
        return Err(format!("{dot_git} is neither a file nor a directory the gateway can read"));
    };
    let named = pointer.trim().strip_prefix("gitdir:").map(str::trim).ok_or_else(|| format!("{dot_git} does not name a git directory"))?;
    let mut registered = None;
    if let Ok(entries) = std::fs::read_dir(format!("{common}/worktrees")) {
        for entry in entries.flatten() {
            let dir = entry.path().to_string_lossy().into_owned();
            if let git_seal::FileState::Text(back) = git_seal::read_state(&format!("{dir}/gitdir")) {
                let owner = std::path::Path::new(back.trim()).parent().map(|parent| parent.to_string_lossy().into_owned());
                if owner.and_then(|owner| canonical(&owner).ok()).is_some_and(|owner| owner == tree) {
                    registered = canonical(&dir).ok();
                    break;
                }
            }
        }
    }
    let registered = registered.ok_or_else(|| format!("{path} is not a worktree the repository ({common}) registers"))?;
    if canonical(named)? != registered {
        return Err(format!("the .git of {path} names {named}, but the repository registers {registered} for it"));
    }
    Ok(registered)
}

/// The copy the gateway's git runs against: the worktree's `HEAD` and `index` as they are now, and a `commondir`
/// file naming the real common directory. Nothing else of the real git directory is copied, so no
/// `config.worktree`, `info` or hook a delegate wrote can be a file git reads.
fn copy_git_dir(real: &str, common: &str, copy: &str) -> Result<(), String> {
    remove_tree(copy)?;
    let seals = format!("{common}/model-gateway/git-seals");
    at(&seals, std::fs::create_dir_all(&seals))?;
    private(&seals)?;
    at(copy, std::fs::create_dir(copy))?;
    private(copy)?;
    let head = match git_seal::read_state(&format!("{real}/HEAD")) {
        git_seal::FileState::Text(text) => text,
        _ => return Err(format!("{real}/HEAD cannot be read")),
    };
    at(&format!("{copy}/HEAD"), std::fs::write(format!("{copy}/HEAD"), head))?;
    // The index is binary: a regular file is copied as it is, anything else there is refused.
    let index = format!("{real}/index");
    match present(&index)? {
        Some(kind) if kind.is_file() => at(&index, std::fs::copy(&index, format!("{copy}/index")).map(drop))?,
        Some(_) => return Err(format!("{index} is not a regular file")),
        None => {}
    }
    at(&format!("{copy}/commondir"), std::fs::write(format!("{copy}/commondir"), format!("{common}\n")))
}

/// An I/O failure with the path it concerns named.
pub(crate) fn at(path: &str, result: std::io::Result<()>) -> Result<(), String> {
    result.map_err(|error| format!("{path}: {error}"))
}

/// What `path` is, without following a symlink, or `None` for a path that is not there; any other failure to look is
/// an error.
pub(crate) fn present(path: &str) -> Result<Option<std::fs::Metadata>, String> {
    match std::fs::symlink_metadata(path) {
        Ok(kind) => Ok(Some(kind)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("{path}: {error}")),
    }
}

/// A directory only the gateway's user may enter.
fn private(dir: &str) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        at(dir, std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)))?;
    }
    Ok(())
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
        let removed = self.run_for_repo(repo, &["worktree", "remove", "--force", path], WORKTREE_TIMEOUT_MS)?;
        if removed.exit_code == 0 {
            self.forget(repo, path);
            return Ok(());
        }
        // A worktree git still knows but refuses to remove (the repository's own, or a locked one) is never deleted by hand.
        if removed.stderr.contains("main working tree") || removed.stderr.contains("locked working tree") {
            return Err(words(&removed));
        }
        // git no longer knows the worktree (its directory moved, or a lock was left): delete it by hand and prune.
        remove_tree(path)?;
        self.forget(repo, path);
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
        // Asked before the delegate runs (to grant what its sandbox may read or write) or of a repository the owner
        // named; a recorded worktree answers from its record, after the same check every call gets.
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
        self.check_version()?;
        self.clear_stale(repo)?;
        let base_oid = self.resolve_commit(repo, "HEAD")?;
        let answer = self.run_for_repo(repo, &["worktree", "add", "--detach", path, &base_oid], WORKTREE_TIMEOUT_MS)?;
        self.settle_add(repo, path, &answer)?;
        self.seal_new(repo, path, &base_oid, None)
    }

    fn git_dir(&self, path: &str) -> Result<String, String> {
        // The git directory the worktree's own `.git` names, which is the one a delegate's sandbox is given; the
        // copy the gateway's git runs against is never named to anyone.
        if let Some(sealed) = git_seal::lookup(path) {
            git_seal::verify(path, &sealed)?;
            return Ok(sealed.real_git_dir);
        }
        let answer = self.run(path, &["rev-parse", "--path-format=absolute", "--git-dir"])?;
        let git_dir = answer.stdout.trim();
        if answer.exit_code != 0 || git_dir.is_empty() {
            return Err(words(&answer));
        }
        Ok(git_dir.to_string())
    }

    fn create_worktree(&self, repo: &str, path: &str, branch: &str, base: &str) -> Result<(), String> {
        self.check_version()?;
        self.clear_stale(repo)?;
        // The base is pinned to a commit now: a ref a delegate could move is never what the run is compared with.
        let base_oid = self.resolve_commit(repo, base)?;
        let answer = self.run_for_repo(repo, &["worktree", "add", "-b", branch, path, &base_oid], WORKTREE_TIMEOUT_MS)?;
        self.settle_add(repo, path, &answer)?;
        self.seal_new(repo, path, &base_oid, Some(branch))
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
        let sealed = git_seal::lookup(path).ok_or_else(|| unrecorded(path))?;
        // A worktree the gateway made is compared with the commit its base named then, never with the ref of that
        // name now; a watched checkout has no such commit and takes the base as it is given.
        let against = sealed.base_oid.as_deref().or(base);
        let mut args = vec!["diff", "--cached", "--name-only", "-z"];
        if let Some(against) = against {
            args.extend(["--end-of-options", against, "--"]);
        }
        let answer = self.run_sealed(path, &args, self.timeout_ms)?;
        if answer.exit_code != 0 {
            return Err(words(&answer));
        }
        let mut names: Vec<String> = split_names(&answer.stdout);
        // What the delegate committed on its own branch counts too, so staging nothing new cannot hide it.
        if let (Some(base_oid), Some(branch)) = (&sealed.base_oid, &sealed.branch) {
            for name in self.committed(path, base_oid, branch, false)? {
                if !names.contains(&name) {
                    names.push(name);
                }
            }
            names.sort();
        }
        Ok(names)
    }

    fn added_files(&self, path: &str, base: &str) -> Result<Vec<String>, String> {
        let sealed = git_seal::lookup(path).ok_or_else(|| unrecorded(path))?;
        // Compared as `staged_files` compares: with the commit the run's base named when its worktree was made, and
        // with the base it is given when the gateway only watches the checkout.
        let against = sealed.base_oid.as_deref().unwrap_or(base);
        let answer = self.run_sealed(path, &["diff", "--cached", "--name-only", "-z", "--diff-filter=A", "--end-of-options", against, "--"], self.timeout_ms)?;
        if answer.exit_code != 0 {
            return Err(words(&answer));
        }
        let mut names: Vec<String> = split_names(&answer.stdout);
        // A Codex delegate may commit its new files instead of staging them, and those are new too.
        if let (Some(base_oid), Some(branch)) = (&sealed.base_oid, &sealed.branch) {
            for name in self.committed(path, base_oid, branch, true)? {
                if !names.contains(&name) {
                    names.push(name);
                }
            }
            names.sort();
        }
        Ok(names)
    }

    fn staged_diff(&self, path: &str, base: &str) -> Result<String, String> {
        let answer = self.run(path, &["diff", "--cached", "--no-color", "--no-ext-diff", "--no-textconv", "--end-of-options", base, "--"])?;
        if answer.exit_code != 0 {
            return Err(words(&answer));
        }
        Ok(answer.stdout)
    }

    fn list_worktrees(&self, repo: &str) -> Result<Vec<String>, String> {
        let answer = self.run(repo, &["worktree", "list", "--porcelain"])?;
        if answer.exit_code != 0 {
            return Err(words(&answer));
        }
        Ok(worktree_blocks(&answer.stdout))
    }

    fn seal(&self, repo: &str, path: &str) -> Result<(), String> {
        // A path already recorded is checked, never recorded again: a record is taken once, before a delegate runs.
        if let Some(sealed) = git_seal::lookup(path) {
            return git_seal::verify(path, &sealed);
        }
        self.record_watched(repo, path).map(|_| ())
    }

    fn verify_worktree(&self, path: &str) -> Result<(), String> {
        match git_seal::lookup(path) {
            Some(sealed) => git_seal::verify(path, &sealed),
            None => Err(unrecorded(path)),
        }
    }

    fn status(&self, path: &str) -> Result<String, String> {
        let answer = self.run_sealed(path, &["status", "--porcelain", "--ignore-submodules=all"], self.timeout_ms)?;
        if answer.exit_code != 0 {
            return Err(words(&answer));
        }
        Ok(answer.stdout)
    }
}

impl SystemGit {
    /// Forgets a worktree's record and deletes the copy of its git directory, also when this process holds no
    /// record (`worktrees clean` runs in a later process than the run).
    fn forget(&self, repo: &str, path: &str) {
        git_seal::forget(path);
        // No git is asked for the common directory: a repository's own `.git` directory is where copies of its
        // worktrees are kept; a repository that is itself a linked worktree leaves its copies to be pruned by hand.
        let dot_git = format!("{repo}/.git");
        if std::fs::symlink_metadata(&dot_git).is_ok_and(|kind| kind.is_dir()) {
            let _ = remove_tree(&copy_path(&dot_git, path));
        }
    }

    /// The files that differ between the run's base and the tip of its branch: the branch must still descend from
    /// the base, or the delegate rewrote its history and the run is `worktree-git-tampered`. `added_only` takes the
    /// files the branch makes new, which is all a `not_added` glob is held to.
    fn committed(&self, path: &str, base_oid: &str, branch: &str, added_only: bool) -> Result<Vec<String>, String> {
        let reference = format!("refs/heads/{branch}");
        let tip = self.run_sealed(path, &["rev-parse", "--verify", "--end-of-options", &reference], self.timeout_ms)?;
        if tip.exit_code != 0 {
            return Err(format!("{TAMPERED}: the branch {branch} of {path} is gone"));
        }
        let tip = tip.stdout.trim();
        if tip == base_oid {
            return Ok(Vec::new());
        }
        let descends = self.run_sealed(path, &["merge-base", "--is-ancestor", base_oid, tip], self.timeout_ms)?;
        if descends.exit_code != 0 {
            return Err(format!("{TAMPERED}: the branch {branch} of {path} no longer descends from the commit the run started from"));
        }
        let mut args = vec!["diff", "--name-only", "-z", "--no-ext-diff", "--no-textconv"];
        if added_only {
            args.push("--diff-filter=A");
        }
        args.extend([base_oid, tip, "--"]);
        let changed = self.run_sealed(path, &args, self.timeout_ms)?;
        if changed.exit_code != 0 {
            return Err(words(&changed));
        }
        Ok(split_names(&changed.stdout))
    }
}

fn split_names(stdout: &str) -> Vec<String> {
    stdout.split('\0').filter(|name| !name.is_empty()).map(str::to_string).collect()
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
    super::fs::remove_tree(std::path::Path::new(path)).map_err(|error| format!("{path}: cannot remove: {error}"))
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
