//! The repair loop of a writing run: when the caller's check fails, when the delegate ends without changing a file, or
//! when the provider drops the run, the gateway asks the same client session to fix it (or a new session on the same
//! worktree, for a client that cannot resume), up to `max_rounds` times, instead of leaving the caller to start a fresh
//! run.
//!
//! This module holds what is pure: the input and its limits, the settings that cap it, what counts as a transient
//! failure, which lines of a check's output a model is shown, the prompts of a repair round and the report of the
//! rounds. The loop itself is `RunCommand::gated_attempt` (run_command.rs): one attempt on one model whose gates
//! are the staged check and these rounds. It takes the model, the worktree, the task and the errors so far, and it
//! gives back the per-round records and whether the gates passed, so a ladder that moves a run from model to model
//! on one worktree can call it once per step.

use crate::error::GatewayError;
use crate::json::{self, Object, Value};
use crate::run::RunClient;

/// What `settings.repair` says: the most rounds any run may ask for, the backoff before a repair after a
/// transient failure (doubled each time, up to the longest), and the total time the rounds of one attempt may
/// take together (every launch, backoff and check included).
#[derive(Clone, Debug, PartialEq)]
pub struct RepairSettings {
    pub max_rounds_cap: u32,
    pub backoff_s: f64,
    pub backoff_max_s: f64,
    pub total_budget_s: f64,
}

impl Default for RepairSettings {
    fn default() -> Self {
        RepairSettings { max_rounds_cap: 5, backoff_s: 5.0, backoff_max_s: 60.0, total_budget_s: 3600.0 }
    }
}

const FIELDS: [&str; 4] = ["max_rounds_cap", "backoff_s", "backoff_max_s", "total_budget_s"];

fn invalid(message: String) -> GatewayError {
    GatewayError::new("invalid-config", message)
}

/// `base` with what `raw` (a `settings.repair` object) states over it.
pub fn merge(base: &RepairSettings, raw: Option<&Value>) -> Result<RepairSettings, GatewayError> {
    let Some(raw) = raw else { return Ok(base.clone()) };
    let Some(object) = raw.as_object() else { return Err(invalid("settings.repair must be an object".to_string())) };
    if let Some((name, _)) = object.entries().into_iter().find(|(name, _)| !FIELDS.contains(name)) {
        return Err(invalid(format!("settings.repair.{name} is not a setting: it has {}", FIELDS.join(", "))));
    }
    let number = |name: &str, current: f64| match object.get(name) {
        None => Ok(current),
        Some(Value::Num(value)) if (0.0..=86_400.0).contains(value) => Ok(*value),
        Some(_) => Err(invalid(format!("settings.repair.{name} must be a number from 0 to 86400"))),
    };
    let cap = number("max_rounds_cap", f64::from(base.max_rounds_cap))?;
    if cap.fract() != 0.0 {
        return Err(invalid("settings.repair.max_rounds_cap must be a whole number".to_string()));
    }
    let total = number("total_budget_s", base.total_budget_s)?;
    if total < 1.0 {
        return Err(invalid("settings.repair.total_budget_s must be a number from 1 to 86400".to_string()));
    }
    Ok(RepairSettings { max_rounds_cap: cap as u32, backoff_s: number("backoff_s", base.backoff_s)?, backoff_max_s: number("backoff_max_s", base.backoff_max_s)?, total_budget_s: total })
}

impl RepairSettings {
    /// The wait before the `n`th repair after a transient failure (from 1): the backoff doubled each time.
    pub fn backoff_ms(&self, n: u32) -> u64 {
        let seconds = (self.backoff_s * 2f64.powi(n.saturating_sub(1).min(20) as i32)).min(self.backoff_max_s);
        (seconds * 1000.0).round() as u64
    }
}

/// A writing run's `repair` input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Repair {
    pub max_rounds: u32,
    pub on_check_failed: bool,
    pub on_transient: bool,
}

const SHAPE: &str = r#"repair must be {"max_rounds": a whole number above 0, "on": a non-empty list of "check-failed" and "transient"}"#;

/// Reads `repair`: `{max_rounds, on}`; `on` names both reasons when it is left out. A run that names none repairs nothing.
pub fn read_repair(raw: &Object) -> Result<Option<Repair>, GatewayError> {
    let Some(value) = raw.get("repair") else { return Ok(None) };
    let object = value.as_object().ok_or_else(|| GatewayError::invalid_input(SHAPE))?;
    if object.entries().into_iter().any(|(key, _)| key != "max_rounds" && key != "on") {
        return Err(GatewayError::invalid_input(SHAPE));
    }
    let max_rounds = match object.get("max_rounds") {
        Some(Value::Num(rounds)) if rounds.fract() == 0.0 && *rounds >= 1.0 && *rounds <= f64::from(u32::MAX) => *rounds as u32,
        _ => return Err(GatewayError::invalid_input(SHAPE)),
    };
    let (mut on_check_failed, mut on_transient) = (true, true);
    match object.get("on") {
        None => {}
        Some(Value::Arr(reasons)) if !reasons.is_empty() => {
            on_check_failed = false;
            on_transient = false;
            for reason in reasons {
                match reason.as_str() {
                    Some("check-failed") => on_check_failed = true,
                    Some("transient") => on_transient = true,
                    _ => return Err(GatewayError::invalid_input(SHAPE)),
                }
            }
        }
        Some(_) => return Err(GatewayError::invalid_input(SHAPE)),
    }
    Ok(Some(Repair { max_rounds, on_check_failed, on_transient }))
}

impl Repair {
    pub fn to_json(&self) -> Value {
        let mut on = Vec::new();
        if self.on_check_failed {
            on.push(Value::str("check-failed"));
        }
        if self.on_transient {
            on.push(Value::str("transient"));
        }
        json::object(vec![("max_rounds", Value::Num(f64::from(self.max_rounds))), ("on", Value::Arr(on))])
    }

    /// The rounds the run gets: what it asked for, held to the cap; and whether the cap held it.
    pub fn limit(&self, settings: &RepairSettings) -> (u32, bool) {
        (self.max_rounds.min(settings.max_rounds_cap), self.max_rounds > settings.max_rounds_cap)
    }
}

/// Whether a client can continue the session of an earlier launch (`claude --resume`, `codex exec resume`,
/// `opencode run --session`). Vibe, Antigravity and Hermes cannot: a repair on them is a new session.
pub fn can_resume(client: RunClient) -> bool {
    matches!(client, RunClient::Claude | RunClient::ClaudePersonal | RunClient::Codex | RunClient::Opencode)
}

/// What a client prints when it is asked to continue a session it does not have.
pub fn session_missing(stderr: &str) -> bool {
    let said = stderr.to_ascii_lowercase();
    (said.contains("session") || said.contains("conversation") || said.contains("thread") || said.contains("rollout")) && (said.contains("not found") || said.contains("no conversation") || said.contains("no rollout") || said.contains("does not exist"))
}

/// Whether a run that failed with `reason` was dropped by the transport rather than ended by the model or the
/// caller: a 5xx (any status from 500 to 599, the Cloudflare edge's 520 to 524 among them, as a number the client
/// reported or as a status its error text names) or a reset, a closed or a refused connection, said in the client's
/// error or on its stderr; and a stall, where the client wrote nothing at all and the provider call behind it never
/// came back. A timeout, the caller's own cancel, a refusal (rate limit, credentials) and a run that exited 0 are not.
pub fn is_transient(reason: Option<&str>, stderr: &str, error: Option<(&str, Option<f64>)>) -> bool {
    let Some(reason) = reason else { return false };
    // A stall is a dropped provider call, whatever the client's stderr has to say about it.
    if reason == crate::stall::STALLED {
        return true;
    }
    if !(reason.starts_with("exit-") || reason == "client-error" || reason == "parse-error") {
        return false;
    }
    if let Some((_, Some(status))) = error {
        if (500.0..600.0).contains(&status) {
            return true;
        }
    }
    let said = format!("{}\n{}", stderr, error.map_or("", |(text, _)| text)).to_ascii_lowercase();
    if says_5xx(&said) {
        return true;
    }
    ["502 bad gateway", "503 service unavailable", "504 gateway timeout", "bad gateway", "service unavailable", "gateway timeout", "overloaded", "connection reset", "econnreset", "connection closed", "connection refused", "socket hang up", "broken pipe", "unexpected eof", "error sending request", "http 500", "http 502", "http 503", "http 504", "status 502", "status 503", "status 504", "status code: 5"]
        .iter()
        .any(|needle| said.contains(needle))
}

/// Whether a text names an HTTP 5xx as a whole number: `http 502`, `status 520`, `Error: 524`, `status code: 503`.
/// A longer number that begins with the same digits (`HTTP 5240 ok`) is not one.
fn says_5xx(said: &str) -> bool {
    said.split(|character: char| !character.is_ascii_digit()).filter_map(|token| token.parse::<u16>().ok()).any(|code| (500..600).contains(&code))
}

/// How much of a check's output a model is shown.
const ERRORS_MAX_CHARS: usize = 8_000;

/// The lines of a check's output that carry its errors, each with the few lines after it that continue it (a
/// compiler's `-->` and source excerpt), cut to the last `ERRORS_MAX_CHARS` characters. An output with no line
/// that looks like an error is shown by its tail.
pub fn error_lines(output: &str) -> String {
    let lines: Vec<&str> = output.lines().collect();
    let mut keep = vec![false; lines.len()];
    for (at, line) in lines.iter().enumerate() {
        let lower = line.to_ascii_lowercase();
        let is_error = ["error", "failed", "failure", "panicked", "assertion", "fatal", "traceback", "cannot find", "not found"].iter().any(|word| lower.contains(word)) || lower.contains("--> ");
        if is_error {
            for next in at..lines.len().min(at + 5) {
                let continuation = next == at || lines[next].starts_with(' ') || lines[next].starts_with('\t') || lines[next].contains(" |") || lines[next].trim_start().starts_with('|') || lines[next].trim_start().starts_with("-->");
                if !continuation {
                    break;
                }
                keep[next] = true;
            }
        }
    }
    let picked: Vec<&str> = lines.iter().zip(&keep).filter(|(_, kept)| **kept).map(|(line, _)| *line).collect();
    let text = if picked.is_empty() { output.to_string() } else { picked.join("\n") };
    crate::run_failure::tail(text.trim_end(), ERRORS_MAX_CHARS)
}

/// What the model of a repair round is told. `files` are what the worktree holds staged.
pub struct Brief<'a> {
    pub task: &'a str,
    pub stage: Option<&'a str>,
    pub command: &'a str,
    pub exit_code: i32,
    pub errors: &'a str,
    pub files: &'a [String],
}

/// What a failed check tells the model: the stage, the command, its exit code and its error lines.
pub fn failed_check(brief: &Brief) -> String {
    let stage = brief.stage.map(|name| format!("stage `{name}` of ")).unwrap_or_default();
    format!("The check did not pass: {stage}`{}` exited {}. These are its errors:\n\n```\n{}\n```", brief.command, brief.exit_code, brief.errors)
}

pub(crate) fn staged_note(files: &[String]) -> String {
    if files.is_empty() {
        String::new()
    } else {
        format!("\n\nYour change so far is in the working directory and staged ({}).", files.join(", "))
    }
}

/// The prompt that resumes a session after a failed check.
pub fn resume_after_check(brief: &Brief) -> String {
    format!("{}{}\n\nFix these errors in place. Edit only what the errors need, and run nothing you were not given.", failed_check(brief), staged_note(brief.files))
}

/// The prompt that resumes a session after the provider dropped the run.
pub fn resume_after_drop(why: &str) -> String {
    format!("Your previous turn was interrupted before it finished ({why}). You are continuing an interrupted turn: your edits so far are in the working directory. Carry on with the task from where you stopped, and finish it.")
}

/// The prompt that resumes a session whose delegate ended without changing a file: there are no errors to show, only
/// the one thing that went wrong, which is that nothing was done.
pub fn resume_after_no_changes() -> String {
    "You ended without changing any file, so nothing was done. The task needs changes to the files: do it now, then end.".to_string()
}

/// The prompt that resumes a session whose staged work does not meet the brief the caller set: there are no errors
/// to show, only the globs the change had to touch and the paths it must not add that it did. `files` are what the
/// worktree holds staged.
pub fn resume_after_unmet(problem: &str, files: &[String]) -> String {
    format!("Your change does not meet the brief: {problem}.{}\n\nThe brief names what the change must and must not touch: make it so, then end.", staged_note(files))
}

/// What a change that does not meet the brief tells the model that takes over from it.
pub fn unmet_run(problem: &str) -> String {
    format!("Its work does not meet the brief: {problem}.")
}

/// How much of the diff so far a new session is shown.
const DIFF_MAX_CHARS: usize = 30_000;

/// What a dropped run tells the model that takes over from it.
pub fn dropped_run(why: &str) -> String {
    format!("It was interrupted before it finished ({why}).")
}

/// What a delegate that ended without changing a file tells the model that takes over from it.
pub fn untouched_run() -> String {
    "It ended without changing any file, so nothing was done.".to_string()
}

/// The prompt of a new session on the worktree an earlier session worked in: the task, what went wrong (the
/// text of `failed_check` or `dropped_run`) and the diff so far.
pub fn new_session(task: &str, diff: &str, problem: &str) -> String {
    let diff = crate::run_failure::tail(diff, DIFF_MAX_CHARS);
    format!("{task}\n\nAn earlier session already worked on this task in this working directory. {problem}\n\nIts changes so far are already in the working directory; this is their diff:\n\n```diff\n{diff}\n```\n\nContinue from there and make the change complete and correct; do not start over.")
}

/// How one round's session went on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Via {
    /// The first launch.
    Initial,
    /// The client's session was continued.
    Resumed,
    /// A new session on the same worktree, with the diff and the errors in its prompt.
    NewSession,
}

impl Via {
    pub fn as_str(self) -> &'static str {
        match self {
            Via::Initial => "initial",
            Via::Resumed => "resumed",
            Via::NewSession => "new-session",
        }
    }
}

/// One launch of an attempt, as the result lists it.
#[derive(Clone, Debug, PartialEq)]
pub struct RoundRecord {
    pub round: usize,
    /// `initial`, `check-failed`, `no-changes`, `brief-unmet` or `transient`: what made this round happen.
    pub reason: &'static str,
    pub via: Via,
    pub session_id: Option<String>,
    /// The seconds waited before this round (a transient repair's backoff).
    pub waited_s: Option<f64>,
    /// The exit code of the check run after this round; `None` when the delegate failed and none ran.
    pub check_exit_code: Option<i32>,
    pub failed_stage: Option<String>,
    pub check_output_path: Option<String>,
    pub cost_usd: f64,
    /// Why the delegate of this round failed, when it did.
    pub delegate_reason: Option<String>,
    /// Set when a resume was refused by the client and the round went on as a new session.
    pub resume_refused: Option<String>,
}

impl RoundRecord {
    pub fn to_json(&self) -> Value {
        let mut members = vec![
            ("round", Value::Num(self.round as f64)),
            ("reason", Value::str(self.reason)),
            ("via", Value::str(self.via.as_str())),
            ("check_exit_code", self.check_exit_code.map_or(Value::Null, |code| Value::Num(f64::from(code)))),
            ("cost_usd", Value::Num(self.cost_usd)),
        ];
        let optional = [
            ("session_id", self.session_id.as_deref().map(Value::str)),
            ("waited_s", self.waited_s.map(Value::Num)),
            ("failed_stage", self.failed_stage.as_deref().map(Value::str)),
            ("check_output_path", self.check_output_path.as_deref().map(Value::str)),
            ("delegate_reason", self.delegate_reason.as_deref().map(Value::str)),
            ("resume_refused", self.resume_refused.as_deref().map(Value::str)),
        ];
        members.extend(optional.into_iter().filter_map(|(key, value)| value.map(|value| (key, value))));
        json::object(members)
    }
}

/// What a repairing run adds to its result: the rounds it was allowed, held to the cap, each launch, and why the
/// loop stopped while the gates still failed.
#[derive(Clone, Debug, PartialEq)]
pub struct RepairReport {
    pub max_rounds: u32,
    pub capped: bool,
    pub rounds: Vec<RoundRecord>,
    /// `max-rounds`, `price-limit`, `grant-expired`, `time-budget` or `no-progress` (the failing errors were the last round's) when the gates still failed and the loop stopped; `None` when it passed or nothing called for a repair.
    pub stopped: Option<&'static str>,
    /// What the advisor said before each round it advised, in order.
    pub advice: Vec<crate::advisor::Advice>,
}

impl RepairReport {
    pub fn to_json(&self) -> Value {
        let mut members = vec![
            ("max_rounds", Value::Num(f64::from(self.max_rounds))),
            ("rounds", Value::Arr(self.rounds.iter().map(RoundRecord::to_json).collect())),
        ];
        if self.capped {
            members.push(("capped", Value::Bool(true)));
        }
        if let Some(stopped) = self.stopped {
            members.push(("stopped", Value::str(stopped)));
        }
        if !self.advice.is_empty() {
            members.push(("advice", Value::Arr(self.advice.iter().map(crate::advisor::Advice::to_json).collect())));
        }
        json::object(members)
    }
}
