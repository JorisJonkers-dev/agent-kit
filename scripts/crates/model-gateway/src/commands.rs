//! The commands the Rust gateway carries: `models`, `usage`, `grant write`,
//! `grant reserve`, `grant list`, `worktrees clean`, the three workflow
//! commands, `run`, read-only and writing, and `batch`.

use crate::availability;
use crate::budget;
use crate::caps;
use crate::config::GatewayConfig;
use crate::config_parse::load_config;
use crate::error::GatewayError;
use crate::grants::{self, NewGrant};
use crate::grants_file::{GrantChange, GrantsStore};
use crate::json::{Object, Value};
use crate::ledger::LedgerEntry;
use crate::ledger_file::{settle_stale, LedgerStore};
use crate::launchers::DELEGATION_MARK;
use crate::locations;
use crate::models::{self, ClientListing};
use crate::policy::{self, PolicySubject};
use crate::profiles::{list_profiles, Blocked, ProfileModel, Standing};
use crate::ports::Runtime;
use crate::sources;
use crate::state_file::Workflows;
use crate::usage::{self, ClientReading};
use crate::workflows::{self, WorkflowRecord};
use std::collections::{BTreeMap, BTreeSet};

/// The subcommands the gateway has, as the command line names them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Batch,
    Cancel,
    Catalog,
    Gc,
    GrantList,
    GrantReserve,
    GrantWrite,
    Logs,
    Matrix,
    Models,
    Plan,
    Ps,
    Run,
    SandboxPrune,
    SandboxRefresh,
    SandboxStatus,
    Status,
    Usage,
    WorkflowEnd,
    WorkflowList,
    WorkflowStart,
    WorktreesClean,
}

/// Runs one subcommand over its parsed input.
pub fn run(command: Command, _name: &str, input: &Object, runtime: &Runtime) -> Result<Value, GatewayError> {
    match command {
        Command::Models => models_command(input, runtime),
        Command::Matrix => crate::matrix::run(input, runtime),
        Command::Plan => crate::chain::plan_command(input, runtime),
        Command::Catalog => crate::catalog::run(input, runtime),
        Command::SandboxPrune => crate::sbx_prune::command(input, runtime),
        Command::SandboxRefresh => crate::sbx_images::refresh_command(runtime),
        Command::SandboxStatus => crate::sbx_images::status_command(runtime),
        Command::Ps => crate::run_status::ps(input, runtime),
        Command::Status => crate::run_status::status(input, runtime),
        Command::Logs => crate::run_status::logs(input, runtime),
        Command::Gc => crate::run_status::gc(input, runtime),
        Command::Cancel => crate::run_cancel::cancel(input, runtime),
        Command::Usage => usage_command(input, runtime),
        Command::GrantWrite => grant_write(input, runtime),
        Command::GrantList => grant_list(input, runtime),
        Command::GrantReserve => crate::reserve::reserve(input, runtime),
        Command::WorktreesClean => crate::worktrees::clean(input, runtime),
        Command::Run => {
            let chosen = crate::harness::choose(&tier_as_model(input)?, runtime)?;
            crate::run_command::RunCommand { runtime }.run(&Value::Obj(chosen))
        }
        Command::Batch => {
            let runs = crate::run_command::RunCommand { runtime };
            crate::batch_command::BatchCommand { runtime, runs: &runs, progress: &|line| eprintln!("{line}") }.run(&Value::Obj(input.clone()))
        }
        Command::WorkflowStart => workflow_start(input, runtime),
        Command::WorkflowEnd => workflow_end(input, runtime),
        Command::WorkflowList => workflow_list(runtime),
    }
}

/// A tier is a chain the gateway walks, named as the model: `tier` stands where `model` stands, and names nothing else.
pub(crate) fn tier_as_model(input: &Object) -> Result<Object, GatewayError> {
    let Some(raw) = input.get("tier") else {
        return Ok(input.clone());
    };
    let tier = match raw {
        Value::Str(text) if !text.is_empty() => text.clone(),
        _ => return Err(GatewayError::invalid_input("tier must be a non-empty string")),
    };
    if ["profile", "harness", "client", "model"].iter().any(|name| input.get(name).is_some()) {
        return Err(GatewayError::invalid_input("tier names the chain to walk: name tier alone, not with profile, harness, client or model"));
    }
    let mut object = input.clone();
    object.remove("tier");
    object.set("model", Value::Str(tier));
    Ok(object)
}

/// Starts a workflow, or reports the one that is already running, under the spend cap `budget_usd` names.
fn workflow_start(input: &Object, runtime: &Runtime) -> Result<Value, GatewayError> {
    let name = read_workflow_input(input)?;
    let budget_usd = budget::read_cap(input.get("budget_usd"), "budget_usd")?;
    let now = runtime.clock.now_ms();
    let workflow = Workflows { runtime }.update(|current| workflows::start(current, &name, now, budget_usd))?;
    let entries = budget_entries(runtime, std::slice::from_ref(&workflow))?;
    Ok(ok_object("workflow", workflow_view(&workflow, &entries, now)))
}

/// Ends a workflow at this moment; one that already ended keeps the moment it ended.
fn workflow_end(input: &Object, runtime: &Runtime) -> Result<Value, GatewayError> {
    let name = read_workflow_input(input)?;
    let now = runtime.clock.now_ms();
    let workflow = Workflows { runtime }.update(|current| workflows::end(current, &name, now))?;
    // What a gateway that died left of the workflow's repair runs' sessions is not needed any more.
    let (_, warnings) = crate::worktrees::discard_kept_homes(runtime, &crate::worktrees::Selection::Workflow(name));
    let entries = budget_entries(runtime, std::slice::from_ref(&workflow))?;
    let mut result = ok_object("workflow", workflow_view(&workflow, &entries, now));
    if let (false, Value::Obj(members)) = (warnings.is_empty(), &mut result) {
        members.set("warnings", Value::Arr(warnings.iter().map(|warning| Value::str(warning)).collect()));
    }
    Ok(result)
}

/// Lists every workflow this machine has started, with the 24-hour end worked out from the clock.
fn workflow_list(runtime: &Runtime) -> Result<Value, GatewayError> {
    let records = Workflows { runtime }.read()?;
    let now = runtime.clock.now_ms();
    let entries = budget_entries(runtime, &records)?;
    Ok(ok_object("workflows", Value::Arr(records.iter().map(|record| workflow_view(record, &entries, now)).collect())))
}

/// The ledger's entries, read only when one of `records` runs under a spend cap: a workflow that has none is not
/// asked for figures, and nothing is read for it.
fn budget_entries(runtime: &Runtime, records: &[WorkflowRecord]) -> Result<Vec<LedgerEntry>, GatewayError> {
    if records.iter().any(|record| record.budget_usd.is_some()) {
        return (LedgerStore { runtime }).read();
    }
    Ok(Vec::new())
}

/// One workflow as a caller reads it: with what its ledger lines say it has spent when it runs under a spend cap.
fn workflow_view(record: &WorkflowRecord, entries: &[LedgerEntry], now: i64) -> Value {
    let spend = record.budget_usd.map(|cap_usd| budget::Spend::of(entries, &record.name, cap_usd));
    workflows::view(record, now, spend.as_ref())
}

/// `workflow start` and `workflow end` take the name of the workflow they act on.
fn read_workflow_input(input: &Object) -> Result<String, GatewayError> {
    workflows::require_name(input.get("name"), "a workflow command must name its workflow")
}

/// `{"status": "ok", <key>: <value>}`.
fn ok_object(key: &str, value: Value) -> Value {
    let mut object = Object::new();
    object.set("status", Value::str("ok"));
    object.set(key, value);
    Value::Obj(object)
}

/// Everything `models` and `catalog` are built from: the listing the data policy permits, the profiles over it and
/// the live LiteLLM catalogue.
pub struct Gathered {
    pub config: GatewayConfig,
    pub reading: crate::litellm_catalogue::CatalogueReading,
    pub permitted: policy::PolicyListing,
    pub profiles: Value,
    pub policy_reason: String,
    /// What each listed client model says of its effort levels, as `models` prints it, by client and model.
    pub effort: BTreeMap<(String, String), Value>,
    /// Why each model a profile names is not usable now.
    pub standing: Standing,
}

/// Lists every client model this machine can use now for the repository the caller works in, and the clients it cannot.
fn models_command(input: &Object, runtime: &Runtime) -> Result<Value, GatewayError> {
    let free_only = read_free(input)?;
    let gathered = gather(input, runtime, free_only, false)?;
    let result = policy::models_result_json(&gathered.policy_reason, &gathered.permitted, &gathered.profiles, gathered.reading.warning.as_deref());
    let mut result = crate::model_facts::annotate(&gathered.config, gathered.reading.catalogue.as_ref(), result);
    if let (Value::Obj(members), false) = (&mut result, gathered.config.chains.is_empty()) {
        members.set("chains", crate::chain::listing_json(&gathered.config.chains));
    }
    Ok(crate::effort::annotate(runtime, result))
}

/// Lists the client models, judges them by the catalogue and holds them to the data policy of the caller's repository.
/// The catalogue is read when a client judges by it, or always when `read_catalogue` is set.
pub fn gather(input: &Object, runtime: &Runtime, free_only: bool, read_catalogue: bool) -> Result<Gathered, GatewayError> {
    let repo = read_repo(input)?;
    let config = load_config(runtime)?;
    let mut installed = BTreeSet::new();
    let mut why_not: BTreeMap<String, String> = BTreeMap::new();
    for (id, client) in &config.clients {
        match crate::claude_accounts::unavailable_reason(runtime.process.as_ref(), runtime.files.as_ref(), &runtime.env, runtime.clock.now_ms(), id, &client.binary) {
            None => {
                installed.insert(id.clone());
            }
            Some(reason) => {
                why_not.insert(id.clone(), reason);
            }
        }
    }
    // The installed clients that list their own models, each with the listing the gateway has a source for.
    let listings: BTreeMap<String, ClientListing> = config
        .clients
        .iter()
        .filter(|(id, client)| installed.contains(*id) && client.model_source != crate::config::ModelSource::Declared)
        .filter_map(|(id, _)| sources::list_client(runtime, id).map(|listing| (id.clone(), listing)))
        .collect();
    let now = runtime.clock.now_ms();
    let refusals = ledger_refusals(runtime, now);
    let unavailable: Vec<models::SkippedModel> = refusals.iter().map(usage::StandingRefusal::to_skipped_model).collect();
    let provider_refused: BTreeSet<String> = refusals.iter().filter(|refusal| refusal.provider_refused).map(|refusal| models::model_key(&refusal.client, &refusal.model)).collect();
    let judges = config.clients.iter().any(|(id, client)| installed.contains(id) && client.litellm_route.is_some());
    let reading = if judges || read_catalogue { crate::litellm_catalogue::read_catalogue(runtime) } else { Default::default() };
    let mut listed = models::list_models(&config, &installed, &listings, &unavailable);
    // A client that is on PATH but cannot start (the personal login has expired) says so, not "not installed".
    for missing in &mut listed.missing {
        if let Some(reason) = why_not.get(&missing.client) {
            missing.reason = reason.clone();
        }
    }
    let judged = crate::litellm_catalogue::judge_listing(&config, listed, reading.catalogue.as_ref());
    let mut listing = sources::hold_to_free(sources::mark_free(&config, reading.catalogue.as_ref(), judged));
    let before_free_only: BTreeSet<String> = listing.models.iter().map(|model| models::model_key(&model.client, &model.model)).collect();
    if free_only {
        listing.models.retain(|model| model.free);
    }
    let declared = policy::read_data_scope(input.get("data_scope"))?;
    let scope = policy::resolve_declared_scope(runtime, repo.as_deref(), declared.as_deref())?;
    let subjects: Vec<PolicySubject> = listing
        .models
        .iter()
        .map(|model| PolicySubject { client: model.client.clone(), model: model.model.clone(), family: model.family.clone() })
        .collect();
    let decision = policy::decide_policy(&config, &scope, &subjects);
    let standing = standing_of(&config, &before_free_only, &provider_refused, &listing, &decision);
    let permitted = policy::permitted_models(listing, &decision);
    let available = available_models(&permitted);
    let profiles = list_profiles(&config, &available, &decision.reason, &standing);
    let effort = crate::effort::of_models(runtime, permitted.models.iter().map(|model| (model.listed.client.as_str(), model.listed.model.as_str())));
    Ok(Gathered { config, reading, permitted, profiles, policy_reason: decision.reason, effort, standing })
}

/// Why each model a profile names is not usable now, by `<client>:<model>`: the listing says which the machine can run
/// (`before_free_only` holds every listed model, whatever a free-only listing later drops), and the data policy which
/// of those a delegation may reach. A model no listing names is stale: the profile names something that left the catalogue.
fn standing_of(config: &GatewayConfig, before_free_only: &BTreeSet<String>, provider_refused: &BTreeSet<String>, listing: &models::ModelListing, decision: &policy::PolicyDecision) -> Standing {
    let listed: BTreeSet<String> = listing.models.iter().map(|model| models::model_key(&model.client, &model.model)).collect();
    let mut blocked = BTreeMap::new();
    // A profile's models are catalogue models, which are always `<client>:<model>`.
    for (key, client, model) in config.profiles.values().flat_map(|profile| profile.models.iter()).filter_map(|key| key.split_once(':').map(|(client, model)| (key, client, model))) {
        let why = if config.disabled.contains(key) {
            Some(Blocked { kind: "unavailable", reason: "this machine's override disables it".to_string() })
        } else if let Some(skipped) = listing.skipped.iter().find(|skipped| skipped.client == client && skipped.model == model) {
            let kind = if provider_refused.contains(key) { "provider-refused" } else { "unavailable" };
            Some(Blocked { kind, reason: skipped.reason.clone() })
        } else if listed.contains(key) {
            let permitted = decision.permissions.iter().rev().find(|permission| permission.client == client && permission.model == model).is_some_and(|permission| permission.permitted);
            (!permitted).then(|| Blocked { kind: "policy", reason: decision.reason.clone() })
        } else if before_free_only.contains(key) {
            Some(Blocked { kind: "not-free", reason: "the listing is free models only, and the catalogue does not mark it free".to_string() })
        } else if let Some(missing) = listing.missing.iter().find(|missing| missing.client == client) {
            Some(Blocked { kind: "unavailable", reason: format!("{client} is not usable here: {}", missing.reason) })
        } else {
            Some(Blocked { kind: "absent", reason: "not in the live catalogue or the client's own list: the profile names a model that left it".to_string() })
        };
        if let Some(why) = why {
            blocked.insert(key.clone(), why);
        }
    }
    Standing { blocked }
}

/// The models of a permitted listing as a profile picks among them.
pub fn available_models(permitted: &policy::PolicyListing) -> Vec<ProfileModel> {
    permitted
        .models
        .iter()
        .map(|model| ProfileModel {
            client: model.listed.client.clone(),
            model: model.listed.model.clone(),
            family: model.listed.family.clone(),
            tier: model.listed.tier,
            cost_class: model.listed.cost_class,
        })
        .collect()
}

/// `models` takes the path of the repository the caller works in, when it has one.
fn read_repo(input: &Object) -> Result<Option<String>, GatewayError> {
    match input.get("repo") {
        None => Ok(None),
        Some(Value::Str(repo)) if !repo.is_empty() => Ok(Some(repo.clone())),
        Some(_) => Err(GatewayError::invalid_input("repo must be a non-empty string")),
    }
}

/// `models` takes `"free": true` to list only the free models, `false` or nothing to list them all.
fn read_free(input: &Object) -> Result<bool, GatewayError> {
    match input.get("free") {
        None => Ok(false),
        Some(Value::Bool(free)) => Ok(*free),
        Some(_) => Err(GatewayError::invalid_input("free must be true or false")),
    }
}

/// The client models this machine cannot run now, as their own answers said: read from the machine-wide ledger.
/// A ledger the gateway cannot read knows nothing, so it lists none and the listing still works.
fn ledger_refusals(runtime: &Runtime, now_ms: i64) -> Vec<usage::StandingRefusal> {
    let Ok(entries) = (LedgerStore { runtime }).read() else {
        return Vec::new();
    };
    usage::standing_refusals(&caps::run_records(&entries), now_ms)
}

/// The ledger's standing refusals as a profile holds a model to them, by `<client>:<model>`. The kind comes from what
/// the ledger recorded, never from the words of a reason.
fn blocked_by(refusals: &[usage::StandingRefusal]) -> BTreeMap<String, Blocked> {
    refusals
        .iter()
        .map(|refusal| {
            let kind = if refusal.provider_refused { "provider-refused" } else { "unavailable" };
            (models::model_key(&refusal.client, &refusal.model), Blocked { kind, reason: refusal.reason.clone() })
        })
        .collect()
}

/// What the machine's ledger says no model can run now, for a run that holds itself to a profile: the same refusals
/// `models` lists, so a model `models` leaves out is a model a run does not start.
pub fn ledger_standing(runtime: &Runtime) -> Standing {
    Standing { blocked: blocked_by(&ledger_refusals(runtime, runtime.clock.now_ms())) }
}

/// What every client can do now and what it has spent; it settles the reservations whose runs died first.
fn usage_command(input: &Object, runtime: &Runtime) -> Result<Value, GatewayError> {
    let input = usage::read_usage_input(&Value::Obj(input.clone()))?;
    let config = load_config(runtime)?;
    let now = runtime.clock.now_ms();
    settle_stale(runtime, now)?;
    let readings = read_clients(runtime, &config);
    let entries = (LedgerStore { runtime }).read()?;
    let budgets = usage::budgets_of(&(Workflows { runtime }).read()?, &entries, input.workflow.as_deref());
    Ok(usage::usage_report(&input, &config, &readings, &entries, now, &budgets))
}

/// What the gateway finds out about each client without sending a prompt: PATH, and the client's own status command.
fn read_clients(runtime: &Runtime, config: &GatewayConfig) -> Vec<ClientReading> {
    availability::read_clients(runtime, config.clients.iter())
}

/// A field a grant must name, refused when it is missing or blank.
fn require_text(value: Option<&Value>, name: &str) -> Result<String, GatewayError> {
    match value {
        Some(Value::Str(text)) if !text.trim().is_empty() => Ok(text.clone()),
        _ => Err(GatewayError::invalid_input(format!("a grant must name its {name}"))),
    }
}

/// Writes the grant the owner gave: refuses a call from inside a delegation, a bad input, a client that is
/// not metered-employer, a workflow that ended, a ledger it cannot read and a live grant already standing.
fn grant_write(input: &Object, runtime: &Runtime) -> Result<Value, GatewayError> {
    if runtime.env.contains_key(DELEGATION_MARK) {
        return Err(GatewayError::new(
            "nested-delegation",
            "a delegate may not write a grant: only the agent the owner works in may, after asking the owner",
        ));
    }
    let cap_usd = match input.get("cap_usd") {
        Some(Value::Num(cap)) if cap.is_finite() && *cap > 0.0 => *cap,
        _ => return Err(GatewayError::invalid_input("cap_usd must be a number above 0")),
    };
    let max_starts = match input.get("max_starts") {
        None => None,
        Some(value) => Some(grants::start_count(value).ok_or_else(|| GatewayError::invalid_input("max_starts must be a whole number above 0"))?),
    };
    let answer = require_text(input.get("answer"), "answer")?;
    let client_name = require_text(input.get("client"), "client")?;
    let question = require_text(input.get("question"), "question")?;
    let workflow = workflows::require_name(input.get("workflow"), "a grant must name its workflow")?;
    let config = load_config(runtime)?;
    let Some(client) = config.clients.get(&client_name) else {
        return Err(GatewayError::new("unknown-model", format!("the gateway knows no client {client_name}")));
    };
    if client.cost_class != crate::config::CostClass::MeteredEmployer {
        return Err(GatewayError::invalid_input(format!(
            "{client_name} is {}: a grant is for a metered-employer client, which is the one that spends someone else's money",
            client.cost_class.as_str()
        )));
    }
    let now = runtime.clock.now_ms();
    let record = workflows::require_open(&(Workflows { runtime }).read()?, &workflow, now)?;
    let entries = read_ledger_for_grant(runtime, now)?;
    let id = grants::grant_id(now, &random_suffix());
    let grant = grants::new_grant(&NewGrant {
        id: &id,
        workflow: &workflow,
        client: &client_name,
        cap_usd,
        max_starts,
        question: &question,
        answer: &answer,
        written_at: now,
        workflow_record: record.as_ref(),
    })?;
    // The duplicate check runs inside the grants lock, so two concurrent writes cannot both pass it.
    let written = (GrantsStore { runtime }).update(|existing| {
        if let Some(standing) = grants::live_grant(existing, &workflow, &client_name, &entries, record.as_ref(), now) {
            let room = grants::grant_room(&entries, &standing);
            return Err(GatewayError::new(
                "grant-exists",
                format!(
                    "workflow {workflow} already has live grant {} of {} with {} left: the owner re-approves only after it lapsed",
                    standing.id,
                    caps::usd(standing.cap_usd),
                    caps::usd(room.remaining_usd)
                ),
            ));
        }
        let mut all = existing.to_vec();
        all.push(grant.clone());
        Ok(GrantChange { grants: all, grant: grant.clone() })
    })?;
    Ok(grant_report(runtime, &written))
}

/// The ledger, after the reservations whose runs died are settled when the ledger can be written. A ledger that
/// cannot be read refuses the write: a standing grant cannot be ruled out, and a second grant carries a fresh full cap.
fn read_ledger_for_grant(runtime: &Runtime, now_ms: i64) -> Result<Vec<LedgerEntry>, GatewayError> {
    // Settling writes the ledger: a ledger that reads fine but cannot be written is no reason to refuse.
    let _ = settle_stale(runtime, now_ms);
    (LedgerStore { runtime }).read().map_err(|error| {
        let path = locations::ledger_path(&runtime.env).unwrap_or_default();
        GatewayError::new(
            "ledger-unreadable",
            format!(
                "{path}: the ledger cannot be read, so a standing grant cannot be ruled out and no grant is written: {}",
                error.message
            ),
        )
    })
}

/// The grant it wrote, with what it has left. The write has already happened, so a ledger that cannot be read
/// is a warning rather than a failure: an agent that saw an error would ask the owner again and write a second grant.
fn grant_report(runtime: &Runtime, grant: &grants::Grant) -> Value {
    let mut object = Object::new();
    match (LedgerStore { runtime }).read() {
        Ok(entries) => {
            let room = grants::grant_room(&entries, grant);
            let view = grants::GrantView {
                grant: grant.clone(),
                spent_usd: room.spent_usd,
                reserved_usd: room.reserved_usd,
                remaining_usd: room.remaining_usd,
            };
            object.set("grant", grants::grant_view_json(&view));
            object.set("status", Value::str("ok"));
        }
        Err(error) => {
            let mut with_room = grants::grant_members(grant);
            with_room.set("room", Value::Null);
            object.set("grant", Value::Obj(with_room));
            object.set("status", Value::str("ok"));
            object.set(
                "warning",
                Value::Str(format!(
                    "the grant is written, but the ledger could not be read, so what it has left is unknown: {}",
                    error.message
                )),
            );
        }
    }
    Value::Obj(object)
}

/// Six lowercase hex digits (three random bytes) that keep two grants of one second apart.
pub fn random_suffix() -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    format!("{:06x}", RandomState::new().build_hasher().finish() & 0x00ff_ffff)
}

/// Lists every grant this machine holds: the live ones with what each has left, and the lapsed ones with why.
fn grant_list(_input: &Object, runtime: &Runtime) -> Result<Value, GatewayError> {
    let now = runtime.clock.now_ms();
    settle_stale(runtime, now)?;
    let grants = (GrantsStore { runtime }).read()?;
    let entries = (LedgerStore { runtime }).read()?;
    let records = (Workflows { runtime }).read()?;
    let (live, lapsed) = grants::grant_views(&grants, &entries, &records, now);
    let mut object = Object::new();
    object.set("grants", Value::Arr(live.iter().map(grants::grant_view_json).collect()));
    object.set("lapsed", Value::Arr(lapsed.iter().map(grants::lapsed_grant_json).collect()));
    object.set("status", Value::str("ok"));
    Ok(Value::Obj(object))
}
