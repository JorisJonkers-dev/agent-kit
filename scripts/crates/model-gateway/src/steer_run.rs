//! The steering supervisor (ADR-0021): the loop around a delegation that, when a rule matched and every check
//! passes, starts a follow-up run with a corrected prompt. It runs in the gateway that runs the delegation and
//! makes no model call. The live half of the rules is in `RunEvents`; this is what happens after a run ends.

use crate::error::GatewayError;
use crate::escalation_run::{Delegation, Escalated};
use crate::json::{self, Value};
use crate::ports::Runtime;
use crate::run::RunInput;
use crate::run_command::{DelegationOptions, RunCommand, RunResult};
use crate::run_events::{envelope, RunIdentity, EVENTS_FILE};
use crate::run_status::read_events;
use crate::stall::cancel_reason;
use crate::steer_chain::{charge, ChainState, Chains};
use crate::steering::{self, clip, group_state, Group, follow_up_prompt, retryable, support, Evidence, Link, Rule, Steering};
use crate::text::{dirname, join};
use std::time::{Duration, Instant};

const SBX: &str = crate::sbx_launch::SBX;
const SBX_TIMEOUT_MS: u64 = 60_000;
const TOOLS_SHOWN: usize = 8;

/// What the supervisor waits for when it confirms the old run is stopped, which a test shortens.
#[derive(Clone, Copy, Debug)]
pub struct StopWaits {
    pub grace_ms: u64,
    pub poll_ms: u64,
}

impl Default for StopWaits {
    fn default() -> Self {
        StopWaits { grace_ms: crate::adapters::process::KILL_GRACE_MS, poll_ms: 50 }
    }
}

/// One line appended to a run's log by a process that is not the run's own, as `cancel` does.
pub(crate) fn append_run_event(runtime: &Runtime, run_dir: &str, identity: &RunIdentity, kind: &str, data: Value) {
    let seq = read_events(runtime, run_dir).len() as u64 + 1;
    let line = format!("{}\n", json::compact(&envelope(identity, seq, runtime.clock.now_ms(), kind, data)));
    let _ = runtime.files.append(&join(&[run_dir, EVENTS_FILE]), &line);
}

fn identity_of(run: &RunResult) -> RunIdentity {
    RunIdentity { run_id: run.run_id.clone(), workflow: run.workflow.clone(), client: run.client.clone(), model: run.model.clone(), family: run.family.clone() }
}

fn event_data(event: &Value) -> Option<&json::Object> {
    event.as_object()?.get("data")?.as_object()
}

fn event_type(event: &Value) -> &str {
    event.as_object().and_then(|object| object.get("type")).and_then(Value::as_str).unwrap_or_default()
}

fn data_text(event: &Value, key: &str) -> String {
    event_data(event).and_then(|data| data.get(key)).and_then(Value::as_str).unwrap_or_default().to_string()
}

/// What a run's log and stderr show of what it did, cut small; the prompt bounds and redacts it again.
fn evidence_of(runtime: &Runtime, run_dir: &str) -> Evidence {
    let events = read_events(runtime, run_dir);
    let tools: Vec<String> = events.iter().filter(|event| event_type(event) == "tool.started").map(|event| clip(&format!("{} {}", data_text(event, "gen_ai.tool.name"), data_text(event, "input")), 160)).collect();
    let tools = tools[tools.len().saturating_sub(TOOLS_SHOWN)..].to_vec();
    let last_message = events.iter().rev().find(|event| event_type(event) == "message").map(|event| clip(&data_text(event, "text"), 1_500)).unwrap_or_default();
    let stderr = runtime.files.read_text(&join(&[run_dir, "stderr.txt"])).unwrap_or_default();
    let tail: String = stderr.chars().rev().take(500).collect::<Vec<_>>().into_iter().rev().collect();
    Evidence { tools, last_message, stderr: tail }
}

/// Confirms the run's whole process group and its sandbox are gone, signalling again when they are not: an `Err`
/// says what is still there, and then no follow-up starts.
pub(crate) fn confirm_stopped(runtime: &Runtime, run_dir: &str, waits: StopWaits) -> Result<(), String> {
    let events = read_events(runtime, run_dir);
    let started_event = events.iter().rev().find(|event| event_type(event) == "process.started").and_then(event_data);
    let pid = started_event.and_then(|data| match data.get("pid") {
        Some(Value::Num(pid)) => Some(*pid as u32),
        _ => None,
    });
    let recorded = started_event.and_then(|data| data.get("start_id")).and_then(Value::as_str);
    let process = runtime.process.as_ref();
    if let Some(pid) = pid {
        // The id is checked against the start time the log recorded before every signal, SIGKILL included, and a
        // signal is sent only to a group shown to be the run's. What cannot be shown ends the chain.
        for signal in [15, 9] {
            match group_state(process, pid, recorded) {
                Group::Stopped => break,
                Group::Unproven(why) => return Err(why),
                Group::Ours => {}
            }
            process.signal_group(pid, signal);
            let started = Instant::now();
            while process.signal_group(pid, 0) && started.elapsed() < Duration::from_millis(waits.grace_ms) {
                std::thread::sleep(Duration::from_millis(waits.poll_ms));
            }
        }
        match group_state(process, pid, recorded) {
            Group::Stopped => {}
            Group::Unproven(why) => return Err(why),
            Group::Ours => return Err(format!("the client's process group {pid} is still running")),
        }
    }
    for name in events.iter().filter(|event| event_type(event) == "sandbox.started").map(|event| data_text(event, "name")) {
        // A sandbox the run removed itself is no failure; one `sbx` still lists is.
        let _ = process.exec(SBX, &["rm", "--force", &name], Some(SBX_TIMEOUT_MS));
        match process.exec(SBX, &["ls", "-q"], Some(SBX_TIMEOUT_MS)) {
            Ok(listing) if listing.exit_code == 0 && !listing.stdout.lines().any(|line| line.trim() == name) => {}
            Ok(listing) if listing.exit_code == 0 => return Err(format!("the sandbox {name} is still listed by sbx")),
            _ => return Err(format!("sbx could not say whether the sandbox {name} is gone")),
        }
    }
    Ok(())
}

/// The rule a finished run matched, and the evidence: a run steering cancelled (or the stall policy did, with the
/// stall rule on), or, when the escalation did not handle a failure a retry can fix, that failure.
fn matched(runtime: &Runtime, run: &RunResult, steering: &Steering, input: &RunInput) -> Option<(Rule, String)> {
    if run.ok {
        return None;
    }
    let dir = dirname(&run.output_path);
    if run.reason.as_deref() == Some("cancelled") {
        let why = cancel_reason(runtime.files.as_ref(), dir)?;
        let stalled = why.starts_with("cancelled by the stall policy") && steering.wants(Rule::Stall) && support(&run.client, Rule::Stall).is_ok();
        return steering::parse_marker(&why).or_else(|| stalled.then_some((Rule::Stall, why)));
    }
    let unhandled = input.escalate == Some(false) || input.free_only == Some(true);
    let failure = steering.wants(Rule::Failure) && support(&run.client, Rule::Failure).is_ok() && unhandled && retryable(run.reason.as_deref());
    failure.then(|| (Rule::Failure, format!("the run failed: {}", run.reason.as_deref().unwrap_or_default())))
}

/// The input of the first run, held to the chain's time.
fn within(input: &RunInput, seconds_left: f64) -> RunInput {
    let mut held = input.clone();
    held.time_limit_s = held.time_limit_s.min(seconds_left.floor());
    held
}

impl RunCommand<'_> {
    /// Runs the delegation under the supervisor: every run of the chain goes through the same checks as any run.
    pub(crate) fn steered(&self, input: &RunInput, given: &DelegationOptions, steering: &Steering) -> Result<Delegation<RunResult>, GatewayError> {
        self.steered_with(input, given, steering, StopWaits::default())
    }

    pub(crate) fn steered_with(&self, input: &RunInput, given: &DelegationOptions, steering: &Steering, waits: StopWaits) -> Result<Delegation<RunResult>, GatewayError> {
        let chains = Chains { runtime: self.runtime };
        let mut known = chains.open(steering, steering.rules_report(&input.client))?;
        let id = known.id.clone();
        let original = input.prompt.clone();
        let mut next = within(input, known.seconds_left(self.runtime.clock.now_ms()));
        let mut link: Option<Link> = None;
        let mut previous: Option<Escalated<RunResult>> = None;
        loop {
            let mut current = next.clone();
            current.steering = Some(Steering { chain: Some(id.clone()), link: link.clone(), ..steering.clone() });
            let escalated = match self.delegation_once(&current, given) {
                Ok(Delegation::Run(escalated)) => escalated,
                other => return self.without_run(&chains, known, previous, other),
            };
            let run = escalated.run.clone();
            let Ok(loaded) = chains.load(&id) else { return Ok(self.report(escalated, json::object(vec![("chain", Value::str(&id)), ("ended", Value::str("state-unreadable"))]))) };
            let mut state = loaded;
            if !state.runs.contains(&run.run_id) {
                // The run left no record of its cost: it is charged as if the cost were unknown.
                let (amount, _) = charge(0.0, false, current.max_price_usd, state.max_usd);
                state.runs.push(run.run_id.clone());
                state.spent_usd += amount;
                state.unknown_runs += 1;
            }
            let Some((rule, detail)) = matched(self.runtime, &run, steering, &current) else {
                let ended = if chains.cancelled(&id) { "cancelled by the owner" } else { "finished" };
                return Ok(self.close(&chains, state, escalated, ended));
            };
            let dir = dirname(&run.output_path).to_string();
            state.last = Some((rule.as_str().to_string(), "matched".to_string()));
            if chains.cancelled(&id) {
                return Ok(self.stop(&chains, state, escalated, &dir, "cancelled by the owner"));
            }
            if let Err(why) = confirm_stopped(self.runtime, &dir, waits) {
                return Ok(self.stop(&chains, state, escalated, &dir, &format!("stop-unconfirmed: {why}")));
            }
            // The owner may have cancelled while the old run was being stopped.
            if chains.cancelled(&id) {
                return Ok(self.stop(&chains, state, escalated, &dir, "cancelled by the owner"));
            }
            if let Some(limit) = state.limit_hit(self.runtime.clock.now_ms()) {
                return Ok(self.stop(&chains, state, escalated, &dir, &limit));
            }
            let number = state.followups + 1;
            let kept = run.write.as_ref().map(|write| (write.worktree.as_str(), write.branch.as_str()));
            let mut follow = within(input, state.seconds_left(self.runtime.clock.now_ms()));
            follow.prompt = follow_up_prompt(&original, rule, &detail, &evidence_of(self.runtime, &dir), (number, state.max_followups), kept);
            follow.max_price_usd = Some(input.max_price_usd.unwrap_or(f64::MAX).min(state.usd_left()));
            state.followups = number;
            state.last = Some((rule.as_str().to_string(), "follow-up".to_string()));
            if let Err(error) = chains.save(&state) {
                return Ok(self.stop(&chains, state, escalated, &dir, &format!("state-unwritable: {}", error.message)));
            }
            link = Some(Link { from: identity_of(&run), from_dir: dir, rule, followup: number });
            known = state;
            previous = Some(escalated);
            next = follow;
        }
    }

    /// The delegation ended without a run: a refusal or no client that could start. A follow-up that could not
    /// start leaves the run it followed as the result; a first run that could not start is the caller's error.
    fn without_run(&self, chains: &Chains, mut known: ChainState, previous: Option<Escalated<RunResult>>, outcome: Result<Delegation<RunResult>, GatewayError>) -> Result<Delegation<RunResult>, GatewayError> {
        let why = match &outcome {
            Err(error) => format!("follow-up refused: {}: {}", error.code, error.message),
            Ok(_) => "follow-up unavailable: no client model could start it".to_string(),
        };
        let Some(held) = previous else {
            known.ended = Some("no run started".to_string());
            let _ = chains.save(&known);
            return outcome;
        };
        let dir = dirname(&held.run.output_path).to_string();
        Ok(self.stop(chains, known, held, &dir, &why))
    }

    /// The chain ends here without a follow-up: the reason is written on the run's log and in the chain.
    fn stop(&self, chains: &Chains, mut state: ChainState, escalated: Escalated<RunResult>, run_dir: &str, why: &str) -> Delegation<RunResult> {
        let rule = state.last.as_ref().map(|(rule, _)| rule.clone()).unwrap_or_default();
        state.last = Some((rule.clone(), format!("stopped: {why}")));
        crate::steer_run::append_run_event(self.runtime, run_dir, &identity_of(&escalated.run), "steer.stopped", json::object(vec![("rule", Value::str(&rule)), ("reason", Value::str(why))]));
        self.close(chains, state, escalated, why)
    }

    fn close(&self, chains: &Chains, mut state: ChainState, escalated: Escalated<RunResult>, ended: &str) -> Delegation<RunResult> {
        state.ended = Some(ended.to_string());
        let _ = chains.save(&state);
        let report = state.report(self.runtime.clock.now_ms());
        self.report(escalated, report)
    }

    fn report(&self, mut escalated: Escalated<RunResult>, steering: Value) -> Delegation<RunResult> {
        escalated.report.steering = Some(steering);
        Delegation::Run(escalated)
    }
}
