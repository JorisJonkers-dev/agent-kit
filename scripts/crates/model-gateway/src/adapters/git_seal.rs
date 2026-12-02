//! What the gateway pins about a worktree before the delegate can touch it, so its own git never follows a
//! pointer the delegate wrote (issue 1082).
//!
//! A worktree's `.git` is a file the delegate can rewrite to `gitdir: <a directory it wrote>`; git then reads
//! that directory's config and runs whatever program it names (`core.fsmonitor`, a filter, a hook). So the
//! gateway never lets git discover a worktree it made: it records the per-worktree git directory and the
//! common directory when the worktree is created, hands both to every later git call explicitly, and checks
//! before each call that the pointer and the few files a delegate could write beside it are as recorded.
//!
//! The record lives in this process only: a run's worktree is made and finished by one process, and a later
//! process (`worktrees clean`) runs git from the repository, never inside the worktree.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

/// Starts the message of every failure that means the worktree's git pointer or git directory was tampered with.
pub const TAMPERED: &str = "worktree-git-tampered";

/// Files of a linked worktree's git directory that decide which other directory git reads: where its common
/// directory is, where the worktree is, and a per-worktree config. A delegate whose sandbox may write that
/// directory (Codex) could change them.
const LINKED_FILES: [&str; 3] = ["commondir", "gitdir", "config.worktree"];

/// What a worktree's `.git` was when it was recorded.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Pointer {
    /// A linked worktree: the file's whole text.
    File(String),
    /// A main checkout: a real directory.
    Directory,
}

/// The pinned state of one worktree.
#[derive(Clone, Debug)]
pub struct Sealed {
    pub git_dir: String,
    pub common_dir: String,
    /// The object id of the empty tree in this repository's hash, which stands in for every in-tree `.gitattributes`.
    pub empty_tree: String,
    pointer: Pointer,
    linked: Vec<Option<String>>,
}

fn records() -> &'static Mutex<HashMap<String, Sealed>> {
    static RECORDS: OnceLock<Mutex<HashMap<String, Sealed>>> = OnceLock::new();
    RECORDS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// What the gateway recorded for `path`, if it recorded anything.
pub fn lookup(path: &str) -> Option<Sealed> {
    records().lock().ok()?.get(path).cloned()
}

/// Forgets `path`, once its worktree is gone.
pub fn forget(path: &str) {
    if let Ok(mut all) = records().lock() {
        all.remove(path);
    }
}

/// Records `path` as it is now.
pub fn record(path: &str, git_dir: String, common_dir: String, empty_tree: String) -> Result<Sealed, String> {
    let pointer = read_pointer(path)?;
    let sealed = Sealed { linked: read_linked(&git_dir), git_dir, common_dir, empty_tree, pointer };
    if let Ok(mut all) = records().lock() {
        all.insert(path.to_string(), sealed.clone());
    }
    Ok(sealed)
}

fn read_pointer(path: &str) -> Result<Pointer, String> {
    let dot_git = format!("{path}/.git");
    let kind = std::fs::symlink_metadata(&dot_git).map_err(|error| format!("{dot_git}: {error}"))?;
    if kind.is_dir() {
        return Ok(Pointer::Directory);
    }
    if kind.is_file() {
        return std::fs::read_to_string(&dot_git).map(Pointer::File).map_err(|error| format!("{dot_git}: {error}"));
    }
    Err(format!("{dot_git} is neither a file nor a directory"))
}

fn read_linked(git_dir: &str) -> Vec<Option<String>> {
    LINKED_FILES.iter().map(|name| std::fs::read_to_string(format!("{git_dir}/{name}")).ok()).collect()
}

/// Fails, with `worktree-git-tampered`, when `path`'s `.git` or the files beside its git directory are no longer
/// what was recorded. Never runs git.
pub fn verify(path: &str, sealed: &Sealed) -> Result<(), String> {
    let now = read_pointer(path).map_err(|error| format!("{TAMPERED}: the .git of {path} changed ({error})"))?;
    if now != sealed.pointer {
        return Err(format!("{TAMPERED}: the .git of {path} no longer is what the gateway recorded"));
    }
    if read_linked(&sealed.git_dir) != sealed.linked {
        return Err(format!("{TAMPERED}: the git directory of {path} ({}) changed since the gateway recorded it", sealed.git_dir));
    }
    Ok(())
}
