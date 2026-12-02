//! Tests for the attempt loop of a delegation: the retry, the climb, the swap of
//! a client that cannot start and the results a delegation ends on. The runs are
//! scripted, so nothing is launched.

use super::effort_image::{machine_for, FakeSbx};
use super::machine::{sleeping, Machine, DEFAULTS};
use crate::error::GatewayError;
use crate::escalation::{AttemptLink, EscalationEnd, UnavailableResult};
use crate::free_fallback::FallbackReport;
use crate::retry_wait::RetryReport;
use crate::escalation_run::{AttemptError, AttemptedRun, Delegation, Escalated, EscalatedRun};
use crate::json::parse;
use crate::ports::ProcessResult;
use crate::run::{read_run_input, RunInput};
use std::collections::VecDeque;

/// One finished attempt, as much of a result as the escalation reads.
#[derive(Clone, Debug, PartialEq)]
struct FakeRun {
    number: usize,
    root: String,
    client: String,
    model: String,
    ok: bool,
    reason: Option<String>,
    refusal: Option<String>,
}

impl AttemptedRun for FakeRun {
    fn is_ok(&self) -> bool {
        self.ok
    }
    fn run_id(&self) -> &str {
        Box::leak(format!("run-{}", self.number).into_boxed_str())
    }
    fn client(&self) -> &str {
        &self.client
    }
    fn model(&self) -> &str {
        &self.model
    }
    fn family(&self) -> Option<&str> {
        match self.model.as_str() {
            model if model.starts_with("claude") => Some("anthropic"),
            model if model.starts_with("zai") => Some("zai"),
            model if model.starts_with("free/") || model.starts_with("vibe-") || model.starts_with("opencode/") => Some("f"),
            // What a run on a model the catalogue does not list reports: a family of its own.
            _ => Some("recursive"),
        }
    }
    fn summary(&self) -> Option<&str> {
        self.family().map(|_| "done")
    }
    fn set_summary(&mut self, summary: String) {
        self.model = format!("{}|{summary}", self.model);
    }
    fn reason(&self) -> Option<&str> {
        self.reason.as_deref()
    }
    fn output_path(&self) -> &str {
        Box::leak(format!("{}/runs/{}/output.txt", self.root, self.number).into_boxed_str())
    }
    fn check_output_path(&self) -> Option<&str> {
        Some(Box::leak(format!("{}/runs/{}/check.txt", self.root, self.number).into_boxed_str()))
    }
    fn free_refusal(&self) -> Option<String> {
        self.refusal.clone()
    }
    fn route(&self) -> Option<crate::json::Value> {
        Some(crate::json::object(vec![("capture", crate::json::Value::str("recorded")), ("served_model", crate::json::Value::Str(format!("served-{}", self.number)))]))
    }
}

/// What an attempt of a script comes to.
enum Step {
    Fail(&'static str),
    /// A failed run that names no reason.
    FailSilently,
    /// A failed run whose client said no free copy of its model is available.
    Refused(&'static str),
    Pass,
    Error(AttemptError),
}

/// What one attempt was launched with.
struct Seen {
    input: RunInput,
    link: Option<AttemptLink>,
    had_check: bool,
    fallback: Option<FallbackReport>,
    retry: Option<RetryReport>,
}

fn input(extra: &str) -> RunInput {
    let text = format!(r#"{{"client":"claude","mode":"read-only","model":"claude-sonnet-5-5","prompt":"p","workflow":"w"{extra}}}"#);
    read_run_input(&parse(&text).expect("JSON")).expect("a run input")
}

fn drive(machine: &Machine, run: &RunInput, steps: Vec<Step>) -> (Result<Delegation<FakeRun>, GatewayError>, Vec<Seen>) {
    let mut steps: VecDeque<Step> = steps.into();
    let mut seen = Vec::new();
    let root = machine.sandbox.text();
    let result = (EscalatedRun { runtime: &machine.runtime }).run(run, &mut |attempt, options| {
        seen.push(Seen { input: attempt.clone(), link: options.link.clone(), had_check: options.start_check.is_some(), fallback: options.fallback.clone(), retry: options.retry.clone() });
        let number = seen.len();
        let mut refusal = None;
        let (ok, reason) = match steps.pop_front().expect("a scripted step") {
            Step::Fail(reason) => (false, Some(reason.to_string())),
            Step::FailSilently => (false, None),
            Step::Refused(text) => {
                refusal = Some(text.to_string());
                (false, Some("rate-limited".to_string()))
            }
            Step::Pass => (true, None),
            Step::Error(error) => return Err(error),
        };
        Ok(FakeRun { number, root: root.clone(), client: attempt.client.clone(), model: attempt.model.clone(), ok, reason, refusal })
    });
    (result, seen)
}

fn ran(result: Result<Delegation<FakeRun>, GatewayError>) -> Escalated<FakeRun> {
    match result.expect("the delegation ends") {
        Delegation::Run(escalated) => escalated,
        Delegation::Unavailable(unavailable) => panic!("unavailable: {unavailable:?}"),
    }
}

fn unavailable(result: Result<Delegation<FakeRun>, GatewayError>) -> UnavailableResult {
    match result.expect("the delegation ends") {
        Delegation::Unavailable(unavailable) => unavailable,
        Delegation::Run(escalated) => panic!("ran: {escalated:?}"),
    }
}

fn models(seen: &[Seen]) -> Vec<&str> {
    seen.iter().map(|attempt| attempt.input.model.as_str()).collect()
}

fn statuses(escalated: &Escalated<FakeRun>) -> Vec<(bool, Option<&str>)> {
    escalated.report.attempts.iter().map(|attempt| (attempt.ok, attempt.reason.as_deref())).collect()
}

#[test]
fn a_delegation_that_may_not_escalate_runs_once_and_lists_its_one_attempt() {
    let machine = Machine::new(DEFAULTS);
    let (result, seen) = drive(&machine, &input(r#","escalate":false"#), vec![Step::Fail("exit-1")]);
    let escalated = ran(result);
    assert_eq!(models(&seen), ["claude-sonnet-5-5"]);
    assert!(seen[0].link.is_none() && !seen[0].had_check);
    assert_eq!(statuses(&escalated), [(false, Some("exit-1"))]);
    assert_eq!(escalated.report.escalation, None);
}

#[test]
fn a_delegation_that_may_not_escalate_ends_with_the_error_its_attempt_ended_with() {
    let machine = Machine::new(DEFAULTS);
    let refused = GatewayError::new("policy-refused", "no");
    let (result, _) = drive(&machine, &input(r#","escalate":false"#), vec![Step::Error(AttemptError::Refused(refused.clone()))]);
    assert_eq!(result.expect_err("refused"), refused);
    let (result, _) = drive(&machine, &input(r#","escalate":false"#), vec![Step::Error(AttemptError::CannotStart("signed out".to_string()))]);
    assert_eq!(result.expect_err("refused"), GatewayError::new("unexpected", "signed out"));
}

#[test]
fn a_result_whose_reason_is_a_refusal_comes_back_as_it_is_after_one_attempt() {
    let machine = Machine::new(DEFAULTS);
    let (result, seen) = drive(&machine, &input(""), vec![Step::Fail("cap-exceeded")]);
    let escalated = ran(result);
    assert_eq!(seen.iter().map(|attempt| attempt.input.prompt.as_str()).collect::<Vec<_>>(), ["p"]);
    assert_eq!(statuses(&escalated), [(false, Some("cap-exceeded"))]);
    assert!(seen[0].had_check);
    assert_eq!(escalated.report.escalation, None);
}

#[test]
fn a_clean_run_comes_back_with_its_summary_untouched_when_its_own_family_answered() {
    let machine = Machine::new(DEFAULTS);
    let (result, seen) = drive(&machine, &input(""), vec![Step::Pass]);
    let escalated = ran(result);
    assert_eq!(seen.len(), 1);
    assert_eq!(escalated.run.model, "claude-sonnet-5-5");
    assert_eq!(statuses(&escalated), [(true, None)]);
}

#[test]
fn a_clean_run_that_names_no_family_is_returned_without_reading_the_catalogue() {
    let machine = Machine::new("this is not json");
    let (result, _) = drive(&machine, &input(r#","model":"mystery""#), vec![Step::Pass]);
    assert_eq!(ran(result).run.model, "mystery");
}

#[test]
fn a_failed_run_is_retried_once_on_the_same_model_with_the_failure_attached() {
    let machine = Machine::new(DEFAULTS);
    machine.write_at(&format!("{}/runs/1/stderr.txt", machine.sandbox.text()), "boom\n");
    let (result, seen) = drive(&machine, &input(""), vec![Step::Fail("exit-1"), Step::Pass]);
    let escalated = ran(result);
    assert_eq!(models(&seen), ["claude-sonnet-5-5", "claude-sonnet-5-5"]);
    assert_eq!(seen[1].input.prompt, "p\n\nA previous attempt failed: exit-1; boom");
    assert_eq!(seen[1].link, Some(AttemptLink { attempt: 2, attempt_of: Some("run-1".to_string()) }));
    assert_eq!(statuses(&escalated), [(false, Some("exit-1")), (true, None)]);
    assert_eq!(escalated.report.escalation, None);
}

#[test]
fn what_a_failed_attempt_tells_the_next_one_comes_from_its_check_then_stderr_then_its_output() {
    let machine = Machine::new(DEFAULTS);
    let root = machine.sandbox.text();
    machine.write_at(&format!("{root}/runs/1/check.txt"), "lint failed");
    machine.write_at(&format!("{root}/runs/1/stderr.txt"), "stderr says");
    let (_, seen) = drive(&machine, &input(""), vec![Step::Fail("check-failed"), Step::Pass]);
    assert_eq!(seen[1].input.prompt, "p\n\nA previous attempt failed: check-failed; lint failed");
    // A check that printed nothing leaves stderr, and a stderr that printed nothing leaves the output.
    machine.write_at(&format!("{root}/runs/1/check.txt"), "  \n");
    let (_, seen) = drive(&machine, &input(""), vec![Step::Fail("check-failed"), Step::Pass]);
    assert_eq!(seen[1].input.prompt, "p\n\nA previous attempt failed: check-failed; stderr says");
    machine.write_at(&format!("{root}/runs/1/stderr.txt"), "\n");
    machine.write_at(&format!("{root}/runs/1/output.txt"), "the answer");
    let (_, seen) = drive(&machine, &input(""), vec![Step::Fail("exit-1"), Step::Pass]);
    assert_eq!(seen[1].input.prompt, "p\n\nA previous attempt failed: exit-1; the answer");
    // Whatever cannot be read says nothing.
    std::fs::remove_file(format!("{root}/runs/1/output.txt")).expect("remove");
    let (_, seen) = drive(&machine, &input(""), vec![Step::Fail("timeout"), Step::Pass]);
    assert_eq!(seen[1].input.prompt, "p\n\nA previous attempt failed: timeout");
}

#[test]
fn a_second_failure_climbs_to_the_next_stronger_model_and_a_third_ends_the_delegation() {
    let machine = Machine::new(DEFAULTS);
    let (result, seen) = drive(&machine, &input(""), vec![Step::Fail("exit-1"), Step::Fail("exit-1"), Step::Pass]);
    let escalated = ran(result);
    assert_eq!(models(&seen), ["claude-sonnet-5-5", "claude-sonnet-5-5", "claude-opus-5"]);
    assert_eq!(seen[2].link, Some(AttemptLink { attempt: 3, attempt_of: Some("run-1".to_string()) }));
    assert_eq!(escalated.run.model, "claude-opus-5");
    let (result, seen) = drive(&machine, &input(""), vec![Step::Fail("exit-1"), Step::Fail("exit-1"), Step::Fail("timeout")]);
    let escalated = ran(result);
    assert_eq!(seen.len(), 3);
    assert_eq!(escalated.report.escalation, Some(EscalationEnd::Exhausted));
    assert_eq!(escalated.run.reason.as_deref(), Some("timeout"));
}

#[test]
fn a_delegation_with_one_attempt_ends_on_its_first_failure() {
    let machine = Machine::new(DEFAULTS);
    let (result, seen) = drive(&machine, &input(r#","max_attempts":1"#), vec![Step::Fail("exit-1")]);
    assert_eq!(seen.len(), 1);
    assert_eq!(ran(result).report.escalation, Some(EscalationEnd::Exhausted));
}

#[test]
fn a_delegation_on_the_strongest_model_has_nowhere_to_climb_and_ends_exhausted_at_once() {
    let machine = Machine::new(DEFAULTS);
    let (result, seen) = drive(&machine, &input(r#","model":"claude-opus-5""#), vec![Step::Fail("exit-1"), Step::Fail("exit-1")]);
    assert_eq!(seen.len(), 2);
    let escalated = ran(result);
    assert_eq!(escalated.report.escalation, Some(EscalationEnd::Exhausted));
    assert_eq!(statuses(&escalated).len(), 2);
}

#[test]
fn a_client_that_cannot_start_is_swapped_for_another_model_of_its_cost_class_that_covers_the_tier() {
    let machine = Machine::new(DEFAULTS);
    machine.write_override(r#"{"settings":{"summary_max_chars":40}}"#);
    let (result, seen) = drive(&machine, &input(r#","family_binding":false"#), vec![Step::Fail("rate-limited"), Step::Pass]);
    let escalated = ran(result);
    assert_eq!(models(&seen), ["claude-sonnet-5-5", "zai-glm-5-3"]);
    assert_eq!(seen[1].input.client, "vibe");
    // The retry prompt does not enter: a client that could not start was not a failed attempt.
    assert_eq!(seen[1].input.prompt, "p");
    assert_eq!(seen[1].link, Some(AttemptLink { attempt: 2, attempt_of: Some("run-1".to_string()) }));
    // The answer of another family opens with the escalation, cut to the machine's limit of 40 characters.
    assert_eq!(escalated.run.model, "zai-glm-5-3|escalated from claude:claude-sonnet-5-5 ");
    assert_eq!(escalated.report.skipped.len(), 1);
    assert_eq!(
        (escalated.report.skipped[0].client.as_str(), escalated.report.skipped[0].model.as_str(), escalated.report.skipped[0].reason.as_str()),
        ("claude", "claude-sonnet-5-5", "rate-limited")
    );
    assert_eq!(statuses(&escalated), [(false, Some("rate-limited")), (true, None)]);
}

#[test]
fn an_answer_of_another_family_after_a_climb_names_the_first_attempts_failure_as_the_cause() {
    let machine = Machine::new(DEFAULTS);
    let loose = input(r#","client":"vibe","model":"zai-glm-5-3","family_binding":false"#);
    let (result, seen) = drive(&machine, &loose, vec![Step::Fail("exit-1"), Step::Fail("exit-1"), Step::Pass]);
    assert_eq!(models(&seen), ["zai-glm-5-3", "zai-glm-5-3", "claude-opus-5"]);
    assert_eq!(ran(result).run.model, "claude-opus-5|escalated from vibe:zai-glm-5-3 (exit-1) to claude:claude-opus-5\ndone");
    // A failed run that named no reason is a plain failure.
    let (result, _) = drive(&machine, &loose, vec![Step::FailSilently, Step::FailSilently, Step::Pass]);
    assert_eq!(ran(result).run.model, "claude-opus-5|escalated from vibe:zai-glm-5-3 (failed) to claude:claude-opus-5\ndone");
    let (_, seen) = drive(&machine, &loose, vec![Step::FailSilently, Step::Pass]);
    assert_eq!(seen[1].input.prompt, "p\n\nA previous attempt failed: failed");
}

#[test]
fn a_family_binding_keeps_the_swap_inside_the_family() {
    let machine = Machine::new(DEFAULTS);
    let (result, seen) = drive(&machine, &input(""), vec![Step::Fail("auth"), Step::Pass]);
    assert_eq!(models(&seen), ["claude-sonnet-5-5", "claude-opus-5"]);
    assert_eq!(ran(result).run.model, "claude-opus-5");
}

#[test]
fn a_client_that_cannot_start_before_it_runs_is_swapped_too() {
    let machine = Machine::new(DEFAULTS);
    let reason = "unavailable: not installed: claude is not on PATH".to_string();
    let (result, seen) = drive(&machine, &input(""), vec![Step::Error(AttemptError::CannotStart(reason.clone())), Step::Pass]);
    let escalated = ran(result);
    assert_eq!(models(&seen), ["claude-sonnet-5-5", "claude-opus-5"]);
    // No attempt ran, so the swapped one is the first and nothing links to anything.
    assert!(seen[1].link.is_none());
    assert_eq!(escalated.report.skipped[0].reason, reason);
    assert_eq!(statuses(&escalated), [(true, None)]);
}

#[test]
fn a_delegation_no_model_of_its_cost_class_can_start_is_unavailable() {
    let machine = Machine::new(DEFAULTS);
    let result = unavailable(drive(&machine, &input(r#","model":"claude-opus-5""#), vec![Step::Fail("rate-limited")]).0);
    assert_eq!(
        result.message,
        "claude:claude-opus-5 cannot start, and no other permitted subsidised client model covers its tier; the gateway never moves into a costlier cost class by itself; the family anthropic is binding, so no other family answers"
    );
    assert_eq!((result.client.as_str(), result.model.as_str(), result.workflow.as_str()), ("claude", "claude-opus-5", "w"));
    assert_eq!(result.reasons.len(), 1);
    assert_eq!(result.attempts.len(), 1);
    let open = unavailable(drive(&machine, &input(r#","model":"claude-opus-5","family_binding":false"#), vec![Step::Fail("rate-limited")]).0);
    assert!(open.message.ends_with("never moves into a costlier cost class by itself"), "{}", open.message);
}

#[test]
fn a_model_the_catalogue_does_not_know_has_its_family_read_from_its_id_and_nothing_to_swap_to() {
    let machine = Machine::new(DEFAULTS);
    let result = unavailable(drive(&machine, &input(r#","model":"claude-brand-new-9""#), vec![Step::Error(AttemptError::CannotStart("signed out".to_string()))]).0);
    assert!(result.message.contains("the family anthropic is binding"), "{}", result.message);
    assert!(result.attempts.is_empty());
}

#[test]
fn a_swap_that_runs_out_after_a_failed_attempt_stops_the_delegation_with_what_it_could_not_start_with() {
    let machine = Machine::new(DEFAULTS);
    let (result, seen) = drive(&machine, &input(r#","model":"claude-opus-5""#), vec![Step::Fail("exit-1"), Step::Fail("auth")]);
    assert_eq!(seen.len(), 2);
    let escalated = ran(result);
    assert_eq!(escalated.report.escalation, Some(EscalationEnd::Stopped));
    assert_eq!(escalated.report.stopped_reason.as_deref(), Some("auth"));
    // The result is the last attempt that really ran.
    assert_eq!(escalated.run.number, 1);
    assert_eq!(statuses(&escalated), [(false, Some("exit-1")), (false, Some("auth"))]);
}

#[test]
fn a_climb_whose_target_cannot_start_ends_the_delegation_exhausted() {
    let machine = Machine::new(DEFAULTS);
    let (result, seen) = drive(&machine, &input(""), vec![Step::Fail("exit-1"), Step::Fail("timeout"), Step::Fail("rate-limited")]);
    assert_eq!(models(&seen), ["claude-sonnet-5-5", "claude-sonnet-5-5", "claude-opus-5"]);
    let escalated = ran(result);
    assert_eq!(escalated.report.escalation, Some(EscalationEnd::Exhausted));
    assert_eq!(escalated.run.number, 2);
    assert_eq!(escalated.report.stopped_reason, None);
}

#[test]
fn an_attempt_the_gateway_refuses_after_a_run_stops_the_delegation_naming_the_refusal() {
    let machine = Machine::new(DEFAULTS);
    let refusal = GatewayError::new("policy-refused", "not for this repository");
    let (result, _) = drive(&machine, &input(""), vec![Step::Fail("exit-1"), Step::Error(AttemptError::Refused(refusal))]);
    let escalated = ran(result);
    assert_eq!(escalated.report.escalation, Some(EscalationEnd::Stopped));
    assert_eq!(escalated.report.stopped_reason.as_deref(), Some("policy-refused: not for this repository"));
    assert_eq!(escalated.run.number, 1);
    let (result, _) = drive(&machine, &input(""), vec![Step::Fail("exit-1"), Step::Error(AttemptError::Other("disk full".to_string()))]);
    assert_eq!(ran(result).report.stopped_reason.as_deref(), Some("disk full"));
}

#[test]
fn an_attempt_that_fails_before_any_run_ends_the_delegation_with_its_error() {
    let machine = Machine::new(DEFAULTS);
    let refusal = GatewayError::new("policy-refused", "not for this repository");
    let (result, _) = drive(&machine, &input(""), vec![Step::Error(AttemptError::Refused(refusal.clone()))]);
    assert_eq!(result.expect_err("refused"), refusal);
    let (result, _) = drive(&machine, &input(""), vec![Step::Error(AttemptError::Other("disk full".to_string()))]);
    assert_eq!(result.expect_err("failed"), GatewayError::new("unexpected", "disk full"));
}

#[test]
fn a_delegation_that_cannot_read_its_catalogue_ends_with_the_error() {
    let machine = Machine::new("this is not json");
    let (result, _) = drive(&machine, &input(""), vec![Step::Fail("exit-1"), Step::Fail("exit-1")]);
    assert_eq!(result.expect_err("no catalogue").code, "invalid-config");
}

#[test]
fn the_attempt_can_ask_whether_its_client_can_start() {
    let machine = Machine::new(DEFAULTS);
    let mut checks: Vec<Option<String>> = Vec::new();
    let run = input("");
    let result = (EscalatedRun { runtime: &machine.runtime }).run(&run, &mut |attempt, options| {
        let check = options.start_check.expect("the escalation hands the check over");
        checks.push(check(attempt).expect("a reading"));
        machine.process.install("claude");
        checks.push(check(attempt).expect("a reading"));
        // A client the gateway does not know has no availability, so nothing stops it.
        checks.push(check(&input(r#","client":"agy","model":"m""#)).expect("a reading"));
        Ok::<FakeRun, AttemptError>(FakeRun {
            number: 1,
            root: String::new(),
            client: attempt.client.clone(),
            model: attempt.model.clone(),
            ok: true,
            reason: None,
            refusal: None,
        })
    });
    assert!(result.is_ok());
    assert_eq!(checks, [Some("unavailable: not installed: claude is not on PATH".to_string()), None, None]);
}

#[test]
fn the_check_fails_with_the_error_when_the_catalogue_cannot_be_read() {
    let machine = Machine::new("this is not json");
    let run = input(r#","model":"mystery""#);
    let result = (EscalatedRun { runtime: &machine.runtime }).run(&run, &mut |attempt, options| {
        let check = options.start_check.expect("the escalation hands the check over");
        assert_eq!(check(attempt).expect_err("no catalogue").code, "invalid-config");
        Ok::<FakeRun, AttemptError>(FakeRun { number: 1, root: String::new(), client: attempt.client.clone(), model: attempt.model.clone(), ok: true, reason: None, refusal: None })
    });
    assert!(result.is_ok());
}


// The free fallback: a run on a free LiteLLM model that finds no free copy is answered once by OpenCode's own
// free copy of the same model, whatever the escalation does.

const FREE_DEFAULTS: &str = r#"{
  "version": 1,
  "clients": {
    "opencode": {"binary": "opencode", "cost_class": "subsidised", "model_source": "declared"}
  },
  "models": [
    {"client": "opencode", "family": "deepseek", "model": "litellm-free/free/deepseek-v4.1-flash", "notes": "n", "tier": "routine"}
  ],
  "settings": {
    "availability_window_minutes": 60,
    "max_batch_delegations": 50,
    "max_parallel_per_client": 3,
    "metered_personal_caps": {"per_day_usd": 5, "per_workflow_usd": 2},
    "output_allowance_tokens": {"frontier": 16000, "hard": 6000, "routine": 2000, "trivial": 500},
    "plan_warning_ratio": 0.8,
    "summary_max_chars": 1500
  }
}"#;

const NO_FREE_COPY: &str = "No deployments available for selected model, Try again in a moment: free limits [limiter refusal, no provider was called]: every free deployment of deepseek-v4.1-flash is limited; the first is back in 90s";

fn free_machine() -> Machine {
    let machine = Machine::new(FREE_DEFAULTS);
    machine.process.answer("opencode", Ok(ProcessResult { stdout: "opencode/deepseek-v4.1-flash-free\nopencode/other-free\n".to_string(), stderr: String::new(), exit_code: 0, timed_out: false }));
    machine
}

fn free_input(extra: &str) -> RunInput {
    let text = format!(r#"{{"client":"opencode","mode":"read-only","model":"litellm-free/free/deepseek-v4.1-flash","prompt":"p","workflow":"w"{extra}}}"#);
    read_run_input(&parse(&text).expect("JSON")).expect("a run input")
}

#[test]
fn a_free_model_with_no_free_copy_is_answered_once_by_opencodes_own_free_copy_of_it() {
    let machine = free_machine();
    let (result, seen) = drive(&machine, &free_input(""), vec![Step::Refused(NO_FREE_COPY), Step::Pass]);
    let escalated = ran(result);
    assert_eq!(models(&seen), ["litellm-free/free/deepseek-v4.1-flash", "opencode/deepseek-v4.1-flash-free"]);
    assert_eq!(seen[1].input.client, "opencode");
    assert!(seen[0].fallback.is_none());
    let fallback = seen[1].fallback.as_ref().expect("the fallback is handed to the attempt");
    assert_eq!(fallback.from, "opencode litellm-free/free/deepseek-v4.1-flash");
    assert_eq!(fallback.to, "opencode opencode/deepseek-v4.1-flash-free");
    assert_eq!(fallback.reason, NO_FREE_COPY);
    assert_eq!(fallback.from_run_id, "run-1");
    assert_eq!(fallback.available_again_in_s, Some(90));
    assert_eq!(statuses(&escalated), [(true, None)]);
}

#[test]
fn the_fallback_does_not_depend_on_escalate_and_is_tried_only_once() {
    let machine = free_machine();
    let (result, seen) = drive(&machine, &free_input(r#","escalate":false"#), vec![Step::Refused(NO_FREE_COPY), Step::Refused(NO_FREE_COPY)]);
    let escalated = ran(result);
    assert_eq!(models(&seen), ["litellm-free/free/deepseek-v4.1-flash", "opencode/deepseek-v4.1-flash-free"]);
    assert_eq!(statuses(&escalated), [(false, Some("rate-limited"))]);
}

#[test]
fn a_fallback_that_cannot_run_leaves_the_refused_run_as_the_answer() {
    let machine = free_machine();
    let refused = GatewayError::new("policy-refused", "no");
    let (result, seen) = drive(&machine, &free_input(r#","escalate":false"#), vec![Step::Refused(NO_FREE_COPY), Step::Error(AttemptError::Refused(refused))]);
    let escalated = ran(result);
    assert_eq!(seen.len(), 2);
    assert_eq!(statuses(&escalated), [(false, Some("rate-limited"))]);
}

#[test]
fn a_run_that_failed_any_other_way_falls_back_to_nothing() {
    let machine = free_machine();
    let (_, seen) = drive(&machine, &free_input(r#","escalate":false"#), vec![Step::Fail("exit-1")]);
    assert_eq!(models(&seen), ["litellm-free/free/deepseek-v4.1-flash"]);
}

#[test]
fn a_run_that_named_its_client_or_turned_the_fallback_off_never_falls_back() {
    let machine = free_machine();
    for extra in [r#","escalate":false,"client_pinned":true"#, r#","escalate":false,"free_fallback":false"#] {
        let (_, seen) = drive(&machine, &free_input(extra), vec![Step::Refused(NO_FREE_COPY)]);
        assert_eq!(models(&seen), ["litellm-free/free/deepseek-v4.1-flash"]);
    }
}

#[test]
fn a_fallback_the_catalogue_or_the_policy_cannot_place_leaves_the_run_failed() {
    let machine = free_machine();
    // No Zen copy of the model: OpenCode's listing does not name it.
    machine.process.answer("opencode", Ok(ProcessResult { stdout: "opencode/other-free\n".to_string(), stderr: String::new(), exit_code: 0, timed_out: false }));
    let (_, seen) = drive(&machine, &free_input(r#","escalate":false"#), vec![Step::Refused(NO_FREE_COPY)]);
    assert_eq!(seen.len(), 1);
    // A configuration that cannot be read ends the plan quietly.
    let broken = Machine::new("this is not json");
    let (_, seen) = drive(&broken, &free_input(r#","escalate":false"#), vec![Step::Refused(NO_FREE_COPY)]);
    assert_eq!(seen.len(), 1);
}

fn waits(slept: &std::sync::Arc<std::sync::Mutex<Vec<u64>>>) -> Vec<u64> {
    slept.lock().expect("the sleeps").clone()
}

fn refused_for(seconds: u32) -> &'static str {
    Box::leak(format!("429: free limits [limiter refusal, no provider was called]: every free deployment of deepseek-v4.1-flash is limited; the first is back in {seconds}s").into_boxed_str())
}

#[test]
fn a_short_wait_the_proxy_names_is_waited_out_and_the_same_model_runs_again() {
    let (machine, slept) = sleeping(free_machine());
    let (result, seen) = drive(&machine, &free_input(""), vec![Step::Refused(refused_for(5)), Step::Pass]);
    let escalated = ran(result);
    assert_eq!(models(&seen), ["litellm-free/free/deepseek-v4.1-flash", "litellm-free/free/deepseek-v4.1-flash"]);
    assert!(seen[0].retry.is_none() && seen[1].fallback.is_none());
    let retry = seen[1].retry.as_ref().expect("the retry is handed to the attempt");
    assert_eq!((retry.retry, retry.of_run_id.as_str(), retry.back_in_s, retry.waited_s, retry.total_waited_s), (1, "run-1", 5, 6.0, 6.0));
    assert_eq!(waits(&slept), [6000]);
    assert_eq!(statuses(&escalated), [(true, None)]);
}

#[test]
fn the_retries_are_bounded_and_the_free_fallback_takes_over_when_they_run_out() {
    let (machine, slept) = sleeping(free_machine());
    let steps = vec![Step::Refused(refused_for(5)), Step::Refused(refused_for(5)), Step::Refused(refused_for(5)), Step::Refused(refused_for(5)), Step::Pass];
    let (result, seen) = drive(&machine, &free_input(r#","escalate":false"#), steps);
    ran(result);
    assert_eq!(models(&seen), ["litellm-free/free/deepseek-v4.1-flash", "litellm-free/free/deepseek-v4.1-flash", "litellm-free/free/deepseek-v4.1-flash", "litellm-free/free/deepseek-v4.1-flash", "opencode/deepseek-v4.1-flash-free"]);
    assert_eq!(waits(&slept), [6000, 6000, 6000]);
    assert_eq!(seen[3].retry.as_ref().map(|retry| (retry.retry, retry.total_waited_s)), Some((3, 18.0)));
    assert!(seen[4].retry.is_none() && seen[4].fallback.is_some());
}

#[test]
fn each_launch_an_attempt_hides_keeps_its_own_route() {
    let (machine, _) = sleeping(free_machine());
    let steps = vec![Step::Refused(refused_for(5)), Step::Refused(NO_FREE_COPY), Step::Pass];
    let (result, _) = drive(&machine, &free_input(r#","escalate":false"#), steps);
    let escalated = ran(result);
    let attempt = &escalated.report.attempts[0];
    let launches: Vec<(&str, &str, bool)> = attempt.launches.iter().map(|launch| (launch.kind, launch.run_id.as_str(), launch.ok)).collect();
    assert_eq!(launches, [("first", "run-1", false), ("retry", "run-2", false), ("fallback", "run-3", true)]);
    let served: Vec<String> = attempt.launches.iter().filter_map(|launch| launch.route.as_ref().and_then(|route| route.as_object()).and_then(|object| object.get("served_model")).and_then(|value| value.as_str().map(str::to_string))).collect();
    assert_eq!(served, ["served-1", "served-2", "served-3"]);
    // The attempt's own route is its last launch's, and the JSON lists every launch.
    let json = crate::json::compact(&attempt.to_json());
    assert!(json.contains(r#""kind":"retry""#) && json.contains(r#""kind":"fallback""#) && json.contains(r#""route":{"capture":"recorded","served_model":"served-3"}"#), "{json}");
    // An attempt of one launch lists no `launches`.
    let (machine, _) = sleeping(free_machine());
    let (result, _) = drive(&machine, &free_input(r#","escalate":false"#), vec![Step::Pass]);
    let json = crate::json::compact(&ran(result).report.attempts[0].to_json());
    assert!(!json.contains("launches") && json.contains(r#""route""#), "{json}");
}

#[test]
fn a_wait_that_does_not_fit_the_total_cap_is_not_taken_and_the_fallback_runs_at_once() {
    let (machine, slept) = sleeping(free_machine());
    // 41s fits the 60s cap once; the second 41s would make 82s.
    let (result, seen) = drive(&machine, &free_input(r#","escalate":false"#), vec![Step::Refused(refused_for(40)), Step::Refused(refused_for(40)), Step::Pass]);
    ran(result);
    assert_eq!(models(&seen), ["litellm-free/free/deepseek-v4.1-flash", "litellm-free/free/deepseek-v4.1-flash", "opencode/deepseek-v4.1-flash-free"]);
    assert_eq!(waits(&slept), [41_000]);
    // A first wait that is already too long is never slept at all.
    let (machine, slept) = sleeping(free_machine());
    let (_, seen) = drive(&machine, &free_input(r#","escalate":false"#), vec![Step::Refused(NO_FREE_COPY), Step::Pass]);
    assert_eq!(models(&seen), ["litellm-free/free/deepseek-v4.1-flash", "opencode/deepseek-v4.1-flash-free"]);
    assert!(waits(&slept).is_empty());
}

#[test]
fn other_refusals_and_other_failures_are_not_waited_for() {
    let (machine, slept) = sleeping(free_machine());
    // A 429 that names no time, a daily limit and a plain failure.
    for step in [Step::Refused("429: slow down"), Step::Refused("daily limit reached; resets at 00:00 UTC"), Step::Fail("exit-1")] {
        let (_, seen) = drive(&machine, &free_input(r#","escalate":false,"free_fallback":false"#), vec![step]);
        assert_eq!(seen.len(), 1);
    }
    assert!(waits(&slept).is_empty());
}

#[test]
fn a_run_that_named_its_client_is_waited_for_too_since_the_same_model_runs_again() {
    let (machine, slept) = sleeping(free_machine());
    let (_, seen) = drive(&machine, &free_input(r#","escalate":false,"client_pinned":true"#), vec![Step::Refused(refused_for(5)), Step::Pass]);
    assert_eq!(models(&seen), ["litellm-free/free/deepseek-v4.1-flash", "litellm-free/free/deepseek-v4.1-flash"]);
    assert_eq!(waits(&slept), [6000]);
}

#[test]
fn a_retry_that_cannot_start_leaves_the_refusal_to_the_fallback() {
    let (machine, _) = sleeping(free_machine());
    let steps = vec![Step::Refused(refused_for(5)), Step::Error(AttemptError::Other("cannot".into())), Step::Pass];
    let (_, seen) = drive(&machine, &free_input(r#","escalate":false"#), steps);
    assert_eq!(models(&seen), ["litellm-free/free/deepseek-v4.1-flash", "litellm-free/free/deepseek-v4.1-flash", "opencode/deepseek-v4.1-flash-free"]);
}

#[test]
fn the_wait_is_the_machines_to_set_and_turned_off_with_zero_retries() {
    let off = FREE_DEFAULTS.replace("\"settings\": {", "\"settings\": {\n    \"retry_wait\": {\"max_retries\": 0},");
    let (machine, slept) = sleeping(Machine::new(&off));
    machine.process.answer("opencode", Ok(ProcessResult { stdout: "opencode/deepseek-v4.1-flash-free\n".to_string(), stderr: String::new(), exit_code: 0, timed_out: false }));
    let (_, seen) = drive(&machine, &free_input(r#","escalate":false"#), vec![Step::Refused(refused_for(5)), Step::Pass]);
    assert_eq!(models(&seen), ["litellm-free/free/deepseek-v4.1-flash", "opencode/deepseek-v4.1-flash-free"]);
    assert!(waits(&slept).is_empty());
}

// A free-only request never reaches a client model that bills unless the input says `"escalate": true`.

/// A request on OpenCode's free LiteLLM route moves among the pool's other models: `vibe-e` and `vibe-f` bill, `vibe-g` is free by the LiteLLM catalogue, `opencode/g-free` is one of OpenCode's own free models.
const GUARD_DEFAULTS: &str = r#"{
  "version": 1,
  "clients": {
    "vibe": {"binary": "vibe", "cost_class": "subsidised", "model_source": "declared", "litellm_route": "vibe"},
    "opencode": {"binary": "opencode", "cost_class": "metered-personal", "model_source": "declared"}
  },
  "models": [
    {"client": "opencode", "family": "f", "model": "litellm-free/free/a", "notes": "n", "tier": "hard"},
    {"client": "vibe", "family": "f", "model": "vibe-e", "notes": "n", "tier": "hard"},
    {"client": "vibe", "family": "f", "model": "vibe-g", "notes": "n", "tier": "hard"},
    {"client": "vibe", "family": "f", "model": "vibe-f", "notes": "n", "tier": "frontier"},
    {"client": "opencode", "family": "f", "model": "opencode/g-free", "notes": "n", "tier": "frontier"},
    {"client": "opencode", "family": "f", "model": "litellm-free/free/b", "notes": "n", "tier": "frontier"}
  ],
  "profiles": {"mixed": {"description": "d", "models": ["opencode:litellm-free/free/a", "vibe:vibe-e", "vibe:vibe-f", "opencode:opencode/g-free"]}},
  "settings": {
    "availability_window_minutes": 60, "max_batch_delegations": 50, "max_parallel_per_client": 3,
    "metered_personal_caps": {"per_day_usd": 5, "per_workflow_usd": 2},
    "output_allowance_tokens": {"frontier": 16000, "hard": 6000, "routine": 2000, "trivial": 500},
    "plan_warning_ratio": 0.8, "summary_max_chars": 1500
  }
}"#;

/// The free LiteLLM route's models cost nothing by their provider's class; the catalogue marks `vibe-g` free and says
/// nothing of `vibe-e` and `vibe-f`.
fn guard_machine() -> Machine {
    let machine = Machine::new(GUARD_DEFAULTS);
    machine.write_at(
        &format!("{}/home/.cache/agent-kit/litellm-catalogue.json", machine.sandbox.text()),
        r#"{"updated_at":"2026-11-03T11:17:01Z","providers":{"vibe":{"models":[{"id":"vibe/vibe-g","metadata":{"status":"usable","free":true,"modality":"chat"}}]}},"groups":{"free/a":{"modality":"chat","deployments":[{"route":"vibe","upstream_id":"vibe-g","order":1}]},"free/b":{"modality":"chat","deployments":[{"route":"vibe","upstream_id":"vibe-g","order":1}]}}}"#,
    );
    machine
}

fn request_on(client: &str, model: &str, extra: &str) -> RunInput {
    input(&format!(r#","client":"{client}","model":"{model}"{extra}"#))
}

/// Whether a client model bills: Vibe's own, but for the one the catalogue marks free.
fn bills_on(client: &str, model: &str) -> bool {
    client == "vibe" && model != "vibe-g"
}

fn bills(attempt: &Seen) -> bool {
    bills_on(&attempt.input.client, &attempt.input.model)
}

/// Every way a free-only request is made: a named free client, a `free/` address on a billed client's route, the
/// other free model, one of OpenCode's own free models, and a model the catalogue marks free on a client that
/// otherwise bills.
const FREE_REQUESTS: [(&str, &str); 4] = [("opencode", "litellm-free/free/a"), ("opencode", "litellm-free/free/b"), ("opencode", "opencode/g-free"), ("vibe", "vibe-g")];

#[test]
fn a_free_only_request_that_fails_or_cannot_start_never_reaches_a_client_that_bills() {
    let machine = guard_machine();
    // Every way a request moves on: a failure, a timeout, a rate limit, an unavailable model, a client that cannot start.
    let script = |reason: &'static str| -> Vec<Step> {
        (0..8)
            .map(|_| if reason == "cannot-start" { Step::Error(AttemptError::CannotStart("signed out".to_string())) } else { Step::Fail(reason) })
            .collect()
    };
    for (client, model) in FREE_REQUESTS {
        for family_binding in ["true", "false"] {
            for reason in ["exit-1", "timeout", "rate-limited", "model-unavailable", "cannot-start"] {
                let request = request_on(client, model, &format!(r#","family_binding":{family_binding},"max_attempts":8"#));
                let (result, seen) = drive(&machine, &request, script(reason));
                assert!(!seen.is_empty() && seen.iter().all(|attempt| !bills(attempt)), "{client} {model} {reason}: {:?}", models(&seen));
                match result.expect("the delegation ends") {
                    Delegation::Run(escalated) => assert!(!escalated.run.is_billed(), "{client} {model} {reason}"),
                    Delegation::Unavailable(_) => {}
                }
            }
        }
    }
}

impl FakeRun {
    fn is_billed(&self) -> bool {
        bills_on(&self.client, &self.model)
    }
}

#[test]
fn a_free_only_request_still_moves_from_one_free_model_to_another() {
    let machine = guard_machine();
    // A second failure climbs past the billed model to OpenCode's free one.
    let (result, seen) = drive(&machine, &request_on("opencode", "litellm-free/free/a", ""), vec![Step::Fail("exit-1"), Step::Fail("exit-1"), Step::Pass]);
    assert_eq!(models(&seen), ["litellm-free/free/a", "litellm-free/free/a", "opencode/g-free"]);
    assert_eq!(ran(result).report.escalation, None);
    // A client that cannot start is swapped for the model the catalogue marks free, not for the billed one before it.
    let (result, seen) = drive(&machine, &request_on("opencode", "litellm-free/free/a", ""), vec![Step::Fail("rate-limited"), Step::Pass]);
    assert_eq!(models(&seen), ["litellm-free/free/a", "vibe-g"]);
    let escalated = ran(result);
    assert_eq!(escalated.run.model, "vibe-g");
    assert!(escalated.report.alternatives.is_empty());
}

#[test]
fn only_an_explicit_escalate_true_lets_a_free_only_request_reach_a_client_that_bills() {
    let machine = guard_machine();
    let (_, seen) = drive(&machine, &request_on("opencode", "litellm-free/free/a", r#","escalate":true"#), vec![Step::Fail("exit-1"), Step::Fail("exit-1"), Step::Pass]);
    assert_eq!(models(&seen), ["litellm-free/free/a", "litellm-free/free/a", "vibe-f"]);
    let (_, seen) = drive(&machine, &request_on("opencode", "litellm-free/free/a", r#","escalate":true"#), vec![Step::Fail("rate-limited"), Step::Pass]);
    assert_eq!(models(&seen), ["litellm-free/free/a", "litellm-free/free/b"]);
    // The default does not.
    let (_, seen) = drive(&machine, &request_on("opencode", "litellm-free/free/a", ""), vec![Step::Fail("exit-1"), Step::Fail("exit-1"), Step::Pass]);
    assert!(seen.iter().all(|attempt| !bills(attempt)));
}

#[test]
fn a_profile_that_holds_billed_models_still_leaves_a_free_only_request_on_free_ones() {
    let machine = guard_machine();
    let (_, seen) = drive(&machine, &request_on("opencode", "litellm-free/free/a", r#","profile":"mixed""#), vec![Step::Fail("exit-1"), Step::Fail("exit-1"), Step::Pass]);
    assert_eq!(models(&seen), ["litellm-free/free/a", "litellm-free/free/a", "opencode/g-free"]);
    let (_, seen) = drive(&machine, &request_on("opencode", "litellm-free/free/a", r#","profile":"mixed","escalate":true"#), vec![Step::Fail("exit-1"), Step::Fail("exit-1"), Step::Pass]);
    assert_eq!(models(&seen), ["litellm-free/free/a", "litellm-free/free/a", "vibe-f"]);
}

#[test]
fn a_failed_free_only_request_says_why_and_names_the_free_models_it_may_still_use() {
    let machine = guard_machine();
    let (result, _) = drive(&machine, &request_on("opencode", "litellm-free/free/b", ""), vec![Step::Fail("exit-1"), Step::Fail("exit-1")]);
    let escalated = ran(result);
    let alternatives: Vec<(&str, &str)> = escalated.report.alternatives.iter().map(|alternative| (alternative.client.as_str(), alternative.model.as_str())).collect();
    assert_eq!(alternatives, [("opencode", "litellm-free/free/a"), ("vibe", "vibe-g"), ("opencode", "opencode/g-free")]);
    let reason = escalated.report.stopped_reason.expect("a reason");
    assert!(reason.contains("free-only") && reason.contains("(exit-1)") && reason.contains("\"escalate\": true"), "{reason}");
    assert_eq!(escalated.report.escalation, Some(EscalationEnd::Exhausted));
    // A request that is not free-only, or may escalate, says nothing of the kind.
    let (result, _) = drive(&machine, &input(r#","max_attempts":1"#), vec![Step::Fail("exit-1")]);
    assert!(ran(result).report.alternatives.is_empty());
    let (result, _) = drive(&machine, &request_on("opencode", "litellm-free/free/b", r#","escalate":true,"max_attempts":1"#), vec![Step::Fail("exit-1")]);
    let escalated = ran(result);
    assert!(escalated.report.alternatives.is_empty() && escalated.report.stopped_reason.is_none());
}

// The escalation note: only a delegation that really moved opens its summary with it, naming the models.

#[test]
fn a_first_attempt_success_on_a_free_litellm_model_has_no_escalation_note() {
    let machine = guard_machine();
    for model in ["litellm-free/free/a", "litellm-free/free/b"] {
        let (result, seen) = drive(&machine, &request_on("opencode", model, ""), vec![Step::Pass]);
        let escalated = ran(result);
        assert_eq!(seen.len(), 1);
        assert_eq!(escalated.run.model, model, "the summary is left alone");
        assert_eq!(escalated.report.attempts.len(), 1);
    }
    // A model the catalogue does not know, which had an empty family before, is no escalation either.
    let (result, _) = drive(&machine, &request_on("opencode", "openrouter/flint-v1.0", ""), vec![Step::Pass]);
    assert_eq!(ran(result).run.model, "openrouter/flint-v1.0");
    // Nor is a retry on the same model.
    let (result, _) = drive(&machine, &request_on("opencode", "litellm-free/free/a", ""), vec![Step::Fail("exit-1"), Step::Pass]);
    assert_eq!(ran(result).run.model, "litellm-free/free/a");
}

// ---------------------------------------------------------------------------------------------------------------
// The effort of a delegation: a retry keeps it, and a candidate that does not accept it is passed over with the reason.

/// The test defaults with the Claude models named the way the gateway declares their levels.
fn defaults_with_claude_55() -> String {
    DEFAULTS.replace("claude-opus-5\"", "claude-opus-5-5\"").replace("claude-haiku-5\"", "claude-haiku-5-5\"")
}

#[test]
fn a_retry_keeps_the_effort_the_run_asked_for() {
    let machine = Machine::new(DEFAULTS);
    let (result, seen) = drive(&machine, &input(r#","effort":"low""#), vec![Step::Fail("exit-1"), Step::Pass]);
    ran(result);
    assert_eq!(models(&seen), ["claude-sonnet-5-5", "claude-sonnet-5-5"]);
    assert_eq!(seen.iter().map(|attempt| attempt.input.effort.as_deref()).collect::<Vec<_>>(), [Some("low"), Some("low")]);
}

#[test]
fn a_swap_passes_over_each_candidate_that_does_not_accept_the_effort_says_why_and_keeps_the_effort_for_the_next() {
    let sbx = FakeSbx::new();
    let machine = machine_for(&sbx, &defaults_with_claude_55());
    // The image of Claude Code was checked by an earlier request, so a candidate on it is accepted from the saved result.
    crate::effort_image::ensure_checked(&machine.runtime, "claude", "claude-sonnet-5-5", "low").expect("checked");
    let (result, seen) = drive(&machine, &input(r#","family_binding":false,"effort":"low""#), vec![Step::Fail("rate-limited"), Step::Pass]);
    let escalated = ran(result);
    assert_eq!(models(&seen), ["claude-sonnet-5-5", "claude-opus-5-5"]);
    assert_eq!(seen[1].input.effort.as_deref(), Some("low"), "the effort is never dropped or changed");
    let skipped: Vec<(&str, &str)> = escalated.report.skipped.iter().map(|skip| (skip.model.as_str(), skip.reason.as_str())).collect();
    assert_eq!(skipped[0], ("claude-sonnet-5-5", "rate-limited"));
    assert_eq!(skipped.iter().map(|skip| skip.0).collect::<Vec<_>>(), ["claude-sonnet-5-5", "zai-glm-5-3", "opencode-go/kimi-k2"]);
    assert!(skipped[1].1.starts_with("effort-refused: effort low is refused for vibe:zai-glm-5-3: its effort levels are unknown"), "{}", skipped[1].1);
    // The same delegation without an effort takes the first candidate, as it always did, and checks nothing.
    let (_, plain) = drive(&machine, &input(r#","family_binding":false"#), vec![Step::Fail("rate-limited"), Step::Pass]);
    assert_eq!(models(&plain), ["claude-sonnet-5-5", "zai-glm-5-3"]);
}

#[test]
fn a_candidate_whose_image_was_not_checked_is_passed_over_and_the_check_is_never_made_for_it() {
    let sbx = FakeSbx::new();
    let machine = machine_for(&sbx, &defaults_with_claude_55());
    let (result, _) = drive(&machine, &input(r#","family_binding":false,"effort":"low""#), vec![Step::Fail("rate-limited")]);
    let result = unavailable(result);
    let opus = result.reasons.iter().find(|reason| reason.model == "claude-opus-5-5").expect("passed over");
    assert!(opus.reason.starts_with("effort-refused: effort low is refused for claude:claude-opus-5-5: the sandbox image of its client is not checked"), "{}", opus.reason);
    assert!(sbx.calls.lock().expect("the calls").is_empty(), "a candidate is judged from what was saved, and nothing is started for it");
}

#[test]
fn a_climb_with_no_candidate_that_accepts_the_effort_ends_exhausted_and_lists_the_candidate_it_passed_over() {
    let machine = Machine::new(DEFAULTS);
    let (result, seen) = drive(&machine, &input(r#","effort":"high""#), vec![Step::Fail("exit-1"), Step::Fail("exit-1")]);
    let escalated = ran(result);
    assert_eq!(models(&seen), ["claude-sonnet-5-5", "claude-sonnet-5-5"]);
    assert_eq!(escalated.report.escalation, Some(EscalationEnd::Exhausted));
    assert_eq!(escalated.report.skipped.len(), 1);
    let skipped = &escalated.report.skipped[0];
    assert_eq!((skipped.client.as_str(), skipped.model.as_str()), ("claude", "claude-opus-5"));
    assert!(skipped.reason.starts_with("effort-refused: effort high is refused for claude:claude-opus-5: its effort levels are unknown"), "{}", skipped.reason);
}

#[test]
fn a_delegation_whose_every_candidate_refuses_the_effort_is_unavailable_with_each_reason() {
    let machine = Machine::new(DEFAULTS);
    let result = unavailable(drive(&machine, &input(r#","family_binding":false,"effort":"high""#), vec![Step::Fail("rate-limited")]).0);
    let reasons: Vec<(&str, bool)> = result.reasons.iter().map(|reason| (reason.model.as_str(), reason.reason.starts_with("effort-refused: "))).collect();
    assert_eq!(reasons, [("claude-sonnet-5-5", false), ("zai-glm-5-3", true), ("opencode-go/kimi-k2", true), ("claude-opus-5", true)]);
}

#[test]
fn the_free_fallback_is_passed_over_when_its_model_does_not_accept_the_effort_and_the_result_says_why() {
    let machine = free_machine();
    let said = |skip: &crate::escalation::Unstartable| {
        assert_eq!((skip.client.as_str(), skip.model.as_str()), ("opencode", "opencode/deepseek-v4.1-flash-free"));
        assert!(skip.reason.starts_with("effort-refused: effort off is refused for opencode:opencode/deepseek-v4.1-flash-free: its effort levels are unknown"), "{}", skip.reason);
    };
    // A delegation that may not escalate ends on the refused run and lists the fallback it passed over.
    let (result, seen) = drive(&machine, &free_input(r#","escalate":false,"effort":"off""#), vec![Step::Refused(NO_FREE_COPY), Step::Pass]);
    let escalated = ran(result);
    assert_eq!(models(&seen), ["litellm-free/free/deepseek-v4.1-flash"]);
    assert_eq!(statuses(&escalated), [(false, Some("rate-limited"))]);
    assert_eq!(escalated.report.skipped.len(), 1);
    said(&escalated.report.skipped[0]);
    // One that may escalate finds no other model to swap to, and the unavailable result names it with the rest.
    let (result, seen) = drive(&machine, &free_input(r#","effort":"off""#), vec![Step::Refused(NO_FREE_COPY), Step::Pass]);
    assert_eq!(models(&seen), ["litellm-free/free/deepseek-v4.1-flash"]);
    let result = unavailable(result);
    assert_eq!(result.reasons.len(), 2);
    said(&result.reasons[1]);
}

#[test]
fn a_delegation_held_to_a_profile_that_cannot_start_names_each_model_of_the_profile_and_why() {
    let machine = guard_machine();
    let now = machine.runtime.clock.now_ms();
    machine.write_ledger(&[format!(
        r#"{{"at":"{}","client":"vibe","cost_class":"subsidised","cost_usd":0,"detail":"the provider refused free use: the provider requires a payment method for free use","model":"vibe-e","outcome":"failed","reason":"model-unavailable","run_id":"r1","unavailable_until":"{}","workflow":"w"}}"#,
        crate::timestamps::to_iso(now - 60_000),
        crate::timestamps::to_iso(now + crate::health::TTL_MS)
    )]);
    let script: Vec<Step> = (0..8).map(|_| Step::Error(AttemptError::CannotStart("signed out".to_string()))).collect();
    let (result, _) = drive(&machine, &request_on("opencode", "litellm-free/free/a", r#","profile":"mixed","max_attempts":8"#), script);
    let message = unavailable(result).message;
    assert!(message.contains("Profile mixed's models"), "{message}");
    assert!(message.contains("vibe:vibe-e (provider-refused: model-unavailable at "), "{message}");
}
