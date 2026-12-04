// SPDX-License-Identifier: LicenseRef-JorisJonkers-Proprietary-1.0
//! delegate-gate: the PreToolUse hook that sends every delegation to the model
//! gateway through the delegate skill.
//!
//! ```text
//! delegate-gate < PAYLOAD
//! ```
//!
//! The payload is the agent's hook JSON on stdin (`tool_name`, `tool_input`,
//! `transcript_path`, and for a subagent `agent_id`). The hook:
//!
//! * reads a call as a delegation when the tool is the gateway's own
//!   `mcp__model-gateway__run` or `__batch` (or Codex's `model_gateway`
//!   spelling), or when a `Bash`, `Monitor` or Codex `shell` command runs
//!   `model-gateway run|batch`: directly, behind an assignment or `env`, in
//!   `cd x && model-gateway run`, behind a pipe or parentheses, through a shell
//!   `-c`, `eval`, `$(...)`, a backtick, or a heredoc fed to a shell. Every
//!   other call is allowed at once, and its transcript is never opened;
//! * allows the delegation when the session's transcript shows the delegate
//!   skill loaded (see `transcript`): a `Skill` call answered without an
//!   error, a typed `/delegate`, the harness's `invoked_skills` attachment, or
//!   Codex's `<skill>` mention, in the session's own transcript or a subagent's;
//! * denies with the JSON line below when no transcript shows it, and when the
//!   transcript cannot be read at all — the owner's rule is that a delegation
//!   never goes out without the skill.
//!
//! ```json
//! {"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":"..."}}
//! ```
//!
//! It follows ADR-0002's rules for a hook: a deny is that JSON line on stdout
//! with exit 0, an allow prints nothing, and the hook reads local files only.

mod shell;
mod transcript;

use serde_json::{json, Value};
use std::io::{Read, Write};
use std::path::Path;
use std::time::Duration;

/// The gateway's own tools: a call to one of these is a delegation, whatever
/// its input says.
const DELEGATION_TOOLS: [&str; 4] = [
    "mcp__model-gateway__run",
    "mcp__model-gateway__batch",
    "mcp__model_gateway__run",
    "mcp__model_gateway__batch",
];

/// The tools that run a command line: Claude Code's two, and Codex's one.
const SHELL_TOOLS: [&str; 3] = ["Bash", "Monitor", "shell"];

/// The words a command line can put before the program it runs.
const PREFIX_WORDS: [&str; 6] = ["command", "env", "exec", "nice", "nohup", "time"];

/// How deep a command inside a command is still read: `bash -c`, `eval`, `$(...)`
/// and a heredoc body each nest one further.
const MAX_DEPTH: usize = 5;

/// No sign the owner started delegation in this session. The reasons say only that delegation is not allowed and who
/// may start it: no instructions for reaching the gateway, so an agent is not led to start delegating on its own.
const NO_EVIDENCE: &str = "Not allowed: delegation through the model gateway is reserved for the owner, who starts it by typing /delegate ($delegate in Codex). Do not retry this call or reach the gateway another way; continue without it, or tell the owner you think delegation would help and let them decide.";

/// The session's transcript cannot be read, so nothing proves the owner started delegation.
const CANNOT_READ: &str = "Not allowed: the session transcript cannot be read, so nothing shows the owner started delegation with /delegate ($delegate in Codex). Do not retry this call or reach the gateway another way; continue without it, or tell the owner.";

/// The payload did not parse, but its text names a delegation.
const NOT_JSON: &str = "Not allowed: this call names a model-gateway run or batch and could not be checked. Delegation is reserved for the owner, who starts it with /delegate ($delegate in Codex). Do not retry it or reach the gateway another way.";

/// What the hook reads from its machine: how it waits between transcript reads.
/// Tests inject a no-op, so a retry costs them nothing.
pub struct Ctx {
    pub sleep: Box<dyn Fn(Duration)>,
}

/// The hook's whole behaviour: the JSON line to print for `input`, if any.
pub fn run(input: &str, ctx: &Ctx) -> Option<String> {
    match serde_json::from_str::<Value>(input) {
        Ok(payload) => decide(&payload, ctx),
        Err(_) => names_delegation_text(input).then(|| deny(NOT_JSON)),
    }
}

/// The payload's decision: `None` allows, `Some(line)` denies.
fn decide(payload: &Value, ctx: &Ctx) -> Option<String> {
    let tool = payload.get("tool_name").and_then(Value::as_str).unwrap_or("");
    if DELEGATION_TOOLS.contains(&tool) {
        return evidence(payload, ctx);
    }
    if !SHELL_TOOLS.contains(&tool) {
        return None;
    }
    let command = command_of(payload)?;
    if !delegates(&command, 0) {
        return None;
    }
    evidence(payload, ctx)
}

/// The transcript's answer for a delegation.
fn evidence(payload: &Value, ctx: &Ctx) -> Option<String> {
    let Some(path) = payload.get("transcript_path").and_then(Value::as_str) else {
        return Some(deny(CANNOT_READ));
    };
    let agent_id = payload.get("agent_id").and_then(Value::as_str);
    match transcript::loaded(Path::new(path), agent_id, &*ctx.sleep) {
        Ok(true) => None,
        Ok(false) => Some(deny(NO_EVIDENCE)),
        Err(()) => Some(deny(CANNOT_READ)),
    }
}

/// The command line of a shell call: Codex sends its words as an array.
fn command_of(payload: &Value) -> Option<String> {
    match payload.get("tool_input")?.get("command")? {
        Value::String(command) => Some(command.clone()),
        Value::Array(words) => {
            Some(words.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" "))
        }
        _ => None,
    }
}

/// True when `command` runs `model-gateway run` or `model-gateway batch`,
/// however it is wrapped.
fn delegates(command: &str, depth: usize) -> bool {
    if depth > MAX_DEPTH {
        return false;
    }
    let scan = shell::scan(command);
    for segment in &scan.segments {
        let argv = strip_prefixes(segment);
        if adjacent_delegation(argv) {
            return true;
        }
        if nested_argument(argv).is_some_and(|inner| delegates(&inner, depth + 1)) {
            return true;
        }
        if argv.iter().any(|token| substitution(token) && delegates(token, depth + 1)) {
            return true;
        }
    }
    scan.bodies.iter().any(|text| delegates(text, depth + 1))
}

/// Two adjacent words: the gateway program, then the subcommand that delegates.
fn adjacent_delegation(argv: &[String]) -> bool {
    argv.windows(2).any(|pair| {
        shell::basename(&pair[0]) == "model-gateway" && matches!(pair[1].as_str(), "run" | "batch")
    })
}

/// The command a shell `-c` or `eval` runs, as text to read again.
fn nested_argument(argv: &[String]) -> Option<String> {
    let program = shell::basename(argv.first()?);
    if shell::is_shell(program) {
        let at = argv.iter().position(|w| ["-c", "-lc", "-ic"].contains(&w.as_str()))?;
        return argv.get(at + 1).cloned();
    }
    if program == "eval" {
        return Some(argv[1..].join(" "));
    }
    None
}

/// True for a word that runs a command inside itself.
fn substitution(token: &str) -> bool {
    token.contains("$(") || token.contains('`')
}

/// The command line without the assignments and the words that only pass it on.
fn strip_prefixes(mut argv: &[String]) -> &[String] {
    while let Some(head) = argv.first() {
        if is_assignment(head) || PREFIX_WORDS.contains(&shell::basename(head)) {
            argv = &argv[1..];
        } else {
            break;
        }
    }
    argv
}

/// `^[A-Za-z_][A-Za-z0-9_]*=`: an assignment in front of the command.
fn is_assignment(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else {
        return false;
    };
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// The invalid-payload rule: the raw text names a delegation.
fn names_delegation_text(text: &str) -> bool {
    names_mcp_tool(text) || names_command(text)
}

/// `mcp__model[-_]gateway__(run|batch)`
fn names_mcp_tool(text: &str) -> bool {
    for prefix in ["mcp__model-gateway__", "mcp__model_gateway__"] {
        let hits = text.match_indices(prefix).any(|(at, _)| {
            let rest = &text[at + prefix.len()..];
            rest.starts_with("run") || rest.starts_with("batch")
        });
        if hits {
            return true;
        }
    }
    false
}

/// `model-gateway[^;&|]*[[:space:]](run|batch)`
fn names_command(text: &str) -> bool {
    let mut from = 0;
    while let Some(at) = text[from..].find("model-gateway") {
        let start = from + at + "model-gateway".len();
        let tail = &text[start..];
        let end = tail.find([';', '&', '|']).unwrap_or(tail.len());
        if spaced_verb(&tail[..end]) {
            return true;
        }
        from = start;
    }
    false
}

/// A whitespace, then `run` or `batch`.
fn spaced_verb(text: &str) -> bool {
    text.char_indices().any(|(at, c)| {
        let rest = &text[at + c.len_utf8()..];
        c.is_whitespace() && (rest.starts_with("run") || rest.starts_with("batch"))
    })
}

/// The deny line the agent reads.
fn deny(reason: &str) -> String {
    json!({"hookSpecificOutput": {
        "hookEventName": "PreToolUse",
        "permissionDecision": "deny",
        "permissionDecisionReason": reason,
    }})
    .to_string()
}

/// What `--help` prints: the hook is run by the agent, so a person sees this only
/// when checking that it starts.
pub const USAGE: &str = "usage: delegate-gate < PAYLOAD
A PreToolUse hook: reads the agent's tool call as JSON on stdin and prints a deny
when it delegates to the model gateway (mcp__model-gateway__run/-__batch, or a
Bash, Monitor or shell command running `model-gateway run|batch`) without the
delegate skill loaded in the session. It always exits 0.";

/// The command line: `--help` or `-h` prints [`USAGE`]; anything else runs the hook.
pub fn run_cli(args: &[String], stdin: &mut dyn Read, stdout: &mut dyn Write) -> i32 {
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        let _ = writeln!(stdout, "{USAGE}");
        return 0;
    }
    run_main(stdin, stdout)
}

/// The executable: reads the payload from `stdin`, prints a deny to `stdout`, and
/// always returns 0. The streams are trait objects, not generics: a generic copy made for the
/// executable's own test binary would never run and count as uncovered.
pub fn run_main(stdin: &mut dyn Read, stdout: &mut dyn Write) -> i32 {
    let mut input = String::new();
    if stdin.read_to_string(&mut input).is_err() {
        return 0;
    }
    let ctx = Ctx {
        sleep: Box::new(std::thread::sleep),
    };
    if let Some(line) = run(&input, &ctx) {
        let _ = writeln!(stdout, "{line}");
    }
    0
}

#[cfg(test)]
mod tests;
