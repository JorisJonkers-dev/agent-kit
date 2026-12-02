//! The two Claude Code accounts on one machine, and where each one's login is.
//!
//! `claude` is the work profile: its config directory is `~/.claude` and its keychain item is
//! `Claude Code-credentials`. `claude-personal` is the personal profile (agent-kit's `claude-personal` wrapper runs
//! `claude` with `CLAUDE_CONFIG_DIR=~/.claude-personal`): its login is in the keychain item Claude Code names after
//! that directory, `Claude Code-credentials-<first 8 hex digits of the SHA-256 of the directory's path>`, or in
//! `~/.claude-personal/.credentials.json` where there is no keychain. The two trust boundaries never mix: the
//! gateway reads the one account's login only for that account's client, never falls back from one to the other,
//! and never lets a `CLAUDE_CONFIG_DIR` that names the personal directory stand for the work account.

use crate::ports::{Files, Process};
use crate::run::CLAUDE_PERSONAL;
use crate::sha256::sha256_hex;
use crate::text::join;
use std::collections::HashMap;

/// The work account's keychain item.
pub const WORK_SERVICE: &str = "Claude Code-credentials";

/// The personal profile's config directory: `$HOME/.claude-personal`; `None` where there is no home.
pub fn personal_dir(env: &HashMap<String, String>) -> Option<String> {
    env.get("HOME").filter(|home| !home.is_empty()).map(|home| join(&[home, ".claude-personal"]))
}

/// The keychain item Claude Code keeps the login of the profile at `config_dir` in.
pub fn keychain_service(config_dir: &str) -> String {
    format!("{WORK_SERVICE}-{}", &sha256_hex(config_dir.as_bytes())[..8])
}

/// Whether `dir` is the personal profile's directory, however it is written.
pub fn is_personal_dir(env: &HashMap<String, String>, dir: &str) -> bool {
    personal_dir(env).is_some_and(|personal| personal.trim_end_matches('/') == dir.trim_end_matches('/'))
}

/// Whether the personal account has a login on this machine: its keychain item (asked for without its secret) or
/// its credentials file.
pub fn personal_login_exists(process: &dyn Process, files: &dyn Files, env: &HashMap<String, String>) -> bool {
    let Some(dir) = personal_dir(env) else { return false };
    if let Some(user) = env.get("USER").filter(|user| !user.is_empty()) {
        let found = process.exec("/usr/bin/security", &["find-generic-password", "-s", &keychain_service(&dir), "-a", user], Some(15_000));
        if found.is_ok_and(|read| read.exit_code == 0) {
            return true;
        }
    }
    files.exists(&join(&[&dir, ".credentials.json"])).unwrap_or(false)
}

/// Whether the client `id` can start: its binary is installed and, for the personal account, its own login exists.
/// An account's client is never available on the strength of the other account's login.
pub fn available(process: &dyn Process, files: &dyn Files, env: &HashMap<String, String>, id: &str, binary: &str) -> bool {
    process.resolve(binary).is_some() && (id != CLAUDE_PERSONAL || personal_login_exists(process, files, env))
}
