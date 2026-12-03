//! The advisor of a writing run: after a gate fails (a repair round's check, or a ladder step's gates), one small
//! call to a strong model at low effort that reads a bounded packet and answers with a few concrete edits, which go
//! at the top of the next round's prompt. The cheap worker does the work; the strong model only reads and points.
//!
//! This module holds the input, the packet the advisor is shown (the task, the failing stage and its first errors,
//! the diff stat and the hunks of the files the errors name, the previous advice, together under `CONTEXT_MAX_BYTES`),
//! the prompt of the call, the signature of a failure (which the loop guard compares between rounds) and the call
//! itself: a Claude Code launch with no tools, in an empty directory, on the account the run names.

use crate::config::ModelPrices;
use crate::error::GatewayError;
use crate::extras::RunExtras;
use crate::json::{self, Object, Value};
use crate::launchers::{LaunchPaths, LaunchRequest, DELEGATION_MARK};
use crate::network::NetworkScope;
use crate::run::{price_run, RunClient, RunInput, RunMode, RunTokens};
use crate::run_command::RunCommand;
use crate::sandbox::SandboxBackend;
use crate::text::join;
use crate::client_run::{ClientRun, ClientRunRequest};
use std::collections::{BTreeMap, BTreeSet};

/// The most bytes of context an advisor is sent.
pub const CONTEXT_MAX_BYTES: usize = 12 * 1024;

/// What the advisor is told of the task, the errors, the diff's hunks and the advice it gave before (characters, each).
const TASK_MAX: usize = 3_000;
const ERRORS_MAX: usize = 3_500;
const STAT_MAX: usize = 800;
const HUNKS_MAX: usize = 3_500;
const PREVIOUS_MAX: usize = 1_000;

/// The effort and the answer length an advisor gets when the input names none.
pub const DEFAULT_EFFORT: &str = "low";
pub const DEFAULT_MAX_OUTPUT_TOKENS: u32 = 600;
const OUTPUT_TOKENS_RANGE: (u32, u32) = (50, 4_000);

/// The longest one call of the advisor may take.
const CALL_TIME_LIMIT_S: f64 = 180.0;

/// A writing run's `advisor` input: the Claude account and model that advise after a failed gate. Off unless given.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Advisor {
    pub client: String,
    pub model: String,
    pub effort: String,
    pub max_output_tokens: u32,
}

const SHAPE: &str = r#"advisor must be {"client": "claude" or "claude-personal", "model": a model id, "effort": a level (default "low"), "max_output_tokens": a whole number from 50 to 4000 (default 600)}"#;

/// Reads `advisor`. A Claude advisor must name its account (`claude` or `claude-personal`): the gateway never picks
/// one for it and never moves it from one to the other. Only Claude Code can be launched with no tools at all, so no
/// other client advises.
pub fn read_advisor(raw: &Object, mode: RunMode) -> Result<Option<Advisor>, GatewayError> {
    let Some(value) = raw.get("advisor") else { return Ok(None) };
    if mode != RunMode::Write {
        return Err(GatewayError::invalid_input("advisor is for writing runs only"));
    }
    let object = value.as_object().ok_or_else(|| GatewayError::invalid_input(SHAPE))?;
    if object.entries().into_iter().any(|(key, _)| !["client", "model", "effort", "max_output_tokens"].contains(&key)) {
        return Err(GatewayError::invalid_input(SHAPE));
    }
    let client = match object.get("client") {
        Some(Value::Str(client)) if client == "claude" || client == "claude-personal" => client.clone(),
        Some(Value::Str(client)) if RunClient::parse(client).is_some() => {
            return Err(GatewayError::invalid_input(format!("advisor.client {client} cannot advise: only Claude Code can be launched with no tools, so name claude or claude-personal")));
        }
        _ => return Err(GatewayError::new("advisor-needs-account", "an advisor must name its Claude account: advisor.client is \"claude\" or \"claude-personal\", and the gateway never falls back from one to the other")),
    };
    let model = match object.get("model") {
        Some(Value::Str(model)) if !model.is_empty() => model.clone(),
        _ => return Err(GatewayError::invalid_input(SHAPE)),
    };
    let effort = match object.get("effort") {
        None => DEFAULT_EFFORT.to_string(),
        Some(Value::Str(effort)) if !effort.is_empty() => effort.clone(),
        Some(_) => return Err(GatewayError::invalid_input(SHAPE)),
    };
    let max_output_tokens = match object.get("max_output_tokens") {
        None => DEFAULT_MAX_OUTPUT_TOKENS,
        Some(Value::Num(tokens)) if tokens.fract() == 0.0 && *tokens >= f64::from(OUTPUT_TOKENS_RANGE.0) && *tokens <= f64::from(OUTPUT_TOKENS_RANGE.1) => *tokens as u32,
        Some(_) => return Err(GatewayError::invalid_input(SHAPE)),
    };
    Ok(Some(Advisor { client, model, effort, max_output_tokens }))
}

impl Advisor {
    pub fn to_json(&self) -> Value {
        json::object(vec![
            ("client", Value::str(&self.client)),
            ("model", Value::str(&self.model)),
            ("effort", Value::str(&self.effort)),
            ("max_output_tokens", Value::Num(f64::from(self.max_output_tokens))),
        ])
    }
}

/// One piece of advice, as the result lists it: the round it was written for, where it was saved, what it cost.
#[derive(Clone, Debug, PartialEq)]
pub struct Advice {
    pub round: usize,
    pub path: String,
    pub text: String,
    pub cost_usd: f64,
}

impl Advice {
    pub fn to_json(&self) -> Value {
        json::object(vec![("round", Value::count(self.round)), ("path", Value::str(&self.path)), ("cost_usd", Value::Num(self.cost_usd)), ("text", Value::str(&self.text))])
    }
}

/// `text` with the advice at the top, under its own heading, for the round that follows the failed gate.
pub fn with_advice(text: &str, advice: Option<&str>) -> String {
    match advice {
        Some(advice) => format!("## Advice for this round\n\nA reviewer looked at the failure and says:\n\n{advice}\n\n---\n\n{text}"),
        None => text.to_string(),
    }
}

/// The first `max` characters of `text`.
fn head(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

/// The error lines with the repeats dropped (a line with a letter or digit in it that was already shown), in order.
pub fn dedupe(errors: &str) -> String {
    let mut seen = BTreeSet::new();
    let kept: Vec<&str> = errors.lines().filter(|line| !line.chars().any(char::is_alphanumeric) || seen.insert(line.trim())).collect();
    kept.join("\n")
}

/// One file of a diff: its path and its text from its `diff --git` line on.
struct FileDiff<'a> {
    path: &'a str,
    text: &'a str,
}

fn files_of(diff: &str) -> Vec<FileDiff<'_>> {
    let starts: Vec<usize> = diff.match_indices("diff --git ").map(|(at, _)| at).filter(|at| *at == 0 || diff.as_bytes()[*at - 1] == b'\n').collect();
    starts
        .iter()
        .enumerate()
        .map(|(n, start)| {
            let text = &diff[*start..starts.get(n + 1).copied().unwrap_or(diff.len())];
            let path = text.lines().next().and_then(|line| line.rsplit_once(" b/")).map_or("", |(_, path)| path.trim());
            FileDiff { path, text }
        })
        .collect()
}

/// The lines changed per file and in all, as `git diff --stat` says it.
pub fn diff_stat(diff: &str) -> String {
    let files = files_of(diff);
    let mut lines: Vec<String> = files
        .iter()
        .map(|file| {
            let added = file.text.lines().filter(|line| line.starts_with('+') && !line.starts_with("+++")).count();
            let removed = file.text.lines().filter(|line| line.starts_with('-') && !line.starts_with("---")).count();
            format!("{} | +{added} -{removed}", file.path)
        })
        .collect();
    lines.push(format!("{} file(s) changed", files.len()));
    lines.join("\n")
}

/// The diff of the files whose path the errors name, and no other file, cut to what the packet may hold.
pub fn hunks_named(diff: &str, errors: &str) -> String {
    let mut text = String::new();
    for file in files_of(diff).into_iter().filter(|file| !file.path.is_empty() && errors.contains(file.path)) {
        text.push_str(file.text.trim_end());
        text.push('\n');
    }
    head(&text, HUNKS_MAX)
}

/// What the advisor is shown of one failed gate.
pub struct Packet<'a> {
    pub task: &'a str,
    pub stage: Option<&'a str>,
    pub command: &'a str,
    pub exit_code: i32,
    /// The check's error lines, as a repair round shows them.
    pub errors: &'a str,
    /// The staged diff of the worktree.
    pub diff: &'a str,
    /// What the advisor said last time, when it did.
    pub previous: Option<&'a str>,
}

/// The packet as text, never more than `CONTEXT_MAX_BYTES`: the task, the failing stage, its first errors
/// (deduplicated, `file:line` kept), the diff stat, the hunks of the files the errors name, the previous advice.
pub fn context(packet: &Packet) -> String {
    let errors = head(&dedupe(packet.errors), ERRORS_MAX);
    let stage = packet.stage.map(|name| format!("stage `{name}`: ")).unwrap_or_default();
    let hunks = hunks_named(packet.diff, &errors);
    let mut text = format!(
        "# Task\n\n{}\n\n# Failing check\n\n{stage}`{}` exited {}. Its first errors:\n\n```\n{errors}\n```\n\n# Diff stat\n\n{}\n\n# Diff of the files the errors name\n\n```diff\n{hunks}\n```\n",
        head(packet.task, TASK_MAX),
        packet.command,
        packet.exit_code,
        head(&diff_stat(packet.diff), STAT_MAX)
    );
    if let Some(previous) = packet.previous {
        text.push_str(&format!("\n# Your previous advice (the errors are still there, or new ones came)\n\n{}\n", head(previous, PREVIOUS_MAX)));
    }
    // The sections are cut to sizes whose sum is under the cap; this holds the packet to it whatever the headings add.
    let mut end = text.len().min(CONTEXT_MAX_BYTES);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    text
}

/// The prompt of the advisor's call: what it is, what it may do and say, and the packet.
pub fn prompt(context: &str, max_output_tokens: u32) -> String {
    format!(
        "You are advising a cheaper model that is editing a repository and whose check just failed. You have no tools and cannot see the repository: you see only the packet below. Reply with a numbered list of at most 6 specific edits that fix the errors, each naming the file and the nearest function or line (for example: `in src/x.rs near fn y, the borrow of z ends too late; clone it or restructure`). Say what to change, not what the errors mean. No preamble and no closing remarks. At most {max_output_tokens} tokens.\n\n{context}"
    )
}

/// The signature of a failure: the failing stage and its normalised error set. Two rounds with the same signature
/// failed in the same way, and the next one will too.
pub type Signature = (Option<String>, BTreeSet<String>);

/// Whether `word` is a duration or a count of milliseconds a test runner prints (`0.52s`, `12ms`), which differs
/// between runs of the same failure.
fn is_timing(word: &str) -> bool {
    let number = word.trim_start_matches(['(', '[']).trim_end_matches([')', ']', ',', '.']);
    let number = number.strip_suffix("ms").or_else(|| number.strip_suffix('s'));
    number.is_some_and(|number| !number.is_empty() && number.chars().all(|c| c.is_ascii_digit() || c == '.'))
}

/// One error line with the escape codes dropped, the spaces collapsed and every timing masked.
fn normalise(line: &str) -> String {
    let mut plain = String::new();
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' && chars.peek() == Some(&'[') {
            for next in chars.by_ref() {
                if next.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            plain.push(c);
        }
    }
    plain.split_whitespace().map(|word| if is_timing(word) { "<time>" } else { word }).collect::<Vec<_>>().join(" ")
}

pub fn signature(stage: Option<&str>, errors: &str) -> Signature {
    (stage.map(str::to_string), errors.lines().map(normalise).filter(|line| !line.is_empty()).collect())
}

/// The advisor's seat for one run: the program of its client and what its model costs.
#[derive(Clone, Debug)]
pub struct AdvisorSeat {
    pub binary: String,
    pub prices: Option<ModelPrices>,
}

/// What one call of the advisor came to.
pub struct Advised {
    pub advice: Option<Advice>,
    /// Why there is no advice, when there is none.
    pub warning: Option<String>,
    pub cost_usd: f64,
    pub tokens: RunTokens,
    /// What the launch warned of (a home that was not removed).
    pub launch_warnings: Vec<String>,
}

/// Where and when one call is made.
pub struct Call<'a> {
    pub run_dir: &'a str,
    /// The round the advice is for.
    pub round: usize,
    /// The seconds left of the attempt's total time, which the call is held to.
    pub time_left_s: Option<f64>,
    /// What is left of the run's price, which the call is held to.
    pub price_left_usd: Option<f64>,
}

impl RunCommand<'_> {
    /// The advisor's seat, or the refusal that says why it may not be used: its model is not known, the data policy
    /// does not let the repository's code reach it, or it needs a grant the workflow lacks. Asked before anything starts.
    pub(crate) fn place_advisor(&self, input: &RunInput) -> Result<Option<AdvisorSeat>, GatewayError> {
        let Some(advisor) = &input.advisor else { return Ok(None) };
        let asked = advisor_input(input, advisor);
        let placed = self.place(&asked, None, false)?;
        self.cap_source(crate::cap_guard::run_cost_class(&placed.client, &asked), &asked)?;
        // A sandboxed launch passes the effort only to an image that was checked to take it; the host backend (a test's) has none.
        if !SandboxBackend::select(&self.runtime.env)?.is_host() {
            self.require_image_checked(&asked)?;
        }
        Ok(Some(AdvisorSeat { binary: placed.client.binary, prices: placed.entry.and_then(|entry| entry.prices) }))
    }

    /// One call of the advisor with `packet`: its prompt on disk, a Claude Code launch with no tools in an empty
    /// directory, the answer saved as `advice-round-<n>.md` in the run's directory. A call that fails (the client
    /// would not start, exited badly, timed out, or said nothing) gives no advice and a warning, and what it cost
    /// still counts.
    pub(crate) fn advise(&self, seat: &AdvisorSeat, advisor: &Advisor, packet: &Packet, call: &Call) -> Result<Advised, GatewayError> {
        let files = self.runtime.files.as_ref();
        let text = prompt(&context(packet), advisor.max_output_tokens);
        let prompt_path = join(&[call.run_dir, &format!("advice-prompt-round-{}.md", call.round)]);
        files.write_text(&prompt_path, &text).map_err(GatewayError::from_fs)?;
        // No worktree: the advisor works in an empty directory of its own, which goes when the call ends.
        let work_dir = files.temp_dir(&crate::run_command::temp_root(&self.runtime.env), "model-gateway-advice-").map_err(GatewayError::from_fs)?;
        let client = RunClient::parse(&advisor.client).expect("an advisor names a client the gateway launches");
        // Its own export directory and home, beside the run's rather than in them: the run's launches own those. It
        // exists before the launch: a sandbox refuses to mount a directory that is not there.
        let export_dir = join(&[call.run_dir, &format!("advisor-round-{}", call.round)]);
        // A directory that cannot be made fails the launch below, which gives the round no advice and says why.
        let _ = files.mkdir_all(&export_dir);
        let paths = LaunchPaths {
            export_dir,
            prompt_path,
            run_dir: None,
            work_dir: work_dir.clone(),
            git_view: crate::launchers::git_view(self.runtime.git.as_ref(), files, &work_dir, &[]),
            git_writable: None,
        };
        let env = BTreeMap::from([(DELEGATION_MARK.to_string(), "1".to_string()), ("CLAUDE_CODE_MAX_OUTPUT_TOKENS".to_string(), advisor.max_output_tokens.to_string())]);
        let launched = (ClientRun { process: self.runtime.process.as_ref(), files, clock: self.runtime.clock.as_ref(), env: &self.runtime.env }).launch(&ClientRunRequest {
            launch: LaunchRequest {
                model: advisor.model.clone(),
                time_limit_s: call.time_left_s.map_or(CALL_TIME_LIMIT_S, |left| left.min(CALL_TIME_LIMIT_S)),
                max_price_usd: call.price_left_usd,
                mode: Some(RunMode::ReadOnly),
                provider: None,
                effort: Some(advisor.effort.clone()),
            },
            binary: seat.binary.clone(),
            client,
            prompt: text,
            paths,
            extras: RunExtras { env: Some(env), network: Some(NetworkScope::default()), no_tools: true, ..RunExtras::default() },
        });
        let _ = files.remove(&work_dir);
        let failed = |why: String, cost_usd: f64, tokens: RunTokens, launch_warnings: Vec<String>| Advised { advice: None, warning: Some(format!("the advisor ({}:{}) gave no advice, so round {} got the plain repair prompt: {why}", advisor.client, advisor.model, call.round)), cost_usd, tokens, launch_warnings };
        let outcome = match launched {
            Ok(outcome) => outcome,
            Err(error) => {
                let (crate::client_run::ClientRunError::Gateway(GatewayError { message, .. }) | crate::client_run::ClientRunError::Spawn(message)) = error;
                return Ok(failed(message, 0.0, crate::run::NO_TOKENS, Vec::new()));
            }
        };
        let cost_usd = price_run(outcome.output.charged, outcome.output.tokens, seat.prices.as_ref());
        let tokens = outcome.output.tokens;
        let answer = outcome.output.answer.as_deref().map(str::trim).filter(|answer| !answer.is_empty());
        let (result, warnings) = (&outcome.result, outcome.warnings.clone());
        let Some(answer) = answer.filter(|_| result.exit_code == 0 && !result.timed_out) else {
            let why = if result.timed_out { "it timed out".to_string() } else if result.exit_code != 0 { format!("it exited {}: {}", result.exit_code, crate::run_failure::tail(result.stderr.trim(), 200)) } else { "it answered nothing".to_string() };
            return Ok(failed(why, cost_usd, tokens, warnings));
        };
        let path = join(&[call.run_dir, &format!("advice-round-{}.md", call.round)]);
        files.write_text(&path, &format!("{answer}\n")).map_err(GatewayError::from_fs)?;
        Ok(Advised { advice: Some(Advice { round: call.round, path, text: answer.to_string(), cost_usd }), warning: None, cost_usd, tokens, launch_warnings: warnings })
    }
}

/// The advisor as a read-only call of its own, which the data policy, the grants and the catalogue judge like any
/// other: the run's repository (what the advisor is shown comes from it), and none of the run's profile, which
/// holds the worker, not the advisor.
fn advisor_input(input: &RunInput, advisor: &Advisor) -> RunInput {
    RunInput {
        client: advisor.client.clone(),
        model: advisor.model.clone(),
        mode: RunMode::ReadOnly,
        effort: Some(advisor.effort.clone()),
        base: None,
        check: None,
        repair: None,
        inner_check: None,
        advisor: None,
        profile: None,
        narrow: None,
        free_only: None,
        provider: None,
        tail: Vec::new(),
        ..input.clone()
    }
}
