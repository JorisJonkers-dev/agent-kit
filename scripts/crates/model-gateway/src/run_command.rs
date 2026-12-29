//! The `run` command: one task handed to one client model, and what came of it. Everything that can refuse
//! the run happens before anything is launched: the nesting guard, the data policy for the repository, and the
//! read-only proof of the client model. A run whose client was launched leaves a run directory and a ledger
//! line, whether the client succeeded or not; a failure of the gateway's own file writes after the launch
//! propagates, as in the node runner.
//!
//! A writing run works in a worktree of its own, on a branch of its own, entered in the kept list; it watches
//! the repository's other checkouts, stages what its delegate left, and runs the caller's check in the
//! worktree. What that adds to the result is in `write_run`.

use crate::cap_guard::{run_cost_class, CapGuard, CapSource, Reservation, ReserveArgs, MIN_GRANT_TIME_LEFT_S};
use crate::caps::Estimate;
use crate::client_run::{ClientRun, ClientRunError, ClientRunRequest};
use crate::config::{ClientConfig, CostClass, GatewayConfig, ModelEntry, ToolScope};
use crate::config_parse::load_config;
use crate::effort::Requested;
use crate::error::GatewayError;
use crate::escalation_run::{AttemptError, AttemptOptions, AttemptedRun, Delegation, EscalatedRun};
use crate::extras::RunExtras;
use crate::free_fallback::FallbackReport;
use crate::go_route::{reroute, Rewrite};
use crate::grant_guard::GrantGuard;
use crate::json::{self, Object, Value};
use crate::launchers::{LaunchPaths, LaunchRequest, DELEGATION_MARK};
use crate::ledger_file::LedgerStore;
use crate::locations;
use crate::models::family_of_model_id;
use crate::outputs::ClientOutput;
use crate::policy::{decide_policy, resolve_declared_scope, DataScope, ModelPermission, PolicySubject};
use crate::ports::{ProcessResult, Runtime};
use crate::proof::read_proof_files;
use crate::network::{NetworkScope, Reach};
use crate::profiles::{hold_to_profile, run_scope, tools_json};
use crate::retry_wait::RetryReport;
use crate::routing::Routing;
use crate::run::{
    Worker, input_json, named_reset, price_run, read_only_proof, read_run_input, require_allowed_provider, run_failure_reason, run_id, summary_of, wrapped_prompt,
    ClientReport, LaunchExit, Rating, ReadOnlyProof, RunClient, RunInput, RunMode, RunTokens, FORBIDDEN_PROVIDERS, NO_TOKENS, PROVIDER_CLIENTS,
};
use crate::slots::SlotGuard;
use crate::state_file::Workflows;
use crate::text::join;
use crate::timestamps::to_iso;
use crate::usage::{plan_windows, warnings_of};
use crate::workflows;
use crate::adapters::process::signal_name;
use crate::ports::{Ending, LaunchWatch};
use crate::run_events::{finished_data, recover_lost, RunEvents, RunIdentity, RunStart};
use crate::run_failure::{failure_of, tail, Failure, FailureKind, GATEWAY_ERROR, TAIL_BYTES};
use crate::write_run::{writing, Brief, FinishedWrite, WatchedWorktree, WriteReport, BRIEF_UNMET, NO_CHANGES};
use std::collections::BTreeMap;

/// What one delegation came to: a short result, with the full output left in its run directory.
#[derive(Clone, Debug, PartialEq)]
pub struct RunResult {
    pub ok: bool,
    pub run_id: String,
    pub workflow: String,
    pub client: String,
    pub model: String,
    pub family: String,
    pub mode: RunMode,
    pub tokens: RunTokens,
    pub cost_usd: f64,
    /// The file the delegate's full output was written to.
    pub output_path: String,
    /// The delegate's own summary, cut at `summary_max_chars`.
    pub summary: String,
    pub reason: Option<String>,
    /// When the client model's own answer said it is usable again.
    pub unavailable_until: Option<String>,
    /// The worktree a writing run worked in, the branch it is on, its staged files and its check.
    pub write: Option<WriteReport>,
    /// This run's place in its delegation when it is a retry or a climb (2 and up).
    pub attempt: Option<usize>,
    /// The run id of the delegation's first attempt, on every later one.
    pub attempt_of: Option<String>,
    /// The client's exit code; `None` when it never started or a signal ended it.
    pub exit_code: Option<i32>,
    /// The signal that ended the client, when one did.
    pub signal: Option<i32>,
    /// The end of what the client wrote to stderr (`TAIL_BYTES`); `None` when no client was launched.
    pub stderr_tail: Option<String>,
    /// Why the delegate failed, when it did: the kind and one line of reason.
    pub failure: Option<Failure>,
    /// Set when the run's throwaway worktree could not be removed.
    pub cleanup_warning: Option<String>,
    /// One line per plan window of this client at or above the warning ratio.
    pub warnings: Vec<String>,
    /// Set when this run is the free fallback of one that found no free copy of its model.
    pub fallback: Option<FallbackReport>,
    /// Set when this run is a retry after a wait the proxy named.
    pub retry: Option<RetryReport>,
    /// Set when the model asked for was OpenCode's direct Go model and the run went through LiteLLM's copy of it.
    pub rewrite: Option<Rewrite>,
    /// What LiteLLM's response headers said of how the run was routed; written on the ledger line, not on the result.
    pub routing: Routing,
    /// The effort the run asked for and the option its client was given. Not what the provider used.
    pub effort: Option<Requested>,
    /// The task the delegation was rated as, when the caller sent one: carried so the owner can audit it.
    pub rating: Option<Rating>,
    /// The reason the caller gave for a model the task's rating does not cover.
    pub over_tier_reason: Option<String>,
    /// The chain this run is the last launch of, when it was run by address: every step, which one served and why each
    /// other did not (docs/model-gateway/routes.md section 5).
    pub chain: Option<Value>,
    /// The rounds of a run that asked for a repair loop, and why the loop stopped when it did.
    pub repair: Option<crate::repair::RepairReport>,
    /// The language servers the run had, and whether they were on.
    pub lsp: Option<crate::lsp::LspReport>,
}

impl RunResult {
    /// The result as the node runner prints it: its members in the order it spreads them.
    pub fn to_json(&self) -> Value {
        Value::Obj(self.to_object())
    }

    pub(crate) fn to_object(&self) -> Object {
        let mut members = vec![
            ("client", Value::str(&self.client)),
            ("cost_usd", Value::Num(self.cost_usd)),
            ("family", Value::str(&self.family)),
            ("mode", Value::str(self.mode.as_str())),
            ("model", Value::str(&self.model)),
            ("output_path", Value::str(&self.output_path)),
            ("run_id", Value::str(&self.run_id)),
            ("status", Value::str(if self.ok { "ok" } else { "failed" })),
            ("summary", Value::str(&self.summary)),
            ("tokens", tokens_json(self.tokens)),
            ("workflow", Value::str(&self.workflow)),
        ];
        let optional = [
            ("reason", self.reason.as_deref().map(Value::str)),
            ("unavailable_until", self.unavailable_until.as_deref().map(Value::str)),
        ];
        members.extend(optional.into_iter().filter_map(|(key, value)| value.map(|value| (key, value))));
        // How the client's process ended, after the reason: its exit code (null for a signal or no start), the
        // signal's name, the end of its stderr, and the failure decoded from them.
        let optional = [
            ("exit_code", self.stderr_tail.as_ref().map(|_| self.exit_code.map_or(Value::Null, |code| Value::Num(f64::from(code))))),
            ("signal", self.signal.map(|signal| Value::str(&signal_name(signal)))),
            ("stderr_tail", self.stderr_tail.as_deref().map(Value::str)),
            ("failure", self.failure.as_ref().map(Failure::to_json)),
        ];
        members.extend(optional.into_iter().filter_map(|(key, value)| value.map(|value| (key, value))));
        // A writing run's report sits where the node runner spreads it: after the reason, before the escalation's own members.
        if let Some(write) = &self.write {
            members.extend(write.members());
        }
        members.extend(self.lsp.iter().map(|lsp| ("lsp", lsp.to_json())));
        members.extend(self.repair.iter().map(|repair| ("repair", repair.to_json())));
        let optional = [
            ("attempt", self.attempt.map(|attempt| Value::Num(attempt as f64))),
            ("attempt_of", self.attempt_of.as_deref().map(Value::str)),
            ("cleanup_warning", self.cleanup_warning.as_deref().map(Value::str)),
            ("warnings", (!self.warnings.is_empty()).then(|| Value::Arr(self.warnings.iter().map(|line| Value::str(line)).collect()))),
            ("rewritten", self.rewrite.as_ref().map(Rewrite::to_json)),
            ("effort", self.effort.as_ref().map(Requested::to_json)),
            ("rating", self.rating.as_ref().map(Rating::to_json)),
            ("over_tier_reason", self.over_tier_reason.as_deref().map(Value::str)),
        ];
        members.extend(optional.into_iter().filter_map(|(key, value)| value.map(|value| (key, value))));
        members.extend(self.fallback.iter().flat_map(FallbackReport::members));
        members.extend(self.retry.iter().map(|retry| ("retry", retry.to_json())));
        members.extend(self.chain.iter().map(|chain| ("chain", chain.clone())));
        if self.fallback.is_some() {
            members.push(("routing", self.routing.report(&self.client, &self.model, self.fallback.is_some())));
        }
        let mut object = Object::new();
        for (key, value) in members {
            object.set(key, value);
        }
        object
    }
}

impl AttemptedRun for RunResult {
    fn is_ok(&self) -> bool {
        self.ok
    }
    fn run_id(&self) -> &str {
        &self.run_id
    }
    fn client(&self) -> &str {
        &self.client
    }
    fn model(&self) -> &str {
        &self.model
    }
    fn family(&self) -> Option<&str> {
        Some(&self.family)
    }
    fn summary(&self) -> Option<&str> {
        Some(&self.summary)
    }
    fn set_summary(&mut self, summary: String) {
        self.summary = summary;
    }
    fn reason(&self) -> Option<&str> {
        self.reason.as_deref()
    }
    fn output_path(&self) -> &str {
        &self.output_path
    }
    fn check_output_path(&self) -> Option<&str> {
        self.write.as_ref().and_then(|write| write.check.as_ref()).map(|check| check.output_path.as_str())
    }
    fn free_refusal(&self) -> Option<String> {
        let said = [self.failure.as_ref().map_or("", |failure| failure.reason.as_str()), self.stderr_tail.as_deref().unwrap_or_default()];
        crate::free_fallback::refusal_in(self.reason.as_deref(), &said)
    }
    fn route(&self) -> Option<Value> {
        Some(self.routing.report(&self.client, &self.model, self.fallback.is_some()))
    }
}

/// The tokens as the result and the ledger write them: `cached`, `input`, `output`.
fn tokens_json(tokens: RunTokens) -> Value {
    json::object(vec![("cached", Value::Num(tokens.cached)), ("input", Value::Num(tokens.input)), ("output", Value::Num(tokens.output))])
}

/// Where a client model stands for one delegation: the facts a run settles before it launches anything.
pub(crate) struct Placed {
    repository: Option<String>,
    pub(crate) client: ClientConfig,
    config: GatewayConfig,
    pub(crate) entry: Option<ModelEntry>,
    family: String,
    root: Option<String>,
}

/// What a delegation needs before it can run, as a batch plan checks it: where it stands, what it costs and what
/// holds that cost.
pub struct Checked {
    pub repository: Option<String>,
    pub client: ClientConfig,
    pub config: GatewayConfig,
    pub entry: Option<ModelEntry>,
    pub family: String,
    pub root: Option<String>,
    pub cap: CapSource,
    pub cost_class: CostClass,
    pub estimate: Option<Estimate>,
}

/// What a batch writes on the ledger line of each attempt of one of its delegations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BatchTag {
    pub batch_id: String,
    pub delegation: String,
}

/// Whether the run asks for an effort on a client model whose levels are unknown. A step of a chain is then planned and
/// the effort passed through as asked, marked unverified in the plan and the report; an explicit client and model
/// run is refused (`effort`).
fn effort_unverified(input: &RunInput) -> bool {
    input.effort.is_some() && matches!(crate::effort::levels_of(&input.client, &input.model), crate::effort::Knowledge::Unknown { .. })
}

/// What one attempt is launched with: the escalation's own options, and the reservation a batch already took for it.
pub struct RunOptions<'a> {
    /// Absent on the first attempt, which nothing links to.
    pub link: Option<crate::escalation::AttemptLink>,
    /// Called once everything that can refuse the run has passed and before anything is launched.
    pub start_check: Option<crate::escalation_run::StartCheck<'a>>,
    /// A reservation taken up front for this attempt, which it uses and settles instead of reserving its own.
    pub reservation: Option<Reservation>,
    /// The batch plan and delegation this attempt belongs to, written on its ledger line.
    pub tag: Option<BatchTag>,
    /// Set when this attempt is the free fallback of one that found no free copy.
    pub fallback: Option<FallbackReport>,
    /// Set when this attempt runs again after a wait the proxy named.
    pub retry: Option<RetryReport>,
    /// Set when this attempt is one step of a chain run by address.
    pub chain: Option<ChainLink>,
    /// The model's family, when the chain already knows it; the catalogue is not asked.
    pub family: Option<String>,
    /// Set when this attempt is one step of an escalation ladder: the worktree the steps share, and what the step before it left.
    pub shared: Option<SharedWork>,
    /// Whether this attempt is a step of an escalation ladder: what its check says goes to the next step's model, so the check runs confined.
    pub ladder: bool,
}

/// What the steps of an escalation ladder share: the worktree the first step made (a later step works in it and
/// makes none of its own) and what the step before left in it (its errors and its diff).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SharedWork {
    pub dir: String,
    pub branch: String,
    pub seed: Option<(String, String, Option<String>)>,
}

/// What a run that is a step of a chain writes into its own log: the chain's events so far, then `step.start`, and
/// at its end `step.served` or `step.fail`, so the log alone says where the run stands in its chain.
#[derive(Clone, Debug, PartialEq)]
pub struct ChainLink {
    /// The chain's events up to this launch: the plan, the steps skipped or failed before it, and the fallback.
    pub before: Vec<(&'static str, Value)>,
    /// The step's place in the plan.
    pub index: usize,
    pub step: String,
    /// The effort the run asked for, which the step was given as asked.
    pub effort_passed: Option<String>,
    /// The step's accounts all have a declared cap, which bounds the run in place of a price estimate.
    pub account_capped: bool,
}

impl ChainLink {
    /// The event that ends this step with `result`: `step.served`, or `step.fail` with the reason and its detail.
    pub fn outcome(&self, result: &RunResult) -> (&'static str, Value) {
        let base = vec![("index", Value::count(self.index)), ("step", Value::str(&self.step)), ("run_id", Value::str(&result.run_id))];
        if result.ok {
            let mut members = base;
            members.extend(self.effort_passed.as_deref().map(|effort| ("effort_passed", Value::str(effort))));
            return ("step.served", json::object(members));
        }
        let mut members = base;
        members.push(("reason", Value::str(result.reason.as_deref().unwrap_or("failed"))));
        members.extend(result.failure.as_ref().map(|failure| ("detail", Value::str(&failure.reason))));
        ("step.fail", json::object(members))
    }
}

impl RunOptions<'_> {
    /// The options of a run that is not part of a batch: nothing taken up front, and nothing tagged.
    fn plain<'a, 'b: 'a>(options: &'a AttemptOptions<'b>) -> RunOptions<'a> {
        RunOptions { link: options.link.clone(), start_check: options.start_check, reservation: None, tag: None, fallback: options.fallback.clone(), retry: options.retry.clone(), chain: None, family: None, shared: None, ladder: false }
    }
}

/// Takes a slot of the client an attempt is about to run on; the attempt gives it back when it ends.
pub type SlotTaker<'a, 'b> = &'a dyn Fn(&str) -> SlotGuard<'b>;

/// What a batch hands one delegation: its pre-taken reservation, its tag, and the slot it must hold on the client
/// each attempt runs on.
#[derive(Default)]
pub struct DelegationOptions<'a, 'b> {
    pub reservation: Option<Reservation>,
    pub tag: Option<BatchTag>,
    pub slot: Option<SlotTaker<'a, 'b>>,
}

/// The task of one attempt on one model with its gates (`gated_attempt`): what it is asked, where, and what an
/// earlier attempt on another model on the same worktree left for it.
pub(crate) struct GatedTask<'a> {
    pub(crate) task: &'a str,
    pub(crate) paths: &'a LaunchPaths,
    pub(crate) network: &'a NetworkScope,
    pub(crate) worker: Option<&'a Worker>,
    /// The errors and the diff so far of an attempt that came before, which a new model starts from.
    pub(crate) seed: Option<Seed>,
}

/// What an earlier attempt left on the worktree: its failure, in words, and the diff it made.
pub(crate) struct Seed {
    pub(crate) problem: String,
    pub(crate) diff: String,
    /// What the advisor said of the failure, which leads the new model's prompt.
    pub(crate) advice: Option<String>,
}

/// One launch of an attempt and what its output and its process said.
pub(crate) struct GatedRound {
    pub(crate) launched: (ProcessResult, Ending),
    pub(crate) output: ClientOutput,
    pub(crate) warnings: Vec<String>,
    pub(crate) routing: Routing,
    pub(crate) delegate_reason: Option<String>,
    pub(crate) cancelled: Option<String>,
    /// What the client's own output said ended the attempt, when it did: the reason the run finishes with and the
    /// words of whoever refused it.
    pub(crate) stopped: Option<crate::event_adapters::Stop>,
}

/// What an attempt came to: its last launch, the staged check after it, what every round cost, and the rounds.
pub(crate) struct Gated {
    pub(crate) last: GatedRound,
    pub(crate) finished: Option<FinishedWrite>,
    pub(crate) tokens: RunTokens,
    pub(crate) cost_usd: f64,
    /// The last answer any round gave.
    pub(crate) answer: Option<String>,
    pub(crate) repair: Option<crate::repair::RepairReport>,
    /// What the attempt's language servers came to; `None` when the repository holds no language the gateway knows.
    pub(crate) lsp: Option<crate::lsp::LspReport>,
    /// What every launch of the attempt warned of, each once, in the order it was said.
    pub(crate) warnings: Vec<String>,
}

/// Adds the warnings of one launch to those of the attempt, each once.
pub(crate) fn remember_warnings(all: &mut Vec<String>, more: &[String]) {
    for warning in more {
        if !all.contains(warning) {
            all.push(warning.clone());
        }
    }
}

/// One line on why a round ended: what its stderr or its own error said last, else its reason.
fn drop_note(played: &GatedRound, stderr: &str) -> String {
    let said = played.output.error.as_ref().map(|error| error.text.trim().to_string()).filter(|text| !text.is_empty());
    let line = stderr.lines().map(str::trim).rfind(|line| !line.is_empty()).map(str::to_string);
    crate::run_failure::tail(&said.or(line).or_else(|| played.delegate_reason.clone()).unwrap_or_else(|| "the run ended".to_string()), 300)
}

/// Where a run works, and how it leaves: in the repository itself when the client model's read-only proof
/// passed, else in a throwaway directory that `release` deletes. A writing run works in a worktree of its own,
/// which it never releases: the kept list is what removes it.
pub(crate) struct Workplace {
    pub(crate) dir: String,
    /// The repository a throwaway worktree was added to; `None` for a plain directory.
    pub(crate) worktree_of: Option<String>,
    pub(crate) throwaway: bool,
    /// The branch a writing run's worktree is on.
    pub(crate) branch: Option<String>,
}

/// Everything one launched run needs beyond its input, settled before anything starts.
pub(crate) struct Delegated<'a> {
    pub(crate) started_at: i64,
    pub(crate) started_ms: f64,
    pub(crate) binary: &'a str,
    pub(crate) config: &'a GatewayConfig,
    pub(crate) entry: Option<&'a ModelEntry>,
    pub(crate) family: &'a str,
    pub(crate) id: &'a str,
    pub(crate) input: &'a RunInput,
    pub(crate) run_dir: &'a str,
    pub(crate) work_dir: &'a str,
    /// The repository root the run works in, when it names a repository.
    pub(crate) repo: Option<&'a str>,
    /// The branch a writing run's worktree is on.
    pub(crate) branch: Option<&'a str>,
    /// The worktrees of the repository a writing run watches, with what they held before the delegate ran.
    pub(crate) watched: Vec<WatchedWorktree>,
    /// When the run's grant or workflow lapses; the check may not outlive it.
    pub(crate) ends_at_ms: Option<i64>,
    /// The spend cap the run's workflow runs under, read before the run started; `None` for a workflow without one.
    pub(crate) budget_usd: Option<f64>,
    /// The run's event log, which the launch reports to as it goes.
    pub(crate) events: &'a RunEvents<'a>,
    /// The seat of the run's advisor, when it asked for one.
    pub(crate) advisor: Option<&'a crate::advisor::AdvisorSeat>,
    /// The ladder this run is a step of: the worktree it shares and what the step before it left.
    pub(crate) shared: Option<&'a SharedWork>,
    /// Whether the run is a step of a ladder (see `RunOptions::ladder`).
    pub(crate) ladder: bool,
}

pub struct RunCommand<'a> {
    pub runtime: &'a Runtime,
}

impl RunCommand<'_> {
    /// Reads the input and runs the delegation: a run, retried, climbed and swapped as the escalation decides.
    pub fn run(&self, raw: &Value) -> Result<Value, GatewayError> {
        // `escalate` as an object asks for the ladder; as a flag it is the retry, the climb and the swap.
        if let Some(request) = crate::ladder::read_request(raw)? {
            return self.run_ladder(&request, raw);
        }
        if crate::chain_run::names_a_chain(raw) {
            return (crate::chain_run::ChainRunner { command: self }).run(raw);
        }
        let input = read_run_input(raw)?;
        let delegation = (EscalatedRun { runtime: self.runtime }).run(&input, &mut |attempt, options| self.run_once(attempt, &RunOptions::plain(options)))?;
        Ok(match delegation {
            Delegation::Run(escalated) => {
                let mut result = escalated.run.to_object();
                for (key, value) in escalated.report.members() {
                    result.set(key, value);
                }
                Value::Obj(result)
            }
            Delegation::Unavailable(unavailable) => unavailable.to_json(),
        })
    }

    /// One delegation whose input is already read, with the reservation a batch took for it. Only its first
    /// attempt holds that reservation: a retry, a climb or a swap reserves its own, as any attempt does. Each
    /// attempt holds a slot of the client it really runs on, which after a fall-through is not the client its
    /// delegation was planned for.
    pub fn delegation(&self, input: &RunInput, given: &DelegationOptions) -> Result<Delegation<RunResult>, GatewayError> {
        let mut held = given.reservation.clone();
        (EscalatedRun { runtime: self.runtime }).run(input, &mut |attempt, options| {
            let taken = held.take();
            let give = given.slot.map(|slot| slot(&attempt.client));
            let result = self.run_once(
                attempt,
                &RunOptions { link: options.link.clone(), start_check: options.start_check, reservation: taken, tag: given.tag.clone(), fallback: options.fallback.clone(), retry: options.retry.clone(), chain: None, family: None, shared: None, ladder: false },
            );
            drop(give);
            result
        })
    }

    /// What a delegation needs before it can run, as a batch plan checks it without launching or reserving
    /// anything: its client model, the data policy, its workflow, its estimate, and the grant that covers it. The
    /// first thing wrong is the refusal it returns.
    pub fn check(&self, asked: &RunInput) -> Result<Checked, GatewayError> {
        let rerouted = reroute(self.runtime, asked)?;
        let input = rerouted.as_ref().map_or(asked, |(routed, _)| routed);
        let placed = self.place(input, None, false)?;
        let cost_class = run_cost_class(&placed.client, input);
        let estimate = (CapGuard { runtime: self.runtime }).estimate(input, placed.entry.as_ref(), &placed.config)?;
        self.require_workflow_open(&input.workflow)?;
        let cap = self.cap_source(cost_class, input)?;
        self.require_image_checked(input)?;
        Ok(Checked {
            repository: placed.repository,
            client: placed.client,
            config: placed.config,
            entry: placed.entry,
            family: placed.family,
            root: placed.root,
            cap,
            cost_class,
            estimate,
        })
    }

    /// A fresh run id, and the run directory that run keeps its prompt, output and result in.
    /// A caller that started this gateway to run one delegation names the id of the first run in `MODEL_GATEWAY_RUN_ID`
    /// (the MCP server does, so it can answer with the id at once); a later attempt, whose directory is not free, takes a fresh one.
    pub fn allot(&self, root: Option<&str>, at_ms: i64) -> Result<(String, String), GatewayError> {
        if let Some(named) = self.runtime.env.get(crate::mcp_spawn::RUN_ID_VARIABLE).filter(|id| crate::mcp_spawn::plain_id(id)) {
            let run_dir = self.run_dir(root, named)?;
            if !self.runtime.files.exists(&run_dir).unwrap_or(true) {
                return Ok((run_dir, named.clone()));
            }
        }
        let id = run_id(at_ms, &crate::commands::random_suffix());
        let run_dir = self.run_dir(root, &id)?;
        // A later attempt of a delegation the MCP server started is linked to the id the client holds, so the client's id leads to the newest attempt.
        if let Some(named) = self.runtime.env.get(crate::mcp_spawn::RUN_ID_VARIABLE).filter(|id| crate::mcp_spawn::plain_id(id)) {
            crate::mcp_spawn::note_attempt(self.runtime, named, &id);
        }
        Ok((run_dir, id))
    }

    /// One attempt: a single run of one client model, which the escalation wraps.
    pub(crate) fn run_once(&self, asked: &RunInput, options: &RunOptions) -> Result<RunResult, AttemptError> {
        self.refuse_nested()?;
        if asked.inner_check.is_some() {
            crate::inner_check::refuse_unsupported(&asked.client)?;
            // A machine that cannot confine the check is told now, before the caps hold an estimate, a workflow is
            // joined or a worktree is made: nothing of the run exists yet to settle. (`prepare` asks again, of the
            // run's own grants, once the worktree is there.)
            crate::check_confine::probe(self.runtime.process.as_ref(), &temp_root(&self.runtime.env))?;
        } else if writing(asked).is_some() && asked.repair.is_some() {
            // The check's output goes back to a model in a repair round, so the check runs confined, and a machine
            // that cannot confine it refuses here, as it does for the inner check (a ladder asks before its steps).
            crate::check_confine::probe(self.runtime.process.as_ref(), &temp_root(&self.runtime.env))?;
        }
        // OpenCode's direct Go provider is run through LiteLLM's copy of the model, and the run says so.
        let rerouted = reroute(self.runtime, asked)?;
        let given = rerouted.as_ref().map_or(asked, |(routed, _)| routed);
        let placed = self.place(given, options.family.as_deref(), options.chain.is_some())?;
        let Placed { repository, client, config, entry, family, root } = placed;
        // The advisor is judged like any call that carries the repository's code, before anything is taken.
        let advisor = self.place_advisor(given)?;
        let held = options.reservation.as_ref();
        let cost_class = run_cost_class(&client, given);
        // The other checkouts of the repository, watched from before anything is taken: the listing itself
        // refuses the run when it cannot be read, so a refusal leaves no reservation to settle, no workflow
        // joined, and no worktree kept behind it.
        let watched = match writing(given) {
            Some(write) => self.watch_others(root.as_deref().unwrap_or(write.repo))?,
            None => Vec::new(),
        };
        // A metered-employer delegation that starts later than its plan was checked (a batch's dependent) needs
        // its grant to still stand.
        let within = match held {
            Some(_) if cost_class == CostClass::MeteredEmployer => Some(self.within_grant(given)?),
            _ => None,
        };
        let input = within.as_ref().unwrap_or(given);
        if let Some(start_check) = options.start_check {
            if let Some(blocked) = start_check(input)? {
                (CapGuard { runtime: self.runtime }).release(held, self.runtime.clock.now_ms())?;
                return Err(AttemptError::CannotStart(blocked));
            }
        }
        // A writing run never works in a throwaway directory: its worktree is the caller's to take.
        let throwaway = match writing(input) {
            Some(_) => false,
            None => self.needs_throwaway(input, entry.as_ref())?,
        };
        let caps = CapGuard { runtime: self.runtime };
        let estimate = match held {
            Some(reservation) => Some(reservation.estimate.clone()),
            None => match caps.estimate(input, entry.as_ref(), &config) {
                // A chain step on accounts with declared caps runs without a price: the caps bound it.
                Err(error) if error.code == "no-estimate" && options.chain.as_ref().is_some_and(|link| link.account_capped) => None,
                estimate => estimate?,
            },
        };
        self.require_workflow_open(&input.workflow)?;
        // The workflow's spend cap, read from the ledger before anything is taken: a run that would start past the
        // cap is refused here, before its estimate is reserved.
        let budget_usd = self.workflow_budget(input)?;
        self.require_budget(input, budget_usd)?;
        let cap = match held {
            Some(_) => CapSource::MeteredPersonal,
            None => self.cap_source(cost_class, input)?,
        };
        // The last refusal before anything is taken: an effort goes only to an image whose client was checked to take it.
        let unverified = options.chain.is_some() && effort_unverified(input);
        if let Err(error) = if unverified { Ok(()) } else { self.require_image_checked(input) } {
            let released = (CapGuard { runtime: self.runtime }).release(held, self.runtime.clock.now_ms());
            return Err(with_release_note(error, released).into());
        }
        let started_at = self.runtime.clock.now_ms();
        let started_ms = self.runtime.clock.monotonic_ms();
        let (run_dir, id) = match held {
            Some(reservation) => (reservation.record.run_dir.clone(), reservation.record.run_id.clone()),
            None => self.allot(root.as_deref(), started_at)?,
        };
        let reservation = match held {
            Some(reservation) => Some(reservation.clone()),
            None => caps.reserve(&ReserveArgs {
                cap: &cap,
                config: &config,
                cost_class,
                estimate: estimate.as_ref(),
                input,
                now_ms: self.runtime.clock.now_ms(),
                run_dir: &run_dir,
                run_id: &id,
            })?,
        };
        self.join_workflow(&input.workflow, budget_usd, reservation.as_ref())?;
        let workplace = match (writing(input), &options.shared) {
            // A step of a ladder works in the worktree the first step made.
            (Some(_), Some(shared)) => Workplace { dir: shared.dir.clone(), worktree_of: None, throwaway: false, branch: Some(shared.branch.clone()) },
            (Some(write), None) => self.write_workplace(&write, root.as_deref().unwrap_or(write.repo), &id, started_at)?,
            (None, _) => self.workplace(root.as_deref(), throwaway)?,
        };
        let input = held_to(input, reservation.as_ref());
        // A gateway killed before it finished a run beside this one left that run's log open; it is closed here.
        let runs = crate::text::dirname(&run_dir);
        recover_lost(self.runtime.files.as_ref(), self.runtime.process.as_ref(), self.runtime.clock.as_ref(), &runs);
        // The log's first line goes in before anything else of the run, so its directory is made here.
        let _ = self.runtime.files.mkdir_all(&run_dir);
        let identity = RunIdentity { run_id: id.clone(), workflow: input.workflow.clone(), client: input.client.clone(), model: input.model.clone(), family: family.clone() };
        let events = RunEvents::start(
            self.runtime.files.as_ref(),
            self.runtime.clock.as_ref(),
            &run_dir,
            identity,
            &RunStart { mode: input.mode.as_str(), time_limit_s: input.time_limit_s },
        )
        .with_stall(crate::stall::StallPolicy::from_settings(&config.settings.stall), self.runtime.process.as_ref());
        // The run is listed in the global index, when this machine has a state directory to keep one in.
        let events = events.indexed(crate::locations::run_index_path(&self.runtime.env).ok().as_deref());
        if let Some((_, rewrite)) = &rerouted {
            events.record("route.rewritten", rewrite.to_json());
        }
        if let Some(fallback) = &options.fallback {
            events.record("fallback", fallback.event());
        }
        if let Some(retry) = &options.retry {
            events.record("retry", retry.to_json());
        }
        if let Some(effort) = input.effort.as_deref() {
            events.record("effort", Requested::of(&input.client, effort).to_json());
        }
        if let Some(tag) = &options.tag {
            events.record("batch", json::object(vec![("batch_id", Value::str(&tag.batch_id)), ("delegation", Value::str(&tag.delegation))]));
        }
        if let Some(link) = &options.chain {
            for (kind, data) in &link.before {
                events.record(kind, data.clone());
            }
            events.record("step.start", json::object(vec![("index", Value::count(link.index)), ("step", Value::str(&link.step)), ("run_id", Value::str(&id))]));
        }
        let delegated = self.delegate(&Delegated {
            started_at,
            started_ms,
            binary: &client.binary,
            config: &config,
            entry: entry.as_ref(),
            family: &family,
            id: &id,
            input: &input,
            run_dir: &run_dir,
            work_dir: &workplace.dir,
            repo: root.as_deref(),
            branch: workplace.branch.as_deref(),
            watched,
            ends_at_ms: reservation.as_ref().and_then(|reservation| reservation.ends_at_ms),
            budget_usd,
            events: &events,
            shared: options.shared.as_ref(),
            ladder: options.ladder,
            advisor: advisor.as_ref(),
        });
        let warning = self.release(&workplace);
        // A run that ends in an error of the gateway's own (the machine could not confine the inner check once the
        // worktree was there, a file it needed could not be written) settles what it reserved, at no cost.
        let mut result = match delegated {
            Ok(result) => result,
            Err(error) => {
                let released = caps.release(reservation.as_ref(), self.runtime.clock.now_ms());
                return Err(with_release_note(error, released).into());
            }
        };
        result.rewrite = rerouted.map(|(_, rewrite)| rewrite);
        result.fallback = options.fallback.clone();
        result.retry = options.retry.clone();
        if result.fallback.is_some() {
            events.record("routing", result.routing.report(&result.client, &result.model, result.fallback.is_some()));
        }
        if let Some(fallback) = &result.fallback {
            result.summary = format!("{}\n{}", fallback.notice(), result.summary);
        }
        if let Some(link) = &options.link {
            result.attempt = Some(link.attempt);
            result.attempt_of = link.attempt_of.clone();
        }
        result.cleanup_warning = warning;
        (LedgerStore { runtime: self.runtime }).append_run(&self.ledger_record(&result, repository.as_deref(), started_ms, cost_class, options.tag.as_ref(), (input.profile.as_deref(), run_scope(&config, input.profile.as_deref(), input.narrow.as_ref()), &client.binary)))?;
        caps.settle(reservation.as_ref(), result.cost_usd, self.runtime.clock.now_ms())?;
        let ledger = (LedgerStore { runtime: self.runtime }).read()?;
        let windows = plan_windows(
            &input.client,
            client.plan_limits.as_deref().unwrap_or(&[]),
            &crate::caps::run_records(&ledger),
            self.runtime.clock.now_ms(),
            config.settings.plan_warning_ratio,
        );
        result.warnings.extend(warnings_of(&input.client, &windows));
        let text = format!("{}\n", json::pretty(&result.to_json()));
        self.runtime.files.write_text(&join(&[&run_dir, "result.json"]), &text).map_err(GatewayError::from_fs)?;
        if let Some(link) = &options.chain {
            let (kind, data) = link.outcome(&result);
            events.record(kind, data);
        }
        events.finish(finished_data(&result));
        Ok(result)
    }

    /// Checks the sandbox image an effort would go to, making the check when none is saved; a run that asks for no
    /// effort neither starts nor reads anything here.
    pub(crate) fn require_image_checked(&self, input: &RunInput) -> Result<(), GatewayError> {
        match input.effort.as_deref() {
            Some(effort) => crate::effort_image::ensure_checked(self.runtime, &input.client, &input.model, effort),
            None => Ok(()),
        }
    }

    /// A metered-employer delegation that starts later than its plan was checked (a batch's dependent) needs its
    /// grant to still stand: it is refused `no-grant` when every grant lapsed, and `grant-expiring` when under a
    /// minute is left on it, and a run with more time than that is held to what is left.
    pub(crate) fn within_grant(&self, input: &RunInput) -> Result<RunInput, GatewayError> {
        let now = self.runtime.clock.now_ms();
        let grant = (GrantGuard { runtime: self.runtime }).require(&input.workflow, &input.client, now)?;
        let expires = crate::timestamps::parse(&grant.expires_at).unwrap_or_default();
        let left_s = (expires - now).div_euclid(1000);
        if left_s < MIN_GRANT_TIME_LEFT_S {
            return Err(GatewayError::new(
                "grant-expiring",
                format!(
                    "grant {} for workflow {} has {} seconds left, under the {} a run needs",
                    grant.id,
                    input.workflow,
                    left_s.max(0),
                    MIN_GRANT_TIME_LEFT_S
                ),
            ));
        }
        if left_s as f64 >= input.time_limit_s {
            return Ok(input.clone());
        }
        let mut held = input.clone();
        held.time_limit_s = left_s as f64;
        Ok(held)
    }

    /// A delegate may not delegate on: the mark is in its environment, so this call came from inside one.
    pub(crate) fn refuse_nested(&self) -> Result<(), GatewayError> {
        if self.runtime.env.contains_key(DELEGATION_MARK) {
            return Err(GatewayError::new("nested-delegation", format!("a delegate may not delegate on: {DELEGATION_MARK} is set in this environment")));
        }
        Ok(())
    }

    /// Where a client model stands for one delegation, or the refusal that says why it cannot run: the client
    /// and its provider, the model the catalogue places, the repository it works in and the data policy for it.
    pub(crate) fn place(&self, input: &RunInput, family_hint: Option<&str>, chain_step: bool) -> Result<Placed, GatewayError> {
        let config = load_config(self.runtime)?;
        let Some(client) = config.clients.get(&input.client).cloned() else {
            return Err(GatewayError::new("unknown-model", format!("the gateway knows no client {}", input.client)));
        };
        // A step of a chain names the provider the shipped chains give it (the Go, Vibe API and free routes); only a
        // provider list this machine states itself can still refuse it.
        if input.client == "opencode" && (!chain_step || client.providers.is_some()) {
            require_allowed_provider(&input.model, client.providers.as_deref())?;
        }
        require_provider(input, &client)?;
        let entry = catalogue_entry(&config, &input.client, &input.model)?;
        crate::litellm_catalogue::require_usable(self.runtime, &config, &input.client, &input.model)?;
        // A model above the task's rating is refused, unless the caller gave the reason the rating could not see. A
        // model the catalogue gives no tier is not refused here (the other rules decide it), and a chain's own step is
        // the chain's choice, never the caller's.
        let over_tier = input.rating.as_ref().zip(entry.as_ref()).filter(|(rating, entry)| !chain_step && entry.tier > rating.tier && input.over_tier_reason.is_none());
        if let Some((rating, entry)) = over_tier {
            return Err(GatewayError::new(
                "over-tier",
                format!(
                    "{}:{} is {}, above the task's rating {}: pick a model of that tier, or give over_tier_reason",
                    input.client,
                    input.model,
                    entry.tier.as_str(),
                    rating.tier.as_str()
                ),
            ));
        }
        // A chain step on the free proxy is the chain's own: its address says free, and the chain never leaves the free half.
        if !chain_step && crate::run::is_free_only(&input.client, &input.model) && !self.is_free(&config, &input.client, &input.model) {
            return Err(GatewayError::new(
                "free-only-refused",
                format!("{}:{} is not priced at zero: this client runs free models only, so a billed one is never run", input.client, input.model),
            ));
        }
        let family = match entry.as_ref().map(|entry| entry.family.clone()).or_else(|| family_hint.map(str::to_string)).or_else(|| family_of_model_id(&input.model).map(str::to_string)) {
            Some(family) => family,
            None => crate::litellm_catalogue::place_unlisted(self.runtime, &config, &input.client, &input.model)?,
        };
        let root = match &input.repo {
            Some(repo) => Some(self.repository_root(repo)?),
            None => None,
        };
        let repository = self.permission(input, &config, &family)?;
        // Last, so every other refusal (the data policy, the profile, the provider) is the one a caller reads first.
        if !(chain_step && effort_unverified(input)) {
            crate::effort::require(input)?;
        }
        Ok(Placed { repository, client, config, entry, family, root })
    }

    /// The data policy's permission for this client model, or a refusal naming the rule. A run with a repository
    /// reads it, so it carries code whatever the caller marks; an inline run carries only what the caller declares.
    /// The result is the repository the ledger keys the run by.
    fn permission(&self, input: &RunInput, config: &GatewayConfig, family: &str) -> Result<Option<String>, GatewayError> {
        let scope = resolve_declared_scope(self.runtime, input.repo.as_deref(), input.data_scope.as_deref())?;
        let subject = PolicySubject { client: input.client.clone(), model: input.model.clone(), family: family.to_string() };
        let decision = decide_policy(config, &scope, std::slice::from_ref(&subject));
        let permission: Option<&ModelPermission> = decision.permissions.first().filter(|permission| permission.permitted);
        let Some(permission) = permission else {
            return Err(GatewayError::new("policy-refused", format!("{}:{} is not permitted: {}", input.client, input.model, decision.reason)));
        };
        let carries = input.carries.map_or((false, false), |carries| (carries.code, carries.history));
        let carries_code = if input.repo.is_none() { carries.0 } else { true };
        if carries_code && !permission.may_send.code {
            return Err(GatewayError::new("policy-refused", format!("{}:{} may not carry code: {}", input.client, input.model, decision.reason)));
        }
        if carries.1 && !permission.may_send.history {
            return Err(GatewayError::new("policy-refused", format!("{}:{} may not carry history: {}", input.client, input.model, decision.reason)));
        }
        if input.free_only == Some(true) && !self.is_free(config, &input.client, &input.model) {
            return Err(GatewayError::new(
                "free-only-refused",
                format!(
                    "{}:{} is not free: the LiteLLM catalogue does not mark it free (every deployment of it must be), and a free-only run never falls back to another model",
                    input.client, input.model
                ),
            ));
        }
        if let Some(profile) = &input.profile {
            let every: Vec<PolicySubject> = config
                .models
                .iter()
                .map(|model| PolicySubject { client: model.client.clone(), model: model.model.clone(), family: model.family.clone() })
                .collect();
            let decision = decide_policy(config, &scope, &every);
            hold_to_profile(config, &decision, profile, input.narrow.as_ref(), &input.client, &input.model, input.provider.as_deref(), &crate::commands::ledger_standing(self.runtime))?;
        }
        Ok(match scope {
            DataScope::Repository { key, .. } | DataScope::Public { key } => Some(key),
            _ => None,
        })
    }

    /// Whether a client model is free: the catalogue's flag; a model the catalogue is silent on is not.
    fn is_free(&self, config: &GatewayConfig, client: &str, model: &str) -> bool {
        let reading = crate::litellm_catalogue::read_catalogue(self.runtime);
        crate::litellm_catalogue::is_free(config, reading.catalogue.as_ref(), client, model)
    }

    /// Whether the run must work in a throwaway directory: a client model goes in place only when its read-only
    /// proof passed on this machine, whatever the client.
    fn needs_throwaway(&self, input: &RunInput, entry: Option<&ModelEntry>) -> Result<bool, GatewayError> {
        let files = read_proof_files(self.runtime)?;
        let names: Vec<&str> = entry.and_then(|entry| entry.names.as_ref()).map_or(Vec::new(), |names| names.iter().map(String::as_str).collect());
        Ok(!matches!(read_only_proof(&files, &input.model, &names, &input.client), ReadOnlyProof::Proven { .. }))
    }

    /// The repository's top level, which is where the delegate works. A path git cannot read, or one in no
    /// repository at all, is an error: a run that names a repository never falls back to an inline one.
    fn repository_root(&self, repo: &str) -> Result<String, GatewayError> {
        let root = self.runtime.git.root(repo).and_then(|root| root.ok_or_else(|| "not a git repository".to_string()));
        root.map_err(|message| GatewayError::new("repository-unreadable", format!("{repo}: {message}")))
    }

    /// Where the run keeps its prompt, its output and its result: in the repository's common directory when it
    /// has one, so a worktree's run is found with the repository's other runs, and in this machine's state
    /// directory otherwise.
    fn run_dir(&self, root: Option<&str>, id: &str) -> Result<String, GatewayError> {
        let Some(root) = root else {
            return Ok(join(&[&locations::runs_dir(&self.runtime.env)?, id]));
        };
        Ok(join(&[&self.common_dir(root)?, "model-gateway", "runs", id]))
    }

    /// The repository's common directory, which every gateway directory of the repository sits in.
    pub(crate) fn common_dir(&self, root: &str) -> Result<String, GatewayError> {
        self.runtime.git.common_dir(root).map_err(|message| GatewayError::new("repository-unreadable", format!("{root}: {message}")))
    }

    /// What the run's estimate is held against: the grant that covers a metered-employer run, which it is
    /// refused without, or the metered-personal caps.
    pub(crate) fn cap_source(&self, cost_class: CostClass, input: &RunInput) -> Result<CapSource, GatewayError> {
        if cost_class != CostClass::MeteredEmployer {
            return Ok(CapSource::MeteredPersonal);
        }
        Ok(CapSource::Grant((GrantGuard { runtime: self.runtime }).require(&input.workflow, &input.client, self.runtime.clock.now_ms())?))
    }

    /// Whether the run may join its workflow: one that ended is refused, and nothing is started.
    fn require_workflow_open(&self, name: &str) -> Result<(), GatewayError> {
        workflows::require_open(&(Workflows { runtime: self.runtime }).read()?, name, self.runtime.clock.now_ms()).map(|_| ())
    }

    /// The spend cap the run's workflow runs under: the one `workflow start` gave it, or the one this run names,
    /// which the workflow takes as its own when it joins. A run that names another cap than the workflow already
    /// holds is refused, so the cap of the runs already counted against it never moves.
    fn workflow_budget(&self, input: &RunInput) -> Result<Option<f64>, GatewayError> {
        let records = (Workflows { runtime: self.runtime }).read()?;
        let record = records.iter().find(|record| record.name == input.workflow);
        workflows::require_budget(record, input.budget_usd, &input.workflow)
    }

    /// The ledger's refusal when the run's workflow has spent the cap `budget_usd` names: the sum is read from the
    /// ledger before every launch, so a run neither starts nor goes on past a cap another run already reached.
    fn require_budget(&self, input: &RunInput, budget_usd: Option<f64>) -> Result<(), GatewayError> {
        let Some(cap_usd) = budget_usd else {
            return Ok(());
        };
        let entries = (LedgerStore { runtime: self.runtime }).read()?;
        crate::budget::require_room(&entries, &input.workflow, cap_usd)
    }

    /// A run names its workflow, and the gateway keeps that workflow's life: one named for the first time starts
    /// now, under the spend cap the run named. It runs once the estimate is reserved, so a run that cannot start
    /// its workflow releases the reservation rather than holding it against the caps.
    fn join_workflow(&self, name: &str, budget_usd: Option<f64>, reservation: Option<&Reservation>) -> Result<(), GatewayError> {
        let now = self.runtime.clock.now_ms();
        let joined = (Workflows { runtime: self.runtime }).update(|records| workflows::start(records, name, now, budget_usd));
        if let Err(error) = joined {
            (CapGuard { runtime: self.runtime }).release(reservation, now)?;
            return Err(error);
        }
        Ok(())
    }

    /// The directory the client works in. A run with a passing proof works in the repository itself, or in a
    /// fresh empty directory when it has none (which stays). A throwaway run works in a worktree of the
    /// repository's HEAD, or in a fresh empty directory when it has none, and `release` deletes it.
    fn workplace(&self, root: Option<&str>, throwaway: bool) -> Result<Workplace, GatewayError> {
        let temp = temp_root(&self.runtime.env);
        if !throwaway {
            let dir = match root {
                Some(root) => root.to_string(),
                None => self.runtime.files.temp_dir(&temp, "model-gateway-run-").map_err(GatewayError::from_fs)?,
            };
            return Ok(Workplace { dir, worktree_of: None, throwaway: false, branch: None });
        }
        let dir = self.runtime.files.temp_dir(&temp, "model-gateway-worktree-").map_err(GatewayError::from_fs)?;
        let Some(root) = root else {
            return Ok(Workplace { dir, worktree_of: None, throwaway: true, branch: None });
        };
        if let Err(message) = self.runtime.git.add_worktree(root, &dir) {
            self.runtime.files.remove(&dir).map_err(GatewayError::from_fs)?;
            return Err(GatewayError::new("worktree-failed", format!("{root}: cannot add a throwaway worktree: {message}")));
        }
        Ok(Workplace { dir, worktree_of: Some(root.to_string()), throwaway: true, branch: None })
    }

    /// Deletes the run's throwaway directory. A cleanup that fails never fails the run: it is reported as a
    /// warning the result carries, and a run that failed keeps its own error.
    fn release(&self, workplace: &Workplace) -> Option<String> {
        let released = match (&workplace.worktree_of, workplace.throwaway) {
            (Some(root), _) => self.runtime.git.remove_worktree(root, &workplace.dir),
            (None, true) => self.runtime.files.remove(&workplace.dir).map_err(|error| error.message),
            (None, false) => Ok(()),
        };
        released.err().map(|message| format!("cannot remove the throwaway worktree {}: {message}", workplace.dir))
    }

    /// One launched run, up to the point where its result is known: its prompt on disk, the attempt on its model
    /// (the launch, and with `repair` the rounds after it) and the client's full output.
    fn delegate(&self, run: &Delegated) -> Result<RunResult, GatewayError> {
        let input = run.input;
        let files = self.runtime.files.as_ref();
        let codex = self.codex_worker(run);
        let paths = LaunchPaths {
            export_dir: join(&[run.run_dir, "vibe"]),
            prompt_path: join(&[run.run_dir, "prompt.md"]),
            run_dir: Some(run.run_dir.to_string()),
            work_dir: run.work_dir.to_string(),
            git_view: crate::launchers::git_view(self.runtime.git.as_ref(), files, run.work_dir, codex.git_writable.as_deref().unwrap_or_default()),
            git_writable: codex.git_writable,
        };
        let input_text = format!("{}\n", json::pretty(&input_json(input)));
        files.write_text(&join(&[run.run_dir, "input.json"]), &input_text).map_err(GatewayError::from_fs)?;
        let network = self.network_scope(run);
        let temp = temp_root(&self.runtime.env);
        let activity = || run.events.note_activity();
        let bridge = input.inner_check.as_deref().map(|command| crate::inner_check::Bridge {
            files,
            process: self.runtime.process.as_ref(),
            clock: self.runtime.clock.as_ref(),
            env: &self.runtime.env,
            temp: &temp,
            command,
            run_dir: run.run_dir,
            work_dir: run.work_dir,
            time_limit_s: input.time_limit_s,
            activity: Some(&activity),
            channel: Default::default(),
        });
        if let Some(bridge) = &bridge {
            bridge.prepare()?;
        }
        let asked = match &bridge {
            Some(_) => format!("{}\n\n{}", input.prompt, crate::inner_check::note(&crate::inner_check::command_of(run.run_dir))),
            None => input.prompt.clone(),
        };
        let attempt = || self.gated_attempt(run, &GatedTask { task: &asked, paths: &paths, network: &network, worker: codex.worker.as_ref(), seed: run.shared.and_then(|shared| shared.seed.as_ref()).map(|(problem, diff, advice)| Seed { problem: problem.clone(), diff: diff.clone(), advice: advice.clone() }) });
        // The bridge answers the delegate's requests across every round of the attempt.
        let (gated, inner_check) = match &bridge {
            Some(bridge) => {
                let (gated, report) = bridge.serving(attempt);
                (gated, Some(report))
            }
            None => (attempt(), None),
        };
        // The kept sessions of the run's rounds end with the run, whatever it came to.
        let kept_warning = crate::kept_home::discard(files, &crate::kept_home::kept_dir(run.run_dir));
        let mut gated = gated?;
        if let Some(warning) = kept_warning {
            remember_warnings(&mut gated.warnings, &[warning]);
        }
        let Gated { last, finished, tokens, cost_usd, answer, repair, lsp, warnings: launch_warnings } = gated;
        let finished = finished.map(|mut finished| {
            finished.report.inner_check = inner_check;
            finished
        });
        let GatedRound { launched: (result, ending), output, routing, delegate_reason, cancelled, stopped, .. } = last;
        let reason = match &finished {
            Some(finished) => finished.reason.clone(),
            None => delegate_reason.clone(),
        };
        let refused = matches!(delegate_reason.as_deref(), Some("rate-limited" | "model-unavailable"));
        let exit = LaunchExit { exit_code: result.exit_code, timed_out: result.timed_out, stderr: crate::event_adapters::error_channel(&input.client, &result.stderr) };
        // A provider that refuses free use (it wants billing set up) is not a login to retry: the model stands
        // unavailable for a short while, with the provider's own words, and the next runs move on at once.
        let provider_refusal = if delegate_reason.as_deref() == Some("model-unavailable") {
            let status = output.error.as_ref().and_then(|error| error.status).map(|status| status as u16).or_else(|| u16::try_from(exit.exit_code).ok());
            crate::health::billing_refusal(&format!("{}\n{}", exit.stderr, output.error.as_ref().map_or("", |error| error.text.as_str())), status)
        } else {
            None
        };
        let unavailable_until = if refused {
            let elapsed = self.runtime.clock.monotonic_ms() - run.started_ms;
            let now = run.started_at + elapsed as i64;
            named_reset(&exit, output.error.as_ref(), now).or_else(|| provider_refusal.as_ref().map(|_| now + crate::health::TTL_MS)).map(to_iso)
        } else {
            None
        };
        let output_path = join(&[run.run_dir, "output.json"]);
        files.write_text(&output_path, &result.stdout).map_err(GatewayError::from_fs)?;
        files.write_text(&join(&[run.run_dir, "stderr.txt"]), &result.stderr).map_err(GatewayError::from_fs)?;
        let failure = delegate_reason.as_deref().map(|why| failure_of(why, &result, &ending, output.error.as_ref().map(|error| error.text.as_str())));
        // The owner's cancel says so in its own words; the stall policy's says the client was silent, and its
        // failure is a stall's, not a cancel's.
        let failure = match cancelled {
            Some(why) if why == crate::stall::STALLED => {
                failure.map(|failure| Failure { kind: FailureKind::Stalled, reason: crate::stall::stall_why(files, run.run_dir), ..failure })
            }
            Some(why) => failure.map(|failure| Failure { kind: FailureKind::Cancelled, reason: if why.is_empty() { "cancelled".to_string() } else { why }, ..failure }),
            None => failure,
        };
        // A client the adapter stopped says why in its own output, which the signal that stopped it would otherwise
        // hide: the provider's words are the failure's reason.
        let failure = match &stopped {
            Some(stop) => failure.map(|failure| Failure { kind: FailureKind::HarnessError, reason: stop.text.clone(), ..failure }),
            None => failure,
        };
        let failure = match &provider_refusal {
            Some(said) => failure.map(|failure| Failure { kind: FailureKind::ProviderRefused, reason: said.clone(), ..failure }),
            None => failure,
        };
        let never_started = matches!(delegate_reason.as_deref(), Some("launch-failed" | GATEWAY_ERROR));
        let summary = answer.as_deref().map_or_else(String::new, |answer| summary_of(answer, run.config.settings.summary_max_chars));
        Ok(RunResult {
            ok: reason.is_none(),
            run_id: run.id.to_string(),
            workflow: input.workflow.clone(),
            client: input.client.clone(),
            model: input.model.clone(),
            family: run.family.to_string(),
            mode: input.mode,
            tokens,
            cost_usd,
            output_path,
            summary,
            reason,
            unavailable_until,
            write: finished.map(|finished| finished.report),
            attempt: None,
            attempt_of: None,
            exit_code: (!never_started && ending.signal.is_none()).then_some(result.exit_code),
            signal: ending.signal,
            stderr_tail: Some(tail(&result.stderr, TAIL_BYTES)),
            failure,
            cleanup_warning: None,
            warnings: launch_warnings,
            fallback: None,
            retry: None,
            rewrite: None,
            routing,
            effort: input.effort.as_deref().map(|effort| Requested::of(&input.client, effort)),
            rating: input.rating.clone(),
            over_tier_reason: input.over_tier_reason.clone(),
            chain: None,
            repair,
            lsp,
        })
    }

    /// One launch of the client with `prompt`: the prompt on disk, the launch and what came of it. It resumes
    /// `resume`, the session of an earlier launch, when one is given.
    fn launch_round(&self, run: &Delegated, input: &RunInput, task: &GatedTask, prompt_path: &str, prompt: &str, (resume, keep_home, launch_no, lsp): (Option<&str>, Option<&str>, u32, Option<&crate::lsp::LspPlan>)) -> Result<GatedRound, GatewayError> {
        let files = self.runtime.files.as_ref();
        let mut paths = task.paths.clone();
        paths.prompt_path = prompt_path.to_string();
        files.write_text(&paths.prompt_path, prompt).map_err(GatewayError::from_fs)?;
        run.events.begin_launch();
        // A client the gateway drives over ACP is told what to ask it.
        run.events.drive(prompt, &paths.work_dir);
        let (launched, output, failure, warnings, routing) = run.events.beating(|| self.launch(run.binary, input, &paths, prompt, task.network.clone(), run.events, (resume, keep_home, launch_no, lsp)));
        let exit = LaunchExit { exit_code: launched.0.exit_code, timed_out: launched.0.timed_out, stderr: crate::event_adapters::error_channel(&input.client, &launched.0.stderr) };
        let report = ClientReport { failure: output.failure.clone(), error: output.error.clone() };
        // A run the owner cancelled ends as cancelled, and one the stall policy cancelled as stalled, whatever the
        // signal that stopped it looked like.
        let cancelled = crate::stall::cancel_reason(files, run.run_dir);
        // A client the adapter stopped, because its own output said the provider will not serve the model now, ends
        // with the reason it gave rather than with the signal that stopped it. A stall cancel keeps its own reason.
        let stopped = run.events.stopped().filter(|_| cancelled.is_none());
        let delegate_reason = stopped
            .as_ref()
            .map(|stop| stop.reason.to_string())
            .or_else(|| cancelled.as_ref().map(|why| if why == crate::stall::STALLED { crate::stall::STALLED } else { "cancelled" }.to_string()))
            .or(failure)
            .or_else(|| run_failure_reason(&exit, output.answer.as_deref(), Some(&report)));
        Ok(GatedRound { launched, output, warnings, routing, delegate_reason, cancelled, stopped })
    }

    /// One attempt on one model, held to its gates: the launch, then the staged check, and for a run that asked
    /// for `repair`, the rounds that put a failed check or a dropped run right. A failed check resumes the
    /// client's session with the failing stage's error lines (a client that cannot resume, or has no session id
    /// to resume, gets a new session on the same worktree with the diff and the errors in its prompt); a
    /// transient failure (a 5xx, a reset connection) backs off and does the same, telling the model it continues
    /// an interrupted turn. The loop ends when the gates pass, when no round is left, or when the run's price or
    /// grant would be overrun. Its inputs are the model and client of `run`, the worktree, the task and the
    /// errors so far; it gives back the rounds and whether the gates passed, so a ladder of models on
    /// one worktree can call it once per step. Every resume is an event of the run's log.
    pub(crate) fn gated_attempt(&self, run: &Delegated, task: &GatedTask) -> Result<Gated, GatewayError> {
        let input = run.input;
        let write = writing(input);
        let settings = &run.config.settings;
        let repair = input.repair.as_ref().filter(|_| write.is_some());
        let (limit, capped) = repair.map_or((0, false), |repair| repair.limit(&settings.repair));
        let client = RunClient::parse(&input.client);
        // The repository's brief starts every prompt of a new session; a resumed one already carries it.
        let (brief, brief_problems) = self.write_brief(run);
        // The language servers the client is given, and the guides of the repository's languages after its brief.
        let lsp = crate::lsp::plan(self.runtime.files.as_ref(), self.runtime.process.as_ref(), &self.runtime.env, run.work_dir, (&input.client, run.binary));
        let brief = crate::lsp::with_guides(brief, lsp.as_ref().map_or(&[], |plan| plan.languages.as_slice()));
        let brief_text = brief.as_ref().map(|brief| brief.text.as_str());
        let wrap = |text: &str, brief: Option<&str>| wrapped_prompt(text, settings.summary_max_chars, input.mode, task.worker, brief);
        let mut prompt = match &task.seed {
            None => wrap(task.task, brief_text),
            Some(seed) => wrap(&crate::advisor::with_advice(&crate::repair::new_session(task.task, &seed.diff, &seed.problem), seed.advice.as_deref()), brief_text),
        };
        let mut prompt_path = task.paths.prompt_path.clone();
        // A run that can go on after a round (a repair) keeps its client's sessions between launches.
        let kept = repair.is_some().then(|| crate::kept_home::kept_dir(run.run_dir));
        let (mut via, mut reason, mut waited_s, mut resume) = (crate::repair::Via::Initial, "initial", None, None::<String>);
        let mut session: Option<String> = None;
        let mut records: Vec<crate::repair::RoundRecord> = Vec::new();
        let (mut cost_usd, mut tokens, mut answer) = (0.0, NO_TOKENS, None::<String>);
        let mut transient_repairs = 0u32;
        let mut round = 0usize;
        let mut launches = 0u32;
        // What went wrong in a round that resumed the session: the new-session prompt that takes its place if the
        // client refuses the session is made then, from the worktree as it is then.
        let mut pending_problem: Option<String> = None;
        // What the advisor said before the round that is resumed or started over, and what it said last.
        let mut pending_advice: Option<String> = None;
        let mut previous_advice: Option<String> = None;
        let mut advice: Vec<crate::advisor::Advice> = Vec::new();
        // How the check failed in the round before: a check that fails the same way again ends the loop.
        let mut last_failure: Option<crate::advisor::Signature> = None;
        // Whether the round before ended without changing a file: two such rounds in a row end the loop too.
        let mut last_untouched = false;
        // The session id a client refused: it is never offered again, so a later round goes straight to a new session.
        let mut refused_session: Option<String> = None;
        // One budget in all for the rounds of this attempt (a ladder step has its own): no round or check outlives it.
        let budget_end_ms = repair.map(|_| self.runtime.clock.now_ms() + (settings.repair.total_budget_s * 1000.0) as i64);
        let hold = |round: usize, cost_usd: f64| RunInput {
            max_price_usd: input.max_price_usd.filter(|_| round > 0 || cost_usd > 0.0).map(|max| (max - cost_usd).max(0.0)).or(input.max_price_usd),
            time_limit_s: budget_end_ms.map_or(input.time_limit_s, |end| input.time_limit_s.min(((end - self.runtime.clock.now_ms()) as f64 / 1000.0).max(1.0))),
            ..input.clone()
        };
        // What the launches of earlier rounds warned of (an unremovable run home, say): the result carries it.
        let mut warnings: Vec<String> = Vec::new();
        loop {
            // A later round is held to what is left of the price the run was given, and every round to what is
            // left of the attempt's total time.
            let held = hold(round, cost_usd);
            let round_input = &held;
            let mut refused = None;
            let (mut refused_cost, mut stop_after_refusal) = (0.0, None::<&'static str>);
            // Every launch has a home of its own, numbered from 0 in the order the launches are made.
            if round > 0 {
                launches += 1;
            }
            let mut played = self.launch_round(run, round_input, task, &prompt_path, &prompt, (resume.as_deref(), kept.as_deref(), launches, lsp.as_ref()))?;
            if via == crate::repair::Via::Resumed && played.output.answer.is_none() && played.delegate_reason.is_some() && crate::repair::session_missing(&played.launched.0.stderr) {
                // The client does not have the session: the round goes on as a new session on the same worktree.
                refused = Some(crate::run_failure::tail(played.launched.0.stderr.trim(), 300));
                via = crate::repair::Via::NewSession;
                self.archive_round(run, round, &played, true)?;
                // The refused launch was a launch: what it cost and used counts, as part of this round.
                refused_cost = price_run(played.output.charged, played.output.tokens, run.entry.and_then(|entry| entry.prices.as_ref()));
                cost_usd += refused_cost;
                tokens = RunTokens { cached: tokens.cached + played.output.tokens.cached, input: tokens.input + played.output.tokens.input, output: tokens.output + played.output.tokens.output };
                refused_session = resume.clone();
                remember_warnings(&mut warnings, &played.warnings);
                // The refused launch used time and money: the new session is a launch like any other, so the stops
                // that guard a next round guard it too, and it is held to what is left.
                stop_after_refusal = self.stop_before_launch(run, input, cost_usd, budget_end_ms, &mut warnings);
                if stop_after_refusal.is_none() {
                    // A resumed round always has what went wrong beside it: the prompt of the new session is made from it.
                    let problem = pending_problem.take().expect("a resumed round has the problem its new session is told");
                    let (fresh, warning) = self.new_session_prompt(run, write.as_ref().expect("a repair loop runs only for a writing run"), task.task, &problem);
                    warnings.extend(warning);
                    prompt = wrap(&crate::advisor::with_advice(&fresh, pending_advice.take().as_deref()), brief_text);
                    prompt_path = join(&[run.run_dir, &format!("prompt-repair-{round}-new-session.md")]);
                    let held = hold(round, cost_usd);
                    launches += 1;
                    played = self.launch_round(run, &held, task, &prompt_path, &prompt, (None, kept.as_deref(), launches, lsp.as_ref()))?;
                }
            }
            remember_warnings(&mut warnings, &played.warnings);
            // A round stopped after its refused launch has only that launch, which is counted already.
            let counted = stop_after_refusal.is_some();
            let launch_cost = if counted { 0.0 } else { price_run(played.output.charged, played.output.tokens, run.entry.and_then(|entry| entry.prices.as_ref())) };
            let round_cost = refused_cost + launch_cost;
            cost_usd += launch_cost;
            if !counted {
                tokens = RunTokens { cached: tokens.cached + played.output.tokens.cached, input: tokens.input + played.output.tokens.input, output: tokens.output + played.output.tokens.output };
            }
            if played.output.answer.is_some() {
                answer = played.output.answer.clone();
            }
            session = played.output.session_id.clone().or(session);
            let finished = write.as_ref().map(|write| self.finish_write(run, write, played.delegate_reason.as_deref(), repair.map(|_| round), budget_end_ms, repair.is_some() || run.ladder));
            let gate_reason = finished.as_ref().map_or(played.delegate_reason.clone(), |finished| finished.reason.clone());
            let check = finished.as_ref().and_then(|finished| finished.report.check.as_ref());
            // What the run's `expect` asked and the staged work did not do, when that is what failed the gate.
            let unmet = finished.as_ref().and_then(|finished| finished.report.brief_unmet.clone());
            if repair.is_some() {
                records.push(crate::repair::RoundRecord {
                    round,
                    reason,
                    via,
                    session_id: session.clone(),
                    waited_s,
                    check_exit_code: check.map(|check| check.exit_code),
                    failed_stage: check.and_then(|check| check.failed_stage.clone()),
                    check_output_path: check.map(|_| join(&[run.run_dir, &format!("check-output-r{round}.txt")])),
                    cost_usd: round_cost,
                    delegate_reason: played.delegate_reason.clone(),
                    resume_refused: refused,
                });
                self.archive_round(run, round, &played, false)?;
            }
            // What calls for another round: a failed check after a finished delegate, a delegate that changed no
            // file, a change that does not meet the brief, or a dropped run. A stall is a dropped provider call, which
            // the repair resumes after the backoff as it does a 5xx; a cancel the owner or the caller made is final.
            let stderr = &played.launched.0.stderr;
            let error = played.output.error.as_ref().map(|error| (error.text.as_str(), error.status));
            let check_failed = repair.is_some_and(|repair| repair.on_check_failed) && played.delegate_reason.is_none() && gate_reason.as_deref() == Some("check-failed");
            let untouched = repair.is_some_and(|repair| repair.on_check_failed) && played.delegate_reason.is_none() && gate_reason.as_deref() == Some(NO_CHANGES);
            let unmet_brief = repair.is_some_and(|repair| repair.on_check_failed) && played.delegate_reason.is_none() && gate_reason.as_deref() == Some(BRIEF_UNMET);
            let owner_cancelled = played.cancelled.as_deref().is_some_and(|why| why != crate::stall::STALLED);
            let dropped = repair.is_some_and(|repair| repair.on_transient)
                && !owner_cancelled
                && gate_reason.is_some()
                && gate_reason == played.delegate_reason
                && crate::repair::is_transient(played.delegate_reason.as_deref(), stderr, error);
            let done = |played: GatedRound, finished: Option<FinishedWrite>, stopped, (cost_usd, tokens): (f64, RunTokens), warnings: &[String], advice: &[crate::advisor::Advice]| Gated {
                last: played,
                finished: finished.map(|mut finished| {
                    finished.report.brief = brief.as_ref().map(Brief::report);
                    finished.report.brief_error = (!brief_problems.is_empty()).then(|| brief_problems.join("; "));
                    finished
                }),
                tokens,
                cost_usd,
                answer: answer.clone(),
                warnings: warnings.to_vec(),
                repair: repair.map(|_| crate::repair::RepairReport { max_rounds: limit, capped, rounds: records.clone(), stopped, advice: advice.to_vec() }),
                lsp: lsp.as_ref().map(crate::lsp::LspPlan::report),
            };
            if let Some(stop) = stop_after_refusal {
                return Ok(done(played, finished, Some(stop), (cost_usd, tokens), &warnings, &advice));
            }
            if !(check_failed || untouched || unmet_brief || dropped) {
                return Ok(done(played, finished, None, (cost_usd, tokens), &warnings, &advice));
            }
            if round >= limit as usize {
                return Ok(done(played, finished, Some("max-rounds"), (cost_usd, tokens), &warnings, &advice));
            }
            if let Some(stop) = self.stop_before_launch(run, input, cost_usd, budget_end_ms, &mut warnings) {
                return Ok(done(played, finished, Some(stop), (cost_usd, tokens), &warnings, &advice));
            }
            // The wait before a dropped run's next round is part of the total budget: one that would leave no time for
            // that round ends the run instead of sleeping past the budget.
            if dropped && budget_end_ms.is_some_and(|end| end - self.runtime.clock.now_ms() - settings.repair.backoff_ms(transient_repairs + 1) as i64 <= 1000) {
                return Ok(done(played, finished, Some("time-budget"), (cost_usd, tokens), &warnings, &advice));
            }
            // The loop guard: a check that fails the way it failed the round before (the same stage, the same errors
            // once normalised) will fail that way again, so no more rounds are spent on it.
            let errors = check_failed.then(|| self.failing_errors(check.expect("a failed check has its report")));
            // A change that does not meet the brief fails the same way next round: the message it did so with is what
            // the guard compares, as a check's errors are.
            let failure = errors.as_deref().map(|errors| crate::advisor::signature(check.and_then(|check| check.failed_stage.as_deref()), errors)).or_else(|| unmet.as_deref().map(|unmet| crate::advisor::signature(None, unmet)));
            if failure.is_some() && failure == last_failure {
                return Ok(done(played, finished, Some("no-progress"), (cost_usd, tokens), &warnings, &advice));
            }
            last_failure = failure;
            // A delegate that changes no file twice in a row will change none in the third round either: no more rounds.
            if untouched && last_untouched {
                return Ok(done(played, finished, Some("no-progress"), (cost_usd, tokens), &warnings, &advice));
            }
            last_untouched = untouched;
            // The next round: what the model is told, resumed or in a new session.
            let write = write.as_ref().expect("a repair loop runs only for a writing run");
            // A stall cancel has nothing on stderr: the silence the policy's marker holds is what the model is told.
            let why = if played.cancelled.as_deref() == Some(crate::stall::STALLED) {
                crate::stall::stall_why(self.runtime.files.as_ref(), run.run_dir)
            } else {
                drop_note(&played, stderr)
            };
            let mut said = None::<String>;
            let (resume_text, problem) = if check_failed {
                let check = check.expect("a failed check has its report");
                let errors = errors.as_deref().expect("a failed check has its errors");
                let files_staged = finished.as_ref().and_then(|finished| finished.report.staged_files.clone()).unwrap_or_default();
                let command = check.stages.as_ref().and_then(|stages| stages.iter().find(|stage| stage.exit_code != 0)).map_or(check.command.as_str(), |stage| stage.command.as_str());
                // The advisor reads what failed and says where the fix is, once per round, before the model is told.
                if let (Some(seat), Some(advisor)) = (run.advisor, input.advisor.as_ref()) {
                    self.stage(run.work_dir, write.base);
                    let diff = self.runtime.git.staged_diff(run.work_dir, write.base).unwrap_or_else(|message| format!("(the diff could not be read: {message})"));
                    let packet = crate::advisor::Packet { task: task.task, stage: check.failed_stage.as_deref(), command, exit_code: check.exit_code, errors, diff: &diff, previous: previous_advice.as_deref() };
                    let call = crate::advisor::Call {
                        run_dir: run.run_dir,
                        round: round + 1,
                        time_left_s: budget_end_ms.map(|end| ((end - self.runtime.clock.now_ms()) as f64 / 1000.0).max(1.0)),
                        price_left_usd: input.max_price_usd.map(|max| (max - cost_usd).max(0.0)),
                    };
                    let advised = self.advise(seat, advisor, &packet, &call)?;
                    cost_usd += advised.cost_usd;
                    tokens = RunTokens { cached: tokens.cached + advised.tokens.cached, input: tokens.input + advised.tokens.input, output: tokens.output + advised.tokens.output };
                    remember_warnings(&mut warnings, &advised.launch_warnings);
                    warnings.extend(advised.warning);
                    run.events.record("advice", json::object(vec![("round", Value::count(round + 1)), ("given", Value::Bool(advised.advice.is_some())), ("cost_usd", Value::Num(advised.cost_usd))]));
                    if let Some(given) = advised.advice {
                        said = Some(given.text.clone());
                        previous_advice = said.clone();
                        advice.push(given);
                    }
                    // What the advisor cost counts against the price the run was given, like any round.
                    if let Some(stop) = self.stop_before_launch(run, input, cost_usd, budget_end_ms, &mut warnings) {
                        return Ok(done(played, finished, Some(stop), (cost_usd, tokens), &warnings, &advice));
                    }
                }
                let brief = crate::repair::Brief { task: task.task, stage: check.failed_stage.as_deref(), command, exit_code: check.exit_code, errors, files: &files_staged };
                (crate::repair::resume_after_check(&brief), crate::repair::failed_check(&brief))
            } else if unmet_brief {
                // There are no errors to show: what went wrong is that the change does not do what the brief asks.
                let problem = unmet.as_deref().expect("a brief-unmet round has the message it failed with");
                let files_staged = finished.as_ref().and_then(|finished| finished.report.staged_files.clone()).unwrap_or_default();
                (crate::repair::resume_after_unmet(problem, &files_staged), crate::repair::unmet_run(problem))
            } else if untouched {
                // There are no errors to show: what went wrong is that the delegate ended without doing anything.
                (crate::repair::resume_after_no_changes(), crate::repair::untouched_run())
            } else {
                transient_repairs += 1;
                waited_s = Some(settings.repair.backoff_ms(transient_repairs) as f64 / 1000.0);
                (crate::repair::resume_after_drop(&why), crate::repair::dropped_run(&why))
            };
            if dropped {
                self.runtime.clock.sleep_ms(settings.repair.backoff_ms(transient_repairs));
            } else {
                waited_s = None;
            }
            reason = if check_failed { "check-failed" } else if untouched { NO_CHANGES } else if unmet_brief { BRIEF_UNMET } else { "transient" };
            round += 1;
            let can = client.is_some_and(crate::repair::can_resume);
            if can && session.is_some() && session != refused_session {
                via = crate::repair::Via::Resumed;
                resume = session.clone();
                prompt = wrap(&crate::advisor::with_advice(&resume_text, said.as_deref()), None);
                pending_problem = Some(problem);
                pending_advice = said;
            } else {
                // Only a new session needs the diff, so it is read (and the worktree staged) only here.
                let (fresh, warning) = self.new_session_prompt(run, write, task.task, &problem);
                warnings.extend(warning);
                via = crate::repair::Via::NewSession;
                resume = None;
                prompt = wrap(&crate::advisor::with_advice(&fresh, said.as_deref()), brief_text);
                pending_problem = None;
                pending_advice = None;
            }
            prompt_path = join(&[run.run_dir, &format!("prompt-repair-{round}.md")]);
            run.events.record(
                "repair.resume",
                json::object(vec![
                    ("round", Value::count(round)),
                    ("reason", Value::str(reason)),
                    ("via", Value::str(via.as_str())),
                    ("session_id", if via == crate::repair::Via::Resumed { session.as_deref().map_or(Value::Null, Value::str) } else { Value::Null }),
                    ("waited_s", waited_s.map_or(Value::Null, Value::Num)),
                    ("of_run_id", Value::str(run.id)),
                ]),
            );
            // The marker a stall cancel left goes before the next launch: the round that resumes the session is
            // not a cancelled one, and an owner's cancel during it is still marked. An owner's marker stays.
            crate::stall::clear_stalled(self.runtime.files.as_ref(), run.run_dir);
            self.reset_output(run)?;
        }
    }

    /// The stop that ends a repair loop before another launch: the workflow's spend cap reached, the price spent,
    /// the grant or workflow about to lapse, or the attempt's total time used up. `None` when the launch may go
    /// ahead. A cap that another run of the workflow reached while this one ran pushes its refusal onto `warnings`,
    /// so the result names what the workflow spent and its cap.
    fn stop_before_launch(&self, run: &Delegated, input: &RunInput, cost_usd: f64, budget_end_ms: Option<i64>, warnings: &mut Vec<String>) -> Option<&'static str> {
        let now = self.runtime.clock.now_ms();
        // A ledger the gateway cannot read holds no spend: it never silently stops a round that another run's
        // figures would have allowed. `require_budget` refuses a run at its start, where the read is the run's own.
        if let Some(cap_usd) = run.budget_usd {
            let entries = (LedgerStore { runtime: self.runtime }).read().unwrap_or_default();
            let spend = crate::budget::Spend::of(&entries, &input.workflow, cap_usd);
            if spend.reached() {
                warnings.push(spend.message(&input.workflow));
                return Some(crate::budget::EXCEEDED);
            }
        }
        if input.max_price_usd.is_some_and(|max| cost_usd >= max) {
            return Some("price-limit");
        }
        if run.ends_at_ms.is_some_and(|ends| ends - now <= 1000) {
            return Some("grant-expired");
        }
        if budget_end_ms.is_some_and(|end| end - now <= 1000) {
            return Some("time-budget");
        }
        None
    }

    /// The prompt of a new session on the worktree an earlier session worked in: the task, `problem` and the diff
    /// so far. The worktree is staged first so the diff holds the earlier session's new files; a git that cannot
    /// stage or read the diff says so in the prompt and in a warning, never silently gives a thinner diff.
    fn new_session_prompt(&self, run: &Delegated, write: &crate::write_run::Writing, task: &str, problem: &str) -> (String, Option<String>) {
        let staged = self.stage(run.work_dir, write.base);
        let diff = self.runtime.git.staged_diff(run.work_dir, write.base).unwrap_or_else(|message| format!("(the diff could not be read: {message})"));
        let warning = staged.error.map(|error| format!("the worktree could not be fully staged for a new session ({error}); the diff it was given may be incomplete"));
        (crate::repair::new_session(task, &diff, problem), warning)
    }

    /// The error lines of the output of the stage that failed (the check's output for a string check).
    pub(crate) fn failing_errors(&self, check: &crate::write_run::CheckReport) -> String {
        let path = check.stages.as_ref().and_then(|stages| stages.iter().find(|stage| stage.exit_code != 0)).map_or(check.output_path.as_str(), |stage| stage.output_path.as_str());
        crate::repair::error_lines(&self.runtime.files.read_text(path).unwrap_or_default())
    }

    /// Keeps one round's raw output and stderr beside the run's own, which the next round starts afresh.
    fn archive_round(&self, run: &Delegated, round: usize, played: &GatedRound, refused: bool) -> Result<(), GatewayError> {
        let files = self.runtime.files.as_ref();
        let suffix = if refused { format!("{round}-resume-refused") } else { round.to_string() };
        files.write_text(&join(&[run.run_dir, &format!("output-round-{suffix}.json")]), &played.launched.0.stdout).map_err(GatewayError::from_fs)?;
        files.write_text(&join(&[run.run_dir, &format!("stderr-round-{suffix}.txt")]), &played.launched.0.stderr).map_err(GatewayError::from_fs)
    }

    /// Empties the run's `output.json` and `stderr.txt`, which the event log appends the next launch's output to.
    fn reset_output(&self, run: &Delegated) -> Result<(), GatewayError> {
        let files = self.runtime.files.as_ref();
        files.write_text(&join(&[run.run_dir, "output.json"]), "").map_err(GatewayError::from_fs)?;
        files.write_text(&join(&[run.run_dir, "stderr.txt"]), "").map_err(GatewayError::from_fs)
    }

    /// The network reach and the sbx secrets the run's profile gives it, with the open web cut to the package
    /// registries when the repository is not public: a private repository keeps its policy of no open reach.
    fn network_scope(&self, run: &Delegated) -> NetworkScope {
        let profile = run.input.profile.as_deref().and_then(|name| run.config.profiles.get(name));
        let wants_open_web = profile.is_some_and(|profile| profile.network == Some(Reach::OpenWeb));
        let public = !wants_open_web || matches!(resolve_declared_scope(self.runtime, run.repo, run.input.data_scope.as_deref()), Ok(DataScope::Public { .. } | DataScope::Outside | DataScope::Declared));
        NetworkScope::of(profile, public)
    }

    /// The client, non-interactively, through the gateway's launch path, with the mark that stops a delegate
    /// delegating on. A launch that cannot start at all is a failed run, not an error: the caller still gets a
    /// result and a ledger line. The failure is the reason the run carries. The routing LiteLLM reports in its headers is never seen by the
    /// gateway.
    /// It reports to `watch` as the client runs, and says how the client's process ended beside its result.
    #[allow(clippy::type_complexity, clippy::too_many_arguments)]
    pub(crate) fn launch(&self, binary: &str, input: &RunInput, paths: &LaunchPaths, prompt: &str, network: NetworkScope, watch: &dyn LaunchWatch, (resume, keep_home, launch_no, lsp): (Option<&str>, Option<&str>, u32, Option<&crate::lsp::LspPlan>)) -> ((ProcessResult, Ending), ClientOutput, Option<String>, Vec<String>, Routing) {
        let client = RunClient::parse(&input.client);
        let go = |env: &std::collections::HashMap<String, String>| {
            client.ok_or_else(|| ClientRunError::Spawn(format!("{} is not a client a run can launch", input.client))).and_then(|client| {
                (ClientRun { process: self.runtime.process.as_ref(), files: self.runtime.files.as_ref(), clock: self.runtime.clock.as_ref(), env }).launch_watched(&ClientRunRequest {
                    launch: LaunchRequest {
                        model: input.model.clone(),
                        time_limit_s: input.time_limit_s,
                        max_price_usd: input.max_price_usd,
                        mode: Some(input.mode),
                        provider: input.provider.clone(),
                        // Levels that are unknown reach here only for a chain step, which passes the effort through unchecked:
                        // no launcher sets an option for such a client, and the image's check is not asked for it.
                        effort: input.effort.clone().filter(|_| !effort_unverified(input)),
                    },
                    binary: binary.to_string(),
                    client,
                    prompt: prompt.to_string(),
                    paths: paths.clone(),
                    extras: RunExtras {
                        env: Some(BTreeMap::from([(DELEGATION_MARK.to_string(), "1".to_string())])),
                        network: Some(network.clone()),
                        resume: resume.map(str::to_string),
                        keep_home: keep_home.map(str::to_string),
                        launch: launch_no,
                        inner_check: input.inner_check.as_ref().zip(paths.run_dir.as_deref()).map(|(_, run_dir)| crate::inner_check::command_of(run_dir)),
                        lsp: lsp.cloned(),
                        account_key: input.account_key.clone(),
                        ..RunExtras::default()
                    },
                }, watch)
            })
        };
        let launched = go(&self.runtime.env);
        let routing = Routing::unseen(&input.client);
        match launched {
            Ok(outcome) => ((outcome.result, outcome.ending), outcome.output, None, outcome.warnings, routing),
            Err(error) => {
                // A refusal by the gateway itself (its own home, its sandbox, its grants) in a later launch of a run is
                // not the client's failure to start: the model is not blamed for it (`gateway-error`).
                let own = launch_no > 0 && matches!(error, ClientRunError::Gateway(_));
                let (ClientRunError::Gateway(GatewayError { message, .. }) | ClientRunError::Spawn(message)) = error;
                let output = ClientOutput { answer: None, tokens: NO_TOKENS, charged: None, failure: None, error: None, session_id: None };
                let reason = if own { GATEWAY_ERROR } else { "launch-failed" };
                ((ProcessResult { stdout: String::new(), stderr: message, exit_code: 1, timed_out: false }, Ending::default()), output, Some(reason.to_string()), Vec::new(), routing)
            }
        }
    }

    /// The run's one ledger line: what it was, what it cost and how it ended.
    fn ledger_record(&self, result: &RunResult, repository: Option<&str>, started_ms: f64, cost_class: CostClass, tag: Option<&BatchTag>, profile: (Option<&str>, Option<ToolScope>, &str)) -> Value {
        let harness = profile.2;
        // The routing record: the harness, and what LiteLLM's headers said of the serving model and the fallbacks (null
        // where the gateway could not see them; `routing_capture` says why).
        let routing = &result.routing;
        let mut members = vec![
            ("at", Value::Str(to_iso(self.runtime.clock.now_ms()))),
            ("attempted_fallbacks", Value::Null),
            ("client", Value::str(&result.client)),
            ("cost_class", Value::str(cost_class.as_str())),
            ("cost_usd", Value::Num(result.cost_usd)),
            ("duration_s", Value::Num((self.runtime.clock.monotonic_ms() - started_ms + 0.5).floor() / 1000.0)),
            ("fallback_fired", Value::Null),
            ("family", Value::str(&result.family)),
            ("harness", Value::str(harness)),
            ("litellm_model_id", Value::Null),
            ("mode", Value::str(result.mode.as_str())),
            ("model", Value::str(&result.model)),
            ("outcome", Value::str(if result.ok { "ok" } else { "failed" })),
            ("repository", repository.map_or(Value::Null, Value::str)),
            ("routing_capture", Value::str(routing.capture.as_str())),
            ("run_id", Value::str(&result.run_id)),
            ("served_model", Value::Null),
            ("tier", Value::Null),
            ("tokens", tokens_json(result.tokens)),
            ("workflow", Value::str(&result.workflow)),
        ];
        let optional = [
            ("reason", result.reason.as_deref().map(Value::str)),
            ("unavailable_until", result.unavailable_until.as_deref().map(Value::str)),
            ("detail", result.failure.as_ref().filter(|failure| failure.kind == FailureKind::ProviderRefused).map(|failure| Value::str(&failure.reason))),
            ("attempt", result.attempt.map(|attempt| Value::Num(attempt as f64))),
            ("attempt_of", result.attempt_of.as_deref().map(Value::str)),
            // The profile a run was held to and the tool scope it ran with.
            ("profile", profile.0.map(Value::str)),
            ("tool_scope", profile.1.as_ref().map(tools_json)),
            // The effort asked for and the option the client was given, which the provider may not have honoured.
            ("effort", result.effort.as_ref().map(Requested::to_json)),
            // The task the delegation was rated as, and the reason a model above it was allowed.
            ("rating", result.rating.as_ref().map(Rating::to_json)),
            ("over_tier_reason", result.over_tier_reason.as_deref().map(Value::str)),
        ];
        members.extend(optional.into_iter().filter_map(|(key, value)| value.map(|value| (key, value))));
        // A batch's tag goes last, as the node runner spreads it.
        if let Some(tag) = tag {
            members.push(("batch_id", Value::str(&tag.batch_id)));
            members.push(("delegation", Value::str(&tag.delegation)));
        }
        json::object(members)
    }
}

/// The input a reserved run is launched with: its own, held to the estimate it reserved and to the time its
/// grant leaves. A run that reserved nothing runs as it was sent.
fn held_to(input: &RunInput, reservation: Option<&Reservation>) -> RunInput {
    let Some(reservation) = reservation else {
        return input.clone();
    };
    let mut held = input.clone();
    // A price the run did not send is written after the members it did.
    held.tail.extend(input.max_price_usd.is_none().then_some("max_price_usd"));
    held.max_price_usd = Some(reservation.estimate.usd);
    held.time_limit_s = input.time_limit_s.min(reservation.time_limit_s);
    held
}

/// A refusal, with a note when the reservation it held could not be given back: the release error never replaces the refusal.
pub(crate) fn with_release_note(refusal: GatewayError, released: Result<(), GatewayError>) -> GatewayError {
    match released {
        Ok(()) => refusal,
        Err(failure) => GatewayError::new(&refusal.code, format!("{}; the reservation it held was not released: {}", refusal.message, failure.message)),
    }
}

/// The directory temporary directories go in: `TMPDIR`, else `TMP`, else `TEMP`, else `/tmp`, as Node's `os.tmpdir()`.
pub(crate) fn temp_root(env: &std::collections::HashMap<String, String>) -> String {
    for name in ["TMPDIR", "TMP", "TEMP"] {
        if let Some(dir) = env.get(name).filter(|dir| !dir.is_empty()) {
            let trimmed = dir.trim_end_matches('/');
            return if trimmed.is_empty() { "/".to_string() } else { trimmed.to_string() };
        }
    }
    "/tmp".to_string()
}

/// The providers a machine lets a client run on, as an error names them.
fn allowed(client: &ClientConfig) -> String {
    match client.providers.as_deref() {
        None | Some([]) => "no provider".to_string(),
        Some(providers) => providers.join(", "),
    }
}

/// The provider a run may use. A client that runs on a provider the caller names must name one this machine
/// lists for it, and no configuration can open OpenRouter to any client: its free models are reached only as the
/// proxy's `free/<model>` groups.
fn require_provider(input: &RunInput, client: &ClientConfig) -> Result<(), GatewayError> {
    let named = PROVIDER_CLIENTS.contains(&input.client.as_str());
    let forbidden = FORBIDDEN_PROVIDERS
        .iter()
        .find(|forbidden| input.provider.as_deref() == Some(**forbidden) || input.model.starts_with(&format!("{forbidden}/")));
    if let Some(forbidden) = forbidden {
        return Err(GatewayError::new(
            "provider-not-allowed",
            format!("{forbidden} is not allowed on {}: a free model runs only as free/<model> on litellm-free", input.client),
        ));
    }
    let Some(provider) = &input.provider else {
        if !named {
            return Ok(());
        }
        return Err(GatewayError::new("provider-not-allowed", format!("a {} run must name its provider: this machine allows {}", input.client, allowed(client))));
    };
    if !client.providers.as_deref().unwrap_or_default().contains(provider) {
        return Err(GatewayError::new(
            "provider-not-allowed",
            format!("{} may not run on {provider}: this machine allows {}", input.client, allowed(client)),
        ));
    }
    Ok(())
}

/// The catalogue entry for a client model, or `None` when the catalogue does not know it; a disabled model is refused.
fn catalogue_entry(config: &GatewayConfig, client: &str, model: &str) -> Result<Option<ModelEntry>, GatewayError> {
    if config.disabled.contains(&format!("{client}:{model}")) {
        return Err(GatewayError::new("unknown-model", format!("{client}:{model} is disabled in this machine's configuration")));
    }
    Ok(config.models.iter().find(|candidate| candidate.client == client && candidate.model == model).cloned())
}
