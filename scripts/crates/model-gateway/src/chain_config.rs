//! The data model of the route layout (docs/model-gateway/routes.md): the accounts the gateway may spend, the steps
//! that reach them, the chain templates per pricing, the tiers, and which steps serve each model. `defaults.json` states
//! all of it; `chain` plans over it. Reading it changes nothing a run does.

use crate::config::{ClientConfig, CostClass};
use crate::config_parse::{invalid, refuse_unknown_fields, require_number, require_one_of, require_string, require_strings};
use crate::error::GatewayError;
use crate::json::{Object, Value};
use crate::run::RunMode;
use std::collections::{BTreeMap, BTreeSet};

/// The pricings an address may carry (`local` is planned here and not yet runnable).
pub const PRICINGS: [&str; 4] = ["free", "paid", "auto", "local"];

const TOP_KEYS: [&str; 4] = ["accounts", "steps", "chains", "chain_models"];
const ACCOUNT_FIELDS: [&str; 4] = ["bound_to", "cap", "cap_unit", "cost_class"];
const STEP_FIELDS: [&str; 10] = ["client", "route", "target", "key", "provider", "accounts", "cost_class", "data_scope", "modes", "inline_only"];
const CHAIN_FIELDS: [&str; 2] = ["templates", "tiers"];
const MODEL_FIELDS: [&str; 5] = ["model", "family", "aliases", "opt_in_only", "runs_on"];
const RUNS_ON_FIELDS: [&str; 3] = ["step", "id", "efforts"];
const CAP_UNITS: [&str; 2] = ["units-per-month", "units-per-30-days"];
const ROUTES: [&str; 2] = ["proxy", "direct"];
const DATA_SCOPES: [&str; 2] = ["any", "public"];
const MODES: [RunMode; 2] = [RunMode::ReadOnly, RunMode::Write];
const UNKNOWN: &str = "unknown";

/// Which client may spend an account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BoundTo {
    Any,
    Client(String),
}

impl BoundTo {
    pub fn allows(&self, client: &str) -> bool {
        match self {
            BoundTo::Any => true,
            BoundTo::Client(bound) => bound == client,
        }
    }
}

/// One account behind a step: who may spend it, its cap, and what a run on it costs.
#[derive(Clone, Debug, PartialEq)]
pub struct Account {
    pub bound_to: BoundTo,
    /// The cap and its unit; `None` for an account with no cap of its own.
    pub cap: Option<(f64, String)>,
    pub cost_class: CostClass,
}

/// How a step reaches its account.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    Proxy,
    Direct,
}

impl Route {
    pub fn as_str(self) -> &'static str {
        match self {
            Route::Proxy => "proxy",
            Route::Direct => "direct",
        }
    }
}

/// One way to run a model: a client, the route it uses and the accounts behind it.
#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    pub client: String,
    pub route: Route,
    /// The model string the route is given, with `{id}` for the model's id on this step (`vibe/{id}`).
    pub target: String,
    /// The secret holding the key the step uses: the proxy's, or on a direct step the key of the account itself,
    /// which its client signs in with instead of its own login.
    pub key: Option<String>,
    /// The provider inside the harness.
    pub provider: Option<String>,
    /// The accounts behind the step, in the order they are spent.
    pub accounts: Vec<String>,
    pub cost_class: CostClass,
    pub public_only: bool,
    pub modes: Vec<RunMode>,
    pub inline_only: bool,
}

/// The effort levels a step accepts for a model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Efforts {
    Unknown,
    Levels(Vec<String>),
}

/// One step that serves a model, with the model's id there and the effort levels it takes.
#[derive(Clone, Debug, PartialEq)]
pub struct RunsOn {
    pub step: String,
    pub id: Option<String>,
    pub efforts: Efforts,
}

/// One model of the chains, by its canonical id.
#[derive(Clone, Debug, PartialEq)]
pub struct ChainModel {
    pub model: String,
    pub family: String,
    pub aliases: Vec<String>,
    /// Reachable by its exact id only, never through an alias.
    pub opt_in_only: bool,
    pub runs_on: Vec<RunsOn>,
}

/// One entry of a tier: a model on a step, or another tier whose entries follow.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TierEntry {
    Slot { step: String, model: String },
    Tier(String),
}

/// Everything the planner reads. Empty when the defaults state none of it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChainConfig {
    pub accounts: BTreeMap<String, Account>,
    pub steps: BTreeMap<String, Step>,
    /// The steps a pricing may try, in order.
    pub templates: BTreeMap<String, Vec<String>>,
    pub tiers: BTreeMap<String, Vec<TierEntry>>,
    pub models: Vec<ChainModel>,
}

impl ChainConfig {
    pub fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }

    /// The model an address names: its id or one of its aliases. An opt-in model answers to its exact id only.
    pub fn find_model(&self, name: &str) -> Option<&ChainModel> {
        self.models.iter().find(|model| model.model == name || model.aliases.iter().any(|alias| alias == name))
    }
}

/// Reads the chain sections of the defaults. None of the four keys is no chain data; some but not all is an error.
pub fn parse_chains(raw: &Object, clients: &BTreeMap<String, ClientConfig>) -> Result<ChainConfig, GatewayError> {
    let present = TOP_KEYS.iter().filter(|key| raw.get(key).is_some()).count();
    if present == 0 {
        return Ok(ChainConfig::default());
    }
    let section = |key: &str| raw.get(key).ok_or_else(|| invalid(format!("{key} is needed beside {}", TOP_KEYS.join(", "))));
    let accounts = parse_accounts(section("accounts")?, clients)?;
    let steps = parse_steps(section("steps")?, clients, &accounts)?;
    let (templates, tiers) = parse_chain_templates(section("chains")?, &steps)?;
    let models = parse_models(section("chain_models")?, &steps)?;
    Ok(ChainConfig { accounts, steps, templates, tiers, models })
}

fn objects<'a>(raw: &'a Value, where_: &str) -> Result<Vec<(&'a str, &'a Object)>, GatewayError> {
    let Some(object) = raw.as_object() else {
        return Err(invalid(format!("{where_} must be an object keyed by id")));
    };
    object.entries().into_iter().map(|(id, value)| value.as_object().map(|inner| (id, inner)).ok_or_else(|| invalid(format!("{where_}.{id} must be an object")))).collect()
}

fn parse_accounts(raw: &Value, clients: &BTreeMap<String, ClientConfig>) -> Result<BTreeMap<String, Account>, GatewayError> {
    let mut accounts = BTreeMap::new();
    for (id, object) in objects(raw, "accounts")? {
        let where_ = format!("accounts.{id}");
        refuse_unknown_fields(object, &where_, &ACCOUNT_FIELDS, "a field an account has")?;
        let bound = require_string(object.get("bound_to"), &format!("{where_}.bound_to"))?;
        if bound != "any" && !clients.contains_key(&bound) {
            return Err(invalid(format!("{where_}.bound_to must be any or a client, not {bound}")));
        }
        let cap = match (object.get("cap"), object.get("cap_unit")) {
            (None, None) => None,
            (cap, unit) => {
                let amount = require_number(cap, &format!("{where_}.cap"))?;
                if amount <= 0.0 {
                    return Err(invalid(format!("{where_}.cap must be above 0")));
                }
                let unit = CAP_UNITS[require_one_of(unit, &CAP_UNITS, &format!("{where_}.cap_unit"))?];
                Some((amount, unit.to_string()))
            }
        };
        let cost = cost_class(object.get("cost_class"), &format!("{where_}.cost_class"))?;
        let bound_to = if bound == "any" { BoundTo::Any } else { BoundTo::Client(bound) };
        accounts.insert(id.to_string(), Account { bound_to, cap, cost_class: cost });
    }
    Ok(accounts)
}

/// A cost class a step or account may state: `free` too, which a client may not.
fn cost_class(value: Option<&Value>, where_: &str) -> Result<CostClass, GatewayError> {
    Ok(CostClass::ALL[require_one_of(value, &CostClass::ALL.map(CostClass::as_str), where_)?])
}

fn parse_steps(raw: &Value, clients: &BTreeMap<String, ClientConfig>, accounts: &BTreeMap<String, Account>) -> Result<BTreeMap<String, Step>, GatewayError> {
    let mut steps = BTreeMap::new();
    for (id, object) in objects(raw, "steps")? {
        let where_ = format!("steps.{id}");
        refuse_unknown_fields(object, &where_, &STEP_FIELDS, "a field a step has")?;
        let client = require_string(object.get("client"), &format!("{where_}.client"))?;
        if !clients.contains_key(&client) {
            return Err(invalid(format!("{where_}.client {client} is not a client")));
        }
        let route = [Route::Proxy, Route::Direct][require_one_of(object.get("route"), &ROUTES, &format!("{where_}.route"))?];
        let target = require_string(object.get("target"), &format!("{where_}.target"))?;
        if !target.contains("{id}") {
            return Err(invalid(format!("{where_}.target must contain {{id}}")));
        }
        let optional = |name: &str| object.get(name).map(|value| require_string(Some(value), &format!("{where_}.{name}"))).transpose();
        let (key, provider) = (optional("key")?, optional("provider")?);
        // Only Vibe is handed an account's key at its launch (launchers.rs, `vibe_account_env`).
        if key.is_some() && route == Route::Direct && client != "vibe" {
            return Err(invalid(format!("{where_}: a direct step names a key only for vibe; {client} signs in itself")));
        }
        let behind = require_strings(object.get("accounts"), &format!("{where_}.accounts"))?;
        if behind.is_empty() {
            return Err(invalid(format!("{where_}.accounts must name at least one account")));
        }
        for account in &behind {
            let Some(found) = accounts.get(account) else {
                return Err(invalid(format!("{where_}.accounts names {account}, which accounts does not state")));
            };
            if !found.bound_to.allows(&client) {
                return Err(invalid(format!("{where_}: account {account} is bound to another client than {client}")));
            }
        }
        let public_only = require_one_of(object.get("data_scope"), &DATA_SCOPES, &format!("{where_}.data_scope"))? == 1;
        let modes = parse_modes(object.get("modes"), &where_)?;
        let inline_only = match object.get("inline_only") {
            Some(Value::Bool(flag)) => *flag,
            _ => return Err(invalid(format!("{where_}.inline_only must be true or false"))),
        };
        let cost = cost_class(object.get("cost_class"), &format!("{where_}.cost_class"))?;
        steps.insert(id.to_string(), Step { client, route, target, key, provider, accounts: behind, cost_class: cost, public_only, modes, inline_only });
    }
    Ok(steps)
}

fn parse_modes(raw: Option<&Value>, where_: &str) -> Result<Vec<RunMode>, GatewayError> {
    let names = MODES.map(RunMode::as_str);
    let listed = require_strings(raw, &format!("{where_}.modes"))?;
    if listed.is_empty() {
        return Err(invalid(format!("{where_}.modes must name at least one mode")));
    }
    listed.iter().map(|mode| Ok(MODES[require_one_of(Some(&Value::str(mode)), &names, &format!("{where_}.modes"))?])).collect()
}

type Templates = (BTreeMap<String, Vec<String>>, BTreeMap<String, Vec<TierEntry>>);

fn parse_chain_templates(raw: &Value, steps: &BTreeMap<String, Step>) -> Result<Templates, GatewayError> {
    let Some(object) = raw.as_object() else {
        return Err(invalid("chains must be an object"));
    };
    refuse_unknown_fields(object, "chains", &CHAIN_FIELDS, "a field chains has")?;
    let mut templates = BTreeMap::new();
    for (pricing, list) in objects_of(object.get("templates"), "chains.templates")? {
        if !PRICINGS.contains(&pricing.as_str()) {
            return Err(invalid(format!("chains.templates.{pricing} is not a pricing; choose from {}", PRICINGS.join(", "))));
        }
        let listed = require_strings(Some(list), &format!("chains.templates.{pricing}"))?;
        if let Some(unknown) = listed.iter().find(|step| !steps.contains_key(*step)) {
            return Err(invalid(format!("chains.templates.{pricing} names the step {unknown}, which steps does not state")));
        }
        templates.insert(pricing, listed);
    }
    let mut tiers = BTreeMap::new();
    for (name, list) in objects_of(object.get("tiers"), "chains.tiers")? {
        tiers.insert(name.clone(), parse_tier(&name, list, steps)?);
    }
    for name in tiers.keys() {
        check_tier_includes(name, &tiers, &mut vec![name.to_string()])?;
    }
    Ok((templates, tiers))
}

fn objects_of<'a>(raw: Option<&'a Value>, where_: &str) -> Result<Vec<(String, &'a Value)>, GatewayError> {
    match raw.and_then(Value::as_object) {
        Some(object) => Ok(object.entries().into_iter().map(|(key, value)| (key.to_string(), value)).collect()),
        None => Err(invalid(format!("{where_} must be an object"))),
    }
}

fn parse_tier(name: &str, raw: &Value, steps: &BTreeMap<String, Step>) -> Result<Vec<TierEntry>, GatewayError> {
    let where_ = format!("chains.tiers.{name}");
    let Value::Arr(items) = raw else {
        return Err(invalid(format!("{where_} must be a list")));
    };
    if !name.starts_with("tier-") || items.is_empty() {
        return Err(invalid(format!("{where_} must be named tier-<name> and hold at least one entry")));
    }
    items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let at = format!("{where_}[{index}]");
            let Some(entry) = item.as_object() else {
                return Err(invalid(format!("{at} must be an object")));
            };
            if let Some(tier) = entry.get("tier") {
                refuse_unknown_fields(entry, &at, &["tier"], "a field a tier include has")?;
                return Ok(TierEntry::Tier(require_string(Some(tier), &format!("{at}.tier"))?));
            }
            refuse_unknown_fields(entry, &at, &["step", "model"], "a field a tier slot has")?;
            let step = require_string(entry.get("step"), &format!("{at}.step"))?;
            if !steps.contains_key(&step) {
                return Err(invalid(format!("{at}.step names {step}, which steps does not state")));
            }
            Ok(TierEntry::Slot { step, model: require_string(entry.get("model"), &format!("{at}.model"))? })
        })
        .collect()
}

/// A tier include must name a tier, and no tier may include itself through others.
fn check_tier_includes(name: &str, tiers: &BTreeMap<String, Vec<TierEntry>>, path: &mut Vec<String>) -> Result<(), GatewayError> {
    for entry in &tiers[name] {
        let TierEntry::Tier(included) = entry else {
            continue;
        };
        if path.contains(included) {
            return Err(invalid(format!("chains.tiers.{name} includes {included}, which includes it back")));
        }
        if !tiers.contains_key(included) {
            return Err(invalid(format!("chains.tiers.{name} includes {included}, which chains.tiers does not state")));
        }
        path.push(included.clone());
        check_tier_includes(included, tiers, path)?;
        path.pop();
    }
    Ok(())
}

fn parse_models(raw: &Value, steps: &BTreeMap<String, Step>) -> Result<Vec<ChainModel>, GatewayError> {
    let Value::Arr(items) = raw else {
        return Err(invalid("chain_models must be a list"));
    };
    let mut models = Vec::new();
    let mut names = BTreeSet::new();
    for (index, item) in items.iter().enumerate() {
        let where_ = format!("chain_models[{index}]");
        let Some(object) = item.as_object() else {
            return Err(invalid(format!("{where_} must be an object")));
        };
        refuse_unknown_fields(object, &where_, &MODEL_FIELDS, "a field a chain model has")?;
        let model = require_string(object.get("model"), &format!("{where_}.model"))?;
        let family = require_string(object.get("family"), &format!("{where_}.family"))?;
        let aliases = object.get("aliases").map(|value| require_strings(Some(value), &format!("{where_}.aliases"))).transpose()?.unwrap_or_default();
        let opt_in_only = match object.get("opt_in_only") {
            None => false,
            Some(Value::Bool(flag)) => *flag,
            Some(_) => return Err(invalid(format!("{where_}.opt_in_only must be true or false"))),
        };
        if opt_in_only && !aliases.is_empty() {
            return Err(invalid(format!("{where_}: an opt-in model is reached by its exact id, so it has no aliases")));
        }
        for name in std::iter::once(&model).chain(&aliases) {
            if !names.insert(name.clone()) {
                return Err(invalid(format!("{where_}: the name {name} is already another chain model's")));
            }
        }
        let runs_on = parse_runs_on(object.get("runs_on"), &where_, steps)?;
        models.push(ChainModel { model, family, aliases, opt_in_only, runs_on });
    }
    Ok(models)
}

fn parse_runs_on(raw: Option<&Value>, where_: &str, steps: &BTreeMap<String, Step>) -> Result<Vec<RunsOn>, GatewayError> {
    let Some(Value::Arr(items)) = raw else {
        return Err(invalid(format!("{where_}.runs_on must be a list")));
    };
    if items.is_empty() {
        return Err(invalid(format!("{where_}.runs_on must name at least one step")));
    }
    let mut served: Vec<RunsOn> = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let at = format!("{where_}.runs_on[{index}]");
        let Some(object) = item.as_object() else {
            return Err(invalid(format!("{at} must be an object")));
        };
        refuse_unknown_fields(object, &at, &RUNS_ON_FIELDS, "a field runs_on has")?;
        let step = require_string(object.get("step"), &format!("{at}.step"))?;
        if !steps.contains_key(&step) {
            return Err(invalid(format!("{at}.step names {step}, which steps does not state")));
        }
        if served.iter().any(|earlier| earlier.step == step) {
            return Err(invalid(format!("{at}.step names {step} twice")));
        }
        let id = object.get("id").map(|value| require_string(Some(value), &format!("{at}.id"))).transpose()?;
        let efforts = match object.get("efforts") {
            Some(Value::Str(word)) if word == UNKNOWN => Efforts::Unknown,
            Some(Value::Arr(_)) => Efforts::Levels(require_strings(object.get("efforts"), &format!("{at}.efforts"))?),
            _ => return Err(invalid(format!("{at}.efforts must be \"{UNKNOWN}\" or a list of levels"))),
        };
        served.push(RunsOn { step, id, efforts });
    }
    Ok(served)
}
