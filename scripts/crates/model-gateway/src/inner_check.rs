//! A writing run's inner check: one command the caller fixed, which the delegate may run from its worktree as
//! often as it likes, through one allowlisted tool, so it sees the compiler's and the linter's errors itself
//! instead of finding them in the caller's `check` after it has finished.
//!
//! A worker runs in a Docker Sandbox from the client's stock image (ADR-0019): it holds neither the repository's
//! toolchain nor its dependencies, so the command cannot run there. It runs on the host, in the worktree, by the
//! gateway, and **confined** (`check_confine`): the command runs what the delegate wrote (`build.rs`, procedural
//! macros, Makefiles, tests), and its output goes back to the delegate, so it reads the worktree and the toolchain
//! and nothing else of the machine, writes the worktree and a private temporary directory, and has no network.
//! A machine that cannot confine it refuses the run with `inner-check-unconfined`. The two sides meet in the
//! run's own directory, which the sandbox mounts written: the delegate runs the shim
//! (`sh <run dir>/inner-check/inner-check.sh`), which leaves a request file there and waits for the answer
//! files; the gateway, while the client runs, picks the request up, runs the command with `sh -c` in the
//! worktree under what is left of the run's time limit, and writes the output (cut to its last characters) and
//! the exit code. The command is never named by the delegate, so the tool is no shell, and nothing here is an MCP
//! server: the gateway's own tools are never reachable from a delegate. The run directory is the answer channel
//! and is never given to the check. The channel's directory (`inner-check`) is opened once, before the client
//! starts, as a directory descriptor that follows no link, and every listing, removal and answer after that is an
//! `*at` call on it: the delegate can move that directory away and put a link in its place, which then leads nowhere
//! the gateway writes to.
//!
//! Only the clients that can allow one command and nothing else take it: Claude Code (one `Bash` pattern), Vibe
//! (a `bash` tool with a one-command allowlist, in an agent file the run's home gets) and OpenCode (one
//! permission pattern). The others are refused with `inner-check-unsupported`.

use crate::check_confine::{confined_check, probe_check, CheckRun, UNCONFINED};
use crate::error::GatewayError;
use crate::json::{self, Value};
use crate::ports::{Clock, Directory, Files, FsError, Process};
use crate::text::{join, js_slice};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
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

/// The exit code of an answer the gateway could not write, as the shim gives it to the delegate.
pub const CANNOT_ANSWER_EXIT: i32 = 70;

/// The exit code of a check the run has no more of (its count or its time).
pub const REFUSED_EXIT: i32 = 75;

/// How often the gateway looks for a request while the client runs.
const POLL_MS: u64 = 100;

/// How many checks one run may have run: the delegate is told to run the check before it finishes, not in a loop.
pub const MAX_CHECKS: u32 = 100;

/// How many requests past `MAX_CHECKS` are answered with a refusal; the rest are removed unanswered.
const MAX_REFUSALS: u32 = 50;

/// How often a running check says it is alive to the stall policy, which otherwise sees a client that has written
/// nothing for as long as the check takes.
const ACTIVITY_MS: u64 = 1_000;

/// The shim: a request file, then a wait for the answer, whose exit code is the check's. The command is not
/// in it, and not in any file the delegate can write: the gateway holds it. It gives up at the run's time limit
/// (exit 124) and when the answer cannot be read it exits 70, so a gateway that died or could not write its answer
/// does not leave the delegate waiting.
pub fn shim(time_limit_s: f64) -> String {
    let limit = if time_limit_s.is_finite() && time_limit_s >= 1.0 { time_limit_s.ceil() as u64 } else { 1 };
    format!(
        r#"#!/bin/sh
# The repository's inner check, run by the model gateway where the toolchain is. It takes no argument.
d=$(dirname "$0")
id="$$-$(date +%s)-$(od -An -N6 -tx1 /dev/urandom 2>/dev/null | tr -d ' \n')"
end=$(( $(date +%s) + {limit} ))
: > "$d/req-$id.tmp" && mv "$d/req-$id.tmp" "$d/req-$id" || exit 70
while [ ! -f "$d/res-$id.code" ]; do
  if [ "$(date +%s)" -ge "$end" ]; then
    rm -f "$d/req-$id"
    echo "inner check: no answer within the run's time limit" >&2
    exit 124
  fi
  sleep 0.2
done
cat "$d/res-$id.out" 2>/dev/null
code=$(cat "$d/res-$id.code" 2>/dev/null)
rm -f "$d/res-$id.out" "$d/res-$id.code"
case "$code" in ''|*[!0-9]*) code=70 ;; esac
exit "$code"
"#
    )
}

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
    /// The gateway's environment: where the toolchain is, which the confined check may read.
    pub env: &'a HashMap<String, String>,
    /// Where the check's private temporary directory is made.
    pub temp: &'a str,
    /// The caller's command, which only the gateway holds.
    pub command: &'a str,
    pub run_dir: &'a str,
    pub work_dir: &'a str,
    pub time_limit_s: f64,
    /// Told while a check runs, so the stall policy does not take a client waiting on its check for a silent one.
    pub activity: Option<&'a (dyn Fn() + Sync)>,
    /// The answer channel's directory, held open from `prepare` on; start it as `Channel::default()`.
    pub channel: Channel<'a>,
}

/// The answer channel's directory, once it is opened.
pub type Channel<'a> = OnceLock<Box<dyn Directory + 'a>>;

/// The directory by its path, for a file system that cannot hold a handle (a test's): what every call does is
/// then by path, as it always was.
struct PathDirectory<'a> {
    files: &'a dyn Files,
    path: String,
}

impl Directory for PathDirectory<'_> {
    fn names(&self) -> Vec<String> {
        self.files.list_dir(&self.path).unwrap_or_default()
    }

    fn remove_file(&self, name: &str) -> Result<(), FsError> {
        self.files.remove_file(&join(&[&self.path, name]))
    }

    fn write_atomic(&self, name: &str, content: &str) -> Result<(), FsError> {
        self.files.write_atomic(&join(&[&self.path, name]), content)
    }

    fn intact(&self) -> bool {
        true
    }
}

/// Sets the flag when it goes out of scope, however the scope ends: a panic in the client's work must still stop
/// the thread that answers, which a scope would otherwise wait for forever.
struct Stop<'a>(&'a AtomicBool);

impl Drop for Stop<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

impl Bridge<'_> {
    /// Refuses a machine that cannot confine the check (`inner-check-unconfined`), then puts the shim where the
    /// sandbox can reach it.
    pub fn prepare(&self) -> Result<(), GatewayError> {
        probe_check(&self.check_run(1_000, true))?;
        self.files.write_text(&shim_path(self.run_dir), &shim(self.time_limit_s)).map_err(GatewayError::from_fs)?;
        // Opened here, before the client starts: the delegate cannot have swapped it for a link yet.
        let dir = join(&[self.run_dir, DIR]);
        let held: Box<dyn Directory + '_> = match self.files.open_dir(&dir) {
            Ok(held) => held,
            Err(error) if error.code == "ENOSYS" => Box::new(PathDirectory { files: self.files, path: dir }),
            Err(error) => return Err(GatewayError::from_fs(error)),
        };
        let _ = self.channel.set(held);
        Ok(())
    }

    fn check_run(&self, timeout_ms: u64, confine: bool) -> CheckRun<'_> {
        CheckRun { files: self.files, process: self.process, env: self.env, temp: self.temp, command: self.command, work_dir: self.work_dir, timeout_ms, confine }
    }

    /// Runs `work` (the client) and answers the delegate's requests while it runs; what the check did comes back
    /// beside what `work` returned. The answer files are gone when it returns.
    pub fn serving<T>(&self, work: impl FnOnce() -> T) -> (T, InnerCheckReport) {
        let mut value = None;
        let mut work = Some(work);
        let report = self.serve(&mut || value = work.take().map(|work| work()));
        (value.expect("the client ran"), report)
    }

    /// `serving` without the client's type: one function for every client, so what it does is the same everywhere.
    fn serve(&self, work: &mut dyn FnMut()) -> InnerCheckReport {
        // With no channel (`prepare` was not called, so there is no shim either) nothing is answered.
        let Some(dir) = self.channel.get() else {
            work();
            return InnerCheckReport { command: self.command.to_string(), runs: 0, last_exit_code: None };
        };
        let stop = AtomicBool::new(false);
        let tally = Mutex::new((0u32, None));
        let started_ms = self.clock.monotonic_ms();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let mut refused = 0;
                while !stop.load(Ordering::SeqCst) {
                    self.answer_all(dir.as_ref(), started_ms, &stop, &tally, &mut refused);
                    std::thread::sleep(Duration::from_millis(POLL_MS));
                }
            });
            let _stop = Stop(&stop);
            work();
        });
        self.clear(dir.as_ref());
        let (runs, last_exit_code) = tally.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner);
        InnerCheckReport { command: self.command.to_string(), runs, last_exit_code }
    }

    /// Removes what is left in the bridge's directory but the shim: requests nobody will answer, answers nobody read.
    fn clear(&self, dir: &dyn Directory) {
        for name in dir.names() {
            if name.starts_with("req-") || name.starts_with("res-") {
                let _ = dir.remove_file(&name);
            }
        }
    }

    /// Every request there is, one at a time, until the client has ended.
    pub(crate) fn answer_all(&self, dir: &dyn Directory, started_ms: f64, stop: &AtomicBool, tally: &Mutex<(u32, Option<i32>)>, refused: &mut u32) {
        // The channel is the directory opened before the client started. If its name no longer leads to it (the
        // delegate moved it and put something else there), nothing is answered: its shim never sees an answer
        // and gives up at the run's time limit, and nothing is written where the name now leads.
        if !dir.intact() {
            return;
        }
        for name in dir.names() {
            if stop.load(Ordering::SeqCst) {
                return;
            }
            let Some(id) = name.strip_prefix("req-").filter(|id| !id.ends_with(".tmp") && !id.is_empty()) else {
                continue;
            };
            // The request goes first: a request that cannot be removed would be answered again.
            if dir.remove_file(&name).is_err() {
                continue;
            }
            if !id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')) {
                continue;
            }
            let used = tally.lock().unwrap_or_else(std::sync::PoisonError::into_inner).0;
            // Only a check that ran counts as a run: an answer that refuses (the run's checks or time are spent) is
            // not one, and does not become the last exit code either.
            let (output, code, ran) = if used >= MAX_CHECKS {
                *refused += 1;
                if *refused > MAX_REFUSALS {
                    continue;
                }
                (format!("inner check: this run has used its {MAX_CHECKS} checks"), REFUSED_EXIT, false)
            } else {
                if let Some(activity) = self.activity {
                    activity();
                }
                self.check(started_ms)
            };
            let code = self.answer(dir, id, &output, code);
            if ran {
                let mut tally = tally.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                *tally = (tally.0 + 1, Some(code));
            }
        }
    }

    /// Writes the answer, output before exit code (the delegate waits for the code), each through a name of its own
    /// that is renamed into place, so neither a link nor a file the delegate left at the answer's name is written
    /// through. An answer that cannot be written is still answered, with an exit code that says so; the exit code
    /// the delegate got is the one returned.
    fn answer(&self, dir: &dyn Directory, id: &str, output: &str, code: i32) -> i32 {
        let out = dir.write_atomic(&format!("res-{id}.out"), output);
        let code = if out.is_ok() { code } else { CANNOT_ANSWER_EXIT };
        if dir.write_atomic(&format!("res-{id}.code"), &code.to_string()).is_err() {
            // The delegate's shim gives up at the run's time limit; there is no second way to tell it.
            return CANNOT_ANSWER_EXIT;
        }
        code
    }

    /// One run of the command: its output cut to the last characters, and its exit code. The run's time is the
    /// bound: a check asked for after it has gone is not run.
    fn check(&self, started_ms: f64) -> (String, i32, bool) {
        let left_ms = self.time_limit_s * 1000.0 - (self.clock.monotonic_ms() - started_ms);
        if left_ms < 1.0 {
            return ("inner check: the run's time is spent".to_string(), TIMED_OUT_EXIT, false);
        }
        let run = self.check_run(left_ms as u64, true);
        let done = AtomicBool::new(false);
        let outcome = std::thread::scope(|scope| {
            if let Some(activity) = self.activity {
                scope.spawn(|| {
                    while !done.load(Ordering::SeqCst) {
                        activity();
                        for _ in 0..ACTIVITY_MS / 50 {
                            if done.load(Ordering::SeqCst) {
                                break;
                            }
                            std::thread::sleep(Duration::from_millis(50));
                        }
                    }
                });
            }
            let _done = Stop(&done);
            confined_check(&run)
        });
        // A refusal of the machine, and a check that could not be started, are not runs of the check.
        let (text, code, ran) = match outcome {
            Ok(result) if result.timed_out => (format!("{}{}\ninner check: ran out of time", result.stdout, result.stderr), TIMED_OUT_EXIT, true),
            Ok(result) => (format!("{}{}", result.stdout, result.stderr), result.exit_code, true),
            Err(error) if error.code == UNCONFINED => (format!("inner check: refused, {}: {}", error.code, error.message), CANNOT_START_EXIT, false),
            Err(error) => (format!("inner check: cannot start: {}", error.message), CANNOT_START_EXIT, false),
        };
        let cut = js_slice(&text, -OUTPUT_MAX_CHARS, None);
        if cut == text {
            return (text, code, ran);
        }
        (format!("[the output is cut to its last {OUTPUT_MAX_CHARS} characters]\n{cut}"), code, ran)
    }
}

/// The agent file a Vibe writing run with an inner check gets in its home: the `delegate-write` agent setup installs,
/// with every tool always allowed. Its `bash` may run anything in the worktree, and `command` too, whose shim lies
/// outside it: the allowlist is what grants that one path past `outside_workdir = "deny"`. A headless run has nobody
/// to answer an `ask`, so `ask` is a refusal; the run's Docker Sandbox is what holds the shell in.
pub fn vibe_agent(command: &str) -> String {
    let quoted = json::compact(&Value::str(command));
    format!(
        r#"display_name = "Delegate Write With Check"
description = "Write delegate for the model gateway: edits files in its worktree and runs its check"
safety = "safe"
enabled_tools = ["read_file", "grep", "write_file", "edit", "bash"]
enabled_skills = ["re:^$"]
outside_workdir = "deny"
enable_subagents = false
include_project_context = false

[tools.read_file]
permission = "always"

[tools.grep]
permission = "always"

[tools.write_file]
permission = "always"

[tools.edit]
permission = "always"

[tools.bash]
permission = "always"
allowlist = [{quoted}]

[session_logging]
enabled = false
"#
    )
}

/// The Vibe agent a writing run with an inner check runs through.
pub const VIBE_AGENT: &str = "delegate-write-check";
