//! The chain runner (docs/model-gateway/routes.md, ADR-0021): a run whose model is an address (`paid/deepseek-flash`,
//! `auto/glm-flash`, `opencode:paid/qwen3.8-flash`, `tier-review`) and that names no client. The planner (`chain`) says
//! which steps the address has; this walks them in order. Step k is launched as one run of its client on its route;
//! when it cannot start, is refused its credentials, fails to launch, has no such model for the account or is rate
//! limited (a spent Vibe budget and a spent Go allowance read as rate-limited), the run moves to step k+1. Inside a
//! step a refusal that names a short wait is waited out and the same step run again, as `retry_wait` decides. Any
//! other failure ends the walk: it is the model's failure, not the route's, and the next step would not change it.
//!
//! The model never changes between the steps of one address; a tier is the one chain whose steps name their own.
//! Every step, the state it ended in and the step that served are reported as `chain` in the result, and as events in
//! the log of each run the walk launched (`chain_report`), which `status` folds back into the same report.

use crate::chain::{plan_address, Conditions, Data, PlannedStep, Skip};
use crate::chain_config::{ChainConfig, Route};
use crate::config::CostClass;
use crate::chain_report::{plan_event, ChainReport};
use crate::config_parse::load_config;
use crate::error::GatewayError;
use crate::escalation::{is_cannot_start, AttemptLink};
use crate::escalation_run::AttemptError;
use crate::json::{self, Object, Value};
use crate::policy::resolve_declared_scope;
use crate::retry_wait::Waiter;
use crate::run::{read_run_input, RunInput};
use crate::run_command::{ChainLink, RunCommand, RunOptions, RunResult};
use crate::text::{dirname, join};
use std::collections::{BTreeMap, BTreeSet};

/// Whether `model` is an address the chain runner walks: `<pricing>/<model>`, `<harness>:<pricing>/<model>` for a
/// harness that is a filter, or a tier name.
pub fn is_chain_address(model: &str) -> bool {
    if model.starts_with("tier-") && !model.contains('/') {
        return true;
    }
    let Some((head, name)) = model.split_once('/') else {
        return false;
    };
    let pricing = match head.split_once(':') {
        Some((filter, pricing)) if crate::chain::FILTERS.contains(&filter) => pricing,
        Some(_) => return false,
        None => head,
    };
    !name.is_empty() && crate::chain_config::PRICINGS.contains(&pricing)
}

/// Whether a run's input names a chain: it names a model that is an address and no client.
pub fn names_a_chain(raw: &Value) -> bool {
    let Some(input) = raw.as_object() else {
        return false;
    };
    input.get("client").is_none() && matches!(input.get("model"), Some(Value::Str(model)) if is_chain_address(model))
}

/// The reason a refusal of one step is a reason to pass over that step, and not to refuse the whole run.
pub(crate) fn skip_reason(code: &str) -> Option<&'static str> {
    match code {
        "effort-refused" => Some("effort"),
        "policy-refused" | "provider-not-allowed" => Some("data-scope"),
        // A metered step the catalogue gives no price cannot be held to the caps, so it is not run.
        "cap-exceeded" | "no-estimate" => Some("cap"),
        "unknown-model" | "model-not-usable" => Some("not-served"),
        _ => None,
    }
}

/// The metered steps whose every account has a declared cap (`accounts` in the defaults): no price is needed to hold
/// such a step, since its accounts' monthly caps, enforced once per account in LiteLLM, bound it. A metered step with
/// an account that has no cap stays held to the estimate guard.
fn account_capped_steps(chains: &ChainConfig) -> BTreeSet<String> {
    let capped = |accounts: &[String]| accounts.iter().all(|account| chains.accounts.get(account).is_some_and(|found| found.cap.is_some()));
    chains.steps.iter().filter(|(_, step)| step.cost_class == CostClass::MeteredPersonal && capped(&step.accounts)).map(|(id, _)| id.clone()).collect()
}

/// The model string a step's client is launched with: OpenCode's `<provider>/<id>`, else what the route names
/// (`vibe/<id>` for the Vibe CLI, the Antigravity id for `agy`).
fn step_model(step: &PlannedStep) -> String {
    let route = step.route.as_deref().map(|route| route.split_once(':').map_or(route, |(_, rest)| rest));
    if step.client == "opencode" { step.launch_model.clone() } else { route.map(str::to_string) }.unwrap_or_default()
}

/// The secret holding the key of the account a step spends: a direct step's own. A proxy step's key is read by the
/// client it launches, and a direct step without one runs on its client's login.
fn account_key(chains: &ChainConfig, step: &str) -> Option<String> {
    let step = &chains.steps[step];
    step.key.clone().filter(|_| step.route == Route::Direct)
}

/// The check that a step's client can start now, without a model call: it is installed and not signed out. What the
/// ledger remembers of a client's recent failures is not asked: it is the client's, and a step is not.
pub(crate) fn start_check(runtime: &crate::ports::Runtime, input: &RunInput) -> Result<Option<String>, GatewayError> {
    let config = load_config(runtime)?;
    let Some((id, known)) = config.clients.get_key_value(&input.client) else { return Ok(None) };
    // A step on an account's own key asks the secret store for it: the client's own login is another account's.
    if let Some(key) = &input.account_key {
        if runtime.process.resolve(&known.binary).is_none() {
            return Ok(Some(format!("unavailable: {} is not on PATH", known.binary)));
        }
        return Ok(crate::sbx_launch::read_key(runtime.process.as_ref(), key).err().map(|error| format!("not-signed-in: {}: {}; agent-kit's setup asks for it", known.binary, error.message)));
    }
    let reading = crate::availability::read_clients(runtime, std::iter::once((id, known))).into_iter().next().expect("one reading for one client");
    let signed_out = reading.status.filter(|status| status.signed_in == crate::usage::SignedIn::No);
    Ok(if reading.installed { signed_out.map(|status| format!("not-signed-in: {}: {}", status.command, status.detail)) } else { Some(format!("unavailable: {} is not on PATH", known.binary)) })
}

/// A reason and its detail, from the text a refusal or start check gave.
pub(crate) fn split_reason(message: &str) -> (String, String) {
    match message.split_once(": ") {
        Some((reason @ ("unavailable" | "not-signed-in"), detail)) => (reason.to_string(), detail.to_string()),
        _ => ("unavailable".to_string(), message.to_string()),
    }
}

/// What a launch that ended in an error comes to for the walk.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Ended {
    /// The step is passed over, with its reason and detail, and the walk goes on.
    Skip(String, String),
    /// The step is refused for a reason that is not the step's: the walk ends here with a run already made.
    Stop(String, String),
    /// Nothing ran and the refusal is the whole run's: the run is refused with it.
    Refuse(String, String),
}

/// How the walk takes an attempt's error; `ran` says whether an earlier step already ran.
pub(crate) fn ended(error: AttemptError, ran: bool) -> Ended {
    let (code, message) = match error {
        AttemptError::CannotStart(message) => (String::new(), message),
        AttemptError::Refused(refused) => (refused.code, refused.message),
        AttemptError::Other(message) => ("unexpected".to_string(), message),
    };
    match (skip_reason(&code), code.is_empty(), ran) {
        (Some(reason), _, _) => Ended::Skip(reason.to_string(), message),
        (None, true, _) => {
            let (reason, detail) = split_reason(&message);
            Ended::Skip(reason, detail)
        }
        (None, false, true) => Ended::Stop(code, message),
        (None, false, false) => Ended::Refuse(code, message),
    }
}

pub struct ChainRunner<'a> {
    pub command: &'a RunCommand<'a>,
}

/// The events of the walk so far, which each launched run writes into its own log.
type History = Vec<(&'static str, Value)>;

fn event(kind: &'static str, index: usize, planned: &PlannedStep, extra: Vec<(&str, Value)>) -> (&'static str, Value) {
    let mut members = vec![("index", Value::count(index)), ("step", Value::str(&planned.step))];
    members.extend(extra);
    (kind, json::object(members))
}

fn report_of(history: &History) -> Option<ChainReport> {
    let events: Vec<(&str, &Object)> = history.iter().filter_map(|(kind, data)| data.as_object().map(|data: &Object| (*kind, data))).collect();
    ChainReport::fold(&events)
}

impl ChainRunner<'_> {
    /// Plans the address, walks its steps and reports the walk. The refusals that precede any launch (the address, the
    /// data policy, a chain with no step to try) are errors; once a step has run, the run's own result goes back with
    /// the chain beside it.
    pub fn run(&self, raw: &Value) -> Result<Value, GatewayError> {
        let runtime = self.command.runtime;
        let mut object = raw.as_object().cloned().unwrap_or_default();
        // The input reads like any run's, and its client is every step's own: the placeholder is never launched.
        object.set("client", Value::str("opencode"));
        let input = read_run_input(&Value::Obj(object))?;
        self.command.refuse_nested()?;
        let address = input.model.clone();
        let data = Data::of_scope(&resolve_declared_scope(runtime, input.repo.as_deref(), input.data_scope.as_deref())?);
        let config = load_config(runtime)?;
        let (capped, mut blocked) = (account_capped_steps(&config.chains), BTreeMap::new());
        let draws = crate::quota::draws(runtime, runtime.clock.now_ms());
        for id in &capped {
            // A step the account caps bound is passed over once the ledger shows every one of its accounts at its cap.
            if config.chains.steps[id].accounts.iter().all(|account| config.chains.accounts[account].cap.as_ref().is_some_and(|cap| crate::quota::cap_reached(&draws, account, cap, runtime.clock.now_ms()))) {
                blocked.insert(id.clone(), Skip::Cap);
            }
        }
        let conditions = Conditions { mode: Some(input.mode), effort: input.effort.clone(), data, blocked };
        let plan = plan_address(runtime, &address, &conditions)?;
        if plan.first_planned().is_none() {
            return Err(GatewayError::new("no-step", format!("{address} has no step that can run this: {}", plan.summary())));
        }
        let mut history: History = vec![("chain", plan_event(&plan))];
        let mut last: Option<RunResult> = None;
        let mut first_run: Option<String> = None;
        let mut moved: Option<(usize, String)> = None;
        let mut launches = 0;
        let check = |checked: &RunInput| start_check(runtime, checked);
        for (index, planned) in plan.steps.iter().enumerate().filter(|(_, step)| step.skip.is_none()) {
            if let Some((from, reason)) = moved.take() {
                let from_step = &plan.steps[from];
                history.push(event("fallback", index, planned, vec![("from", Value::str(&from_step.step)), ("to", Value::str(&planned.step)), ("reason", Value::str(&reason))]));
            }
            let model = step_model(planned);
            let family = config.chains.find_model(&planned.model).map(|found| found.family.clone());
            let step_input = RunInput { client: planned.client.clone(), model, provider: None, account_key: account_key(&config.chains, &planned.step), ..input.clone() };
            let chain = |before: History| ChainLink { before, index, step: planned.step.clone(), effort_passed: input.effort.clone(), account_capped: capped.contains(&planned.step) };
            let link = first_run.as_ref().map(|first| AttemptLink { attempt: launches + 1, attempt_of: Some(first.clone()) });
            let options = RunOptions { link, start_check: Some(&check), reservation: None, tag: None, fallback: None, retry: None, chain: Some(chain(history.clone())), family: family.clone(), shared: None, ladder: false };
            let mut run = match self.command.run_once(&step_input, &options) {
                Ok(run) => run,
                Err(error) => {
                    let (reason, detail, stop) = match ended(error, last.is_some()) { Ended::Skip(r, d) => (r, d, false), Ended::Stop(r, d) => (r, d, true), Ended::Refuse(c, m) => return Err(GatewayError::new(&c, m)) };
                    history.push(event("step.skip", index, planned, vec![("reason", Value::str(&reason)), ("detail", Value::str(&detail))]));
                    if stop { break }
                    moved = Some((index, reason));
                    continue;
                }
            };
            launches += 1;
            first_run.get_or_insert_with(|| run.run_id.clone());
            // A refusal that names a short wait is waited out, and the same step run again.
            let mut waiter: Option<Waiter> = None;
            while !run.ok {
                let said = [run.failure.as_ref().map_or("", |failure| failure.reason.as_str()), run.stderr_tail.as_deref().unwrap_or_default()];
                let Some(text) = crate::free_fallback::refusal_in(run.reason.as_deref(), &said) else { break };
                let waiter = waiter.get_or_insert_with(|| Waiter::new(config.settings.retry_wait.clone()));
                let Some(wait) = waiter.next(&run.run_id, &text, runtime.clock.now_ms()) else { break };
                runtime.clock.sleep_ms(wait.sleep_ms);
                let again = RunOptions {
                    link: Some(AttemptLink { attempt: launches + 1, attempt_of: first_run.clone() }),
                    start_check: Some(&check),
                    reservation: None,
                    tag: None,
                    fallback: None,
                    retry: Some(wait.report),
                    chain: Some(chain(history.clone())),
                    family: family.clone(),
                    shared: None,
                    ladder: false,
                };
                let Ok(retried) = self.command.run_once(&step_input, &again) else { break };
                launches += 1;
                run = retried;
            }
            history.push(chain(Vec::new()).outcome(&run));
            let ended = run.ok || !is_cannot_start(run.reason.as_deref());
            if !run.ok && !ended {
                moved = Some((index, run.reason.clone().unwrap_or("failed".to_string())));
            }
            last = Some(run);
            if ended {
                break;
            }
        }
        self.finish(&address, &input, history, last)
    }

    /// The result: the last run with the chain beside it, or `unavailable` when no step ran.
    fn finish(&self, address: &str, input: &RunInput, history: History, last: Option<RunResult>) -> Result<Value, GatewayError> {
        let report = report_of(&history).ok_or(GatewayError::new("unexpected", "the chain's plan event is missing"))?;
        let Some(mut run) = last else {
            return Ok(json::object(vec![
                ("chain", report.to_json()),
                ("message", Value::str(&format!("no step of {address} could start: {}", report.summary()))),
                ("model", Value::str(address)),
                ("status", Value::str("unavailable")),
                ("workflow", Value::str(&input.workflow)),
            ]));
        };
        if report.fell_through {
            run.summary = format!("{}\n{}", report.summary(), run.summary);
        }
        run.chain = Some(report.to_json());
        let path = join(&[&dirname(&run.output_path), "result.json"]);
        let text = format!("{}\n", json::pretty(&run.to_json()));
        self.command.runtime.files.write_text(&path, &text).map_err(GatewayError::from_fs)?;
        Ok(run.to_json())
    }
}
