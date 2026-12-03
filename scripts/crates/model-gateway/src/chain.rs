//! The chain planner of the route layout (docs/model-gateway/routes.md): for an address, a mode, an effort and what the
//! run carries, which steps the gateway would try, in order, and why it would skip each one it cannot. It is pure and
//! launches nothing; `plan` prints it and `models` shows it per address. `run` walks it (`chain_run`).

use crate::chain_config::{ChainConfig, ChainModel, Efforts, TierEntry, PRICINGS};
use crate::config_parse::load_config;
use crate::error::GatewayError;
use crate::json::{object, Object, Value};
use crate::policy::{read_data_scope, resolve_declared_scope, DataScope};
use crate::ports::Runtime;
use crate::run::RunMode;
use std::collections::BTreeMap;

/// The harnesses an address may use as a filter: `<harness>:<pricing>/<model>` keeps only that client's steps.
pub const FILTERS: [&str; 2] = ["vibe", "opencode"];

/// What the run would carry, which decides the steps a policy refuses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Data {
    /// Only what the caller declares, no repository.
    Inline,
    /// A repository GitHub says is public.
    Public,
    /// A private repository whose allowlist entry lets a delegation send.
    Private,
    /// A repository nothing may be sent from (nedap, no remote, no allowlist entry). A nedap repository is refused
    /// whatever the machine's employer opt-in says: a chain's steps run on Vibe, OpenCode, Antigravity and the local
    /// route, never on one of the employer's clients, so a chain has no step it may send nedap code to.
    Refused,
}

impl Data {
    pub fn as_str(self) -> &'static str {
        match self {
            Data::Inline => "inline",
            Data::Public => "public",
            Data::Private => "private",
            Data::Refused => "refused",
        }
    }

    /// What a repository's data scope comes to for the steps.
    pub fn of_scope(scope: &DataScope) -> Data {
        match scope {
            // A declared run carries no repository, like any other repository-less run: inline.
            DataScope::Outside | DataScope::Declared => Data::Inline,
            DataScope::Public { .. } => Data::Public,
            DataScope::Repository { entry: Some(_), .. } => Data::Private,
            DataScope::NoRemote | DataScope::Nedap | DataScope::Repository { entry: None, .. } => Data::Refused,
        }
    }
}

/// Why a step is not tried, in the order the planner checks them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Skip {
    NotServed,
    Mode,
    InlineOnly,
    DataScope,
    Effort,
    Cap,
    Unavailable,
    NotSignedIn,
}

impl Skip {
    pub fn as_str(self) -> &'static str {
        match self {
            Skip::NotServed => "not-served",
            Skip::Mode => "mode",
            Skip::InlineOnly => "inline-only",
            Skip::DataScope => "data-scope",
            Skip::Effort => "effort",
            Skip::Cap => "cap",
            Skip::Unavailable => "unavailable",
            Skip::NotSignedIn => "not-signed-in",
        }
    }
}

/// What the planner is asked beyond the address.
#[derive(Clone, Debug)]
pub struct Conditions {
    /// `None` leaves the mode out of the check, as a listing does.
    pub mode: Option<RunMode>,
    /// `None` asks for no effort level.
    pub effort: Option<String>,
    pub data: Data,
    /// Steps the caller already knows cannot start now: a spent cap, a recent failure, a signed-out CLI.
    pub blocked: BTreeMap<String, Skip>,
}

impl Conditions {
    /// A listing's conditions: any mode and effort, inline data, nothing blocked.
    pub fn listing() -> Conditions {
        Conditions { mode: None, effort: None, data: Data::Inline, blocked: BTreeMap::new() }
    }
}

/// One step of a plan.
#[derive(Clone, Debug, PartialEq)]
pub struct PlannedStep {
    pub step: String,
    pub model: String,
    pub client: String,
    /// `proxy:<group>` or `direct:<model>`; `None` when the step does not serve the model.
    pub route: Option<String>,
    /// The model string the step's client is launched with, `<provider>/<id>` (`litellm-opencode-go/qwen3.8-flash`);
    /// `None` when the step does not serve the model or runs on no provider of its own.
    pub launch_model: Option<String>,
    pub accounts: Vec<String>,
    pub cost_class: &'static str,
    pub data_scope: &'static str,
    pub efforts: Option<Efforts>,
    /// An effort was asked for and the step's levels are not known, so it is passed through unchecked.
    pub effort_unverified: bool,
    pub skip: Option<Skip>,
    pub detail: Option<String>,
}

/// The steps an address would try.
#[derive(Clone, Debug, PartialEq)]
pub struct ChainPlan {
    pub address: String,
    pub pricing: Option<String>,
    pub tier: Option<String>,
    /// The canonical model; `None` for a tier, whose steps name their own.
    pub model: Option<String>,
    /// The canonical model's family; `None` for a tier.
    pub family: Option<String>,
    pub conditions: Conditions,
    pub steps: Vec<PlannedStep>,
}

impl PartialEq for Conditions {
    fn eq(&self, other: &Self) -> bool {
        (self.mode, &self.effort, self.data, &self.blocked) == (other.mode, &other.effort, other.data, &other.blocked)
    }
}

impl ChainPlan {
    /// The first step the run would start on.
    pub fn first_planned(&self) -> Option<&PlannedStep> {
        self.steps.iter().find(|step| step.skip.is_none())
    }

    /// `paid/deepseek-flash: vibe-plan (effort) → go → vibe-api`, a step with no reason being planned.
    pub fn summary(&self) -> String {
        let steps: Vec<String> = self
            .steps
            .iter()
            .map(|step| step.skip.map_or_else(|| step.step.clone(), |skip| format!("{} ({})", step.step, skip.as_str())))
            .collect();
        format!("{}: {}", self.address, steps.join(" → "))
    }

    pub fn to_json(&self) -> Value {
        let text = |value: &Option<String>| value.as_deref().map_or(Value::Null, Value::str);
        object(vec![
            ("address", Value::str(&self.address)),
            ("pricing", text(&self.pricing)),
            ("tier", text(&self.tier)),
            ("model", text(&self.model)),
            ("mode", self.conditions.mode.map_or(Value::Null, |mode| Value::str(mode.as_str()))),
            ("effort", text(&self.conditions.effort)),
            ("data", Value::str(self.conditions.data.as_str())),
            ("steps", Value::Arr(self.steps.iter().map(PlannedStep::to_json).collect())),
        ])
    }
}

impl PlannedStep {
    fn to_json(&self) -> Value {
        let efforts = match &self.efforts {
            None => Value::Null,
            Some(Efforts::Unknown) => Value::str("unknown"),
            Some(Efforts::Levels(levels)) => Value::Arr(levels.iter().map(|level| Value::str(level)).collect()),
        };
        let mut members = vec![
            ("step", Value::str(&self.step)),
            ("model", Value::str(&self.model)),
            ("client", Value::str(&self.client)),
            ("route", self.route.as_deref().map_or(Value::Null, Value::str)),
            ("accounts", Value::Arr(self.accounts.iter().map(|account| Value::str(account)).collect())),
            ("cost_class", Value::str(self.cost_class)),
            ("data_scope", Value::str(self.data_scope)),
            ("efforts", efforts),
            ("state", Value::str(if self.skip.is_some() { "skipped" } else { "planned" })),
        ];
        if let Some(skip) = self.skip {
            members.push(("reason", Value::str(skip.as_str())));
        }
        if self.effort_unverified {
            members.push(("effort_unverified", Value::Bool(true)));
        }
        if let Some(detail) = &self.detail {
            members.push(("detail", Value::str(detail)));
        }
        object(members)
    }
}

fn refusal(code: &str, message: String) -> GatewayError {
    GatewayError::new(code, message)
}

/// The chain of one address: a pricing and a model (`paid/deepseek-flash`), optionally filtered to one harness
/// (`opencode:paid/deepseek-flash`), or a tier name.
pub fn plan(config: &ChainConfig, address: &str, conditions: &Conditions) -> Result<ChainPlan, GatewayError> {
    if address.starts_with("tier-") && !address.contains('/') {
        return plan_tier(config, address, conditions);
    }
    let Some((head, name)) = address.split_once('/') else {
        return Err(refusal("invalid-input", format!("{address} is not an address: it is <pricing>/<model> or a tier name")));
    };
    let (filter, pricing) = match head.split_once(':') {
        Some((filter, pricing)) => (Some(filter), pricing),
        None => (None, head),
    };
    if !PRICINGS.contains(&pricing) {
        return Err(refusal("unknown-pricing", format!("{address} names the pricing {pricing:?}: use {}", PRICINGS.join(", "))));
    }
    if let Some(filter) = filter.filter(|filter| !FILTERS.contains(filter)) {
        return Err(refusal("unknown-harness", format!("{address} names the harness {filter:?}, which is not a filter: use {}", FILTERS.join(" or "))));
    }
    let Some(model) = config.find_model(name) else {
        return Err(refusal("unknown-model", format!("{address}: the chains know no model {name:?}")));
    };
    let template = config.templates.get(pricing).ok_or_else(|| refusal("unknown-pricing", format!("{address}: the chains state no template for {pricing}")))?;
    let steps: Vec<PlannedStep> = template
        .iter()
        .filter(|id| filter.is_none_or(|client| config.steps[*id].client == client))
        .map(|id| plan_step(config, id, Some(model), &model.model, conditions))
        .collect();
    if steps.is_empty() {
        return Err(refusal("no-step", format!("{address}: no step of the {pricing} chain belongs to the harness it names")));
    }
    Ok(ChainPlan { address: address.to_string(), pricing: Some(pricing.to_string()), tier: None, model: Some(model.model.clone()), family: Some(model.family.clone()), conditions: conditions.clone(), steps })
}

fn plan_tier(config: &ChainConfig, name: &str, conditions: &Conditions) -> Result<ChainPlan, GatewayError> {
    if !config.tiers.contains_key(name) {
        return Err(refusal("unknown-tier", format!("{name} is not a tier the chains state: {}", config.tiers.keys().cloned().collect::<Vec<_>>().join(", "))));
    }
    let steps = tier_slots(config, name).into_iter().map(|(step, model)| plan_step(config, step, config.find_model(model), model, conditions)).collect();
    Ok(ChainPlan { address: name.to_string(), pricing: None, tier: Some(name.to_string()), model: None, family: None, conditions: conditions.clone(), steps })
}

/// A tier's slots in order, the slots of an included tier where it is included.
fn tier_slots<'a>(config: &'a ChainConfig, name: &str) -> Vec<(&'a str, &'a str)> {
    config.tiers[name]
        .iter()
        .flat_map(|entry| match entry {
            TierEntry::Slot { step, model } => vec![(step.as_str(), model.as_str())],
            TierEntry::Tier(included) => tier_slots(config, included),
        })
        .collect()
}

/// The model string OpenCode is launched with, formed as agent-kit forms OpenCode model ids today: `<provider>/<id>`, as
/// `litellm-opencode-go/<id>` (`go_route.rs`) and OpenCode's own `opencode/<id>-free`. The one route whose model ids carry
/// their group (`litellm-free` lists `free/<id>`, as `opencode:free/x` is `litellm-free/free/x` in `address.rs`) keeps the
/// step's target whole.
fn launch_model_of(provider: &str, target: &str, id: &str) -> String {
    if provider == "litellm-free" {
        format!("{provider}/{}", target.replace("{id}", id))
    } else {
        format!("{provider}/{id}")
    }
}

fn plan_step(config: &ChainConfig, id: &str, model: Option<&ChainModel>, asked: &str, conditions: &Conditions) -> PlannedStep {
    let step = &config.steps[id];
    let served = model.and_then(|model| model.runs_on.iter().find(|runs_on| runs_on.step == id));
    let (skip, detail) = match served {
        None => (Some(Skip::NotServed), None),
        Some(runs_on) => skip_of(step, &runs_on.efforts, id, conditions),
    };
    let route = served.zip(model).map(|(runs_on, model)| {
        format!("{}:{}", step.route.as_str(), step.target.replace("{id}", runs_on.id.as_deref().unwrap_or(&model.model)))
    });
    let launch_model = served.zip(model).zip(step.provider.as_deref()).map(|((runs_on, model), provider)| launch_model_of(provider, &step.target, runs_on.id.as_deref().unwrap_or(&model.model)));
    PlannedStep {
        step: id.to_string(),
        model: model.map_or(asked, |model| model.model.as_str()).to_string(),
        client: step.client.clone(),
        route,
        launch_model,
        accounts: step.accounts.clone(),
        cost_class: step.cost_class.as_str(),
        data_scope: if step.public_only { "public" } else { "any" },
        efforts: served.map(|runs_on| runs_on.efforts.clone()),
        effort_unverified: conditions.effort.is_some() && served.is_some_and(|runs_on| runs_on.efforts == Efforts::Unknown),
        skip,
        detail,
    }
}

/// The first reason, in the documented order, a step that serves the model is still not tried. Levels that are not
/// known never skip a step: the effort is passed through and the plan marks it unverified.
fn skip_of(step: &crate::chain_config::Step, efforts: &Efforts, id: &str, conditions: &Conditions) -> (Option<Skip>, Option<String>) {
    if conditions.mode.is_some_and(|mode| !step.modes.contains(&mode)) {
        return (Some(Skip::Mode), None);
    }
    if step.inline_only && conditions.data != Data::Inline {
        return (Some(Skip::InlineOnly), None);
    }
    if conditions.data == Data::Refused || (step.public_only && conditions.data == Data::Private) {
        return (Some(Skip::DataScope), None);
    }
    if let Some(effort) = &conditions.effort {
        match efforts {
            Efforts::Levels(levels) if !levels.contains(effort) => return (Some(Skip::Effort), Some(format!("the step accepts {}", levels.join(", ")))),
            Efforts::Levels(_) | Efforts::Unknown => {}
        }
    }
    (conditions.blocked.get(id).copied(), None)
}

/// What `models --json` adds: per model, every address with a step that serves it and its chain, and every tier.
pub fn listing_json(config: &ChainConfig) -> Value {
    let conditions = Conditions::listing();
    let models = config.models.iter().map(|model| {
        let name = model.aliases.first().unwrap_or(&model.model);
        let addresses: Vec<Value> = PRICINGS
            .iter()
            .filter_map(|pricing| plan(config, &format!("{pricing}/{name}"), &conditions).ok())
            .filter(|chain| chain.steps.iter().any(|step| step.skip != Some(Skip::NotServed)))
            .map(|chain| chain.to_json())
            .collect();
        let aliases = Value::Arr(model.aliases.iter().map(|alias| Value::str(alias)).collect());
        object(vec![("model", Value::str(&model.model)), ("family", Value::str(&model.family)), ("aliases", aliases), ("opt_in_only", Value::Bool(model.opt_in_only)), ("addresses", Value::Arr(addresses))])
    });
    let tiers = config.tiers.keys().filter_map(|name| plan(config, name, &conditions).ok()).map(|chain| chain.to_json());
    object(vec![("models", Value::Arr(models.collect())), ("tiers", Value::Arr(tiers.collect()))])
}

/// The chain of one address under this machine's chains (the shipped defaults with its override): what a caller that
/// launches a step itself plans from, until the chain runner launches for it.
pub fn plan_address(runtime: &Runtime, address: &str, conditions: &Conditions) -> Result<ChainPlan, GatewayError> {
    let config = load_config(runtime)?;
    if config.chains.is_empty() {
        return Err(refusal("no-chains", "the defaults state no chains".to_string()));
    }
    plan(&config.chains, address, conditions)
}

/// `plan --json '{"model": "paid/deepseek-flash", "mode": "write", "effort": "high", "repo": "/path"}'`: the chain a
/// run would walk, with no model call and no launch. Nothing is checked against the ledger or the clients yet, so
/// no step is skipped as `cap`, `unavailable` or `not-signed-in`.
pub fn plan_command(input: &Object, runtime: &Runtime) -> Result<Value, GatewayError> {
    let text = |name: &str| match input.get(name) {
        None => Ok(None),
        Some(Value::Str(value)) if !value.is_empty() => Ok(Some(value.clone())),
        Some(_) => Err(GatewayError::invalid_input(format!("{name} must be a non-empty string"))),
    };
    let Some(address) = text("model")? else {
        return Err(GatewayError::invalid_input("plan needs the model to plan, an address such as paid/deepseek-flash"));
    };
    let mode = match text("mode")?.as_deref() {
        None | Some("read-only") => RunMode::ReadOnly,
        Some("write") => RunMode::Write,
        Some(other) => return Err(GatewayError::invalid_input(format!("mode must be read-only or write, not {other}"))),
    };
    let repo = text("repo")?;
    let declared = read_data_scope(input.get("data_scope"))?;
    let data = Data::of_scope(&resolve_declared_scope(runtime, repo.as_deref(), declared.as_deref())?);
    let conditions = Conditions { mode: Some(mode), effort: text("effort")?, data, blocked: BTreeMap::new() };
    let chain = plan_address(runtime, &address, &conditions)?;
    Ok(object(vec![("status", Value::str("ok")), ("summary", Value::str(&chain.summary())), ("chain", chain.to_json())]))
}
