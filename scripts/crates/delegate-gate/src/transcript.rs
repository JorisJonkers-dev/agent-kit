// SPDX-License-Identifier: LicenseRef-JorisJonkers-Proprietary-1.0
//! The session transcript, asked one question: was the delegate skill loaded?
//!
//! A transcript is JSONL, one object per line, and lines the reader cannot parse
//! are skipped. Four shapes count, and nothing else does: a `Skill` call the
//! harness answered without an error, a typed `/delegate` command from the
//! human, the `invoked_skills` attachment the harness writes when it reloads
//! the skill after a compaction, and Codex's `<skill>` mention. A subagent's own
//! transcript (`agent-<id>.jsonl` under `subagents/`) counts for the first and
//! the attachment shape, never for the typed command.

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The skill every gateway delegation goes through.
const SKILL: &str = "delegate";

/// How many times the transcript is read again, and how long between reads: the
/// harness may still be writing the line the hook is looking for.
const RETRIES: usize = 2;
const RETRY_WAIT: Duration = Duration::from_millis(200);

/// True when any transcript of the session shows the delegate skill loaded.
/// `Err(())` means no transcript could be read at all, which is not evidence of
/// anything and the caller treats as its own kind of deny.
pub fn loaded(
    transcript: &Path,
    agent_id: Option<&str>,
    sleep: &dyn Fn(Duration),
) -> Result<bool, ()> {
    let mut outcome = Err(());
    for attempt in 0..=RETRIES {
        if attempt > 0 {
            sleep(RETRY_WAIT);
        }
        outcome = read_all(transcript, agent_id);
        if matches!(outcome, Ok(true)) {
            break;
        }
    }
    outcome
}

/// The main transcript and every subagent transcript of the session, in turn.
fn read_all(transcript: &Path, agent_id: Option<&str>) -> Result<bool, ()> {
    let mut readable = false;
    if let Ok(text) = std::fs::read_to_string(transcript) {
        readable = true;
        if allows(&text, true) {
            return Ok(true);
        }
    }
    for file in agent_files(transcript, agent_id) {
        if let Ok(text) = std::fs::read_to_string(&file) {
            readable = true;
            if allows(&text, false) {
                return Ok(true);
            }
        }
    }
    if readable {
        Ok(false)
    } else {
        Err(())
    }
}

/// The `agent-<id>.jsonl` files under `<transcript without .jsonl>/subagents/`,
/// however deep the harness nests them. An id that is not a plain name is
/// ignored rather than joined into a path.
fn agent_files(transcript: &Path, agent_id: Option<&str>) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let Some(id) = agent_id else { return files };
    if !safe_id(id) {
        return files;
    }

    let Some(name) = transcript.file_name().and_then(|n| n.to_str()) else { return files };
    let stem = name.strip_suffix(".jsonl").unwrap_or(name);
    let dir = transcript.with_file_name(stem).join("subagents");
    collect(&dir, &format!("agent-{id}.jsonl"), &mut files);
    files
}

/// `^[A-Za-z0-9_-]+$`: an id that names one file and nothing else.
fn safe_id(id: &str) -> bool {
    !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Every file called `name` in `dir` or below it.
fn collect(dir: &Path, name: &str, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect(&path, name, out);
        } else if path.file_name().and_then(|file| file.to_str()) == Some(name) {
            out.push(path);
        }
    }
}

/// True when one transcript's lines carry the evidence. `main` is the session's
/// own transcript, the only one a typed slash command can arrive in.
fn allows(text: &str, main: bool) -> bool {
    let mut skills: Vec<(String, usize)> = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let Ok(value) = serde_json::from_str::<Value>(line) else { continue };
        note_skill_call(&value, index, &mut skills);
        if skill_returned(&value, index, &skills)
            || (main && typed_command(&value))
            || invoked_skills(&value)
            || codex_mention(&value)
        {
            return true;
        }
    }
    false
}

/// Record the id of a `Skill` call for the skill, for its result to answer.
fn note_skill_call(value: &Value, index: usize, skills: &mut Vec<(String, usize)>) {
    if value.get("type").and_then(Value::as_str) != Some("assistant") {
        return;
    }
    let Some(items) = content(value) else { return };
    for item in items {
        if item.get("type").and_then(Value::as_str) != Some("tool_use") {
            continue;
        }
        if item.get("name").and_then(Value::as_str) != Some("Skill") {
            continue;
        }
        let wanted = item
            .get("input")
            .and_then(|input| input.get("skill"))
            .and_then(Value::as_str)
            .is_some_and(names_skill);
        if !wanted {
            continue;
        }
        if let Some(id) = item.get("id").and_then(Value::as_str) {
            skills.push((id.to_string(), index));
        }
    }
}

/// The skill a `Skill` call asks for, `/` before the name allowed.
fn names_skill(skill: &str) -> bool {
    skill.strip_prefix('/').unwrap_or(skill) == SKILL
}

/// A tool result that answered one of the recorded calls, on a later line, and
/// without an error.
fn skill_returned(value: &Value, index: usize, skills: &[(String, usize)]) -> bool {
    if value.get("type").and_then(Value::as_str) != Some("user") {
        return false;
    }
    let Some(items) = content(value) else {
        return false;
    };
    items.iter().any(|item| {
        if item.get("type").and_then(Value::as_str) != Some("tool_result") || flag(item, "is_error")
        {
            return false;
        }
        let Some(id) = item.get("tool_use_id").and_then(Value::as_str) else {
            return false;
        };
        skills
            .iter()
            .any(|(skill_id, at)| skill_id == id && *at < index)
    })
}

/// The `message.content` array of a transcript line.
fn content(value: &Value) -> Option<&[Value]> {
    value.get("message")?.get("content")?.as_array().map(Vec::as_slice)
}

/// True for a JSON `true`, which is what the transcript writes.
fn flag(value: &Value, key: &str) -> bool {
    matches!(value.get(key), Some(Value::Bool(true)))
}

/// A typed `/delegate`: the command the human ran, not a quoted marker.
fn typed_command(value: &Value) -> bool {
    if value.get("type").and_then(Value::as_str) != Some("user") {
        return false;
    }
    if flag(value, "isMeta") || flag(value, "isSidechain") || flag(value, "isCompactSummary") {
        return false;
    }
    if !human_origin(value) {
        return false;
    }
    let Some(text) = value
        .get("message")
        .and_then(|message| message.get("content"))
        .and_then(Value::as_str)
    else {
        return false;
    };
    let text = text.trim_start();
    text.starts_with("<command-message>delegate</command-message>")
        || text.starts_with("<command-name>/delegate</command-name>")
}

/// `origin` absent, null, or the human.
fn human_origin(value: &Value) -> bool {
    match value.get("origin") {
        None | Some(Value::Null) => true,
        Some(origin) => origin.get("kind").and_then(Value::as_str) == Some("human"),
    }
}

/// The harness reloading the skills after a compaction.
fn invoked_skills(value: &Value) -> bool {
    if value.get("type").and_then(Value::as_str) != Some("attachment") {
        return false;
    }
    let Some(attachment) = value.get("attachment") else {
        return false;
    };
    if attachment.get("type").and_then(Value::as_str) != Some("invoked_skills") {
        return false;
    }
    let Some(skills) = attachment.get("skills").and_then(Value::as_array) else { return false };
    skills.iter().any(|skill| skill.get("name").and_then(Value::as_str) == Some(SKILL))
}

/// Codex's `<skill>` mention of the delegate skill in a user message.
fn codex_mention(value: &Value) -> bool {
    if value.get("type").and_then(Value::as_str) != Some("response_item") {
        return false;
    }
    let Some(payload) = value.get("payload") else {
        return false;
    };
    if payload.get("role").and_then(Value::as_str) != Some("user") {
        return false;
    }
    let Some(text) = payload_text(payload) else {
        return false;
    };
    let text = text.trim_start();
    text.starts_with("<skill>") && text.contains("<name>delegate</name>")
}

/// The text of a Codex payload: a string, or the `text` parts of its content.
fn payload_text(payload: &Value) -> Option<String> {
    let content = payload.get("content")?;
    if let Some(text) = content.as_str() {
        return Some(text.to_string());
    }
    let mut text = String::new();
    for item in content.as_array()? {
        if let Some(part) = item.get("text").and_then(Value::as_str) {
            text.push_str(part);
            text.push('\n');
        }
    }
    Some(text)
}
