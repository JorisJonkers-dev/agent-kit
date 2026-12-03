//! The escalation ladder of a writing run (#1067): one gated attempt per model, cheapest first. An attempt is a run
//! of one model whose gates are the staged check and its repair rounds (`RunCommand::gated_attempt`); only when it
//! fails them does the run move up to the next model, on the same worktree, which is told the task, the errors and
//! the diff so far. Non-Claude models come first and Claude last (its allowed usage is the more limited): Haiku,
//! then Sonnet, then Opus. The ladder is off unless the run's `escalate` is an object
//! (`{ladder, start_at, stop_at, account, tier}`); `escalate` as a flag is the retry, the climb and the swap of
//! `escalation.rs`, which are not the ladder.
//!
//! This module holds the steps, their reading and their order, the start point, and the report; the loop is
//! `RunCommand::run_ladder`. Policy, the data policy and the caps are checked for every step before anything is
//! launched (`RunCommand::check`): a step that is refused is reported and skipped with its reason. A Claude step
//! must name the account it bills, `claude` or `claude-personal`; the gateway never picks one.

use crate::config::Tier;
use crate::config_parse::load_config;
use crate::error::GatewayError;
use crate::json::{self, Object, Value};
use crate::repair::{self, Brief};
use crate::run::{read_run_input, RunMode, RunTokens, RUN_CLIENTS};
use crate::run_command::{RunCommand, RunOptions, SharedWork};
use crate::escalation_run::AttemptError;
use crate::write_run::writing;

/// The accounts a Claude step bills.
pub const CLAUDE_ACCOUNTS: [&str; 2] = ["claude", "claude-personal"];

/// One step as it is written: the client that runs it (none for a Claude step that names no account) and the model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StepSpec {
    pub client: Option<String>,
    pub model: String,
}

impl StepSpec {
    /// Whether the step bills a Claude account: it runs on `claude` or `claude-personal`, or it names a Claude model and no client.
    pub fn is_claude(&self) -> bool {
        match &self.client {
            Some(client) => CLAUDE_ACCOUNTS.contains(&client.as_str()),
            None => self.model.starts_with("claude-"),
        }
    }

    pub fn address(&self) -> String {
        match &self.client {
            Some(client) => format!("{client}:{}", self.model),
            None => self.model.clone(),
        }
    }
}

/// The ladder's steps in `settings.ladder`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LadderSettings {
    pub steps: Vec<StepSpec>,
}

impl Default for LadderSettings {
    /// Non-Claude cheap, non-Claude hard, then Claude Haiku, Sonnet and Opus. The Claude steps name no account.
    fn default() -> Self {
        let step = |client: Option<&str>, model: &str| StepSpec { client: client.map(str::to_string), model: model.to_string() };
        LadderSettings {
            steps: vec![
                step(Some("vibe"), "zai-glm-5-3-flash"),
                step(Some("vibe"), "deepseek-v4-1-flash-1017"),
                step(Some("vibe"), "glm-5-3"),
                step(Some("vibe"), "mistral-large-latest"),
                step(None, "claude-haiku-5-5"),
                step(None, "claude-sonnet-5-5"),
                step(None, "claude-opus-5-5"),
            ],
        }
    }
}

/// One step: `"<client>:<model>"`, a bare Claude model (no account yet), or `{"client","model"}`.
fn read_step(value: &Value, code: &str, place: &str) -> Result<StepSpec, GatewayError> {
    let invalid = |why: &str| GatewayError::new(code, format!("{place}: {why}: a step is \"<client>:<model>\", a Claude model with no account, or {{\"client\", \"model\"}}"));
    match value {
        Value::Str(text) => {
            if let Some((client, model)) = text.split_once(':') {
                if (RUN_CLIENTS.contains(&client) || CLAUDE_ACCOUNTS.contains(&client)) && !model.is_empty() {
                    return Ok(StepSpec { client: Some(client.to_string()), model: model.to_string() });
                }
            }
            if text.starts_with("claude-") {
                return Ok(StepSpec { client: None, model: text.clone() });
            }
            Err(invalid(&format!("{text:?} names no client")))
        }
        Value::Obj(object) => {
            if object.entries().into_iter().any(|(key, _)| key != "client" && key != "model") {
                return Err(invalid("a step has only client and model"));
            }
            let Some(Value::Str(model)) = object.get("model").filter(|model| model.as_str() != Some("")) else { return Err(invalid("a step names its model")) };
            let client = match object.get("client") {
                None => None,
                Some(Value::Str(client)) if RUN_CLIENTS.contains(&client.as_str()) || CLAUDE_ACCOUNTS.contains(&client.as_str()) => Some(client.clone()),
                Some(_) => return Err(invalid("the client is not one a run can launch")),
            };
            let step = StepSpec { client, model: model.clone() };
            if step.client.is_none() && !step.is_claude() {
                return Err(invalid(&format!("{model:?} names no client")));
            }
            Ok(step)
        }
        _ => Err(invalid("not a step")),
    }
}

fn read_steps(value: &Value, code: &str, place: &str) -> Result<Vec<StepSpec>, GatewayError> {
    match value {
        Value::Arr(items) if !items.is_empty() => items.iter().enumerate().map(|(at, item)| read_step(item, code, &format!("{place}[{at}]"))).collect(),
        _ => Err(GatewayError::new(code, format!("{place} must be a non-empty list of steps"))),
    }
}

/// `base` with what `raw` (a `settings.ladder` object) states over it.
pub fn merge(base: &LadderSettings, raw: Option<&Value>) -> Result<LadderSettings, GatewayError> {
    let Some(raw) = raw else { return Ok(base.clone()) };
    let Some(object) = raw.as_object() else { return Err(GatewayError::new("invalid-config", "settings.ladder must be an object")) };
    if let Some((name, _)) = object.entries().into_iter().find(|(name, _)| *name != "steps") {
        return Err(GatewayError::new("invalid-config", format!("settings.ladder.{name} is not a setting: it has steps")));
    }
    match object.get("steps") {
        None => Ok(base.clone()),
        Some(steps) => Ok(LadderSettings { steps: read_steps(steps, "invalid-config", "settings.ladder.steps")? }),
    }
}

/// Where `start_at` or `stop_at` points: a step's place in the ladder (from 1), or its address or model id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mark {
    Place(usize),
    Name(String),
}

/// A run's `escalate` object.
#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    pub ladder: Option<Vec<StepSpec>>,
    pub start_at: Option<Mark>,
    pub stop_at: Option<Mark>,
    /// The account every Claude step that names none bills, when the caller says one account for all of them.
    pub account: Option<String>,
    /// How hard the task is, which picks the first step when `start_at` names none; the cheapest step when it is left out.
    pub tier: Option<Tier>,
}

const SHAPE: &str = r#"escalate is true or false, or {"ladder": [steps], "start_at", "stop_at", "account": "claude" or "claude-personal", "tier": "trivial", "routine", "hard" or "frontier"}"#;

fn read_mark(value: Option<&Value>, name: &str) -> Result<Option<Mark>, GatewayError> {
    match value {
        None => Ok(None),
        Some(Value::Num(place)) if place.fract() == 0.0 && *place >= 1.0 => Ok(Some(Mark::Place(*place as usize))),
        Some(Value::Str(text)) if !text.is_empty() => Ok(Some(Mark::Name(text.clone()))),
        Some(_) => Err(GatewayError::invalid_input(format!("{name} must be a step's place in the ladder (from 1) or its address"))),
    }
}

/// Reads `escalate` when it is an object; `None` when it is a flag or absent, which is not the ladder.
pub fn read_request(raw: &Value) -> Result<Option<Request>, GatewayError> {
    let Some(Value::Obj(object)) = raw.as_object().and_then(|raw| raw.get("escalate")) else { return Ok(None) };
    if object.entries().into_iter().any(|(key, _)| !["ladder", "start_at", "stop_at", "account", "tier"].contains(&key)) {
        return Err(GatewayError::invalid_input(SHAPE));
    }
    let ladder = match object.get("ladder") {
        None => None,
        Some(steps) => Some(read_steps(steps, "invalid-input", "escalate.ladder")?),
    };
    let account = match object.get("account") {
        None => None,
        Some(Value::Str(account)) if CLAUDE_ACCOUNTS.contains(&account.as_str()) => Some(account.clone()),
        Some(_) => return Err(GatewayError::invalid_input("escalate.account must be claude or claude-personal")),
    };
    let tier = match object.get("tier") {
        None => None,
        Some(Value::Str(name)) => Some(Tier::ALL.into_iter().find(|tier| tier.as_str() == name).ok_or_else(|| GatewayError::invalid_input(SHAPE))?),
        Some(_) => return Err(GatewayError::invalid_input(SHAPE)),
    };
    Ok(Some(Request { ladder, start_at: read_mark(object.get("start_at"), "escalate.start_at")?, stop_at: read_mark(object.get("stop_at"), "escalate.stop_at")?, account, tier }))
}

/// A step with the client that runs it settled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    pub client: String,
    pub model: String,
    pub claude: bool,
}

/// The ladder to climb, each step's client settled. A Claude step that names no account takes the request's
/// `account`; one with none left refuses the whole ladder (`claude-account-required`), before anything is
/// checked or launched. The gateway never chooses an account.
pub fn resolve(settings: &LadderSettings, request: &Request) -> Result<Vec<Step>, GatewayError> {
    let specs = request.ladder.as_ref().unwrap_or(&settings.steps);
    let unnamed: Vec<String> = specs.iter().filter(|spec| spec.is_claude() && spec.client.is_none()).map(StepSpec::address).collect();
    if request.account.is_none() && !unnamed.is_empty() {
        return Err(GatewayError::new(
            "claude-account-required",
            format!("the ladder has Claude steps that name no account ({}): name client claude or claude-personal on each, or set escalate.account; the gateway never picks the account to bill", unnamed.join(", ")),
        ));
    }
    Ok(specs
        .iter()
        .map(|spec| {
            let claude = spec.is_claude();
            let client = spec.client.clone().or_else(|| request.account.clone()).unwrap_or_default();
            Step { client, model: spec.model.clone(), claude }
        })
        .collect())
}

fn locate(steps: &[Step], mark: &Mark, name: &str) -> Result<usize, GatewayError> {
    let found = match mark {
        Mark::Place(place) => (*place <= steps.len()).then(|| place - 1),
        Mark::Name(text) => steps.iter().position(|step| format!("{}:{}", step.client, step.model) == *text || step.model == *text),
    };
    found.ok_or_else(|| GatewayError::invalid_input(format!("{name} names no step of the ladder, which has {} steps: {}", steps.len(), steps.iter().map(|step| format!("{}:{}", step.client, step.model)).collect::<Vec<_>>().join(", "))))
}

/// The first and the last step the run may use, from `start_at` and `stop_at` (the whole ladder when neither is named).
pub fn window(steps: &[Step], request: &Request) -> Result<(Option<usize>, usize), GatewayError> {
    let first = request.start_at.as_ref().map(|mark| locate(steps, mark, "escalate.start_at")).transpose()?;
    let last = match &request.stop_at {
        Some(mark) => locate(steps, mark, "escalate.stop_at")?,
        None => steps.len() - 1,
    };
    if first.is_some_and(|first| first > last) {
        return Err(GatewayError::invalid_input("escalate.start_at is above escalate.stop_at"));
    }
    Ok((first, last))
}

fn rank(tier: Tier) -> usize {
    Tier::ALL.iter().position(|candidate| *candidate == tier).unwrap_or(0)
}

/// The first step the gateway starts at when `start_at` names none: among the steps that may run (`ready`, with
/// each step's tier), the first non-Claude step whose tier is at least the task's, else the first Claude step
/// that is, else the last step that may run (nothing is stronger). `None` when no step may run.
pub fn auto_start(steps: &[Step], tiers: &[Tier], ready: &[bool], from: usize, to: usize, task: Tier) -> Option<usize> {
    let fits = |at: &usize| ready[*at] && rank(tiers[*at]) >= rank(task);
    (from..=to).filter(|at| !steps[*at].claude).find(fits).or_else(|| (from..=to).filter(|at| steps[*at].claude).find(fits)).or_else(|| (from..=to).rev().find(|at| ready[*at]))
}

/// How one step ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Status {
    /// The step passed every gate.
    Passed,
    /// It ran and did not pass them.
    Failed,
    /// Policy, the caps or the client refused it before it started; the ladder went on.
    Refused,
    /// Not tried: below the start point, above the stop point, or after a step passed.
    Skipped,
}

impl Status {
    fn as_str(self) -> &'static str {
        match self {
            Status::Passed => "passed",
            Status::Failed => "failed",
            Status::Refused => "refused",
            Status::Skipped => "skipped",
        }
    }
}

/// One step in the result: the model, the account, how it ended, the gate results of its attempt and its cost.
struct StepReport {
    step: Step,
    tier: Option<Tier>,
    status: Status,
    reason: Option<String>,
    run: Option<Value>,
    /// What the advisor said of this step's failure, for the step after it.
    advice: Option<crate::advisor::Advice>,
}

impl StepReport {
    fn to_json(&self, place: usize) -> Value {
        let mut members = vec![
            ("step", Value::count(place)),
            ("client", Value::str(&self.step.client)),
            ("model", Value::str(&self.step.model)),
            ("status", Value::str(self.status.as_str())),
        ];
        if self.step.claude {
            members.push(("account", Value::str(&self.step.client)));
        }
        if let Some(tier) = self.tier {
            members.push(("tier", Value::str(tier.as_str())));
        }
        if let Some(reason) = &self.reason {
            members.push(("reason", Value::str(reason)));
        }
        if let Some(Value::Obj(run)) = &self.run {
            for key in ["run_id", "family", "cost_usd", "tokens", "check", "staged_files", "repair"] {
                if let Some(value) = run.get(key) {
                    members.push((if key == "repair" { "gates" } else { key }, value.clone()));
                }
            }
        }
        if let Some(advice) = &self.advice {
            members.push(("advice", advice.to_json()));
        }
        json::object(members)
    }
}

/// The problem the next step is told: the failing stage's errors, or why the attempt was cut short.
fn problem_of(command: &RunCommand, task: &str, run: &crate::run_command::RunResult, write: &crate::write_run::WriteReport) -> String {
    match &write.check {
        Some(check) if check.exit_code != 0 => {
            let errors = command.failing_errors(check);
            let files = write.staged_files.clone().unwrap_or_default();
            let failed = check.stages.as_ref().and_then(|stages| stages.iter().find(|stage| stage.exit_code != 0));
            let brief = Brief { task, stage: check.failed_stage.as_deref(), command: failed.map_or(check.command.as_str(), |stage| stage.command.as_str()), exit_code: check.exit_code, errors: &errors, files: &files };
            repair::failed_check(&brief)
        }
        _ => repair::dropped_run(&format!("{}{}", run.reason.as_deref().unwrap_or("the run failed"), run.failure.as_ref().map_or(String::new(), |failure| format!(": {}", failure.reason)))),
    }
}

/// The reasons that end the ladder: the owner cancelled, or another checkout changed beside it. Another model would meet the same.
fn ends_ladder(reason: Option<&str>) -> bool {
    matches!(reason, Some("cancelled" | "foreign-worktree-change"))
}

impl RunCommand<'_> {
    /// Runs a writing run up the ladder: one attempt per model on one worktree, until a step passes every gate.
    pub(crate) fn run_ladder(&self, request: &Request, raw: &Value) -> Result<Value, GatewayError> {
        self.refuse_nested()?;
        let config = load_config(self.runtime)?;
        let steps = resolve(&config.settings.ladder, request)?;
        let (named_start, last) = window(&steps, request)?;
        // The run's input is read as a run of the first step; the steps decide the client and the model.
        let mut object = Object::new();
        for (key, value) in raw.as_object().map(Object::entries).unwrap_or_default() {
            if !matches!(key, "escalate" | "client" | "model") {
                object.set(key, value.clone());
            }
        }
        object.set("client", Value::str(&steps[0].client));
        object.set("model", Value::str(&steps[0].model));
        let input = read_run_input(&Value::Obj(object))?;
        if input.mode != RunMode::Write || writing(&input).is_none() {
            return Err(GatewayError::invalid_input("an escalation ladder is for writing runs: it needs mode write, a repo, a base and a check"));
        }
        // Each step's check output seeds the next step's model, so every check of the ladder runs confined: a machine
        // that cannot confine it is refused now, before any step, with `inner-check-unconfined`.
        crate::check_confine::probe(self.runtime.process.as_ref(), &crate::run_command::temp_root(&self.runtime.env))?;
        // The advisor, if the run asked for one, is judged now like any call that carries the repository's code.
        let seat = self.place_advisor(&input)?;
        let step_input = |step: &Step, spent: f64| {
            let mut one = input.clone();
            one.client = step.client.clone();
            one.model = step.model.clone();
            one.escalate = Some(false);
            one.max_price_usd = input.max_price_usd.map(|max| (max - spent).max(0.0));
            one
        };
        // Policy, the caps and the client are checked for every step before anything starts.
        let n = steps.len();
        let mut reports: Vec<StepReport> = steps.iter().map(|step| StepReport { step: step.clone(), tier: None, status: Status::Skipped, reason: None, run: None, advice: None }).collect();
        let (mut ready, mut tiers) = (vec![false; n], vec![Tier::Routine; n]);
        for at in named_start.unwrap_or(0)..=last {
            match self.check(&step_input(&steps[at], 0.0)) {
                Ok(checked) => {
                    ready[at] = true;
                    tiers[at] = checked.entry.as_ref().map_or(Tier::Routine, |entry| entry.tier);
                    reports[at].tier = Some(tiers[at]);
                }
                Err(refused) => {
                    reports[at].status = Status::Refused;
                    reports[at].reason = Some(format!("{}: {}", refused.code, refused.message));
                }
            }
        }
        let task_tier = request.tier.unwrap_or(Tier::Trivial);
        let first_window = named_start.unwrap_or(0);
        let start = match named_start {
            Some(_) => (first_window..=last).find(|at| ready[*at]),
            None => auto_start(&steps, &tiers, &ready, 0, last, task_tier),
        };
        let Some(start) = start else {
            let why: Vec<String> = reports.iter().enumerate().filter(|(at, report)| *at >= first_window && *at <= last && report.status == Status::Refused).map(|(at, report)| format!("step {} ({}:{}) {}", at + 1, report.step.client, report.step.model, report.reason.as_deref().unwrap_or_default())).collect();
            return Err(GatewayError::new("no-ladder-step", format!("no step of the ladder can run: {}", why.join("; "))));
        };
        let skip_reason = if named_start.is_some() { "before escalate.start_at".to_string() } else { format!("below the task's tier ({}) or not preferred as a start", task_tier.as_str()) };
        for (at, report) in reports.iter_mut().enumerate().filter(|(_, report)| report.status == Status::Skipped) {
            report.reason = Some(if at < start { skip_reason.clone() } else if at > last { "above escalate.stop_at".to_string() } else { "not needed".to_string() });
        }
        let write = writing(&input).expect("a ladder runs a writing run");
        let (mut shared, mut spent, mut tokens, mut last_run): (Option<SharedWork>, f64, RunTokens, Option<crate::run_command::RunResult>) = (None, 0.0, crate::run::NO_TOKENS, None);
        let mut ended = None::<&str>;
        let (mut last_advice, mut advice_warnings) = (None::<String>, Vec::<String>::new());
        for at in start..=last {
            if !ready[at] {
                continue;
            }
            if input.max_price_usd.is_some_and(|max| spent >= max) {
                ended = Some("price-limit");
                break;
            }
            let options = RunOptions { link: None, start_check: None, reservation: None, tag: None, fallback: None, retry: None, chain: None, family: None, shared: shared.clone(), ladder: true };
            let ran = self.run_once(&step_input(&steps[at], spent), &options);
            let run = match ran {
                Ok(run) => run,
                Err(AttemptError::Refused(refused)) => {
                    reports[at].status = Status::Refused;
                    reports[at].reason = Some(format!("{}: {}", refused.code, refused.message));
                    continue;
                }
                Err(AttemptError::CannotStart(message) | AttemptError::Other(message)) => {
                    reports[at].status = Status::Failed;
                    reports[at].reason = Some(message);
                    continue;
                }
            };
            spent += run.cost_usd;
            tokens = RunTokens { cached: tokens.cached + run.tokens.cached, input: tokens.input + run.tokens.input, output: tokens.output + run.tokens.output };
            reports[at].status = if run.ok { Status::Passed } else { Status::Failed };
            // A step whose client never started says why (a missing login, say), not only that the launch failed.
            reports[at].reason = match (run.reason.as_deref(), run.stderr_tail.as_deref().map(str::trim).filter(|tail| !tail.is_empty())) {
                (Some("launch-failed"), Some(tail)) => Some(format!("launch-failed: {tail}")),
                _ => run.reason.clone(),
            };
            reports[at].run = Some(run.to_json());
            let (passed, stop) = (run.ok, ends_ladder(run.reason.as_deref()));
            // The next step works in this worktree, told what is wrong with it.
            let report = run.write.as_ref().expect("a step of a ladder is a writing run, which reports its worktree");
            self.stage(&report.worktree, write.base);
            let diff = self.runtime.git.staged_diff(&report.worktree, write.base).unwrap_or_else(|message| format!("(the diff could not be read: {message})"));
            // A step that failed its check, with another step still to run, is read by the advisor, whose advice leads that step's prompt.
            let mut said = None::<String>;
            let failed_check = report.check.as_ref().filter(|check| check.exit_code != 0);
            if let (false, false, true, Some(seat), Some(advisor), Some(check)) = (passed, stop, (at + 1..=last).any(|next| ready[next]), &seat, &input.advisor, failed_check) {
                let errors = self.failing_errors(check);
                let command = check.stages.as_ref().and_then(|stages| stages.iter().find(|stage| stage.exit_code != 0)).map_or(check.command.as_str(), |stage| stage.command.as_str());
                let packet = crate::advisor::Packet { task: &input.prompt, stage: check.failed_stage.as_deref(), command, exit_code: check.exit_code, errors: &errors, diff: &diff, previous: last_advice.as_deref() };
                let call = crate::advisor::Call {
                    run_dir: crate::text::dirname(&run.output_path),
                    round: run.repair.as_ref().map_or(1, |repair| repair.rounds.len()),
                    time_left_s: None,
                    price_left_usd: input.max_price_usd.map(|max| (max - spent).max(0.0)),
                };
                let advised = self.advise(seat, advisor, &packet, &call)?;
                spent += advised.cost_usd;
                tokens = RunTokens { cached: tokens.cached + advised.tokens.cached, input: tokens.input + advised.tokens.input, output: tokens.output + advised.tokens.output };
                advice_warnings.extend(advised.warning);
                advice_warnings.extend(advised.launch_warnings);
                if let Some(given) = advised.advice {
                    said = Some(given.text.clone());
                    last_advice = said.clone();
                    reports[at].advice = Some(given);
                }
            }
            shared = Some(SharedWork { dir: report.worktree.clone(), branch: report.branch.clone(), seed: Some((problem_of(self, &input.prompt, &run, report), diff, said)) });
            last_run = Some(run);
            if passed {
                break;
            }
            if stop {
                ended = Some("stopped");
                break;
            }
        }
        for report in reports.iter_mut().filter(|report| report.status == Status::Skipped && report.reason.as_deref() == Some("not needed")) {
            report.reason = Some("an earlier step ended the ladder".to_string());
        }
        let ok = reports.iter().any(|report| report.status == Status::Passed);
        let mut result = last_run.as_ref().map_or_else(Object::new, crate::run_command::RunResult::to_object);
        result.set("status", Value::str(if ok { "ok" } else { "failed" }));
        result.set("cost_usd", Value::Num(spent));
        result.set("tokens", json::object(vec![("cached_input", Value::Num(tokens.cached)), ("input", Value::Num(tokens.input)), ("output", Value::Num(tokens.output))]));
        if ok {
            result.remove("reason");
        } else if let Some(stopped) = ended {
            result.set("reason", Value::str(stopped));
        } else if last_run.is_none() {
            result.set("reason", Value::str("no-step-ran"));
        }
        // What the advisor's calls warned of is the run's warning, beside the last step's own.
        let warnings: Vec<String> = last_run.as_ref().map_or_else(Vec::new, |run| run.warnings.clone()).into_iter().chain(advice_warnings).collect();
        if !warnings.is_empty() {
            result.set("warnings", Value::Arr(warnings.iter().map(|warning| Value::str(warning)).collect()));
        }
        let listed: Vec<Value> = reports.iter().enumerate().map(|(at, report)| report.to_json(at + 1)).collect();
        let ladder = vec![
            ("steps", Value::Arr(listed)),
            ("start", Value::count(start + 1)),
            ("start_by", Value::str(if named_start.is_some() { "start_at" } else { "task-tier" })),
            ("task_tier", Value::str(task_tier.as_str())),
        ];
        result.set("ladder", json::object(ladder));
        Ok(Value::Obj(result))
    }
}
