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

/// Whether `dir` is the personal profile's directory, however it is written: with `.` or `..` in it, relative, behind
/// a symlink or with a trailing slash. Both are resolved to their real paths first. `None` when `dir` cannot be
/// resolved (it is not there): it is then suspicious, and what it names must not be read.
pub fn names_personal_dir(files: &dyn Files, env: &HashMap<String, String>, dir: &str) -> Option<bool> {
    let real = files.canonical(dir)?;
    let Some(personal) = personal_dir(env) else { return Some(false) };
    // The personal directory may not exist yet: then only its text can be compared.
    let personal = files.canonical(&personal).or_else(|| crate::ports::lexical_absolute(&personal))?;
    Some(real == personal)
}

/// What the personal account's login on this machine is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoginState {
    /// Neither its keychain item nor its credentials file exists.
    Missing,
    /// It exists and its `expiresAt` has passed (or cannot be read): every launch refuses it as `credential-expired`.
    Expired,
    /// It exists and has not expired, or holds no expiry the gateway could read.
    Valid,
}

/// Whether a Claude Code login's text has expired: `Some(true)` when its `expiresAt` has passed or is unreadable,
/// `Some(false)` when it has not, `None` when the text holds no login at all.
fn expired(text: &str, now_ms: i64) -> Option<bool> {
    let login = crate::json::parse(text).ok().and_then(|value| value.as_object()?.get("claudeAiOauth")?.as_object().cloned())?;
    login.get("accessToken").and_then(crate::json::Value::as_str).filter(|token| !token.is_empty())?;
    Some(match login.get("expiresAt") {
        None => false,
        Some(crate::json::Value::Num(expires)) if expires.is_finite() => *expires <= now_ms as f64,
        Some(_) => true,
    })
}

/// The state of the personal account's login: its keychain item, else its credentials file, read the way a launch
/// reads them (the first that holds a login decides).
pub fn personal_login(process: &dyn Process, files: &dyn Files, env: &HashMap<String, String>, now_ms: i64) -> LoginState {
    let Some(dir) = personal_dir(env) else { return LoginState::Missing };
    let mut exists = false;
    if let Some(user) = env.get("USER").filter(|user| !user.is_empty()) {
        let service = keychain_service(&dir);
        if let Ok(read) = process.exec("/usr/bin/security", &["find-generic-password", "-s", &service, "-a", user, "-w"], Some(15_000)) {
            if read.exit_code == 0 {
                match expired(crate::text::js_trim(&read.stdout), now_ms) {
                    Some(true) => return LoginState::Expired,
                    Some(false) => return LoginState::Valid,
                    None => {}
                }
            }
        }
        // Whatever it holds, the item is there.
        exists = process.exec("/usr/bin/security", &["find-generic-password", "-s", &service, "-a", user], Some(15_000)).is_ok_and(|read| read.exit_code == 0);
    }
    let file = join(&[&dir, ".credentials.json"]);
    match files.read_text(&file).ok().and_then(|text| expired(&text, now_ms)) {
        Some(true) => LoginState::Expired,
        Some(false) => LoginState::Valid,
        None if exists || files.exists(&file).unwrap_or(false) => LoginState::Valid,
        None => LoginState::Missing,
    }
}

/// Why `claude-personal` cannot start when its login has expired.
pub const EXPIRED_REASON: &str = "not available: the personal account's login has expired (sign in again with `claude-personal`)";

/// Why `claude-personal` is missing: it cannot be told apart from outside which of the two is the cause.
fn missing_personal(binary: &str) -> String {
    format!("not available: {binary} is not on PATH, or the personal account has no login of its own (sign in with `claude-personal`; the work account's login is never used for it)")
}

/// Why the client `id` cannot start, or `None` when it can: its binary is not installed, or, for the personal
/// account, its own login is missing or has expired. An account's client is never available on the strength of the
/// other account's login.
pub fn unavailable_reason(process: &dyn Process, files: &dyn Files, env: &HashMap<String, String>, now_ms: i64, id: &str, binary: &str) -> Option<String> {
    if process.resolve(binary).is_none() {
        return Some(if id == CLAUDE_PERSONAL { missing_personal(binary) } else { format!("not installed: {binary} is not on PATH") });
    }
    if id != CLAUDE_PERSONAL {
        return None;
    }
    match personal_login(process, files, env, now_ms) {
        LoginState::Valid => None,
        LoginState::Missing => Some(missing_personal(binary)),
        LoginState::Expired => Some(EXPIRED_REASON.to_string()),
    }
}

/// Whether the client `id` can start: see `unavailable_reason`.
pub fn available(process: &dyn Process, files: &dyn Files, env: &HashMap<String, String>, now_ms: i64, id: &str, binary: &str) -> bool {
    unavailable_reason(process, files, env, now_ms, id, binary).is_none()
}
