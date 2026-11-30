//! The report of a chain run (docs/model-gateway/routes.md section 5): every step of the chain in order, the state each
//! ended in, which one served and whether the run fell through. It is built by folding the chain's run events, so the
//! result of `run` and the answer of `status` read the same events and cannot disagree.
//!
//! The events are `chain` (the plan, first), `step.start`, `step.skip` (a step found at run time to be unusable),
//! `step.fail`, `fallback` (from, to, reason) and `step.served`. `retry` is the run's own event and does not change the
//! report. A step is `served`, `failed`, `skipped` or `not-reached`; one that is being launched is `running`.

use crate::chain::{ChainPlan, PlannedStep};
use crate::json::{object, Object, Value};

/// The events that carry the chain, which a run's log writes and `status` folds.
pub const CHAIN_EVENTS: [&str; 5] = ["chain", "step.start", "step.skip", "step.fail", "step.served"];

/// One step of the report.
#[derive(Clone, Debug, PartialEq)]
pub struct ReportStep {
    pub step: String,
    pub client: String,
    pub route: Option<String>,
    /// The account behind the step when it has exactly one; a step with several says none, as the proxy picks among them.
    pub account: Option<String>,
    pub cost_class: String,
    /// The model of the step; only a tier's steps name their own.
    pub model: Option<String>,
    pub state: String,
    pub reason: Option<String>,
    pub detail: Option<String>,
    pub run_id: Option<String>,
    pub effort_passed: Option<String>,
    pub effort_unverified: bool,
}

impl ReportStep {
    fn planned(step: &PlannedStep, tier: bool) -> ReportStep {
        ReportStep {
            step: step.step.clone(),
            client: step.client.clone(),
            route: step.route.clone(),
            account: (step.accounts.len() == 1).then(|| step.accounts[0].clone()),
            cost_class: step.cost_class.to_string(),
            model: tier.then(|| step.model.clone()),
            state: if step.skip.is_some() { "skipped" } else { "not-reached" }.to_string(),
            reason: step.skip.map(|skip| skip.as_str().to_string()),
            detail: step.detail.clone(),
            run_id: None,
            effort_passed: None,
            effort_unverified: step.effort_unverified,
        }
    }

    fn to_json(&self) -> Value {
        let text = |value: &Option<String>| value.as_deref().map(Value::str);
        let mut members = vec![("step", Value::str(&self.step)), ("client", Value::str(&self.client))];
        let optional = [
            ("model", text(&self.model)),
            ("route", text(&self.route)),
            ("account", text(&self.account)),
            ("cost_class", Some(Value::str(&self.cost_class))),
            ("state", Some(Value::str(&self.state))),
            ("reason", text(&self.reason)),
            ("detail", text(&self.detail)),
            ("run_id", text(&self.run_id)),
            ("effort_passed", text(&self.effort_passed)),
            ("effort_unverified", self.effort_unverified.then_some(Value::Bool(true))),
        ];
        members.extend(optional.into_iter().filter_map(|(key, value)| value.map(|value| (key, value))));
        object(members)
    }

    fn from_json(raw: &Value) -> Option<ReportStep> {
        let object = raw.as_object()?;
        let text = |key: &str| object.get(key).and_then(Value::as_str).map(str::to_string);
        Some(ReportStep {
            step: text("step")?,
            client: text("client")?,
            route: text("route"),
            account: text("account"),
            cost_class: text("cost_class").unwrap_or_default(),
            model: text("model"),
            state: text("state").unwrap_or_else(|| "not-reached".to_string()),
            reason: text("reason"),
            detail: text("detail"),
            run_id: text("run_id"),
            effort_passed: text("effort_passed"),
            effort_unverified: matches!(object.get("effort_unverified"), Some(Value::Bool(true))),
        })
    }
}

/// A chain run as its events say it stands.
#[derive(Clone, Debug, PartialEq)]
pub struct ChainReport {
    pub address: String,
    pub model: Option<String>,
    pub mode: Option<String>,
    pub effort: Option<String>,
    pub steps: Vec<ReportStep>,
    pub served: Option<usize>,
    pub fell_through: bool,
}

/// The `chain` event's data for a plan: the report with nothing launched yet.
pub fn plan_event(plan: &ChainPlan) -> Value {
    let tier = plan.tier.is_some();
    ChainReport {
        address: plan.address.clone(),
        model: plan.model.clone(),
        mode: plan.conditions.mode.map(|mode| mode.as_str().to_string()),
        effort: plan.conditions.effort.clone(),
        steps: plan.steps.iter().map(|step| ReportStep::planned(step, tier)).collect(),
        served: None,
        fell_through: false,
    }
    .to_json()
}

impl ChainReport {
    /// The report the events say, or `None` when none of them is the `chain` plan.
    pub fn fold<'a>(events: impl IntoIterator<Item = (&'a str, &'a Object)>) -> Option<ChainReport> {
        let mut report: Option<ChainReport> = None;
        for (kind, data) in events {
            match (kind, report.as_mut()) {
                ("chain", _) => report = ChainReport::from_event(data),
                (_, Some(report)) => report.apply(kind, data),
                _ => {}
            }
        }
        report
    }

    fn from_event(data: &Object) -> Option<ChainReport> {
        let text = |key: &str| data.get(key).and_then(Value::as_str).map(str::to_string);
        let Some(Value::Arr(steps)) = data.get("steps") else {
            return None;
        };
        Some(ChainReport {
            address: text("address")?,
            model: text("model"),
            mode: text("mode"),
            effort: text("effort"),
            steps: steps.iter().filter_map(ReportStep::from_json).collect(),
            served: None,
            fell_through: false,
        })
    }

    /// Takes one more event of the chain into the report.
    pub fn apply(&mut self, kind: &str, data: &Object) {
        let text = |key: &str| data.get(key).and_then(Value::as_str).map(str::to_string);
        if kind == "fallback" {
            // The free fallback of a run on a client alone writes a `fallback` event too, with no `from`.
            self.fell_through |= data.get("from").is_some();
            return;
        }
        let Some(Value::Num(index)) = data.get("index") else {
            return;
        };
        let at = *index as usize;
        if at >= self.steps.len() {
            return;
        }
        let step = &mut self.steps[at];
        match kind {
            "step.start" => {
                step.state = "running".to_string();
                step.run_id = text("run_id");
            }
            "step.skip" => {
                step.state = "skipped".to_string();
                step.reason = text("reason");
                step.detail = text("detail");
            }
            "step.fail" => {
                step.state = "failed".to_string();
                step.reason = text("reason");
                step.detail = text("detail");
                step.run_id = text("run_id").or_else(|| step.run_id.take());
            }
            "step.served" => {
                step.state = "served".to_string();
                step.reason = None;
                step.detail = None;
                step.run_id = text("run_id").or_else(|| step.run_id.take());
                step.effort_passed = text("effort_passed");
                self.served = Some(at);
            }
            _ => {}
        }
    }

    pub fn to_json(&self) -> Value {
        let text = |value: &Option<String>| value.as_deref().map_or(Value::Null, Value::str);
        let mut members = vec![
            ("address", Value::str(&self.address)),
            ("model", text(&self.model)),
            ("mode", text(&self.mode)),
            ("effort", text(&self.effort)),
            ("steps", Value::Arr(self.steps.iter().map(ReportStep::to_json).collect())),
        ];
        let served = self.served.map(|at| &self.steps[at]).map_or(Value::Null, |step| {
            let mut served = vec![("step", Value::str(&step.step)), ("client", Value::str(&step.client))];
            served.extend(step.account.as_deref().map(|account| ("account", Value::str(account))));
            served.push(("cost_class", Value::str(&step.cost_class)));
            object(served)
        });
        members.push(("served", served));
        members.push(("fell_through", Value::Bool(self.fell_through)));
        members.push(("summary", Value::str(&self.summary())));
        object(members)
    }

    /// `paid/deepseek-flash: vibe-plan (rate-limited) → go served`: the steps that were tried or refused, not those the
    /// model never had, and not those the run never reached.
    pub fn summary(&self) -> String {
        let parts: Vec<String> = self
            .steps
            .iter()
            .filter_map(|step| match (step.state.as_str(), step.reason.as_deref()) {
                ("served", _) => Some(format!("{} served", step.step)),
                ("running", _) => Some(format!("{} running", step.step)),
                ("failed" | "skipped", Some("not-served")) => None,
                ("failed" | "skipped", Some(reason)) => Some(format!("{} ({reason})", step.step)),
                _ => None,
            })
            .collect();
        let running = self.steps.iter().any(|step| step.state == "running");
        let ended = if self.served.is_some() || running || parts.is_empty() { "" } else { " (none served)" };
        format!("{}: {}{ended}", self.address, if parts.is_empty() { "no step ran".to_string() } else { parts.join(" → ") })
    }
}
