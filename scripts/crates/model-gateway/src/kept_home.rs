//! The run home kept between the rounds of one run (#1065). A launch's home is made for that launch and removed
//! when it ends, and on the sbx backend so is its sandbox, so a client asked to resume would find no session. The
//! gateway therefore keeps what the client needs to resume (its session files, never its credentials) under the
//! run's own directory when a round ends, and copies it into the next round's fresh home before the client starts.
//! The kept state goes when the run ends, like a kept worktree; each step of a ladder is a run of its own.
//!
//! Neither keeping nor restoring follows a symlink (a client's own session directory is not trusted: a link in it to
//! `~/.ssh` would be copied into the kept state and the next home): links are skipped, and a path that leads out of the
//! home or the kept directory is refused.
//!
//! Where each client keeps a session, relative to the run home:
//! - Codex: `sessions` (its `CODEX_HOME` is the run home).
//! - OpenCode: `.local/share/opencode` (its data directory: the storage, or the database a run on a route holds).
//! - Vibe: `vibe/logs/session` (its `VIBE_HOME` is `vibe` in the run home).
//! - Claude Code: `~/.claude/projects` inside the sandbox, which the sbx launch copies to `claude-state` in the
//!   run home (a directory the sandbox mounts) and back (`sbx_launch::run`).

use crate::ports::Files;
use crate::run::RunClient;
use crate::text::join;

/// The directory of the kept state, in the run's own directory.
pub const KEPT_HOME: &str = "kept-home";

/// Where, in the run home, the sbx launch of Claude Code copies `~/.claude/projects` to and from.
pub const CLAUDE_STATE: &str = "claude-state";

/// The kept state of the run in `run_dir`.
pub fn kept_dir(run_dir: &str) -> String {
    join(&[run_dir, KEPT_HOME])
}

/// The paths, relative to a run home, that hold the client's sessions.
pub fn state_paths(client: RunClient) -> &'static [&'static str] {
    match client {
        RunClient::Codex => &["sessions"],
        RunClient::Opencode => &[".local/share/opencode"],
        RunClient::Vibe => &["vibe/logs/session"],
        RunClient::Claude | RunClient::ClaudePersonal => &[CLAUDE_STATE],
        _ => &[],
    }
}

/// Refuses a kept directory that is not the `kept-home` of the run's own directory: the gateway removes it before it
/// copies into it, so a path that names anything else (or climbs out with `..`) must never reach `keep`.
pub fn require_own(kept: &str, run_dir: Option<&str>) -> Result<(), crate::error::GatewayError> {
    let own = run_dir.filter(|dir| !dir.is_empty() && !dir.split('/').any(|part| part == "..")).map(kept_dir);
    if own.as_deref() == Some(kept) {
        return Ok(());
    }
    Err(crate::error::GatewayError::new("invalid-input", format!("the kept run home must be {KEPT_HOME} in the run's own directory, not {kept}")))
}

/// Whether a file name is a credential, which is never kept: Claude Code's `.credentials.json`, Codex's and
/// OpenCode's `auth.json`, and anything else that names itself a credential, a token or a key.
pub fn is_credential(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.contains("credential")
        || name.contains("token")
        || name.contains("auth")
        || name.contains("secret")
        || name.ends_with(".key")
        || name.ends_with(".pem")
        || name.ends_with(".p12")
        || name.ends_with(".pfx")
        || name == ".netrc"
        || name == ".env"
        || name.starts_with(".env.")
        || ["id_rsa", "id_ed25519", "id_ecdsa", "id_dsa"].iter().any(|key| name.starts_with(key))
}

/// Removes every credential under `path`, whatever its depth; how many it removed.
fn scrub(files: &dyn Files, path: &str) -> Result<usize, String> {
    // A file lists as an error: there is nothing under it.
    let Ok(names) = files.list_dir(path) else { return Ok(0) };
    let mut removed = 0;
    for name in names {
        let child = join(&[path, &name]);
        // A directory is never removed on its name (Claude Code names a project's directory after its path, which may
        // say `auth` or `token`): only what is in it is judged. A file lists as an error.
        if is_credential(&name) && files.list_dir(&child).is_err() {
            files.remove(&child).map_err(|error| error.message)?;
            removed += 1;
        } else {
            removed += scrub(files, &child)?;
        }
    }
    Ok(removed)
}

/// Keeps the sessions of the run home `home` of `client` in `kept`, without any credential. What was kept before
/// is replaced by what the home holds now, since the home started from it. Problems are warnings: a round that
/// could not keep its state still ends as it ended.
pub fn keep(files: &dyn Files, client: RunClient, home: &str, kept: &str) -> Vec<String> {
    let mut warnings = Vec::new();
    for path in state_paths(client) {
        let (from, to) = (join(&[home, path]), join(&[kept, path]));
        if !files.exists(&from).unwrap_or(false) {
            // The client removed it during the round: what was kept of it is gone too, never offered to `--resume`.
            if let Err(error) = files.remove(&to) {
                warnings.push(format!("the {} state {path} kept before could not be removed: {}", client.as_str(), error.message));
            }
            continue;
        }
        let done = files.remove(&to).and_then(|()| files.copy_tree_confined(&from, home, &to, kept)).map_err(|error| error.message).and_then(|()| scrub(files, &to));
        match &done {
            Ok(0) => {}
            Ok(count) => warnings.push(format!("{count} credential file(s) in the {} state {path} were not kept", client.as_str())),
            Err(_) => {}
        }
        if let Err(message) = done {
            // Half a copy may hold a credential: nothing of it stays.
            let _ = files.remove(&to);
            warnings.push(format!("the {} state {path} could not be kept for the next round: {message}", client.as_str()));
        }
    }
    warnings
}

/// Copies the kept sessions of `client` into the fresh run home `home`, before the client starts.
pub fn restore(files: &dyn Files, client: RunClient, kept: &str, home: &str) -> Vec<String> {
    let mut warnings = Vec::new();
    for path in state_paths(client) {
        let from = join(&[kept, path]);
        if !files.exists(&from).unwrap_or(false) {
            continue;
        }
        if let Err(error) = files.copy_tree_confined(&from, kept, &join(&[home, path]), home) {
            warnings.push(format!("the kept {} state {path} could not be restored: {}", client.as_str(), error.message));
        }
    }
    warnings
}

/// Removes the kept state, when the run that holds it ends. A directory that stays is named.
pub fn discard(files: &dyn Files, kept: &str) -> Option<String> {
    files.remove(kept).err().map(|error| format!("the kept run home {kept} was not removed: {}", error.message))
}

/// Removes the kept state a gateway that died left behind: the `kept-home` of each of `run_dirs`. The directories
/// removed, and a warning for each that stays.
pub fn discard_left(files: &dyn Files, run_dirs: &[String]) -> (Vec<String>, Vec<String>) {
    let (mut removed, mut warnings) = (Vec::new(), Vec::new());
    for dir in run_dirs.iter().map(|dir| kept_dir(dir)).filter(|dir| files.exists(dir).unwrap_or(false)) {
        match discard(files, &dir) {
            None => removed.push(dir),
            Some(warning) => warnings.push(warning),
        }
    }
    (removed, warnings)
}
