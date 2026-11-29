//! `worktrees build-output`: finds the Cargo build output that merged worktrees under
//! `~/Projects/<owner>/worktrees/<repo>/<name>` still hold. By default it only lists each path with its size and why
//! it would be deleted or kept; `--delete` removes what the list says to delete.
//!
//! Whenever a check is missing, fails or is unclear, the files stay and the reason says so. What may go is a
//! directory named `target`, with a valid `CACHEDIR.TAG`, ignored by git and holding no tracked file, inside a linked
//! worktree that is clean, not locked, whose HEAD is the head commit of a merged pull request (a squash merge
//! included), and that nothing has open and nothing wrote to lately. Symlinks are never followed. Shared build
//! folders (`~/.cache/*-target`) are reported and never deleted.

use crate::error::GatewayError;
use crate::git_remote::parse_remote;
use crate::json::{self, Object, Value};
use crate::ports::{Process, ProcessResult, Runtime};
use std::collections::HashSet;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// What a Cargo target directory's `CACHEDIR.TAG` starts with (https://bford.info/cachedir/).
const CACHEDIR_SIGNATURE: &str = "Signature: 8a477f597d28d172789f06886806bc55";
/// A write younger than this many minutes keeps the build output, unless the input says otherwise.
pub const DEFAULT_IDLE_MINUTES: u64 = 10;
const GIT_TIMEOUT_MS: u64 = 30_000;
const GH_TIMEOUT_MS: u64 = 30_000;
const LSOF_TIMEOUT_MS: u64 = 120_000;
const MAX_DEPTH: usize = 6;

/// One path the command looked at, and what it did or would do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub path: String,
    pub size: u64,
    /// `delete`, `keep`, `report`, `deleted` or `failed`.
    pub action: &'static str,
    pub reason: String,
    /// The worktree's HEAD when the check passed, so a deletion can tell it did not move.
    head: Option<String>,
}

impl Entry {
    fn keep(path: &Path, size: u64, reason: impl Into<String>) -> Entry {
        Entry { path: path.to_string_lossy().into_owned(), size, action: "keep", reason: reason.into(), head: None }
    }
}

/// What a tree weighs and when anything in it was last written.
struct Measure {
    size: u64,
    newest_ms: i64,
}

fn io<T>(result: std::io::Result<T>, path: &Path) -> Result<T, String> {
    result.map_err(|error| format!("{}: {error}", path.display()))
}

/// Disk use of a tree without following a symlink; a hard link is counted once.
fn measure(root: &Path) -> Result<Measure, String> {
    let (mut size, mut newest_ms, mut seen, mut stack) = (0u64, 0i64, HashSet::new(), vec![root.to_path_buf()]);
    while let Some(dir) = stack.pop() {
        for entry in io(fs::read_dir(&dir), &dir)? {
            let entry = io(entry, &dir)?;
            let meta = io(entry.metadata(), &entry.path())?;
            newest_ms = newest_ms.max(meta.mtime() * 1000 + meta.mtime_nsec() / 1_000_000);
            if meta.nlink() < 2 || seen.insert((meta.dev(), meta.ino())) {
                size += meta.blocks() * 512;
            }
            if meta.is_dir() {
                stack.push(entry.path());
            }
        }
    }
    Ok(Measure { size, newest_ms })
}

/// The entries of a directory, sorted, each with whether it is a symlink; none when it cannot be read.
fn children(dir: &Path) -> Vec<(PathBuf, bool, bool)> {
    let Ok(read) = fs::read_dir(dir) else { return Vec::new() };
    let mut found: Vec<(PathBuf, bool, bool)> = read.flatten().filter_map(|entry| entry.metadata().ok().map(|meta| (entry.path(), meta.is_dir(), meta.is_symlink()))).collect();
    found.sort();
    found
}

/// Every `target` below a worktree, as a symlink or a directory; it does not look inside `.git`, `node_modules`
/// or a `target` it found, and it goes `MAX_DEPTH` levels down.
fn candidates(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        for (path, is_dir, is_link) in children(&dir) {
            let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
            if name == "target" && (is_dir || is_link) {
                found.push(path);
            } else if is_dir && depth < MAX_DEPTH && name != ".git" && name != "node_modules" {
                stack.push((path, depth + 1));
            }
        }
    }
    found.sort();
    found
}

/// The linked worktrees: `<projects>/<owner>/worktrees/<repo>/<name>`, none of them reached through a symlink, with
/// a symlink in the place of a worktree listed so it can be reported.
fn worktrees(projects: &Path) -> Vec<(PathBuf, bool)> {
    let real = |dir: &Path| children(dir).into_iter().filter(|(_, is_dir, _)| *is_dir).map(|(path, _, _)| path).collect::<Vec<_>>();
    let mut found = Vec::new();
    for owner in real(projects) {
        for repo in real(&owner.join("worktrees")) {
            found.extend(children(&repo).into_iter().filter(|(_, is_dir, is_link)| *is_dir || *is_link).map(|(path, _, is_link)| (path, is_link)));
        }
    }
    found
}

fn run(process: &dyn Process, program: &str, args: &[&str], timeout_ms: u64) -> Result<ProcessResult, String> {
    let result = process.exec(program, args, Some(timeout_ms)).map_err(|reason| format!("{program} did not run ({reason})"))?;
    if result.timed_out {
        return Err(format!("{program} did not answer within {} s", timeout_ms / 1000));
    }
    Ok(result)
}

/// git's answer in a worktree; an `Err` when git did not run or exited with anything but 0 or `also_ok`.
fn git(process: &dyn Process, worktree: &Path, args: &[&str], also_ok: Option<i32>) -> Result<ProcessResult, String> {
    let dir = worktree.to_string_lossy();
    let mut all = vec!["-C", &dir];
    all.extend_from_slice(args);
    let result = run(process, "git", &all, GIT_TIMEOUT_MS)?;
    if result.exit_code != 0 && Some(result.exit_code) != also_ok {
        return Err(format!("git {} failed ({})", args.join(" "), result.stderr.trim()));
    }
    Ok(result)
}

fn field<'a>(value: &'a Value, path: &[&str]) -> Option<&'a Value> {
    path.iter().try_fold(value, |value, key| value.as_object()?.get(key))
}

/// The worktree's own checks, which do not depend on the build output: a linked worktree, clean, not locked, and its
/// HEAD the head of a merged pull request. Gives the HEAD and what the pull request was.
fn confirm_merged(process: &dyn Process, worktree: &Path) -> Result<(String, String), String> {
    let canonical = io(fs::canonicalize(worktree), worktree)?;
    let linked = fs::symlink_metadata(worktree.join(".git")).map(|meta| meta.is_file()).unwrap_or(false);
    if !linked {
        return Err("not a linked git worktree (its .git is not a file)".to_string());
    }
    let head = git(process, worktree, &["rev-parse", "HEAD"], None)?.stdout.trim().to_string();
    if !git(process, worktree, &["status", "--porcelain"], None)?.stdout.trim().is_empty() {
        return Err("uncommitted or untracked files".to_string());
    }
    let listing = git(process, worktree, &["worktree", "list", "--porcelain"], None)?.stdout;
    let block = listing.split("\n\n").find(|block| block.lines().next().and_then(|line| line.strip_prefix("worktree ")).and_then(|path| fs::canonicalize(path).ok()).as_deref() == Some(canonical.as_path()));
    if block.is_none_or(|block| block.lines().any(|line| line.starts_with("locked"))) {
        return Err("git lists the worktree as locked, or does not list it".to_string());
    }
    let url = git(process, worktree, &["config", "--get", "remote.origin.url"], None)?.stdout;
    let location = parse_remote(url.trim()).filter(|location| location.host == "github.com").ok_or("origin is not a GitHub remote, so a merge cannot be confirmed")?;
    let api = format!("repos/{}/{}/commits/{head}/pulls", location.owner, location.repo);
    let answer = run(process, "gh", &["api", "-H", "Accept: application/vnd.github+json", &api], GH_TIMEOUT_MS).map_err(|why| format!("merge not confirmed: {why}"))?;
    if answer.exit_code != 0 {
        return Err(format!("merge not confirmed: gh api failed, perhaps offline ({})", answer.stderr.trim()));
    }
    let Ok(Value::Arr(pulls)) = json::parse(&answer.stdout) else {
        return Err("merge not confirmed: gh api did not answer with a list of pull requests".to_string());
    };
    let text = |pull: &Value, path: &[&str]| field(pull, path).and_then(Value::as_str).map(str::to_string);
    let merged = pulls.iter().find(|pull| {
        let into_default = text(pull, &["base", "ref"]).is_some() && text(pull, &["base", "ref"]) == text(pull, &["base", "repo", "default_branch"]);
        text(pull, &["merged_at"]).is_some() && text(pull, &["head", "sha"]).as_deref() == Some(head.as_str()) && into_default
    });
    match merged {
        Some(pull) => Ok((head, format!("pull request #{} was merged into {}", field(pull, &["number"]).map(json::compact).unwrap_or_default(), text(pull, &["base", "ref"]).unwrap_or_default()))),
        None => Err("no merged pull request has this HEAD as its head commit (unmerged, or commits were added after the merge)".to_string()),
    }
}

/// Whether a process has anything open in the worktree, its current directory included.
fn idle(process: &dyn Process, worktree: &Path) -> Result<(), String> {
    let busy = |why: String| format!("could not check whether the build output is in use ({why}); kept");
    let answer = run(process, "lsof", &["-w", "-t", "+D", &worktree.to_string_lossy()], LSOF_TIMEOUT_MS).map_err(busy)?;
    match (answer.exit_code, answer.stdout.trim(), answer.stderr.trim()) {
        (1, "", "") => Ok(()),
        (0, pids, _) if !pids.is_empty() => Err(format!("in use: open in the worktree by process {}", pids.lines().collect::<Vec<_>>().join(", "))),
        (code, _, why) => Err(busy(format!("lsof exited {code}: {why}"))),
    }
}

/// What a `target` directory has to be before anything is deleted, apart from its worktree.
fn check_target(process: &dyn Process, worktree: &Path, target: &Path, now_ms: i64, idle_ms: i64) -> Result<u64, String> {
    let meta = io(fs::symlink_metadata(target), target)?;
    if !meta.is_dir() {
        return Err("a symlink, never followed".to_string());
    }
    let tag = fs::read_to_string(target.join("CACHEDIR.TAG")).unwrap_or_default();
    let tagged = fs::symlink_metadata(target.join("CACHEDIR.TAG")).map(|meta| meta.is_file()).unwrap_or(false);
    let manifest = fs::symlink_metadata(target.parent().unwrap_or(target).join("Cargo.toml")).map(|meta| meta.is_file()).unwrap_or(false);
    if !(tagged && tag.starts_with(CACHEDIR_SIGNATURE) && manifest) {
        return Err("not a Cargo target directory (no valid CACHEDIR.TAG beside a Cargo.toml)".to_string());
    }
    let relative = io(target.strip_prefix(worktree).map_err(std::io::Error::other), target)?.to_string_lossy().into_owned();
    let tag_path = format!("{relative}/CACHEDIR.TAG");
    let ignored = git(process, worktree, &["check-ignore", "-q", "--", &tag_path], Some(1))?;
    if ignored.exit_code != 0 {
        return Err("not ignored by git".to_string());
    }
    if !git(process, worktree, &["ls-files", "--", &relative], None)?.stdout.trim().is_empty() {
        return Err("holds files git tracks".to_string());
    }
    let measured = measure(target)?;
    if now_ms - measured.newest_ms < idle_ms {
        return Err(format!("written to within the last {} minutes", idle_ms / 60_000));
    }
    Ok(measured.size)
}

/// The size of a tree for the listing, 0 when it cannot be measured.
fn size_of(path: &Path) -> u64 {
    measure(path).map(|measured| measured.size).unwrap_or(0)
}

/// Every `target` of one worktree, judged.
fn judge_worktree(runtime: &Runtime, worktree: &Path, now_ms: i64, idle_ms: i64) -> Vec<Entry> {
    let process = runtime.process.as_ref();
    let found = candidates(worktree);
    if found.is_empty() {
        return Vec::new();
    }
    let merged = confirm_merged(process, worktree);
    let mut busy: Option<Result<(), String>> = None;
    let mut entries = Vec::new();
    for target in found {
        let weighed = check_target(process, worktree, &target, now_ms, idle_ms);
        let size = weighed.as_ref().copied().unwrap_or_else(|_| size_of(&target));
        let verdict = weighed.and_then(|_| merged.as_ref().map_err(String::clone)).and_then(|(head, note)| {
            busy.get_or_insert_with(|| idle(process, worktree)).clone()?;
            Ok((head.clone(), note.clone()))
        });
        entries.push(match verdict {
            Ok((head, note)) => Entry { path: target.to_string_lossy().into_owned(), size, action: "delete", reason: format!("{note}; ignored by git, no tracked file, nothing open, no recent write"), head: Some(head) },
            Err(reason) => Entry::keep(&target, size, reason),
        });
    }
    entries
}

/// The shared build folders under `~/.cache`: reported with their size, never deleted.
fn shared(home: &str) -> Vec<Entry> {
    let cache = Path::new(home).join(".cache");
    children(&cache)
        .into_iter()
        .filter(|(path, _, _)| path.file_name().is_some_and(|name| name.to_string_lossy().ends_with("-target")))
        .map(|(path, is_dir, _)| Entry { size: if is_dir { size_of(&path) } else { 0 }, path: path.to_string_lossy().into_owned(), action: "report", reason: "shared build folder: reported, never deleted".to_string(), head: None })
        .collect()
}

/// The checks the deletion makes again, immediately before it removes `target`: it is a directory named `target`
/// inside the worktree it was found in, and nothing between them is a symlink.
pub(crate) fn guard(projects: &Path, worktree: &Path, target: &Path) -> Result<(), String> {
    let (root, wt) = (io(fs::canonicalize(projects), projects)?, io(fs::canonicalize(worktree), worktree)?);
    let relative = target.strip_prefix(worktree).map_err(|_| "the path is not inside its worktree".to_string())?;
    let real = io(fs::canonicalize(target), target)?;
    let flat = relative.components().all(|part| matches!(part, std::path::Component::Normal(_)));
    let named = target.file_name().is_some_and(|name| name == "target");
    let is_dir = fs::symlink_metadata(target).is_ok_and(|meta| meta.is_dir());
    let layout = wt.strip_prefix(&root).is_ok_and(|rest| rest.components().count() >= 4 && rest.components().nth(1).is_some_and(|part| part.as_os_str() == "worktrees"));
    if !layout || relative.as_os_str().is_empty() || !flat || !named || !is_dir || real != wt.join(relative) {
        return Err("the path changed or is not what was checked; nothing was deleted".to_string());
    }
    Ok(())
}

/// Lists, and with `delete` removes, the build output of merged worktrees.
pub fn command(input: &Object, runtime: &Runtime) -> Result<Value, GatewayError> {
    let home = runtime.env.get("HOME").filter(|home| home.starts_with('/')).ok_or_else(|| GatewayError::new("unexpected", "required environment variable is missing: HOME"))?;
    let projects = PathBuf::from(input.get("projects").and_then(Value::as_str).map_or_else(|| format!("{home}/Projects"), str::to_string));
    let delete = input.get("delete") == Some(&Value::Bool(true));
    let minutes = match input.get("idle_minutes") {
        Some(Value::Num(number)) if *number >= 0.0 => *number as u64,
        None => DEFAULT_IDLE_MINUTES,
        Some(_) => return Err(GatewayError::invalid_input("idle_minutes must be a number of minutes, 0 or more")),
    };
    let (idle_ms, now_ms) = (minutes as i64 * 60_000, runtime.clock.now_ms());
    let mut entries = Vec::new();
    for (worktree, is_link) in worktrees(&projects) {
        if is_link {
            entries.push(Entry::keep(&worktree, 0, "a symlink in the place of a worktree, never followed"));
            continue;
        }
        let mut judged = judge_worktree(runtime, &worktree, now_ms, idle_ms);
        if delete && judged.iter().any(|entry| entry.action == "delete") {
            // Everything is checked again, as late as it can be, and the HEAD must be the one the first pass saw.
            let again = judge_worktree(runtime, &worktree, now_ms, idle_ms);
            for entry in &mut judged {
                let fresh = again.iter().find(|fresh| fresh.path == entry.path);
                if entry.action == "delete" {
                    *entry = remove(&projects, &worktree, entry.clone(), fresh);
                }
            }
        }
        entries.extend(judged);
    }
    entries.extend(shared(home));
    Ok(answer(&entries, delete, &projects))
}

/// Moves the target to a sibling name in one step, then checks that what moved is the directory that was checked: a
/// real directory with a valid `CACHEDIR.TAG`. `rename` moves a symlink itself and never what it points at, so a
/// target swapped for a link after the guard is moved, found out and put back, and the link's destination is never
/// touched. Only the removal of the renamed directory remains, and nothing can reach it by its old name.
pub(crate) fn take_aside(target: &Path) -> Result<PathBuf, String> {
    let aside = target.with_file_name(format!("target.deleting-{}", std::process::id()));
    io(fs::rename(target, &aside), target)?;
    let tag = fs::read_to_string(aside.join("CACHEDIR.TAG")).unwrap_or_default();
    if !fs::symlink_metadata(&aside).is_ok_and(|meta| meta.is_dir()) || !tag.starts_with(CACHEDIR_SIGNATURE) {
        let restored = io(fs::rename(&aside, target), &aside);
        return Err(format!("what was moved aside is not the checked build output; put back ({restored:?})"));
    }
    Ok(aside)
}

/// Removes one target the first pass chose, when the second pass chose it too with the same HEAD.
fn remove(projects: &Path, worktree: &Path, entry: Entry, fresh: Option<&Entry>) -> Entry {
    let target = PathBuf::from(&entry.path);
    let outcome = match fresh {
        Some(fresh) if fresh.action == "delete" && fresh.head == entry.head => guard(projects, worktree, &target).and_then(|()| take_aside(&target)).and_then(|aside| io(fs::remove_dir_all(&aside), &aside)),
        Some(fresh) => Err(format!("kept: it changed since the first check ({})", fresh.reason)),
        None => Err("kept: it is gone".to_string()),
    };
    match outcome {
        Ok(()) => Entry { action: "deleted", head: None, ..entry },
        Err(reason) => Entry { action: "failed", reason, head: None, ..entry },
    }
}

fn answer(entries: &[Entry], delete: bool, projects: &Path) -> Value {
    let total = |actions: &[&str]| entries.iter().filter(|entry| actions.contains(&entry.action)).map(|entry| entry.size).sum::<u64>();
    let rows = entries
        .iter()
        .map(|entry| json::object(vec![("path", Value::str(&entry.path)), ("size_bytes", Value::Num(entry.size as f64)), ("action", Value::str(entry.action)), ("reason", Value::str(&entry.reason))]))
        .collect();
    json::object(vec![
        ("dry_run", Value::Bool(!delete)),
        ("projects", Value::str(&projects.to_string_lossy())),
        ("entries", Value::Arr(rows)),
        ("would_free_bytes", Value::Num(total(&["delete"]) as f64)),
        ("freed_bytes", Value::Num(total(&["deleted"]) as f64)),
    ])
}

/// The plain-text answer: one line per path, then what a deletion frees.
pub fn table(result: &Value) -> String {
    let object = result.as_object();
    let number = |key: &str| if let Some(Value::Num(bytes)) = object.and_then(|object| object.get(key)) { *bytes } else { 0.0 };
    let gib = |bytes: f64| format!("{:.2} GiB", bytes / (1u64 << 30) as f64);
    let mut lines = Vec::new();
    let rows = if let Some(Value::Arr(rows)) = object.and_then(|object| object.get("entries")) { rows.as_slice() } else { &[] };
    for row in rows.iter().filter_map(Value::as_object) {
        let text = |key: &str| row.get(key).and_then(Value::as_str).unwrap_or_default();
        let size = if let Some(Value::Num(bytes)) = row.get("size_bytes") { *bytes } else { 0.0 };
        let verb = match text("action") {
            "delete" => "would delete",
            other => other,
        };
        lines.push(format!("{verb} {} ({}): {}", text("path"), gib(size), text("reason")));
    }
    let dry = object.and_then(|object| object.get("dry_run")) == Some(&Value::Bool(true));
    lines.push(if dry { format!("a dry run: {} would be freed; add --delete to delete it", gib(number("would_free_bytes"))) } else { format!("freed {}", gib(number("freed_bytes"))) });
    format!("{}\n", lines.join("\n"))
}
