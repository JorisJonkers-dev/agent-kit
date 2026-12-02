//! A delegation that does not come back clean. A failed result is retried once
//! on the same client model with the failure attached; a second failure climbs
//! to the next stronger permitted model that is no costlier; a client that
//! cannot start is swapped for another client model of the same cost class that
//! covers the tier. When nothing is left the last result goes back with
//! `escalation: "exhausted"`, or the delegation is `unavailable` when no client
//! model of its cost class can start. Each attempt is a run of its own.
//!
//! Batch delegations call `run` once each: it takes the single-run path as a
//! function, so it knows nothing of how a run is launched.

use crate::availability::client_availability;
use crate::config_parse::load_config;
use crate::error::GatewayError;
use crate::escalation::{
    attempt_input, bind_family, candidate_key, candidate_pool, climb_order, escalation_notice, fall_through_order, is_cannot_start, is_refusal,
    requested_candidate, retry_prompt, Alternative, AttemptLink, AttemptSummary, Launch, Candidate, EscalationEnd, EscalationReport, UnavailableResult,
    Unstartable, DEFAULT_MAX_ATTEMPTS,
};
use crate::free_fallback::{self, FallbackReport};
use crate::json::Value;
use crate::grant_guard::GrantGuard;
use crate::config::{CostClass, GatewayConfig};
use crate::litellm_catalogue::{is_free, read_catalogue, LiteLlmCatalogue};
use crate::models::family_of_model_id;
use crate::policy::{decide_policy, resolve_declared_scope, PolicySubject};
use crate::profiles::{explain, profile_models, verdicts, Blocked, ProfileModel};
use crate::ports::Runtime;
use crate::retry_wait::{RetryReport, Waiter};
use crate::run::RunInput;
use crate::text::{dirname, join, js_slice, js_trim};
use std::cell::RefCell;
use std::collections::BTreeSet;

/// How many free alternatives a failed free-only result names.
const MAX_ALTERNATIVES: usize = 10;

/// What the escalation needs to know of one finished run, whatever else its result carries.
pub trait AttemptedRun: Clone {
    /// Whether the run's status is `ok`.
    fn is_ok(&self) -> bool;
    fn run_id(&self) -> &str;
    fn client(&self) -> &str;
    fn model(&self) -> &str;
    fn family(&self) -> Option<&str>;
    fn summary(&self) -> Option<&str>;
    /// A run answered by another family opens its summary with the escalation; the run keeps the key's place.
    fn set_summary(&mut self, summary: String);
    fn reason(&self) -> Option<&str>;
    fn output_path(&self) -> &str;
    /// The output of the check a writing run ran, when it ran one.
    fn check_output_path(&self) -> Option<&str>;
    /// What a failed run said when no free copy of its model was available (the proxy's limiter refusal, a daily
    /// limit, every copy blocked); `None` for a run that failed any other way.
    fn free_refusal(&self) -> Option<String>;
    /// The route that served the run: what LiteLLM's headers said, or why the gateway could not see them.
    fn route(&self) -> Option<Value>;
}

/// The check that a client can start: the reason it cannot, or `None` when it can.
pub type StartCheck<'a> = &'a dyn Fn(&RunInput) -> Result<Option<String>, GatewayError>;

/// What one attempt is launched with: how it links to the first, and the check that its client can start.
#[derive(Default)]
pub struct AttemptOptions<'a> {
    /// Absent on the first attempt, which nothing links to.
    pub link: Option<AttemptLink>,
    /// Called once everything that can refuse the run has passed and before anything is launched; a reason says
    /// the client cannot start, and the attempt then ends with `AttemptError::CannotStart` instead of a run.
    pub start_check: Option<StartCheck<'a>>,
    /// Set on the attempt that is the free fallback of one that found no free copy; the attempt records it in its
    /// events and result.
    pub fallback: Option<FallbackReport>,
    /// Set on the attempt that runs again after a wait the proxy named; the attempt records it in its events and
    /// result.
    pub retry: Option<RetryReport>,
}

/// Why an attempt ended without a run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AttemptError {
    /// The attempt's client cannot start, so the delegation swaps the client rather than failing.
    CannotStart(String),
    /// The gateway refused the attempt.
    Refused(GatewayError),
    /// Anything else that went wrong, by its message.
    Other(String),
}

impl AttemptError {
    /// The error a delegation that cannot go on without its first run ends with.
    fn into_gateway(self) -> GatewayError {
        match self {
            AttemptError::Refused(error) => error,
            AttemptError::CannotStart(message) | AttemptError::Other(message) => GatewayError::new("unexpected", message),
        }
    }
}

impl From<GatewayError> for AttemptError {
    /// A refusal of the gateway; a platform failure (code `unexpected`) is whatever else went wrong, by its message.
    fn from(error: GatewayError) -> Self {
        if error.code == "unexpected" {
            AttemptError::Other(error.message)
        } else {
            AttemptError::Refused(error)
        }
    }
}

/// A delegation's last run, with what the escalation did to get there.
#[derive(Clone, Debug, PartialEq)]
pub struct Escalated<R> {
    pub run: R,
    pub report: EscalationReport,
}

/// How a delegation ended.
#[derive(Clone, Debug, PartialEq)]
pub enum Delegation<R> {
    Run(Escalated<R>),
    Unavailable(UnavailableResult),
}

/// Where the delegation's catalogue stands: the model asked for and every model it may move to.
struct Plan {
    summary_max: f64,
    /// Set when the request is free-only and the caller did not say `"escalate": true`: the pool then holds free
    /// client models only, so nothing in the walk can reach a client that bills.
    free_only: bool,
    requested: Candidate,
    pool: Vec<Candidate>,
}

/// What a client that cannot start leads to: another client model to try, or the end of the delegation.
enum Step<R> {
    Swap(Candidate),
    End(Delegation<R>),
}

/// The free fallback's candidate, when its model does not accept the run's effort: why it was passed over.
fn effort_skip(runtime: &Runtime, fallen: &RunInput) -> Option<Unstartable> {
    let why = crate::effort::refusal(runtime, &fallen.client, &fallen.model, fallen.effort.as_deref()?)?;
    Some(Unstartable { client: fallen.client.clone(), model: fallen.model.clone(), reason: format!("{}: {why}", crate::effort::REFUSED) })
}

fn launch_of(kind: &'static str, run: &impl AttemptedRun) -> Launch {
    Launch { kind, run_id: run.run_id().to_string(), client: run.client().to_string(), model: run.model().to_string(), ok: run.is_ok(), reason: run.reason().map(str::to_string), route: run.route() }
}

fn summary_of(run: &impl AttemptedRun, launches: Vec<Launch>) -> AttemptSummary {
    // The attempt names a route only when the gateway saw one; a launch that was not watched still lists why in `launches`.
    let seen = launches.last().and_then(|launch| launch.route.clone()).filter(|route| matches!(route.as_object().and_then(|object| object.get("capture")).and_then(Value::as_str), Some("recorded" | "no-litellm-headers")));
    AttemptSummary {
        route: seen,
        launches,
        run_id: run.run_id().to_string(),
        client: run.client().to_string(),
        model: run.model().to_string(),
        ok: run.is_ok(),
        reason: run.reason().map(str::to_string),
    }
}

pub struct EscalatedRun<'a> {
    pub runtime: &'a Runtime,
}

/// The state of one delegation as it walks through its attempts.
struct Walk<'a> {
    escalated: &'a EscalatedRun<'a>,
    input: &'a RunInput,
    plan: Option<Plan>,
    attempts: Vec<AttemptSummary>,
    skipped: Vec<Unstartable>,
    dead: BTreeSet<String>,
    /// The model the next swap is measured from: the one the slot wanted, or the one that failed twice when climbing.
    from: Option<Candidate>,
    climbing: bool,
    /// What the free fallback was passed over for, which the report lists among the skipped.
    passed: &'a RefCell<Vec<Unstartable>>,
}

impl<'a> EscalatedRun<'a> {
    /// Runs the delegation: `attempt` is the single-run path, called once per attempt. It is a trait object so
    /// the loop is compiled once per kind of run, whatever closure launches it.
    pub fn run<R: AttemptedRun>(
        &self,
        input: &RunInput,
        launch: &mut dyn FnMut(&RunInput, &AttemptOptions) -> Result<R, AttemptError>,
    ) -> Result<Delegation<R>, GatewayError> {
        // An attempt that finds no free copy of its free model is answered by OpenCode's own free copy of it,
        // once, whatever the escalation does: the fallback stays in the free cost class.
        let mut fell_back = false;
        // Every launch of the attempt in progress: a retry or the fallback is a run of its own, with its own route.
        let launched: RefCell<Vec<Launch>> = RefCell::new(Vec::new());
        // The free fallback is a candidate too: when it would take the run to a model that does not accept its
        // effort, it is passed over and the result says so.
        let passed: RefCell<Vec<Unstartable>> = RefCell::new(Vec::new());
        let mut attempt = |next: &RunInput, options: &AttemptOptions| -> Result<R, AttemptError> {
            launched.borrow_mut().clear();
            let mut run = launch(next, options)?;
            launched.borrow_mut().push(launch_of("first", &run));
            // A refusal that names a short wait is waited out and the same model run again, a bounded number of
            // times; a wait that does not fit the cap is left to the fallback below.
            let mut waiter: Option<Waiter> = None;
            while !run.is_ok() {
                let Some(text) = run.free_refusal() else { break };
                let waiter = waiter.get_or_insert_with(|| Waiter::new(load_config(self.runtime).map(|config| config.settings.retry_wait).unwrap_or_default()));
                let Some(wait) = waiter.next(run.run_id(), &text, self.runtime.clock.now_ms()) else { break };
                self.runtime.clock.sleep_ms(wait.sleep_ms);
                let again = AttemptOptions { link: options.link.clone(), start_check: options.start_check, fallback: None, retry: Some(wait.report) };
                match launch(next, &again) {
                    Ok(retried) => {
                        launched.borrow_mut().push(launch_of("retry", &retried));
                        run = retried;
                    }
                    Err(_) => break,
                }
            }
            let refusal = if fell_back || run.is_ok() { None } else { run.free_refusal() };
            let Some((fallen, report)) = refusal.and_then(|text| free_fallback::plan(self.runtime, next, run.run_id(), &text).ok().flatten()) else {
                return Ok(run);
            };
            if let Some(skip) = effort_skip(self.runtime, &fallen) {
                let mut listed = passed.borrow_mut();
                listed.push(skip);
                // A later attempt that fails the same way passes over the same fallback; it is listed once.
                listed.dedup();
                return Ok(run);
            }
            fell_back = true;
            match launch(&fallen, &AttemptOptions { link: options.link.clone(), start_check: options.start_check, fallback: Some(report), retry: None }) {
                Ok(fallback) => {
                    launched.borrow_mut().push(launch_of("fallback", &fallback));
                    Ok(fallback)
                }
                Err(_) => Ok(run),
            }
        };
        if input.escalate == Some(false) || input.free_only == Some(true) {
            let only = attempt(input, &AttemptOptions::default()).map_err(AttemptError::into_gateway)?;
            let attempts = vec![summary_of(&only, launched.take())];
            return Ok(Delegation::Run(Escalated { run: only, report: EscalationReport { attempts, skipped: passed.take(), ..EscalationReport::default() } }));
        }
        let max_attempts = input.max_attempts.unwrap_or(DEFAULT_MAX_ATTEMPTS);
        let start_check = |checked: &RunInput| self.start_check(checked);
        let mut walk = Walk {
            escalated: self,
            input,
            plan: None,
            attempts: Vec::new(),
            skipped: Vec::new(),
            dead: BTreeSet::new(),
            from: None,
            climbing: false,
            passed: &passed,
        };
        // The model to launch next; `None` is the model the caller asked for, launched as the caller sent it.
        let mut current: Option<Candidate> = None;
        let mut failures = 0;
        // The attempts that count toward `max_attempts`: a run whose client could not start does not.
        let mut counted = 0.0;
        let mut prompt = input.prompt.clone();
        let mut last: Option<R> = None;
        // The last attempt that really ran: a run with an output path and a cost, which a later attempt that cannot start never replaces.
        let mut real: Option<R> = None;
        loop {
            if let Some(run) = &last {
                if counted >= max_attempts {
                    return walk.done(run.clone(), Some(EscalationEnd::Exhausted), None);
                }
            }
            let link = walk.attempts.first().map(|first| AttemptLink { attempt: walk.attempts.len() + 1, attempt_of: Some(first.run_id.clone()) });
            let next = match &current {
                None => input.clone(),
                Some(candidate) => attempt_input(input, candidate, &prompt),
            };
            let run = match attempt(&next, &AttemptOptions { link, start_check: Some(&start_check), fallback: None, retry: None }) {
                Ok(run) => run,
                Err(AttemptError::CannotStart(message)) => {
                    match walk.cannot_start(&current, &real, &message)? {
                        Step::Swap(swapped) => current = Some(swapped),
                        Step::End(ended) => return Ok(ended),
                    }
                    continue;
                }
                Err(error) => {
                    let Some(run) = &last else {
                        return Err(error.into_gateway());
                    };
                    let stopped = match error {
                        AttemptError::Refused(refused) => format!("{}: {}", refused.code, refused.message),
                        AttemptError::Other(message) | AttemptError::CannotStart(message) => message,
                    };
                    return walk.done(run.clone(), Some(EscalationEnd::Stopped), Some(stopped));
                }
            };
            walk.attempts.push(summary_of(&run, launched.take()));
            last = Some(run.clone());
            if run.is_ok() {
                return walk.done(run, None, None);
            }
            if is_cannot_start(run.reason()) {
                let reason = run.reason().unwrap_or("launch-failed").to_string();
                match walk.cannot_start(&current, &real, &reason)? {
                    Step::Swap(swapped) => current = Some(swapped),
                    Step::End(ended) => return Ok(ended),
                }
                continue;
            }
            real = Some(run.clone());
            counted += 1.0;
            if is_refusal(run.reason()) {
                return walk.done(run, None, None);
            }
            failures += 1;
            let again = match &current {
                Some(candidate) => candidate.clone(),
                None => walk.planned()?.requested.clone(),
            };
            walk.from = Some(again.clone());
            current = Some(again);
            walk.climbing = false;
            prompt = retry_prompt(&input.prompt, run.reason().unwrap_or("failed"), &self.failure_detail(&run));
            if failures == 1 {
                continue;
            }
            walk.climbing = true;
            let Some(stronger) = walk.replacement()? else {
                return walk.done(run, Some(EscalationEnd::Exhausted), None);
            };
            current = Some(stronger);
            failures = 0;
        }
    }

    /// The catalogue the delegation may move through: the model asked for, and every permitted model it may be
    /// moved to. A metered-employer model is in that pool only while a live grant covers the workflow, so a client
    /// that cannot start is swapped for one of them only when the owner allowed it.
    fn plan(&self, input: &RunInput) -> Result<Plan, GatewayError> {
        let config = load_config(self.runtime)?;
        let entry = config.models.iter().find(|candidate| candidate.client == input.client && candidate.model == input.model);
        let family = entry
            .map(|entry| entry.family.clone())
            .or_else(|| family_of_model_id(&input.model).map(str::to_string))
            .unwrap_or_default();
        let mut requested = requested_candidate(&config, input, entry, &family);
        let scope = resolve_declared_scope(self.runtime, input.repo.as_deref(), input.data_scope.as_deref())?;
        let granted = (GrantGuard { runtime: self.runtime }).live_clients(&input.workflow, self.runtime.clock.now_ms())?;
        let subjects: Vec<PolicySubject> = config
            .models
            .iter()
            .map(|model| PolicySubject { client: model.client.clone(), model: model.model.clone(), family: model.family.clone() })
            .collect();
        let decision = decide_policy(&config, &scope, &subjects);
        let everyone = candidate_pool(&config, input, &decision.permissions, &granted);
        // A delegation held to a profile never moves outside it: the climb and the fall-through stay among its models.
        let everyone = match &input.profile {
            None => everyone,
            Some(profile) => {
                let allowed = profile_models(&config, &decision, profile, input.narrow.as_ref(), &crate::commands::ledger_standing(self.runtime))?.models;
                everyone.into_iter().filter(|candidate| allowed.iter().any(|model| model.client == candidate.client && model.model == candidate.model)).collect()
            }
        };
        let mut pool = bind_family(input, &requested, everyone);
        // A free-only request moves among free client models on its own; only an explicit `"escalate": true` lets
        // it reach one that bills. Free is what the cost data says (the class,         // price), never a list of names, and a model nothing says is free is not.
        let catalogue = read_catalogue(self.runtime).catalogue;
        let free_only = input.escalate != Some(true)
            && (crate::run::is_free_only(&input.client, &input.model) || self.is_free_model(&config, catalogue.as_ref(), &requested));
        if free_only {
            pool.retain(|candidate| self.is_free_model(&config, catalogue.as_ref(), candidate));
            for candidate in pool.iter_mut().chain(std::iter::once(&mut requested)) {
                candidate.cost_class = CostClass::Free;
            }
        }
        Ok(Plan { pool, requested, free_only, summary_max: config.settings.summary_max_chars })
    }

    /// Whether a client model costs nothing: its cost class says so, or the catalogue does.
    fn is_free_model(&self, config: &GatewayConfig, catalogue: Option<&LiteLlmCatalogue>, candidate: &Candidate) -> bool {
        candidate.cost_class == CostClass::Free || is_free(config, catalogue, &candidate.client, &candidate.model)
    }

    /// Why a client cannot start, or `None` when it can: what `usage` reports as its availability.
    fn start_check(&self, input: &RunInput) -> Result<Option<String>, GatewayError> {
        let config = load_config(self.runtime)?;
        Ok(match client_availability(self.runtime, &config, &input.client)? {
            Some(availability) if availability.status != "available" => Some(format!("{}: {}", availability.status, availability.reason)),
            _ => None,
        })
    }

    /// What a failed attempt tells the next one: the check's output for a writing run whose check failed, else
    /// what the client printed on stderr, else its output. Whatever cannot be read says nothing.
    fn failure_detail(&self, run: &impl AttemptedRun) -> String {
        let check = if run.reason().is_some_and(|reason| reason.starts_with("check-")) { run.check_output_path() } else { None };
        let stderr = join(&[dirname(run.output_path()), "stderr.txt"]);
        for path in [check, Some(stderr.as_str()), Some(run.output_path())].into_iter().flatten() {
            // A missing stderr file is a client that printed none.
            let text = self.runtime.files.read_text(path).unwrap_or_default();
            if !js_trim(&text).is_empty() {
                return text;
            }
        }
        String::new()
    }
}

impl Walk<'_> {
    /// The catalogue, read once the delegation needs it.
    fn planned(&mut self) -> Result<&Plan, GatewayError> {
        if self.plan.is_none() {
            self.plan = Some(self.escalated.plan(self.input)?);
        }
        Ok(self.plan.as_ref().expect("the plan was just read"))
    }

    /// A delegation's last run, with what the escalation did to get there. A run that was moved to another client
    /// model opens its summary with the escalation: both models and the cause. A failed free-only run says why it
    /// did not move to a client that bills and which free client models it could still be retried on.
    fn done<R: AttemptedRun>(&mut self, mut run: R, escalation: Option<EscalationEnd>, mut stopped_reason: Option<String>) -> Result<Delegation<R>, GatewayError> {
        let mut alternatives = Vec::new();
        // Only a delegation that really moved says so: it had an attempt before this one, or passed a client model over.
        let moved = self.attempts.len() > 1 || !self.skipped.is_empty();
        if !run.is_ok() || moved {
            let (requested, summary_max, free_only) = {
                let plan = self.planned()?;
                (plan.requested.clone(), plan.summary_max, plan.free_only)
            };
            let summary = run.summary().map(str::to_string);
            // An answer of another family than the one asked for, after the delegation really moved.
            if let (true, Some(family), Some(summary)) = (run.is_ok(), run.family().map(str::to_string), summary) {
                if family != requested.family && (run.client(), run.model()) != (requested.client.as_str(), requested.model.as_str()) {
                    let cause = self
                        .skipped
                        .iter()
                        .find(|who| who.client == requested.client && who.model == requested.model)
                        .map(|who| who.reason.clone())
                        .or_else(|| self.attempts.first().and_then(|first| first.reason.clone()))
                        .unwrap_or_else(|| "failed".to_string());
                    let notice = escalation_notice((&requested.client, &requested.model), &cause, (run.client(), run.model()));
                    run.set_summary(js_slice(&format!("{notice}\n{summary}"), 0.0, Some(summary_max)));
                }
            }
            if free_only && !run.is_ok() {
                let tried: BTreeSet<String> = self.attempts.iter().map(|attempt| candidate_key(&attempt.client, &attempt.model)).collect();
                let dead = self.dead.clone();
                alternatives = self
                    .planned()?
                    .pool
                    .iter()
                    .filter(|candidate| {
                        let key = candidate_key(&candidate.client, &candidate.model);
                        !tried.contains(&key) && !dead.contains(&key)
                    })
                    .take(MAX_ALTERNATIVES)
                    .map(|candidate| Alternative { client: candidate.client.clone(), model: candidate.model.clone() })
                    .collect();
                stopped_reason.get_or_insert_with(|| {
                    format!(
                        "a free-only request stays on free client models: it failed ({}) and does not move to a client that bills unless the input says \"escalate\": true; retry on one of the alternatives",
                        run.reason().unwrap_or("failed")
                    )
                });
            }
        }
        let skipped = self.skipped.iter().cloned().chain(self.passed.borrow().iter().cloned()).collect();
        let report = EscalationReport { attempts: self.attempts.clone(), escalation, skipped, stopped_reason, alternatives };
        Ok(Delegation::Run(Escalated { run, report }))
    }

    /// The delegation that no permitted client model of its cost class can start.
    fn unavailable<R>(&mut self) -> Result<Delegation<R>, GatewayError> {
        let requested = self.planned()?.requested.clone();
        let from = self.from.clone().unwrap_or(requested);
        let binding = if self.input.family_binding == Some(false) {
            String::new()
        } else {
            format!("; the family {} is binding, so no other family answers", from.family)
        };
        let reasons: Vec<Unstartable> = self.skipped.iter().cloned().chain(self.passed.borrow().iter().cloned()).collect();
        let headline = format!(
            "{}:{} cannot start, and no other permitted {} client model covers its tier; the gateway never moves into a costlier cost class by itself{binding}",
            from.client,
            from.model,
            from.cost_class.as_str()
        );
        let message = match self.profile_account(&reasons)? {
            Some(account) => format!("{headline}. {account}"),
            None => headline,
        };
        Ok(Delegation::Unavailable(UnavailableResult {
            attempts: self.attempts.clone(),
            client: self.input.client.clone(),
            message,
            model: self.input.model.clone(),
            reasons,
            workflow: self.input.workflow.clone(),
        }))
    }

    /// For a delegation held to a profile: each of the profile's models with why it did not run (the data policy, the
    /// request's narrowing or family, a refusal its own answer gave, a provider that refused it) and which would be allowed.
    fn profile_account(&mut self, reasons: &[Unstartable]) -> Result<Option<String>, GatewayError> {
        let config = load_config(self.escalated.runtime)?;
        // The run was planned against its profile, so a profile that is named is one the configuration holds.
        let Some((name, profile)) = self.input.profile.as_ref().and_then(|name| config.profiles.get(name).map(|profile| (name.clone(), profile))) else {
            return Ok(None);
        };
        let pool: Vec<ProfileModel> = self
            .planned()?
            .pool
            .iter()
            .map(|candidate| ProfileModel { client: candidate.client.clone(), model: candidate.model.clone(), family: candidate.family.clone(), tier: candidate.tier, cost_class: candidate.cost_class })
            .collect();
        // The ledger knows which models a provider refused; the rest of the walk's reasons are plain unavailability,
        // or the effort the model does not take.
        let mut standing = crate::commands::ledger_standing(self.escalated.runtime);
        for reason in reasons {
            let key = candidate_key(&reason.client, &reason.model);
            let kind = if reason.reason.starts_with(crate::effort::REFUSED) { "effort" } else { "unavailable" };
            standing.blocked.entry(key).or_insert(Blocked { kind, reason: reason.reason.clone() });
        }
        let each = verdicts(profile, &pool, "the data policy, the free-only rule or the family binding left it out", self.input.narrow.as_ref(), None, &standing);
        Ok(Some(explain(&format!("Profile {name}'s models"), &each)))
    }

    fn pass_over(&mut self, client: &str, model: &str, reason: &str) {
        self.dead.insert(candidate_key(client, model));
        self.skipped.push(Unstartable { client: client.to_string(), model: model.to_string(), reason: reason.to_string() });
    }

    /// The next client model the delegation may move to: a climb moves to a stronger one, any other swap to one
    /// that covers the tier, and neither to one that already could not start.
    fn replacement(&mut self) -> Result<Option<Candidate>, GatewayError> {
        let climbing = self.climbing;
        let from = self.from.clone();
        let plan = self.planned()?;
        let from = from.as_ref().unwrap_or(&plan.requested);
        let order = if climbing { climb_order(from, &plan.pool) } else { fall_through_order(from, &plan.pool) };
        for candidate in order {
            if self.dead.contains(&candidate_key(&candidate.client, &candidate.model)) {
                continue;
            }
            // A candidate that does not accept the run's effort is passed over, and the result says why: the
            // effort is never dropped or changed to fit it.
            let refused = self.input.effort.as_deref().and_then(|effort| crate::effort::refusal(self.escalated.runtime, &candidate.client, &candidate.model, effort));
            match refused {
                Some(why) => self.pass_over(&candidate.client, &candidate.model, &format!("{}: {why}", crate::effort::REFUSED)),
                None => return Ok(Some(candidate)),
            }
        }
        Ok(None)
    }

    /// The client of the attempt that just ran cannot start: pass it over, and swap it for another client model,
    /// or end the delegation when none can stand in for it.
    fn cannot_start<R: AttemptedRun>(&mut self, current: &Option<Candidate>, real: &Option<R>, reason: &str) -> Result<Step<R>, GatewayError> {
        match current {
            Some(candidate) => self.pass_over(&candidate.client, &candidate.model, reason),
            None => self.pass_over(&self.input.client, &self.input.model, reason),
        }
        if let Some(swapped) = self.replacement()? {
            return Ok(Step::Swap(swapped));
        }
        let Some(real) = real else {
            return Ok(Step::End(self.unavailable()?));
        };
        let ended = if self.climbing {
            self.done(real.clone(), Some(EscalationEnd::Exhausted), None)?
        } else {
            self.done(real.clone(), Some(EscalationEnd::Stopped), Some(reason.to_string()))?
        };
        Ok(Step::End(ended))
    }
}
