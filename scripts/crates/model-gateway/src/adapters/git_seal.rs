//! What the gateway pins about a worktree before the delegate can touch it, so its own git never follows a
//! pointer, a config or an index a delegate wrote (issue 1082).
//!
//! A worktree's `.git` is a file the delegate can rewrite to `gitdir: <a directory it wrote>`; git then reads
//! that directory's config and runs whatever program it names (`core.fsmonitor`, a filter, a hook). A Codex
//! delegate may also write the worktree's own git directory (`HEAD`, `index`, `commondir`, `config.worktree`).
//! So the gateway trusts nothing a delegate can write:
//!
//! - a worktree it makes gets a copy of its per-worktree git directory (`HEAD`, `index`, and a `commondir`
//!   file naming the real common directory) in a directory of its own, `<common>/model-gateway/git-seals/`,
//!   which no sandbox grant names and only the gateway's user can enter; every later git call runs against that
//!   copy with `--git-dir` and `--work-tree`, so nothing the delegate wrote is a file git reads;
//! - the base of the run is resolved to an object id before the delegate starts, and everything is compared
//!   against that id, never a ref the delegate could move;
//! - a checkout the gateway only watches is found through the repository's own registry of worktrees, never
//!   through the pointer in the checkout, and its git directory is the repository's, checked before every call;
//! - the pointer of the run's worktree and the few files beside its real git directory are still checked: the
//!   worktree is kept for the caller, whose own git would follow them.
//!
//! A path with no record is refused. The record lives in this process only: a run's worktree is made and
//! finished by one process, and a later process (`worktrees clean`) runs git from the repository, never inside
//! the worktree.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

/// Starts the message of every failure that means the worktree's git pointer or git directory was tampered with.
pub const TAMPERED: &str = "worktree-git-tampered";

/// Starts the message of a call in a path the gateway recorded no git directory for.
pub const UNRECORDED: &str = "worktree-git-unrecorded";

/// Files of a linked worktree's real git directory that decide which other directory git reads. A delegate whose
/// sandbox may write that directory (Codex) could change them; the gateway's own git never reads them, but the
/// worktree is kept for the caller's git.
const LINKED_FILES: [&str; 3] = ["commondir", "gitdir", "config.worktree"];

/// What one watched file was.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileState {
    Absent,
    Text(String),
    /// Anything else that is there: a directory, a symlink, a FIFO, a file that cannot be read.
    Other(String),
}

/// Reads `path` without ever blocking: a missing file is `Absent`, a regular file is its text, and everything
/// else (a FIFO a reader would hang on, a directory, a file that cannot be opened) is `Other`.
pub fn read_state(path: &str) -> FileState {
    let kind = match std::fs::symlink_metadata(path) {
        Ok(kind) => kind,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return FileState::Absent,
        Err(error) => return FileState::Other(format!("cannot inspect: {error}")),
    };
    if kind.file_type().is_symlink() {
        return FileState::Other("a symlink".to_string());
    }
    if !kind.is_file() {
        return FileState::Other("neither a file nor absent".to_string());
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // Not blocking on open: a file swapped for a FIFO since the check above must not stall the gateway.
        #[cfg(target_os = "macos")]
        options.custom_flags(0x4);
        #[cfg(not(target_os = "macos"))]
        options.custom_flags(0o4000);
    }
    let mut file = match options.open(path) {
        Ok(file) => file,
        Err(error) => return FileState::Other(format!("cannot open: {error}")),
    };
    // Read only a file that is still a regular one once opened: a file swapped for a device since the check above
    // is never read.
    let regular = file.metadata().is_ok_and(|opened| opened.is_file());
    let mut text = String::new();
    let read = if regular { std::io::Read::read_to_string(&mut file, &mut text).map_err(|error| format!("cannot read: {error}")) } else { Err("swapped for something that is not a file".to_string()) };
    read.map_or_else(FileState::Other, |_| FileState::Text(text))
}

/// What a worktree's `.git` was when it was recorded.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Pointer {
    /// A linked worktree: the file's whole text.
    File(String),
    /// A main checkout: a real directory.
    Directory,
}

/// What a record is made of.
pub struct Parts {
    /// The git directory the gateway's git runs against: its own copy for a worktree it made, the repository's
    /// own for a checkout it only watches.
    pub git_dir: String,
    /// The git directory the worktree's own `.git` names, which the delegate can see and a Codex one may write.
    pub real_git_dir: String,
    pub common_dir: String,
    /// The object id of the empty tree in this repository's hash, which stands in for every in-tree `.gitattributes`.
    pub empty_tree: String,
    /// The commit the run's base named when the worktree was made.
    pub base_oid: Option<String>,
    /// The branch the worktree was made on.
    pub branch: Option<String>,
    /// The copy of the git directory, when the gateway made one.
    pub copy: Option<String>,
}

/// The pinned state of one worktree.
#[derive(Clone, Debug)]
pub struct Sealed {
    pub git_dir: String,
    pub real_git_dir: String,
    pub common_dir: String,
    pub empty_tree: String,
    pub base_oid: Option<String>,
    pub branch: Option<String>,
    pub copy: Option<String>,
    pointer: Pointer,
    watched: Vec<(String, FileState)>,
}

fn records() -> &'static Mutex<HashMap<String, Sealed>> {
    static RECORDS: OnceLock<Mutex<HashMap<String, Sealed>>> = OnceLock::new();
    RECORDS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// What the gateway recorded for `path`, if it recorded anything.
pub fn lookup(path: &str) -> Option<Sealed> {
    records().lock().ok()?.get(path).cloned()
}

/// Forgets `path`, once its worktree is gone, and deletes the copy of its git directory.
pub fn forget(path: &str) {
    let gone = records().lock().ok().and_then(|mut all| all.remove(path));
    if let Some(copy) = gone.and_then(|sealed| sealed.copy) {
        let _ = std::fs::remove_dir_all(copy);
    }
}

/// The files whose state is pinned beside a record: what a delegate could write that the caller's git, or the
/// gateway's, would read.
fn watched_paths(parts: &Parts) -> Vec<String> {
    let mut paths: Vec<String> = LINKED_FILES.iter().map(|name| format!("{}/{name}", parts.real_git_dir)).collect();
    // Alternates name other object stores git would read; nothing legitimate writes one during a run.
    paths.push(format!("{}/objects/info/alternates", parts.common_dir));
    if let Some(copy) = &parts.copy {
        paths.push(format!("{copy}/HEAD"));
        paths.push(format!("{copy}/commondir"));
    }
    paths
}

/// Records `path` as it is now, whole or not at all: a failure leaves nothing recorded.
pub fn record(path: &str, parts: Parts) -> Result<Sealed, String> {
    let pointer = read_pointer(path)?;
    let mut watched = Vec::new();
    for file in watched_paths(&parts) {
        let state = read_state(&file);
        if let FileState::Other(why) = &state {
            return Err(format!("{file}: cannot be recorded ({why})"));
        }
        watched.push((file, state));
    }
    let sealed = Sealed {
        git_dir: parts.git_dir,
        real_git_dir: parts.real_git_dir,
        common_dir: parts.common_dir,
        empty_tree: parts.empty_tree,
        base_oid: parts.base_oid,
        branch: parts.branch,
        copy: parts.copy,
        pointer,
        watched,
    };
    let mut all = records().lock().map_err(|_| "the record of worktrees is poisoned".to_string())?;
    all.insert(path.to_string(), sealed.clone());
    Ok(sealed)
}

fn read_pointer(path: &str) -> Result<Pointer, String> {
    let dot_git = format!("{path}/.git");
    let kind = std::fs::symlink_metadata(&dot_git).map_err(|error| format!("{dot_git}: {error}"))?;
    if kind.is_dir() {
        return Ok(Pointer::Directory);
    }
    // Gone since the check above is as much no pointer as a swapped file is.
    let why = match read_state(&dot_git) { FileState::Text(text) => return Ok(Pointer::File(text)), FileState::Absent => "gone".to_string(), FileState::Other(why) => why };
    Err(format!("{dot_git} is neither a file nor a directory ({why})"))
}

/// Fails, with `worktree-git-tampered`, when `path`'s `.git` or any watched file is no longer what was recorded.
/// Never runs git.
pub fn verify(path: &str, sealed: &Sealed) -> Result<(), String> {
    let now = read_pointer(path).map_err(|error| format!("{TAMPERED}: the .git of {path} changed ({error})"))?;
    if now != sealed.pointer {
        return Err(format!("{TAMPERED}: the .git of {path} no longer is what the gateway recorded"));
    }
    for (file, state) in &sealed.watched {
        if &read_state(file) != state {
            return Err(format!("{TAMPERED}: {file} changed since the gateway recorded the git directory of {path}"));
        }
    }
    Ok(())
}
