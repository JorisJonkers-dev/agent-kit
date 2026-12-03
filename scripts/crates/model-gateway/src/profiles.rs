//! Delegation profiles: one named profile owns the models a delegation may use
//! and the tool scope it runs with. A request may name a profile or narrow it,
//! never widen it. The repository data policy always wins: it is intersected
//! with the profile, and a profile left with no allowed model is an error,
//! never a silent fallback. The profiles come from the shipped defaults, which
//! `scripts/render_registry.py` renders from `registry/delegation-profiles.yaml`.

use crate::config::{CostClass, DelegationProfile, GatewayConfig, Tier, ToolList, ToolScope, TOOL_KINDS};
use crate::error::GatewayError;
use crate::json::{object, Object, Value};
use crate::policy::PolicyDecision;
use std::collections::{BTreeMap, BTreeSet};

/// What a request narrows a profile to; every field may only take something away.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Narrowing {
    pub models: Option<Vec<String>>,
    pub mcp: Option<Vec<String>>,
    pub skills: Option<Vec<String>>,
    pub plugins: Option<Vec<String>>,
    pub max_spend_usd: Option<f64>,
    /// The family of the writer whose work a critic reads; it is left out of the allowed models.
    pub writer_family: Option<String>,
}

impl Narrowing {
    fn tools(&self, kind: &str) -> Option<&Vec<String>> {
        match kind {
            "mcp" => self.mcp.as_ref(),
            "plugins" => self.plugins.as_ref(),
            _ => self.skills.as_ref(),
        }
    }

    /// The narrowing as the run's `input.json` holds it.
    pub fn to_json(&self) -> Value {
        let list = |items: &Vec<String>| Value::Arr(items.iter().map(|item| Value::str(item)).collect());
        let mut members: Vec<(&str, Value)> = Vec::new();
        if let Some(models) = &self.models {
            members.push(("models", list(models)));
        }
        for kind in ["mcp", "skills", "plugins"] {
            if let Some(items) = self.tools(kind) {
                members.push((kind, list(items)));
            }
        }
        if let Some(cap) = self.max_spend_usd {
            members.push(("max_spend_usd", Value::Num(cap)));
        }
        if let Some(family) = &self.writer_family {
            members.push(("writer_family", Value::str(family)));
        }
        object(members)
    }
}

const NARROWING_FIELDS: [&str; 6] = ["models", "mcp", "skills", "plugins", "max_spend_usd", "writer_family"];

/// Reads a request's narrowing, or says what is wrong with it.
pub fn read_narrowing(raw: Option<&Value>) -> Result<Option<Narrowing>, GatewayError> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let Some(object) = raw.as_object() else {
        return Err(GatewayError::invalid_input("narrow must be an object"));
    };
    if let Some((key, _)) = object.entries().into_iter().find(|(key, _)| !NARROWING_FIELDS.contains(key)) {
        return Err(GatewayError::invalid_input(format!("narrow.{key} is not a field; choose from {}", NARROWING_FIELDS.join(", "))));
    }
    let models = narrowing_list(object, "models")?;
    let mcp = narrowing_list(object, "mcp")?;
    let skills = narrowing_list(object, "skills")?;
    let plugins = narrowing_list(object, "plugins")?;
    let max_spend_usd = match object.get("max_spend_usd") {
        None => None,
        Some(Value::Num(cap)) if cap.is_finite() && *cap > 0.0 => Some(*cap),
        Some(_) => return Err(GatewayError::invalid_input("narrow.max_spend_usd must be a number above 0")),
    };
    let writer_family = match object.get("writer_family") {
        None => None,
        Some(Value::Str(family)) if !family.is_empty() => Some(family.clone()),
        Some(_) => return Err(GatewayError::invalid_input("narrow.writer_family must be a non-empty string")),
    };
    Ok(Some(Narrowing { models, mcp, skills, plugins, max_spend_usd, writer_family }))
}

fn narrowing_list(object: &Object, name: &str) -> Result<Option<Vec<String>>, GatewayError> {
    let Some(value) = object.get(name) else {
        return Ok(None);
    };
    let items: Option<Vec<String>> = match value {
        Value::Arr(items) => items.iter().map(|item| item.as_str().filter(|text| !text.is_empty()).map(str::to_string)).collect(),
        _ => None,
    };
    match items {
        Some(items) if name != "models" || !items.is_empty() => Ok(Some(items)),
        _ => Err(GatewayError::invalid_input(format!(
            "narrow.{name} must be a {}list of non-empty strings",
            if name == "models" { "non-empty " } else { "" }
        ))),
    }
}

/// One model a profile leaves a request, with what the delegate picks by.
#[derive(Clone, Debug, PartialEq)]
pub struct ProfileModel {
    pub client: String,
    pub model: String,
    pub family: String,
    pub tier: Option<Tier>,
    pub cost_class: CostClass,
}

impl ProfileModel {
    fn key(&self) -> String {
        format!("{}:{}", self.client, self.model)
    }

    fn to_json(&self) -> Value {
        object(vec![
            ("client", Value::str(&self.client)),
            ("cost_class", Value::str(self.cost_class.as_str())),
            ("family", Value::str(&self.family)),
            ("model", Value::str(&self.model)),
            ("tier", self.tier.map_or(Value::Null, |tier| Value::str(tier.as_str()))),
        ])
    }
}

/// The allowed models, cheapest first, or why there are none.
#[derive(Clone, Debug, PartialEq)]
pub struct Resolution {
    pub models: Vec<ProfileModel>,
    /// Set exactly when `models` is empty.
    pub error: Option<String>,
    /// Whether the error is the sum of the models' own refusals (a verdict names each), as opposed to a rule of the
    /// profile as a whole (its distinct families, the writer's family left unnamed), which no model's verdict states.
    pub per_model: bool,
}

impl Resolution {
    /// The refusal as a caller reads it: the models' verdicts follow an error they explain, and stand out of one they do not.
    pub fn refusal(&self, each: &[Verdict]) -> Option<String> {
        let error = self.error.as_ref()?;
        Some(if self.per_model { explain(error, each) } else { error.clone() })
    }
}

fn refused(message: impl Into<String>) -> GatewayError {
    GatewayError::new("profile-refused", message)
}

/// The named profile, or the refusal that says the defaults state no such profile.
pub fn require_profile<'a>(config: &'a GatewayConfig, name: &str) -> Result<&'a DelegationProfile, GatewayError> {
    config.profiles.get(name).ok_or_else(|| {
        let known: Vec<&str> = config.profiles.keys().map(String::as_str).collect();
        let known = if known.is_empty() { "none".to_string() } else { known.join(", ") };
        GatewayError::new("unknown-profile", format!("no delegation profile {name}: the defaults state {known}"))
    })
}

/// Refuses a narrowing that widens the profile: a model, a tool or a spend the profile does not give.
pub fn require_narrowing(profile: &DelegationProfile, narrow: Option<&Narrowing>) -> Result<(), GatewayError> {
    let Some(narrow) = narrow else {
        return Ok(());
    };
    let name = &profile.name;
    for key in narrow.models.iter().flatten() {
        if !profile.models.contains(key) {
            return Err(refused(format!(
                "narrow.models names {key}, which profile {name} does not allow: a request may narrow a profile, never widen it"
            )));
        }
    }
    for kind in TOOL_KINDS {
        let (Some(asked), ToolList::Only(given)) = (narrow.tools(kind), profile.tools.of(kind)) else {
            continue;
        };
        if let Some(extra) = asked.iter().find(|item| !given.contains(item)) {
            return Err(refused(format!(
                "narrow.{kind} names {extra}, which profile {name} does not grant (its {kind} scope is {}): a request may narrow a profile, never widen it",
                if given.is_empty() { "deny-all".to_string() } else { given.join(", ") }
            )));
        }
    }
    if let (Some(cap), Some(asked)) = (profile.max_spend_usd, narrow.max_spend_usd) {
        if asked > cap {
            return Err(refused(format!(
                "narrow.max_spend_usd {} is above profile {name}'s cap of {}: a request may narrow a profile, never widen it",
                crate::json::number_text(asked),
                crate::json::number_text(cap)
            )));
        }
    }
    Ok(())
}

/// The tool scope a run holds: the profile's, narrowed.
pub fn effective_tools(profile: &DelegationProfile, narrow: Option<&Narrowing>) -> ToolScope {
    let pick = |kind: &str| match narrow.and_then(|narrow| narrow.tools(kind)) {
        Some(items) => ToolList::Only(items.clone()),
        None => profile.tools.of(kind).clone(),
    };
    ToolScope { mcp: pick("mcp"), plugins: pick("plugins"), skills: pick("skills") }
}

/// The clients that run confined in a per-run home that holds no MCP server, skill or plugin (#903), and whose
/// escape probe in the harness matrix passes live: a deny-all scope holds for them, since the home has none to
/// load and the confinement reads nothing of the owner's beyond the client's own sign-in. Antigravity is not
/// here (its confinement grants the owner's `~/.gemini/config`, where its skills are), nor are Codex and Vibe
/// (their probe cells cannot run on this machine's profiles).
pub const CONFINED_CLIENTS: [&str; 3] = ["claude", "hermes", "opencode"];

/// The limit the chosen client cannot enforce, as a reason, or `None` when it can hold the scope. No client enforces
/// a list: a client in [`CONFINED_CLIENTS`] holds a scope that grants nothing, since its home has nothing to grant,
/// and every other client is unable to hold a restricted scope.
pub fn unenforceable(profile: &str, client: &str, tools: &ToolScope) -> Option<String> {
    let restricted: Vec<&str> = TOOL_KINDS.into_iter().filter(|kind| *tools.of(kind) != ToolList::Any).collect();
    if restricted.is_empty() {
        return None;
    }
    if CONFINED_CLIENTS.contains(&crate::run::harness_of(client)) {
        let granted: Vec<&str> = TOOL_KINDS.into_iter().filter(|kind| matches!(tools.of(kind), ToolList::Only(items) if !items.is_empty())).collect();
        if granted.is_empty() {
            return None;
        }
        return Some(format!(
            "profile {profile} grants {}, and {client} cannot enforce a list: its per-run home holds no MCP server, skill or plugin, so only a scope that grants none holds",
            granted.join(", ")
        ));
    }
    Some(format!(
        "profile {profile} restricts {} (a scope is deny-all unless the profile lists it), and {client} cannot enforce a tool scope",
        restricted.join(", ")
    ))
}

/// The tool scope a run holds, or `None` when it names no profile (or one the defaults do not state).
pub fn run_scope(config: &GatewayConfig, profile: Option<&str>, narrow: Option<&Narrowing>) -> Option<ToolScope> {
    config.profiles.get(profile?).map(|profile| effective_tools(profile, narrow))
}

/// A tool scope as the ledger and `models` write it: each kind a list of names, or `any`.
pub fn tools_json(scope: &ToolScope) -> Value {
    let list = |list: &ToolList| match list {
        ToolList::Any => Value::str("any"),
        ToolList::Only(items) => Value::Arr(items.iter().map(|item| Value::str(item)).collect()),
    };
    object(vec![("mcp", list(&scope.mcp)), ("plugins", list(&scope.plugins)), ("skills", list(&scope.skills))])
}

/// Why a model that a profile names is not usable now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Blocked {
    /// `policy`, `unavailable`, `provider-refused`, `effort`, `absent` or `not-free`.
    pub kind: &'static str,
    pub reason: String,
}

/// What is known about the models profiles name beyond the data policy: the ones that cannot be used now, by
/// `<client>:<model>` key, and why.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Standing {
    pub blocked: BTreeMap<String, Blocked>,
}

/// What a request does to one model of a profile: it is allowed, or refused for one reason.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Verdict {
    pub model: String,
    pub allowed: bool,
    /// `policy`, `unavailable`, `provider-refused`, `absent`, `not-free`, `not-on-harness`, `not-in-narrow-set`, `pinned`,
    /// `writer-family` or `profile` (the rule of the profile as a whole); empty for an allowed model.
    pub kind: &'static str,
    pub reason: String,
}

impl Verdict {
    pub fn to_json(&self) -> Value {
        let mut members = vec![("allowed", Value::Bool(self.allowed)), ("model", Value::str(&self.model))];
        if !self.allowed {
            members.push(("kind", Value::str(self.kind)));
            members.push(("reason", Value::str(&self.reason)));
        }
        object(members)
    }
}

/// Whether a model of the profile runs on the harness the caller named.
fn runs_on_harness(key: &str, harness: &str) -> bool {
    key.split_once(':').is_some_and(|(client, model)| {
        if harness == crate::run::HERMES {
            client == "opencode" && model.split_once('/').is_some_and(|(provider, group)| crate::run::hermes_model_of(provider, group).is_some())
        } else {
            client == harness
        }
    })
}

/// What happens to each model a profile names, for one request: refused for the first reason that applies (it is
/// outside the narrowed set, it is blocked now, the data policy does not permit it, it is not on the harness, it
/// is the writer's family), or allowed. `available` is what the data policy permits.
pub fn verdicts(
    profile: &DelegationProfile,
    available: &[ProfileModel],
    policy_reason: &str,
    narrow: Option<&Narrowing>,
    harness: Option<&str>,
    standing: &Standing,
) -> Vec<Verdict> {
    let refuse = |key: &String, kind: &'static str, reason: String| Verdict { model: key.clone(), allowed: false, kind, reason };
    profile
        .models
        .iter()
        .map(|key| {
            if narrow.and_then(|narrow| narrow.models.as_ref()).is_some_and(|asked| !asked.contains(key)) {
                return refuse(key, "not-in-narrow-set", "the request narrows the profile to other models".to_string());
            }
            if let Some(pin) = profile.pin.as_ref().filter(|pin| *pin != key) {
                return refuse(key, "pinned", format!("the profile is pinned to {pin}"));
            }
            if let Some(blocked) = standing.blocked.get(key) {
                return refuse(key, blocked.kind, blocked.reason.clone());
            }
            let Some(model) = available.iter().find(|model| model.key() == *key) else {
                return refuse(key, "policy", format!("not permitted for this run: {policy_reason}"));
            };
            if harness.is_some_and(|harness| !runs_on_harness(key, harness)) {
                let named = harness.unwrap_or_default();
                return refuse(key, "not-on-harness", format!("it runs on {}, not on the {named} harness", model.client));
            }
            if profile.exclude_writer_family == Some(true) && narrow.and_then(|narrow| narrow.writer_family.as_ref()).is_some_and(|writer| *writer == model.family) {
                return refuse(key, "writer-family", format!("the profile leaves out the writer's family, {}", model.family));
            }
            Verdict { model: key.clone(), allowed: true, kind: "", reason: String::new() }
        })
        .collect()
}

/// `headline`, then each model of the profile with why it was refused, and which would be allowed:
/// `a (policy: ...); b (unavailable: ...). Would be allowed: c.`
pub fn explain(headline: &str, verdicts: &[Verdict]) -> String {
    let refused: Vec<String> = verdicts.iter().filter(|verdict| !verdict.allowed).map(|verdict| format!("{} ({}: {})", verdict.model, verdict.kind, verdict.reason)).collect();
    let allowed: Vec<&str> = verdicts.iter().filter(|verdict| verdict.allowed).map(|verdict| verdict.model.as_str()).collect();
    let refused = if refused.is_empty() { "none".to_string() } else { refused.join("; ") };
    let allowed = if allowed.is_empty() { "none".to_string() } else { allowed.join(", ") };
    format!("{headline}. Refused: {refused}. Would be allowed: {allowed}")
}

/// The models of the profile a request may use. `available` is what the data policy permits (and, for a
/// listing, what is usable now), so the policy is the intersection; a profile with nothing left is an error
/// with its reason. With `for_run`, a profile that leaves out the writer's family needs the writer's family named.
pub fn resolve_profile(profile: &DelegationProfile, available: &[ProfileModel], policy_reason: &str, narrow: Option<&Narrowing>, for_run: bool) -> Resolution {
    let name = &profile.name;
    let asked = narrow.and_then(|narrow| narrow.models.as_ref()).unwrap_or(&profile.models);
    let pinned = profile.pin.as_ref().map_or(String::new(), |pin| format!(" (pinned to {pin})"));
    let wanted: Vec<&String> = profile.models.iter().filter(|key| asked.contains(key) && profile.pin.as_ref().is_none_or(|pin| pin == *key)).collect();
    let permitted: Vec<ProfileModel> =
        wanted.iter().filter_map(|key| available.iter().find(|model| model.key() == **key)).cloned().collect();
    let failed = |error: String| Resolution { models: Vec::new(), error: Some(error), per_model: true };
    let whole = |error: String| Resolution { models: Vec::new(), error: Some(error), per_model: false };
    if permitted.is_empty() {
        return failed(format!(
            "profile {name} has no allowed model{pinned}: none of its {} models is both usable now and permitted by the data policy ({policy_reason})",
            wanted.len()
        ));
    }
    let mut left = permitted;
    if profile.exclude_writer_family == Some(true) {
        match narrow.and_then(|narrow| narrow.writer_family.as_ref()) {
            None if for_run => {
                return whole(format!("profile {name} leaves out the writer's family, so the request must name it as narrow.writer_family"));
            }
            None => {}
            Some(writer) => {
                left.retain(|model| model.family != *writer);
                if left.is_empty() {
                    return failed(format!("profile {name} has no allowed model once the writer's family {writer} is left out"));
                }
            }
        }
    }
    let families: BTreeSet<&str> = left.iter().map(|model| model.family.as_str()).collect();
    if let Some(distinct) = profile.distinct_families {
        if (families.len() as f64) < distinct {
            let seen: Vec<&str> = families.into_iter().collect();
            return whole(format!(
                "profile {name} needs {} distinct families but only {} remain ({})",
                crate::json::number_text(distinct),
                seen.len(),
                seen.join(", ")
            ));
        }
    }
    left.sort_by_key(|model| {
        let tier = model.tier.map_or(Tier::ALL.len(), |tier| Tier::ALL.iter().position(|candidate| *candidate == tier).unwrap_or(0));
        let cost = CostClass::ALL.iter().position(|candidate| *candidate == model.cost_class).unwrap_or(0);
        (cost, tier, profile.models.iter().position(|key| *key == model.key()))
    });
    Resolution { models: left, error: None, per_model: false }
}

/// What a run is held to beyond the data policy: the models the machine's ledger holds unavailable now (`standing`),
/// and the profile's models the gateway's catalogue does not name at all, which are absent whatever else is true.
fn run_standing(config: &GatewayConfig, profile: &DelegationProfile, standing: &Standing) -> Standing {
    let mut standing = standing.clone();
    for key in &profile.models {
        let known = key.split_once(':').is_some_and(|(client, model)| config.models.iter().any(|entry| entry.client == client && entry.model == model));
        if !known {
            standing.blocked.entry(key.clone()).or_insert_with(|| Blocked { kind: "absent", reason: "not in the gateway's catalogue: the profile names a model that left it".to_string() });
        }
    }
    standing
}

/// The models a run's profile leaves it for the repository the decision was made about: the catalogue's models
/// the data policy permits and the ledger does not hold unavailable, cut to the profile's (narrowed) models.
pub fn profile_models(config: &GatewayConfig, decision: &PolicyDecision, name: &str, narrow: Option<&Narrowing>, standing: &Standing) -> Result<Resolution, GatewayError> {
    let profile = require_profile(config, name)?;
    require_narrowing(profile, narrow)?;
    let standing = run_standing(config, profile, standing);
    let available: Vec<ProfileModel> = catalogue_available(config, decision).into_iter().filter(|model| !standing.blocked.contains_key(&model.key())).collect();
    let mut resolution = resolve_profile(profile, &available, &decision.reason, narrow, true);
    resolution.error = resolution.refusal(&verdicts(profile, &catalogue_available(config, decision), &decision.reason, narrow, None, &standing));
    Ok(resolution)
}

/// The catalogue's models the data policy permits, as a profile picks among them.
fn catalogue_available(config: &GatewayConfig, decision: &PolicyDecision) -> Vec<ProfileModel> {
    let permitted: BTreeSet<(&str, &str)> =
        decision.permissions.iter().filter(|permission| permission.permitted).map(|permission| (permission.client.as_str(), permission.model.as_str())).collect();
    config
        .models
        .iter()
        .filter(|entry| permitted.contains(&(entry.client.as_str(), entry.model.as_str())))
        .filter_map(|entry| {
            let client = config.clients.get(&entry.client)?;
            Some(ProfileModel { client: entry.client.clone(), model: entry.model.clone(), family: entry.family.clone(), tier: Some(entry.tier), cost_class: client.cost_class })
        })
        .collect()
}

/// Holds a run to its profile, or refuses it with the reason: the profile leaves no allowed model for the
/// repository, the client model is not one of them, the request widens the profile, or the profile's tool scope
/// names a limit the client cannot enforce.
#[allow(clippy::too_many_arguments)]
pub fn hold_to_profile(
    config: &GatewayConfig,
    decision: &PolicyDecision,
    name: &str,
    narrow: Option<&Narrowing>,
    client: &str,
    model: &str,
    provider: Option<&str>,
    standing: &Standing,
) -> Result<(), GatewayError> {
    let resolution = profile_models(config, decision, name, narrow, standing)?;
    if let Some(error) = resolution.error {
        return Err(refused(error));
    }
    // A Hermes run on a LiteLLM route's provider runs the model the profile allows on that route's OpenCode provider.
    let hermes_as = if client == crate::run::HERMES { provider.and_then(|provider| crate::run::hermes_model_of(provider, model)) } else { None };
    let (allowed_as, allowed_model) = match &hermes_as {
        Some(opencode_model) => ("opencode", opencode_model.as_str()),
        None => (client, model),
    };
    if !resolution.models.iter().any(|allowed| allowed.client == allowed_as && allowed.model == allowed_model) {
        let profile = require_profile(config, name)?;
        let each = verdicts(profile, &catalogue_available(config, decision), &decision.reason, narrow, None, &run_standing(config, profile, standing));
        let outside = if profile.models.contains(&format!("{client}:{model}")) { "" } else { " (it is not one of the profile's models)" };
        return Err(refused(explain(&format!("{client}:{model} is not allowed by profile {name} here{outside}"), &each)));
    }
    let profile = require_profile(config, name)?;
    if profile.unenforced_clients.as_ref().is_some_and(|clients| clients.iter().any(|named| named == client)) {
        return Ok(());
    }
    match unenforceable(name, client, &effective_tools(profile, narrow)) {
        Some(reason) => Err(refused(reason)),
        None => Ok(()),
    }
}

/// Every profile, by name, as `models` lists it: what it allows among the models `models` lists as permitted
/// (the repository's data policy and what is usable now), or why it allows nothing.
pub fn list_profiles(config: &GatewayConfig, permitted: &[ProfileModel], policy_reason: &str, standing: &Standing) -> Value {
    let strings = |items: &[String]| Value::Arr(items.iter().map(|item| Value::str(item)).collect());
    Value::Arr(
        config
            .profiles
            .values()
            .map(|profile| {
                let resolution = resolve_profile(profile, permitted, policy_reason, None, false);
                let mut each = verdicts(profile, permitted, policy_reason, None, None, standing);
                // A rule of the profile as a whole that leaves it no model leaves none of the models allowed either.
                if let (Some(error), false) = (&resolution.error, resolution.per_model) {
                    for verdict in each.iter_mut().filter(|verdict| verdict.allowed) {
                        *verdict = Verdict { model: verdict.model.clone(), allowed: false, kind: "profile", reason: error.clone() };
                    }
                }
                let stale: Vec<Value> = each.iter().filter(|verdict| verdict.kind == "absent").map(|verdict| Value::str(&verdict.model)).collect();
                let mut members = vec![
                    ("description", Value::str(&profile.description)),
                    ("models", Value::Arr(resolution.models.iter().map(ProfileModel::to_json).collect())),
                    ("model_status", Value::Arr(each.iter().map(Verdict::to_json).collect())),
                    ("name", Value::str(&profile.name)),
                    ("tools", tools_json(&profile.tools)),
                ];
                if !stale.is_empty() {
                    members.push(("stale", Value::Arr(stale)));
                }
                members.extend(profile.pin.as_deref().map(|pin| ("pin", Value::str(pin))));
                members.extend(profile.ladder.as_deref().map(|ladder| ("ladder", strings(ladder))));
                members.extend(profile.distinct_families.map(|count| ("distinct_families", Value::Num(count))));
                members.extend(profile.exclude_writer_family.map(|flag| ("exclude_writer_family", Value::Bool(flag))));
                members.extend(profile.max_spend_usd.map(|cap| ("max_spend_usd", Value::Num(cap))));
                members.extend(profile.unenforced_clients.as_deref().map(|clients| ("unenforced_clients", strings(clients))));
                members.extend(resolution.error.as_deref().map(|error| ("error", Value::str(error))));
                object(members)
            })
            .collect(),
    )
}
