//! Tests for the chain data model (`chain_config`) and the planner over it (`chain`), and the `plan` command.

use super::config::{home_env, runtime, StubFiles, StubGit};
use crate::chain::{listing_json, plan, plan_command, ChainPlan, Conditions, Data, Skip};
use crate::chain_config::{BoundTo, ChainConfig, Efforts, TierEntry};
use crate::config_parse::parse_defaults;
use crate::error::GatewayError;
use crate::json::{parse, Object, Value};
use crate::policy::DataScope;
use crate::run::RunMode;
use std::collections::BTreeMap;

const ACCOUNTS: &str = r#"{
"plan": {"bound_to": "vibe", "cap": 100, "cap_unit": "units-per-month", "cost_class": "subsidised"},
"go": {"bound_to": "opencode", "cap": 40, "cap_unit": "units-per-30-days", "cost_class": "subsidised"},
"pool": {"bound_to": "any", "cost_class": "free"},
"google": {"bound_to": "agy", "cost_class": "subsidised"}
}"#;

const STEPS: &str = r#"{
"vibe-plan": {"client": "vibe", "route": "proxy", "target": "vibe/{id}", "key": "K", "provider": "litellm-vibe-cli", "accounts": ["plan"], "cost_class": "subsidised", "data_scope": "any", "modes": ["read-only", "write"], "inline_only": false},
"go": {"client": "opencode", "route": "proxy", "target": "go/{id}", "accounts": ["go"], "cost_class": "subsidised", "data_scope": "any", "modes": ["read-only", "write"], "inline_only": false},
"free": {"client": "opencode", "route": "proxy", "target": "free/{id}", "accounts": ["pool"], "cost_class": "free", "data_scope": "public", "modes": ["read-only", "write"], "inline_only": false},
"agy": {"client": "agy", "route": "direct", "target": "{id}", "accounts": ["google"], "cost_class": "subsidised", "data_scope": "any", "modes": ["read-only", "write"], "inline_only": true},
"ro": {"client": "opencode", "route": "direct", "target": "ro/{id}", "accounts": ["pool"], "cost_class": "free", "data_scope": "any", "modes": ["read-only"], "inline_only": false}
}"#;

const CHAINS: &str = r#"{
"templates": {"paid": ["vibe-plan", "go", "agy", "ro"], "free": ["free"], "auto": ["free", "vibe-plan", "go"]},
"tiers": {"tier-a": [{"step": "go", "model": "m"}, {"tier": "tier-b"}], "tier-b": [{"step": "free", "model": "m"}, {"step": "go", "model": "nope"}]}
}"#;

const MODELS: &str = r#"[
{"model": "m", "family": "f", "aliases": ["mm"], "runs_on": [{"step": "vibe-plan", "efforts": ["low", "high"]}, {"step": "go", "id": "m-go", "efforts": "unknown"}, {"step": "free", "efforts": "unknown"}, {"step": "ro", "efforts": "unknown"}]},
{"model": "o", "family": "f", "opt_in_only": true, "runs_on": [{"step": "go", "efforts": "unknown"}]},
{"model": "g", "family": "google", "runs_on": [{"step": "agy", "id": "g-flash", "efforts": ["low"]}]}
]"#;

/// The four sections, as text, for a test to change before it reads them.
#[derive(Clone)]
struct Sections {
    accounts: String,
    steps: String,
    chains: String,
    models: String,
}

fn sections() -> Sections {
    Sections { accounts: ACCOUNTS.into(), steps: STEPS.into(), chains: CHAINS.into(), models: MODELS.into() }
}

impl Sections {
    fn document(&self) -> String {
        format!(
            r#"{{"version": 1,
"clients": {{
  "vibe": {{"binary": "vibe", "cost_class": "subsidised", "model_source": "live"}},
  "opencode": {{"binary": "opencode", "cost_class": "metered-personal", "model_source": "live"}},
  "agy": {{"binary": "agy", "cost_class": "subsidised", "model_source": "live"}}
}},
"models": [],
"settings": {{"availability_window_minutes": 60, "max_batch_delegations": 50, "max_parallel_per_client": 3,
  "metered_personal_caps": {{"per_day_usd": 5, "per_workflow_usd": 2}},
  "output_allowance_tokens": {{"frontier": 16000, "hard": 6000, "routine": 2000, "trivial": 500}},
  "plan_warning_ratio": 0.8, "summary_max_chars": 1500}},
"accounts": {}, "steps": {}, "chains": {}, "chain_models": {}}}"#,
            self.accounts, self.steps, self.chains, self.models
        )
    }

    fn read(&self) -> Result<ChainConfig, GatewayError> {
        parse_defaults(&parse(&self.document()).expect("the fixture is JSON")).map(|config| config.chains)
    }
}

fn chains() -> ChainConfig {
    sections().read().expect("the fixture chains")
}

/// The message of the refusal a changed section earns.
fn refused(section: &str, from: &str, to: &str) -> String {
    let mut changed = sections();
    let text = match section {
        "accounts" => &mut changed.accounts,
        "steps" => &mut changed.steps,
        "chains" => &mut changed.chains,
        _ => &mut changed.models,
    };
    assert_eq!(text.matches(from).count(), 1, "{from} is not one place in {section}");
    *text = text.replacen(from, to, 1);
    match changed.read() {
        Ok(_) => panic!("{section}: {from} -> {to} was accepted"),
        Err(error) => {
            assert_eq!(error.code, "invalid-config");
            error.message
        }
    }
}

fn conditions(mode: Option<RunMode>, effort: Option<&str>, data: Data) -> Conditions {
    Conditions { mode, effort: effort.map(str::to_string), data, blocked: BTreeMap::new() }
}

fn planned(address: &str, conditions: &Conditions) -> ChainPlan {
    plan(&chains(), address, conditions).expect("the plan")
}

fn skips(chain: &ChainPlan) -> Vec<(&str, Option<&str>)> {
    chain.steps.iter().map(|step| (step.step.as_str(), step.skip.map(Skip::as_str))).collect()
}

fn failure(address: &str) -> GatewayError {
    plan(&chains(), address, &Conditions::listing()).expect_err("the address is refused")
}

fn without_chains(text: &str) -> Value {
    let mut raw = parse(text).unwrap();
    let Value::Obj(object) = &mut raw else { unreachable!() };
    for key in ["accounts", "steps", "chains", "chain_models"] {
        object.remove(key);
    }
    raw
}

// ------------------------------------------------------------------ reading the data

#[test]
fn the_fixture_chains_are_read_whole() {
    let config = chains();
    assert_eq!(config.accounts["plan"].bound_to, BoundTo::Client("vibe".into()));
    assert_eq!(config.accounts["plan"].cap, Some((100.0, "units-per-month".to_string())));
    assert_eq!(config.accounts["pool"].bound_to, BoundTo::Any);
    assert_eq!(config.accounts["pool"].cap, None);
    assert_eq!(config.steps["vibe-plan"].key.as_deref(), Some("K"));
    assert_eq!(config.steps["go"].key, None);
    assert!(config.steps["free"].public_only && config.steps["agy"].inline_only);
    assert_eq!(config.steps["ro"].modes, vec![RunMode::ReadOnly]);
    assert_eq!(config.templates["free"], vec!["free".to_string()]);
    assert_eq!(config.tiers["tier-a"][1], TierEntry::Tier("tier-b".into()));
    assert!(config.models[1].opt_in_only);
    assert_eq!(config.models[0].runs_on[0].efforts, Efforts::Levels(vec!["low".into(), "high".into()]));
    assert!(!config.is_empty());
}

#[test]
fn a_bound_account_allows_only_its_client_and_any_allows_all() {
    assert!(BoundTo::Any.allows("agy") && BoundTo::Client("vibe".into()).allows("vibe"));
    assert!(!BoundTo::Client("vibe".into()).allows("opencode"));
}

#[test]
fn a_route_names_itself() {
    let config = chains();
    assert_eq!((config.steps["go"].route.as_str(), config.steps["agy"].route.as_str()), ("proxy", "direct"));
}

#[test]
fn defaults_with_no_chain_sections_state_no_chains() {
    let raw = without_chains(&sections().document());
    assert!(parse_defaults(&raw).unwrap().chains.is_empty());
}

#[test]
fn a_section_beside_the_others_is_needed() {
    let mut raw = parse(&sections().document()).unwrap();
    let Value::Obj(object) = &mut raw else { unreachable!() };
    object.remove("steps");
    assert!(parse_defaults(&raw).unwrap_err().message.contains("steps is needed beside accounts, steps, chains, chain_models"));
}

#[test]
fn the_shipped_defaults_state_every_family_of_the_layout() {
    let config = parse_defaults(&parse(crate::SHIPPED_DEFAULTS).unwrap()).expect("the shipped defaults").chains;
    let shape = |address: &str| {
        let chain = plan(&config, address, &Conditions::listing()).expect("the address");
        chain.steps.iter().filter(|step| step.skip.is_none()).map(|step| step.route.clone().unwrap()).collect::<Vec<_>>()
    };
    assert_eq!(shape("paid/deepseek-flash"), ["direct:mistral/deepseek-v4-1-flash-1017", "direct:mistral/deepseek-v4-1-flash-1017", "proxy:opencode-go/deepseek-v4.1-flash", "proxy:vibe-api/deepseek-v4.1-flash"]);
    assert_eq!(shape("paid/glm-flash").len(), 4);
    assert_eq!(shape("paid/glm-5.3"), ["direct:mistral/zai-glm-5-3", "direct:mistral/zai-glm-5-3", "proxy:vibe-api/glm-5.3"]);
    assert_eq!(shape("paid/mistral-large"), ["direct:mistral/mistral-large-4", "direct:mistral/mistral-large-4", "proxy:vibe-api/mistral-large-4"]);
    assert_eq!(shape("paid/mistral-flash"), ["direct:mistral/mistral-5-flash", "direct:mistral/mistral-5-flash", "proxy:vibe-api/mistral-5-flash"]);
    // Mistral bills a Vibe key that comes through the proxy as API use, so no chain takes that step.
    assert!(config.templates.values().flatten().all(|step| step != "vibe-proxy"));
    assert_eq!(shape("paid/kimi-k2.7-code"), ["proxy:opencode-go/kimi-k2.7-code"]);
    assert_eq!(shape("paid/gemini-flash"), ["direct:gemini-3.8-flash"]);
    assert_eq!(shape("free/glm-flash"), ["proxy:free/glm-5.3-flash"]);
    assert_eq!(shape("free/deepseek-flash"), ["proxy:free/deepseek-v4.1-flash", "direct:opencode/deepseek-v4.1-flash-free"]);
    assert_eq!(shape("free/hy4-flash"), ["direct:opencode/hy4-flash-free"]);
    assert_eq!(shape("free/flint"), ["direct:opencode/flint-40b-free"]);
    assert_eq!(shape("auto/deepseek-flash").len(), 6);
    assert_eq!(shape("auto/glm-5.3"), shape("paid/glm-5.3"));
    assert_eq!(shape("local/qwen3:32b"), ["proxy:local/qwen3:32b"]);
    for tier in ["tier-vibe", "tier-go-cheap", "tier-strong-open", "tier-review", "tier-free"] {
        assert!(!plan(&config, tier, &Conditions::listing()).unwrap().steps.is_empty(), "{tier}");
    }
    let strong = plan(&config, "tier-strong-open", &Conditions::listing()).unwrap();
    let not_served: Vec<_> = strong.steps.iter().filter(|step| step.skip == Some(Skip::NotServed)).map(|step| step.model.as_str()).collect();
    assert_eq!(not_served, ["kimi-k3.1-pro", "qwen4-max"]);
    let go_only = plan(&config, "paid/glm-5.3", &Conditions::listing()).unwrap();
    assert!(skips(&go_only).contains(&("go", Some("not-served"))));
}

#[test]
fn the_shipped_accounts_are_bound_and_capped_as_the_layout_says() {
    let config = parse_defaults(&parse(crate::SHIPPED_DEFAULTS).unwrap()).unwrap().chains;
    for (account, bound, cap) in [
        ("vibe", "vibe", 255.0),
        ("vibe-study", "vibe", 127.0),
        ("opencode-go", "opencode", 40.0),
        ("vibe-api", "", 25.5),
        ("vibe-study-api", "", 12.7),
    ] {
        let found = &config.accounts[account];
        assert_eq!(found.cap.as_ref().map(|cap| cap.0), Some(cap), "{account}");
        assert_eq!(found.bound_to, if bound.is_empty() { BoundTo::Any } else { BoundTo::Client(bound.into()) }, "{account}");
    }
    assert_eq!(config.accounts["opencode-go"].cap.as_ref().unwrap().1, "units-per-30-days");
}

#[test]
fn a_section_that_is_not_an_object_is_refused() {
    let mut changed = sections();
    changed.accounts = "[]".into();
    assert!(changed.read().unwrap_err().message.contains("accounts must be an object keyed by id"));
    let mut changed = sections();
    changed.steps = r#"{"go": 1}"#.into();
    assert!(changed.read().unwrap_err().message.contains("steps.go must be an object"));
    let mut changed = sections();
    changed.chains = "1".into();
    assert!(changed.read().unwrap_err().message.contains("chains must be an object"));
    let mut changed = sections();
    changed.models = "{}".into();
    assert!(changed.read().unwrap_err().message.contains("chain_models must be a list"));
}

#[test]
fn a_bad_account_is_refused_with_what_is_wrong() {
    assert!(refused("accounts", r#""cap": 100,"#, r#""cap": 100, "kind": 1,"#).contains("accounts.plan.kind is not a field an account has"));
    assert!(refused("accounts", r#""bound_to": "vibe""#, r#""bound_to": "codexx""#).contains("accounts.plan.bound_to must be any or a client, not codexx"));
    assert!(refused("accounts", r#""bound_to": "vibe""#, r#""bound_to": 1"#).contains("accounts.plan.bound_to must be a non-empty string"));
    assert!(refused("accounts", r#""cap": 100,"#, "").contains("accounts.plan.cap must be a number"));
    assert!(refused("accounts", r#""cap": 100"#, r#""cap": 0"#).contains("accounts.plan.cap must be above 0"));
    assert!(refused("accounts", r#""units-per-month""#, r#""eur""#).contains("accounts.plan.cap_unit must be one of units-per-month, units-per-30-days"));
    assert!(refused("accounts", r#""cost_class": "free""#, r#""cost_class": "gold""#).contains("accounts.pool.cost_class must be one of free, subsidised"));
}

#[test]
fn a_bad_step_is_refused_with_what_is_wrong() {
    assert!(refused("steps", r#""key": "K""#, r#""key": "K", "colour": 1"#).contains("steps.vibe-plan.colour is not a field a step has"));
    assert!(refused("steps", r#""client": "vibe""#, r#""client": "codexx""#).contains("steps.vibe-plan.client codexx is not a client"));
    assert!(refused("steps", r#""route": "direct", "target": "ro/{id}""#, r#""route": "tunnel", "target": "ro/{id}""#).contains("steps.ro.route must be one of proxy, direct"));
    assert!(refused("steps", r#""target": "vibe/{id}""#, r#""target": "vibe""#).contains("steps.vibe-plan.target must contain {id}"));
    assert!(refused("steps", r#""target": "ro/{id}""#, r#""target": "ro/{id}", "key": "K""#).contains("steps.ro: a direct step names a key only for vibe; opencode signs in itself"));
    assert!(refused("steps", r#""key": "K""#, r#""key": 1"#).contains("steps.vibe-plan.key must be a non-empty string"));
    assert!(refused("steps", r#""accounts": ["plan"]"#, r#""accounts": []"#).contains("steps.vibe-plan.accounts must name at least one account"));
    assert!(refused("steps", r#""accounts": ["plan"]"#, r#""accounts": ["ghost"]"#).contains("names ghost, which accounts does not state"));
    assert!(refused("steps", r#""accounts": ["plan"]"#, r#""accounts": ["go"]"#).contains("account go is bound to another client than vibe"));
    assert!(refused("steps", r#""data_scope": "public""#, r#""data_scope": "private""#).contains("steps.free.data_scope must be one of any, public"));
    assert!(refused("steps", r#""modes": ["read-only"]"#, r#""modes": []"#).contains("steps.ro.modes must name at least one mode"));
    assert!(refused("steps", r#""modes": ["read-only"]"#, r#""modes": ["delete"]"#).contains("steps.ro.modes must be one of read-only, write"));
    assert!(refused("steps", r#""inline_only": true"#, r#""inline_only": "yes""#).contains("steps.agy.inline_only must be true or false"));
    assert!(refused("steps", r#""accounts": ["google"], "cost_class": "subsidised""#, r#""accounts": ["google"], "cost_class": "cheap""#).contains("steps.agy.cost_class must be one of"));
}

#[test]
fn bad_templates_are_refused() {
    assert!(refused("chains", r#""templates": {"#, r#""colour": 1, "templates": {"#).contains("chains.colour is not a field chains has"));
    assert!(refused("chains", r#""templates": {"paid""#, r#""templates": {"cheap""#).contains("chains.templates.cheap is not a pricing; choose from free, paid, auto, local"));
    assert!(refused("chains", r#""free": ["free"]"#, r#""free": ["ghost"]"#).contains("chains.templates.free names the step ghost"));
    assert!(refused("chains", r#""free": ["free"]"#, r#""free": "free""#).contains("chains.templates.free must be a list of non-empty strings"));
}

#[test]
fn a_chains_section_without_its_tiers_is_refused() {
    let mut changed = sections();
    changed.chains = r#"{"templates": {}}"#.into();
    assert!(changed.read().unwrap_err().message.contains("chains.tiers must be an object"));
}

#[test]
fn two_plans_of_one_request_are_equal_and_a_different_request_is_not() {
    let asked = conditions(Some(RunMode::Write), Some("low"), Data::Public);
    assert_eq!(planned("paid/mm", &asked), planned("paid/mm", &asked));
    assert_ne!(planned("paid/mm", &asked), planned("paid/mm", &Conditions::listing()));
}

#[test]
fn a_bad_tier_is_refused_with_what_is_wrong() {
    assert!(refused("chains", r#""tier-a": ["#, r#""other": ["#).contains("must be named tier-<name>"));
    assert!(refused("chains", r#""tier-b": [{"step": "free", "model": "m"}, {"step": "go", "model": "nope"}]"#, r#""tier-b": 1"#).contains("chains.tiers.tier-b must be a list"));
    assert!(refused("chains", r#"{"tier": "tier-b"}"#, "7").contains("chains.tiers.tier-a[1] must be an object"));
    assert!(refused("chains", r#"{"tier": "tier-b"}"#, r#"{"tier": "tier-b", "x": 1}"#).contains("is not a field a tier include has"));
    assert!(refused("chains", r#"{"step": "go", "model": "m"}"#, r#"{"step": "go", "model": "m", "x": 1}"#).contains("is not a field a tier slot has"));
    assert!(refused("chains", r#"{"step": "go", "model": "m"}"#, r#"{"step": "ghost", "model": "m"}"#).contains("chains.tiers.tier-a[0].step names ghost"));
    assert!(refused("chains", r#"{"tier": "tier-b"}"#, r#"{"tier": "tier-z"}"#).contains("includes tier-z, which chains.tiers does not state"));
    assert!(refused("chains", r#"{"step": "go", "model": "nope"}]"#, r#"{"tier": "tier-a"}]"#).contains("includes tier-a, which includes it back"));
    assert!(refused("chains", r#""tier-a": [{"step": "go", "model": "m"}, {"tier": "tier-b"}]"#, r#""tier-a": []"#).contains("hold at least one entry"));
}

#[test]
fn a_bad_chain_model_is_refused_with_what_is_wrong() {
    assert!(refused("models", r#""family": "google""#, r#""family": "google", "x": 1"#).contains("is not a field a chain model has"));
    assert!(refused("models", r#""model": "g""#, r#""model": 1"#).contains("chain_models[2].model must be a non-empty string"));
    assert!(refused("models", r#""aliases": ["mm"]"#, r#""aliases": "mm""#).contains("chain_models[0].aliases must be a list of non-empty strings"));
    assert!(refused("models", r#""opt_in_only": true"#, r#""opt_in_only": 1"#).contains("chain_models[1].opt_in_only must be true or false"));
    assert!(refused("models", r#""opt_in_only": true"#, r#""opt_in_only": true, "aliases": ["oo"]"#).contains("an opt-in model is reached by its exact id"));
    assert!(refused("models", r#""model": "o""#, r#""model": "mm""#).contains("the name mm is already another chain model's"));
    let g_runs = r#""runs_on": [{"step": "agy", "id": "g-flash", "efforts": ["low"]}]"#;
    assert!(refused("models", g_runs, r#""runs_on": 1"#).contains("chain_models[2].runs_on must be a list"));
    assert!(refused("models", g_runs, r#""runs_on": []"#).contains("chain_models[2].runs_on must name at least one step"));
    assert!(refused("models", g_runs, r#""runs_on": [3]"#).contains("chain_models[2].runs_on[0] must be an object"));
    assert!(refused("models", r#""id": "g-flash""#, r#""id": "g-flash", "x": 1"#).contains("is not a field runs_on has"));
    assert!(refused("models", r#""step": "agy""#, r#""step": "ghost""#).contains("runs_on[0].step names ghost"));
    assert!(refused("models", r#"{"step": "ro", "efforts": "unknown"}"#, r#"{"step": "free", "efforts": "unknown"}"#).contains("names free twice"));
    assert!(refused("models", r#""id": "g-flash""#, r#""id": 1"#).contains("runs_on[0].id must be a non-empty string"));
    assert!(refused("models", r#""efforts": ["low"]"#, r#""efforts": "some""#).contains(r#"efforts must be "unknown" or a list of levels"#));
    let mut not_object = sections();
    not_object.models = "[7]".into();
    assert!(not_object.read().unwrap_err().message.contains("chain_models[0] must be an object"));
}

// ------------------------------------------------------------------ the address

#[test]
fn an_address_is_a_pricing_and_a_model_by_alias_or_id() {
    let by_alias = planned("paid/mm", &Conditions::listing());
    let by_id = planned("paid/m", &Conditions::listing());
    assert_eq!(by_alias.model.as_deref(), Some("m"));
    assert_eq!(by_alias.steps, by_id.steps);
    assert_eq!(by_alias.pricing.as_deref(), Some("paid"));
    assert_eq!(skips(&by_alias), [("vibe-plan", None), ("go", None), ("agy", Some("not-served")), ("ro", None)]);
}

#[test]
fn a_step_reports_the_route_it_would_use_with_the_models_id_there() {
    let chain = planned("paid/mm", &Conditions::listing());
    let routes: Vec<_> = chain.steps.iter().map(|step| step.route.as_deref()).collect();
    assert_eq!(routes, [Some("proxy:vibe/m"), Some("proxy:go/m-go"), None, Some("direct:ro/m")]);
    assert_eq!(chain.steps[1].accounts, ["go"]);
    assert_eq!((chain.steps[0].cost_class, chain.steps[0].data_scope), ("subsidised", "any"));
}

#[test]
fn an_opt_in_model_is_reached_by_its_exact_id() {
    assert_eq!(planned("paid/o", &Conditions::listing()).model.as_deref(), Some("o"));
}

#[test]
fn a_bad_address_is_refused_with_its_own_code() {
    assert_eq!(failure("paid").code, "invalid-input");
    assert_eq!(failure("cheap/m").code, "unknown-pricing");
    assert_eq!(failure("claude:paid/m").code, "unknown-harness");
    assert!(failure("claude:paid/m").message.contains("vibe or opencode"));
    assert_eq!(failure("paid/ghost").code, "unknown-model");
    assert_eq!(failure("local/m").code, "unknown-pricing");
    assert!(failure("local/m").message.contains("no template for local"));
    assert_eq!(failure("tier-z").code, "unknown-tier");
    assert!(failure("tier-z").message.contains("tier-a, tier-b"));
}

#[test]
fn a_harness_filter_keeps_only_that_clients_steps_in_order() {
    let opencode = planned("opencode:paid/mm", &Conditions::listing());
    assert_eq!(skips(&opencode), [("go", None), ("ro", None)]);
    let vibe = planned("vibe:paid/mm", &Conditions::listing());
    assert_eq!(skips(&vibe), [("vibe-plan", None)]);
    let none = failure("vibe:free/m");
    assert_eq!((none.code.as_str(), none.message.contains("no step of the free chain")), ("no-step", true));
}

// ------------------------------------------------------------------ the skip reasons

#[test]
fn a_step_that_does_not_serve_the_model_is_not_served() {
    assert_eq!(
        skips(&planned("paid/g", &Conditions::listing())),
        [("vibe-plan", Some("not-served")), ("go", Some("not-served")), ("agy", None), ("ro", Some("not-served"))]
    );
}

#[test]
fn a_step_whose_client_cannot_run_the_mode_is_skipped_for_it() {
    let write = planned("paid/mm", &conditions(Some(RunMode::Write), None, Data::Inline));
    assert_eq!(skips(&write), [("vibe-plan", None), ("go", None), ("agy", Some("not-served")), ("ro", Some("mode"))]);
    let read = planned("paid/mm", &conditions(Some(RunMode::ReadOnly), None, Data::Inline));
    assert_eq!(read.steps[3].skip, None);
}

#[test]
fn an_inline_only_step_is_skipped_when_the_run_has_a_repository() {
    for data in [Data::Public, Data::Private] {
        assert_eq!(planned("paid/g", &conditions(None, None, data)).steps[2].skip, Some(Skip::InlineOnly), "{data:?}");
    }
    assert_eq!(planned("paid/g", &conditions(None, None, Data::Inline)).steps[2].skip, None);
}

#[test]
fn a_free_step_is_skipped_for_private_data_and_every_step_for_refused_data() {
    let private = planned("auto/mm", &conditions(None, None, Data::Private));
    assert_eq!(skips(&private), [("free", Some("data-scope")), ("vibe-plan", None), ("go", None)]);
    let refused = planned("auto/mm", &conditions(None, None, Data::Refused));
    assert!(refused.steps.iter().all(|step| step.skip == Some(Skip::DataScope)));
    let public = planned("auto/mm", &conditions(None, None, Data::Public));
    assert!(public.steps.iter().all(|step| step.skip.is_none()));
    assert_eq!(planned("free/mm", &conditions(None, None, Data::Inline)).steps[0].skip, None);
}

#[test]
fn an_effort_outside_the_known_levels_is_skipped() {
    let max = planned("paid/mm", &conditions(None, Some("max"), Data::Inline));
    assert_eq!(max.steps[0].skip, Some(Skip::Effort));
    assert_eq!(max.steps[0].detail.as_deref(), Some("the step accepts low, high"));
    let low = planned("paid/mm", &conditions(None, Some("low"), Data::Inline));
    assert_eq!(low.steps[0].skip, None);
    assert!(!low.steps[0].effort_unverified);
}

#[test]
fn an_effort_on_a_step_with_unknown_levels_is_planned_and_marked_unverified() {
    let low = planned("paid/mm", &conditions(None, Some("low"), Data::Inline));
    assert_eq!(skips(&low), [("vibe-plan", None), ("go", None), ("agy", Some("not-served")), ("ro", None)]);
    assert!(low.steps[1].effort_unverified && low.steps[3].effort_unverified);
    assert!(!planned("paid/mm", &Conditions::listing()).steps[1].effort_unverified);
}

#[test]
fn a_step_the_caller_knows_cannot_start_is_skipped_for_the_reason_given() {
    for skip in [Skip::Cap, Skip::Unavailable, Skip::NotSignedIn] {
        let mut asked = Conditions::listing();
        asked.blocked.insert("go".to_string(), skip);
        let chain = planned("paid/mm", &asked);
        assert_eq!(chain.steps[1].skip, Some(skip));
        assert_eq!(chain.first_planned().unwrap().step, "vibe-plan");
    }
}

#[test]
fn the_reasons_are_checked_in_the_order_the_layout_lists_them() {
    let mut asked = conditions(Some(RunMode::Write), Some("max"), Data::Refused);
    asked.blocked.insert("vibe-plan".to_string(), Skip::Cap);
    assert_eq!(planned("paid/mm", &asked).steps[3].skip, Some(Skip::Mode));
    assert_eq!(planned("paid/mm", &asked).steps[0].skip, Some(Skip::DataScope));
    asked.data = Data::Inline;
    assert_eq!(planned("paid/mm", &asked).steps[0].skip, Some(Skip::Effort));
    asked.effort = None;
    assert_eq!(planned("paid/mm", &asked).steps[0].skip, Some(Skip::Cap));
}

#[test]
fn every_reason_has_its_own_name() {
    let names: Vec<_> =
        [Skip::NotServed, Skip::Mode, Skip::InlineOnly, Skip::DataScope, Skip::Effort, Skip::Cap, Skip::Unavailable, Skip::NotSignedIn].map(Skip::as_str).to_vec();
    assert_eq!(names, ["not-served", "mode", "inline-only", "data-scope", "effort", "cap", "unavailable", "not-signed-in"]);
}

// ------------------------------------------------------------------ the pricings and tiers

#[test]
fn each_pricing_walks_its_own_template() {
    assert_eq!(skips(&planned("free/mm", &Conditions::listing())), [("free", None)]);
    assert_eq!(skips(&planned("auto/mm", &Conditions::listing())), [("free", None), ("vibe-plan", None), ("go", None)]);
    assert_eq!(skips(&planned("paid/mm", &Conditions::listing())).len(), 4);
}

#[test]
fn a_tier_walks_its_slots_with_an_included_tier_where_it_is_included() {
    let chain = planned("tier-a", &Conditions::listing());
    assert_eq!(chain.tier.as_deref(), Some("tier-a"));
    assert_eq!(chain.model, None);
    let slots: Vec<_> = chain.steps.iter().map(|step| (step.step.as_str(), step.model.as_str(), step.skip.map(Skip::as_str))).collect();
    assert_eq!(slots, [("go", "m", None), ("free", "m", None), ("go", "nope", Some("not-served"))]);
    let private = planned("tier-a", &conditions(None, None, Data::Private));
    assert_eq!(private.steps[1].skip, Some(Skip::DataScope));
}

// ------------------------------------------------------------------ what is printed

#[test]
fn a_plan_prints_one_line_and_every_step_with_its_state() {
    let chain = planned("paid/mm", &conditions(Some(RunMode::Write), Some("max"), Data::Private));
    assert_eq!(chain.summary(), "paid/mm: vibe-plan (effort) → go → agy (not-served) → ro (mode)");
    let json = chain.to_json();
    let object = json.as_object().unwrap();
    assert_eq!(object.get("mode").and_then(Value::as_str), Some("write"));
    assert_eq!(object.get("effort").and_then(Value::as_str), Some("max"));
    assert_eq!(object.get("data").and_then(Value::as_str), Some("private"));
    let Some(Value::Arr(steps)) = object.get("steps") else { panic!("steps") };
    let first = steps[0].as_object().unwrap();
    assert_eq!(first.get("state").and_then(Value::as_str), Some("skipped"));
    assert_eq!(first.get("reason").and_then(Value::as_str), Some("effort"));
    assert!(first.get("detail").is_some());
    assert!(matches!(first.get("efforts"), Some(Value::Arr(levels)) if levels.len() == 2));
    let go = steps[1].as_object().unwrap();
    assert_eq!(go.get("state").and_then(Value::as_str), Some("planned"));
    assert_eq!(go.get("effort_unverified"), Some(&Value::Bool(true)));
    assert_eq!(go.get("efforts").and_then(Value::as_str), Some("unknown"));
    assert!(go.get("reason").is_none() && go.get("detail").is_none());
    let missing = steps[2].as_object().unwrap();
    assert_eq!((missing.get("route"), missing.get("efforts")), (Some(&Value::Null), Some(&Value::Null)));
}

#[test]
fn a_listing_gives_each_model_its_addresses_and_leaves_out_one_nothing_serves() {
    let listing = listing_json(&chains());
    let Some(Value::Arr(models)) = listing.as_object().unwrap().get("models") else { panic!("models") };
    let addresses = |index: usize| -> Vec<String> {
        let Some(Value::Arr(found)) = models[index].as_object().unwrap().get("addresses") else { panic!("addresses") };
        found.iter().map(|chain| chain.as_object().unwrap().get("address").and_then(Value::as_str).unwrap().to_string()).collect()
    };
    assert_eq!(addresses(0), ["free/mm", "paid/mm", "auto/mm"]);
    assert_eq!(addresses(1), ["paid/o", "auto/o"]);
    assert_eq!(addresses(2), ["paid/g"]);
    assert_eq!(models[1].as_object().unwrap().get("opt_in_only"), Some(&Value::Bool(true)));
    let Some(Value::Arr(tiers)) = listing.as_object().unwrap().get("tiers") else { panic!("tiers") };
    assert_eq!(tiers.len(), 2);
}

#[test]
fn a_repository_scope_comes_to_what_the_steps_may_carry() {
    let entry = crate::allowlist::AllowlistEntry { families: Vec::new(), code: false, history: false };
    assert_eq!(Data::of_scope(&DataScope::Outside), Data::Inline);
    assert_eq!(Data::of_scope(&DataScope::Public { key: "k".into() }), Data::Public);
    assert_eq!(Data::of_scope(&DataScope::Repository { key: "k".into(), entry: Some(entry) }), Data::Private);
    assert_eq!(Data::of_scope(&DataScope::Repository { key: "k".into(), entry: None }), Data::Refused);
    assert_eq!(Data::of_scope(&DataScope::NoRemote), Data::Refused);
    assert_eq!(Data::of_scope(&DataScope::Nedap), Data::Refused);
    assert_eq!([Data::Inline, Data::Public, Data::Private, Data::Refused].map(Data::as_str), ["inline", "public", "private", "refused"]);
}

#[test]
fn no_shipped_step_runs_on_an_employer_client_so_a_chain_from_a_nedap_repository_tries_none() {
    let config = parse_defaults(&parse(crate::SHIPPED_DEFAULTS).unwrap()).unwrap().chains;
    assert!(!config.steps.is_empty());
    assert!(config.steps.values().all(|step| !crate::employer::EMPLOYER_CLIENTS.contains(&step.client.as_str())));
    // A nedap repository is refused data whatever the machine's employer opt-in says, so every step is passed over.
    let nedap = Conditions { data: Data::of_scope(&DataScope::Nedap), ..Conditions::listing() };
    for address in ["paid/deepseek-flash", "free/deepseek-flash", "auto/deepseek-flash", "tier-strong-open", "local/qwen3:32b"] {
        let chain = plan(&config, address, &nedap).unwrap();
        assert!(!chain.steps.is_empty() && chain.steps.iter().all(|step| step.skip.is_some()), "{address}");
    }
}

// ------------------------------------------------------------------ the command

fn input(text: &str) -> Object {
    parse(text).unwrap().as_object().unwrap().clone()
}

fn machine(git: StubGit) -> crate::ports::Runtime {
    runtime(StubFiles::new(), git, home_env("/home/me"))
}

fn machine_without_chains() -> crate::ports::Runtime {
    crate::ports::Runtime { defaults: crate::json::pretty(&without_chains(crate::SHIPPED_DEFAULTS)), ..machine(StubGit::new(None, &[])) }
}

#[test]
fn the_plan_command_prints_the_chain_of_the_shipped_defaults_without_a_model_call() {
    let result = plan_command(&input(r#"{"model": "paid/deepseek-flash", "mode": "write"}"#), &machine(StubGit::new(None, &[]))).unwrap();
    let object = result.as_object().unwrap();
    assert_eq!(object.get("status").and_then(Value::as_str), Some("ok"));
    assert_eq!(object.get("summary").and_then(Value::as_str), Some("paid/deepseek-flash: agy (not-served) → vibe-study → vibe-plan → go → vibe-api"));
    let chain = object.get("chain").and_then(Value::as_object).unwrap();
    assert_eq!(chain.get("data").and_then(Value::as_str), Some("inline"));
}

#[test]
fn the_plan_command_refuses_a_repository_nothing_may_be_sent_from() {
    let git = StubGit::new(Some("/repo"), &[]);
    let result = plan_command(&input(r#"{"model": "free/glm-flash", "repo": "/repo", "effort": "high"}"#), &machine(git)).unwrap();
    let chain = result.as_object().unwrap().get("chain").and_then(Value::as_object).unwrap();
    assert_eq!(chain.get("data").and_then(Value::as_str), Some("refused"));
    assert_eq!(chain.get("mode").and_then(Value::as_str), Some("read-only"));
    assert_eq!(chain.get("effort").and_then(Value::as_str), Some("high"));
}

#[test]
fn the_plan_command_refuses_what_it_cannot_plan() {
    let run = |text: &str| plan_command(&input(text), &machine(StubGit::new(None, &[]))).unwrap_err();
    assert_eq!(run("{}").code, "invalid-input");
    assert_eq!(run(r#"{"model": 3}"#).message, "model must be a non-empty string");
    assert_eq!(run(r#"{"model": "paid/deepseek-flash", "mode": "admin"}"#).message, "mode must be read-only or write, not admin");
    assert_eq!(run(r#"{"model": "paid/nothing"}"#).code, "unknown-model");
    let error = plan_command(&input(r#"{"model": "paid/deepseek-flash"}"#), &machine_without_chains()).unwrap_err();
    assert_eq!(error.code, "no-chains");
}

#[test]
fn the_command_line_runs_plan_and_models_shows_the_chains() {
    let runtime = machine(StubGit::new(None, &[]));
    let args = |words: &[&str]| words.iter().map(|word| word.to_string()).collect::<Vec<_>>();
    let planned = crate::cli::run_cli(&args(&["plan", "--json", r#"{"model": "tier-free"}"#]), &runtime);
    assert_eq!(planned.exit_code, 0, "{}", planned.stdout);
    assert!(planned.stdout.contains("\"tier\": \"tier-free\""));
    let models = crate::cli::run_cli(&args(&["models"]), &runtime);
    assert_eq!(models.exit_code, 0, "{}", models.stdout);
    let parsed = parse(&models.stdout).unwrap();
    let chains = parsed.as_object().unwrap().get("chains").and_then(Value::as_object).expect("models lists the chains");
    assert!(matches!(chains.get("models"), Some(Value::Arr(found)) if found.len() > 40));
    let without = crate::cli::run_cli(&args(&["models"]), &machine_without_chains());
    assert!(parse(&without.stdout).unwrap().as_object().unwrap().get("chains").is_none());
}

#[test]
fn a_step_is_launched_with_the_opencode_model_id_agent_kit_forms_today() {
    // An account route's model ids are bare (`litellm-opencode-go/<id>`, go_route.rs); the free route's carry `free/`
    // (`opencode:free/x` is `litellm-free/free/x`, address.rs).
    let mut parts = sections();
    parts.steps = parts.steps.replace(r#""go": {"client": "opencode","#, r#""go": {"provider": "litellm-opencode-go", "client": "opencode","#).replace(r#""free": {"client": "opencode","#, r#""free": {"provider": "litellm-free", "client": "opencode","#);
    let config = parts.read().expect("chains");
    let chain = plan(&config, "auto/m", &Conditions { mode: Some(RunMode::ReadOnly), effort: None, data: Data::Public, blocked: BTreeMap::new() }).expect("the plan");
    let models: Vec<(&str, Option<&str>)> = chain.steps.iter().map(|step| (step.step.as_str(), step.launch_model.as_deref())).collect();
    assert_eq!(models, [("free", Some("litellm-free/free/m")), ("vibe-plan", Some("litellm-vibe-cli/m")), ("go", Some("litellm-opencode-go/m-go"))]);
    // A step that does not serve the model has none.
    let other = plan(&config, "auto/o", &Conditions::listing()).expect("the plan");
    assert_eq!(other.steps.iter().find(|step| step.step == "free").map(|step| step.launch_model.clone()), Some(None));
}
