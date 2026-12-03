//! A writing run's inner check: one command the caller fixed, which the delegate may run from its worktree as
//! often as it likes, through one allowlisted tool, so it sees the compiler's and the linter's errors itself
//! instead of finding them in the caller's `check` after it has finished.
//!
//! A worker runs in a Docker Sandbox from the client's stock image (ADR-0019): it holds neither the repository's
//! toolchain nor its dependencies, so the command cannot run there. It runs on the host, in the worktree, by the
//! gateway. The two meet in the run's own directory, which the sandbox mounts written: the delegate runs the
//! shim (`sh <run dir>/inner-check/inner-check.sh`), which leaves a request file there and waits for the answer
//! files; the gateway, while the client runs, picks the request up, runs the command with `sh -c` in the
//! worktree under the run's time limit, and writes the output (cut to its last characters) and the exit code.
//! The command is never named by the delegate, so the tool is no shell, and nothing here is an MCP server: the
//! gateway's own tools are never reachable from a delegate.
//!
//! Only the clients that can allow one command and nothing else take it: Claude Code (one `Bash` pattern), Vibe
//! (a `bash` tool with a one-command allowlist, in an agent file the run's home gets) and OpenCode (one
//! permission pattern). The others are refused with `inner-check-unsupported`.

use crate::error::GatewayError;
use crate::json::{self, Value};
use crate::launchers::DELEGATION_MARK;
use crate::ports::{Clock, Files, Process, ProcessCommand};
use crate::text::{join, js_slice};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

/// The directory of the run directory the bridge lives in.
pub const DIR: &str = "inner-check";

/// The shim the delegate runs, in `DIR`.
pub const SHIM_FILE: &str = "inner-check.sh";

/// How much of the check's output the delegate gets: the last characters, where compilers put their summary.
pub const OUTPUT_MAX_CHARS: f64 = 16_000.0;

/// The exit code of a check that ran out of time, as `timeout(1)` has it.
pub const TIMED_OUT_EXIT: i32 = 124;

/// The exit code of a check that could not start, as `sh` has it.
pub const CANNOT_START_EXIT: i32 = 127;

/// How often the gateway looks for a request while the client runs.
const POLL_MS: u64 = 100;

/// The shim: a request file, then a wait for the answer, whose exit code is the check's. The command is not
/// in it, and not in any file the delegate can write: the gateway holds it.
const SHIM: &str = r#"#!/bin/sh
# The repository's inner check, run by the model gateway where the toolchain is. It takes no argument.
d=$(dirname "$0")
id="$$-$(date +%s)"
: > "$d/req-$id.tmp" && mv "$d/req-$id.tmp" "$d/req-$id" || exit 70
while [ ! -f "$d/res-$id.code" ]; do sleep 0.2; done
cat "$d/res-$id.out"
exit "$(cat "$d/res-$id.code")"
"#;

/// Whether the client can allow the delegate that one command and nothing else.
pub fn supports(client: &str) -> bool {
    matches!(client, "claude" | "vibe" | "opencode")
}

/// The refusal of a client that cannot.
pub fn refuse_unsupported(client: &str) -> Result<(), GatewayError> {
    if supports(client) {
        return Ok(());
    }
    Err(GatewayError::new(
        "inner-check-unsupported",
        format!("{client} cannot be given one allowlisted command: inner_check works with claude, vibe and opencode"),
    ))
}

/// Where the shim is for a run.
pub fn shim_path(run_dir: &str) -> String {
    join(&[run_dir, DIR, SHIM_FILE])
}

/// The command the delegate is allowed to run, as its client's shell tool sees it.
pub fn command_of(run_dir: &str) -> String {
    format!("sh {}", shim_path(run_dir))
}

/// What the delegate is told about it.
pub fn note(command: &str) -> String {
    format!(
        "You can run the repository's fast check with the command `{command}`. It takes no argument and is the only command you can run. Run it before you finish, and fix what it reports until it exits 0."
    )
}

/// How the inner check went, as the result says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InnerCheckReport {
    pub command: String,
    pub runs: u32,
    pub last_exit_code: Option<i32>,
}

impl InnerCheckReport {
    pub fn to_json(&self) -> Value {
        json::object(vec![
            ("command", Value::str(&self.command)),
            ("runs", Value::Num(f64::from(self.runs))),
            ("last_exit_code", self.last_exit_code.map_or(Value::Null, |code| Value::Num(f64::from(code)))),
        ])
    }
}

/// The gateway's side of the bridge for one run.
pub struct Bridge<'a> {
    pub files: &'a dyn Files,
    pub process: &'a dyn Process,
    pub clock: &'a dyn Clock,
    /// The caller's command, which only the gateway holds.
    pub command: &'a str,
    pub run_dir: &'a str,
    pub work_dir: &'a str,
    pub time_limit_s: f64,
}

impl Bridge<'_> {
    /// Puts the shim where the sandbox can reach it.
    pub fn prepare(&self) -> Result<(), GatewayError> {
        self.files.write_text(&shim_path(self.run_dir), SHIM).map_err(GatewayError::from_fs)
    }

    /// Runs `work` (the client) and answers the delegate's requests while it runs; what the check did comes back
    /// beside what `work` returned.
    pub fn serving<T>(&self, work: impl FnOnce() -> T) -> (T, InnerCheckReport) {
        let stop = AtomicBool::new(false);
        let tally = Mutex::new((0u32, None));
        let started_ms = self.clock.monotonic_ms();
        let value = std::thread::scope(|scope| {
            scope.spawn(|| {
                while !stop.load(Ordering::SeqCst) {
                    self.answer_all(started_ms, &tally);
                    std::thread::sleep(Duration::from_millis(POLL_MS));
                }
            });
            let value = work();
            stop.store(true, Ordering::SeqCst);
            value
        });
        let (runs, last_exit_code) = tally.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner);
        (value, InnerCheckReport { command: self.command.to_string(), runs, last_exit_code })
    }

    /// Every request there is, one at a time.
    fn answer_all(&self, started_ms: f64, tally: &Mutex<(u32, Option<i32>)>) {
        let dir = join(&[self.run_dir, DIR]);
        let names = self.files.list_dir(&dir).unwrap_or_default();
        for name in names {
            let Some(id) = name.strip_prefix("req-").filter(|id| !id.ends_with(".tmp")) else {
                continue;
            };
            // The request goes first: a request that cannot be removed would be answered again.
            if self.files.remove_file(&join(&[&dir, &name])).is_err() {
                continue;
            }
            let (output, code) = self.check(started_ms);
            let _ = self.files.write_text(&join(&[&dir, &format!("res-{id}.out")]), &output);
            let _ = self.files.write_text(&join(&[&dir, &format!("res-{id}.code")]), &code.to_string());
            let mut tally = tally.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            *tally = (tally.0 + 1, Some(code));
        }
    }

    /// One run of the command: its output cut to the last characters, and its exit code.
    fn check(&self, started_ms: f64) -> (String, i32) {
        let left_ms = self.time_limit_s * 1000.0 - (self.clock.monotonic_ms() - started_ms);
        let timeout_ms = left_ms.max(1000.0);
        let command = ProcessCommand {
            command: "sh".to_string(),
            args: vec!["-c".to_string(), self.command.to_string()],
            cwd: Some(self.work_dir.to_string()),
            env: BTreeMap::from([(DELEGATION_MARK.to_string(), "1".to_string())]),
            timeout_ms: Some(timeout_ms as u64),
            stdin: None,
        };
        let (text, code) = match self.process.run(&command) {
            Ok(result) if result.timed_out => (format!("{}{}\ninner check: ran out of time", result.stdout, result.stderr), TIMED_OUT_EXIT),
            Ok(result) => (format!("{}{}", result.stdout, result.stderr), result.exit_code),
            Err(message) => (format!("inner check: cannot start: {message}"), CANNOT_START_EXIT),
        };
        let cut = js_slice(&text, -OUTPUT_MAX_CHARS, None);
        if cut == text {
            return (text, code);
        }
        (format!("[the output is cut to its last {OUTPUT_MAX_CHARS} characters]\n{cut}"), code)
    }
}

/// The agent file a Vibe writing run with an inner check gets in its home: the `delegate-write` agent, and a
/// `bash` tool that may run `command` and nothing else.
pub fn vibe_agent(command: &str) -> String {
    let quoted = json::compact(&Value::str(command));
    format!(
        r#"display_name = "Delegate Write With Check"
description = "Write delegate for the model gateway: edits files in its worktree and runs one fixed check"
safety = "safe"
enabled_tools = ["read_file", "grep", "write_file", "edit", "bash"]
enabled_skills = ["re:^$"]
outside_workdir = "deny"
enable_subagents = false
include_project_context = false

[tools.write_file]
permission = "always"

[tools.edit]
permission = "always"

[tools.bash]
permission = "ask"
allowlist = [{quoted}]

[session_logging]
enabled = false
"#
    )
}

/// The Vibe agent a writing run with an inner check runs through.
pub const VIBE_AGENT: &str = "delegate-write-check";
