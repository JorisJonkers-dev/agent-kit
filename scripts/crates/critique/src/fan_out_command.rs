//! `fan-out`: runs every critic of a prepared run, each in its own copy of the packet and blind to the others, then merges
//! duplicate findings and gives each the evidence check's verdict. A critic that failed is retried once through the first
//! of its fallbacks that may run and that no critic that reviewed already has. The node runner's
//! `application/fan-out.ts`.
//!
//! The critics of a wave run one after another, in roster order, where the node runner starts them side by side; what a
//! run records is the same, but its ledger lines follow the roster rather than the order the critics finished in.

use crate::assets::read_asset;
use crate::budget_command::quota_reached;
use crate::checks::{check_named, check_runnable, declared_checks, with_declared_severity, DeclaredCheck};
use crate::critic::CriticRun;
use crate::critic_run::{read_frozen_packet, run_critic, CriticTools, Launch, FINDING_SCHEMA};
use crate::decode::{read_input, read_json_file};
use crate::error::{CritiqueError, ShapeError};
use crate::evidence::{check_evidence, index_packet, skipped_checks, PacketIndex};
use crate::fields::Fields;
use crate::findings::{CriticFinding, FindingBody, PreVerdict, RunFinding};
use crate::flow_budget::{FlowBudget, InvocationContext, LedgerClient, LedgerRun};
use crate::locations::{findings_path, manifest_path};
use crate::manifest::{listed_files, PacketFile, parse_manifest, spec_reference, RunManifest};
use crate::merge::{merge_findings, CriticFindings, Merged};
use crate::paths::join;
use crate::plan::plan_limit;
use crate::prompt::{assemble_prompt, window_note, PromptSources};
use crate::stage_table::is_code_stage;
use crate::refute_round::{body_json, run_json};
use crate::roster::RosterCritic;
use crate::routing::CriticClient;
use crate::runtime::Runtime;
use crate::tripwire::ReadOnlyTripwire;
use model_gateway::json::{self, Object, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};

/// What one critic's launch left: its findings, its run, the checks its prompt declared, and why the gateway's ledger
/// would not take the run, where it would not.
struct Attempt {
    findings: Vec<CriticFinding>,
    run: CriticRun,
    checks: Vec<DeclaredCheck>,
    ledger_warning: Option<String>,
}

/// What one wave of critics shares: the run, its tripwire and its budget.
struct Wave<'a> {
    manifest: &'a RunManifest,
    tripwire: ReadOnlyTripwire,
    /// The tripwire of a critic that reviews window `i` of the diff, which is the run's with the other windows hidden.
    window_tripwires: Vec<ReadOnlyTripwire>,
    tools: CriticTools,
    /// The gateway's ledger takes one line at a time, so critics that run side by side log one after another.
    ledger: Mutex<()>,
}

/// How long one try of a code stage's critic may take, unless the input names another: a window is short, so a critic
/// that has not answered in this time is failed and retried at once instead of waiting out its routing limit.
pub const TRY_LIMIT_S: f64 = 300.0;

/// How many critics run side by side when the diff came in windows.
const PARALLEL: usize = 4;

/// One critic's launch: the critic, and the window of the diff it reviews, if the diff came in windows.
#[derive(Clone)]
pub(crate) struct Task {
    pub(crate) critic: RosterCritic,
    pub(crate) window: Option<usize>,
}

fn read(raw: &Value) -> Result<(String, Option<f64>), ShapeError> {
    let fields = Fields::of(raw, "")?;
    let limit = if fields.has("try_limit_s") { Some(fields.positive_integer("try_limit_s")?) } else { None };
    Ok((fields.string("run_dir")?, limit))
}

/// Every critic once per window of the diff, in roster order, each under the time limit of one try. A critic of a code
/// stage is held to `try_limit_s` (or [`TRY_LIMIT_S`]) at most, whatever its routing says; other stages keep theirs.
pub(crate) fn tasks(manifest: &RunManifest, try_limit_s: Option<f64>) -> Vec<Task> {
    let windows = manifest.code.as_ref().and_then(|code| code.windows.as_ref()).map_or(0, Vec::len);
    let limit = if is_code_stage(&manifest.stage) { Some(try_limit_s.unwrap_or(TRY_LIMIT_S)) } else { None };
    let mut tasks = Vec::new();
    for critic in &manifest.critics {
        let critic = RosterCritic { time_limit_s: limit.map_or(critic.time_limit_s, |limit| critic.time_limit_s.min(limit)), ..critic.clone() };
        if windows == 0 {
            tasks.push(Task { critic: critic.clone(), window: None });
        }
        for window in 0..windows {
            tasks.push(Task { critic: RosterCritic { critic_id: format!("{}-w{}", critic.critic_id, window + 1), ..critic.clone() }, window: Some(window) });
        }
    }
    tasks
}

pub fn run(raw: &Value, runtime: &Runtime) -> Result<Value, CritiqueError> {
    let (run_dir, try_limit_s) = read_input("fan-out", read(raw))?;
    let manifest = read_json_file(runtime, &manifest_path(&run_dir), "invalid-run", parse_manifest)?;
    // A work client served only the nedap roster, which no run has any more: a run that names one is refused, whatever its manifest says.
    if manifest.work.is_none() {
        if let Some(stray) = manifest.critics.iter().find(|critic| matches!(critic.client_config, CriticClient::Codex(_) | CriticClient::Claude(_))) {
            return Err(CritiqueError::new(
                "invalid-run",
                format!("critic {} runs on the work client {}, which only a nedap repository's run may use", stray.critic_id, stray.client),
            ));
        }
    }
    let tripwire = ReadOnlyTripwire::load(runtime, &manifest)?;
    let packet = index_packet(&read_frozen_packet(runtime, &manifest)?, manifest.ticket_check.as_ref().map_or(&[][..], |check| &check.ticket_ids));
    let tools = CriticTools::new(manifest.limits.search.clone(), join(&[&run_dir, "search-proof"]));
    let windows: Vec<String> = manifest.code.as_ref().and_then(|code| code.windows.clone()).unwrap_or_default();
    let window_tripwires = windows.iter().map(|window| tripwire.for_window(window, &windows)).collect();
    let wave = Wave { manifest: &manifest, tripwire, window_tripwires, tools, ledger: Mutex::new(()) };
    let tasks = tasks(&manifest, try_limit_s);
    let parallel = if windows.len() > 1 { PARALLEL } else { 1 };
    let jobs: Vec<(Task, Option<String>)> = tasks.iter().cloned().map(|task| (task, None)).collect();
    let mut outcomes = launch_all(runtime, &wave, &jobs, parallel)?;
    let retries = retries(runtime, &wave, &tasks, &outcomes, parallel)?;
    outcomes.extend(retries);
    let merged = merge_findings(
        &outcomes.iter().map(|outcome| CriticFindings { critic_id: outcome.run.critic_id.clone(), findings: outcome.findings.clone() }).collect::<Vec<_>>(),
    );
    let raisers: HashMap<&str, (&str, &[DeclaredCheck])> =
        outcomes.iter().map(|outcome| (outcome.run.critic_id.as_str(), (outcome.run.role.as_str(), outcome.checks.as_slice()))).collect();
    let findings: Vec<Merged> = merged.into_iter().map(|finding| with_pre_verdict(finding, &manifest.stage, &packet, &raisers)).collect();
    let ledger_warnings: Vec<&String> = outcomes.iter().filter_map(|outcome| outcome.ledger_warning.as_ref()).collect();
    let skipped = skipped_checks(&manifest.stage, packet.tree, &check_sources(runtime, &manifest)?);
    let path = findings_path(&run_dir);
    let mut result = Object::new();
    result.set("critics", Value::Arr(outcomes.iter().map(|outcome| run_json(&outcome.run)).collect()));
    result.set("degraded", Value::Bool(outcomes.iter().all(|outcome| outcome.run.status != "ok")));
    result.set("findings", Value::Arr(findings.iter().map(finding_json).collect()));
    result.set("findings_path", Value::str(&path));
    if !ledger_warnings.is_empty() {
        result.set("ledger_warnings", Value::Arr(ledger_warnings.iter().map(|warning| Value::str(warning)).collect()));
    }
    result.set("run_id", Value::str(&manifest.run_id));
    if !skipped.is_empty() {
        let entry = |check: &crate::fan_out_result::SkippedCheck| {
            let mut object = Object::new();
            if let Some(about) = &check.about {
                object.set("about", Value::str(about));
            }
            object.set("check", Value::str(&check.check));
            object.set("from", Value::str(&check.from));
            Value::Obj(object)
        };
        result.set("skipped_checks", Value::Arr(skipped.iter().map(entry).collect()));
    }
    result.set("stage", Value::str(&manifest.stage));
    result.set("status", Value::str("reviewed"));
    let result = Value::Obj(result);
    runtime.files.write_text(&path, &format!("{}\n", json::pretty(&result))).map_err(CritiqueError::from_fs)?;
    Ok(result)
}

/// A finding is judged against the prompt of the critic that raised it first, whose check a merged finding keeps: that
/// check's declared severity, if it declares one, replaces the critic's. The stage's evidence check speaks first; only a
/// finding it leaves to the orchestrator is checked for its check id.
fn with_pre_verdict(mut merged: Merged, stage: &str, packet: &PacketIndex, raisers: &HashMap<&str, (&str, &[DeclaredCheck])>) -> Merged {
    let raiser = merged.finding.raised_by.first().and_then(|id| raisers.get(id.as_str()));
    let declared = raiser.map_or(&[][..], |(_, checks)| *checks);
    let rated = with_declared_severity(&merged.finding, declared);
    let check = rated.body.check.as_deref();
    let verdict: Option<PreVerdict> = check_evidence(&rated.body, stage, packet, raiser.map(|(role, _)| *role))
        .or_else(|| check_named(check, declared))
        .or_else(|| check_runnable(check, declared, packet.tree));
    merged.finding = RunFinding { pre_verdict: verdict, ..rated };
    merged
}

/// A merged finding as `findings.json` holds it: the first critic's fields, who raised it, its number, then what fan-out
/// added, in the order the node runner builds the object.
pub(crate) fn finding_json(merged: &Merged) -> Value {
    let finding = &merged.finding;
    let body: &FindingBody = &finding.body;
    let Value::Obj(mut object) = Value::Obj(body_json(&FindingBody { suggestion: None, ..body.clone() })) else { unreachable!("a body is an object") };
    let early = body.suggestion.as_ref().filter(|_| !merged.late_suggestion);
    if let Some(suggestion) = early {
        object.set("suggestion", Value::str(suggestion));
    }
    object.set("critic_finding_id", Value::str(&finding.critic_finding_id));
    object.set("raised_by", Value::Arr(finding.raised_by.iter().map(|id| Value::str(id)).collect()));
    if let Some(suggestion) = body.suggestion.as_ref().filter(|_| merged.late_suggestion) {
        object.set("suggestion", Value::str(suggestion));
    }
    object.set("id", Value::str(&finding.id));
    if let Some(declared) = &finding.declared_severity {
        object.set("declared_severity", Value::str(declared));
    }
    if let Some(pre) = &finding.pre_verdict {
        let mut verdict = Object::new();
        verdict.set("reason", Value::str(&pre.reason));
        verdict.set("reason_code", Value::str(&pre.reason_code));
        verdict.set("verdict", Value::str(&pre.verdict));
        object.set("pre_verdict", Value::Obj(verdict));
    }
    Value::Obj(object)
}

/// Once the first wave has ended, retries every failed critic that has a fallback left, with today's agy count and
/// Vibe's plan read again, since the first wave (and any other session on this machine) has added to them.
fn retries(runtime: &Runtime, wave: &Wave<'_>, tasks: &[Task], first: &[Attempt], parallel: usize) -> Result<Vec<Attempt>, CritiqueError> {
    let manifest = wave.manifest;
    let agy = quota_reached(FlowBudget::new(runtime).agy_invocations_today()?, &manifest.limits.antigravity_quota, &manifest.stage).is_some();
    let vibe = plan_limit(runtime, "vibe")?.unable_to_start.is_some();
    let runs: Vec<&CriticRun> = first.iter().map(|attempt| &attempt.run).collect();
    let critics: Vec<RosterCritic> = tasks.iter().map(|task| task.critic.clone()).collect();
    let jobs: Vec<(Task, Option<String>)> = retries_through(&critics, manifest.distinct_families, &runs, (agy, vibe))
        .into_iter()
        .map(|(critic, retry_of)| {
            let window = tasks.iter().find(|task| task.critic.critic_id == retry_of).and_then(|task| task.window);
            (Task { critic, window }, Some(retry_of))
        })
        .collect();
    launch_all(runtime, wave, &jobs, parallel)
}

/// Launches each job, `parallel` at a time, and returns their attempts in the order of the jobs. The first error any
/// of them gives is the one returned, once the jobs already running have ended.
fn launch_all(runtime: &Runtime, wave: &Wave<'_>, jobs: &[(Task, Option<String>)], parallel: usize) -> Result<Vec<Attempt>, CritiqueError> {
    if parallel <= 1 || jobs.len() <= 1 {
        return jobs.iter().map(|(task, retry_of)| attempt(runtime, wave, task, retry_of.clone())).collect();
    }
    let next = AtomicUsize::new(0);
    let done: Mutex<Vec<(usize, Result<Attempt, CritiqueError>)>> = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..parallel.min(jobs.len()) {
            scope.spawn(|| loop {
                let index = next.fetch_add(1, Ordering::SeqCst);
                let Some((task, retry_of)) = jobs.get(index) else { break };
                let result = attempt(runtime, wave, task, retry_of.clone());
                done.lock().unwrap_or_else(PoisonError::into_inner).push((index, result));
            });
        }
    });
    let mut done = done.into_inner().unwrap_or_else(PoisonError::into_inner);
    done.sort_by_key(|(index, _)| *index);
    done.into_iter().map(|(_, result)| result).collect()
}

/// One retry per failed critic, through the first of its fallbacks whose family no critic that reviewed, and no earlier
/// retry, already has (when the stage requires distinct families). A critic that violated read-only gets none: a client
/// that wrote once may write again. A retry runs with the failed critic's role, lenses, cap and time limit, under its own
/// critic id, so it has its own packet copy and tripwire, and it has no fallbacks of its own. `blocked` says whether agy
/// is past its quota and whether Vibe is at its plan limit.
/// The retry of each failed critic in `critics`, one run each in `first`: a diff in windows has a critic per window.
pub(crate) fn retries_through(critics: &[RosterCritic], distinct_families: bool, first: &[&CriticRun], blocked: (bool, bool)) -> Vec<(RosterCritic, String)> {
    let taken: Vec<String> = first.iter().filter(|run| run.status == "ok").map(|run| run.family.clone()).collect();
    // The families earlier retries took, by the critic they retried: the windows of one critic may share a fallback.
    let mut retried: Vec<(String, String)> = Vec::new();
    let mut retries = Vec::new();
    for (critic, outcome) in critics.iter().zip(first) {
        if outcome.status != "failed" {
            continue;
        }
        let fallback = critic.fallbacks.iter().find(|candidate| {
            let held = match candidate.client_config {
                CriticClient::Agy(_) => blocked.0,
                CriticClient::Vibe(_) => blocked.1,
                _ => false,
            };
            let family = candidate.client_config.family();
            !held && (!distinct_families || (!taken.iter().any(|taken| taken == family) && !retried.iter().any(|(of, took)| took == family && *of != whole_critic(&critic.critic_id))))
        });
        let Some(fallback) = fallback else { continue };
        retried.push((whole_critic(&critic.critic_id).to_string(), fallback.client_config.family().to_string()));
        retries.push((
            RosterCritic {
                client: fallback.client.clone(),
                client_config: fallback.client_config.clone(),
                critic_id: format!("{}-retry-{}", critic.critic_id, fallback.client),
                fallbacks: Vec::new(),
                ..critic.clone()
            },
            critic.critic_id.clone(),
        ));
    }
    retries
}

/// A critic's id without the `-w<k>` a window of the diff adds to it.
fn whole_critic(critic_id: &str) -> &str {
    match critic_id.rsplit_once("-w") {
        Some((whole, number)) if !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit()) => whole,
        _ => critic_id,
    }
}

/// The packet path of a window of the run's diff.
fn files_window_path(manifest: &RunManifest, window: usize) -> String {
    manifest.code.as_ref().and_then(|code| code.windows.as_ref()).map(|windows| windows[window].clone()).unwrap_or_default()
}

/// Launches one critic in its own copy of the packet, and records the launch in both ledgers.
fn attempt(runtime: &Runtime, wave: &Wave<'_>, task: &Task, retry_of: Option<String>) -> Result<Attempt, CritiqueError> {
    let (manifest, critic) = (wave.manifest, &task.critic);
    let tripwire = task.window.map_or(&wave.tripwire, |window| &wave.window_tripwires[window]);
    let files: Vec<PacketFile> = match (task.window, manifest.code.as_ref().and_then(|code| code.windows.as_ref())) {
        (Some(window), Some(windows)) => listed_files(manifest).into_iter().filter(|file| file.path == windows[window] || !windows.contains(&file.path)).collect(),
        _ => listed_files(manifest),
    };
    let windows_total = manifest.code.as_ref().and_then(|code| code.windows.as_ref()).map_or(0, Vec::len);
    let critic_dir = join(&[&manifest.run_dir, "critics", &critic.critic_id]);
    let role = read_asset(runtime, &format!("roles/{}.md", critic.role))?;
    let mut lenses = Vec::new();
    for name in &critic.lenses {
        lenses.push((name.clone(), read_asset(runtime, &format!("lenses/{name}.md"))?));
    }
    let sources = PromptSources {
        contract: read_asset(runtime, "prompts/output-contract.md")?,
        lenses,
        preamble: read_asset(runtime, "prompts/preamble.md")?,
        role,
        schema: read_asset(runtime, FINDING_SCHEMA)?,
    };
    let texts: Vec<&str> = std::iter::once(sources.role.as_str()).chain(sources.lenses.iter().map(|(_, text)| text.as_str())).collect();
    let checks = declared_checks(&texts);
    let prompt = |toolset: &_| {
        let slices = match &manifest.code { Some(code) => code.slices.as_deref().unwrap_or(&[]), None => &[] };
        let mut prompt = assemble_prompt(&sources, &files, &manifest.stage, slices, toolset);
        if let Some(window) = task.window {
            prompt.text.push_str(&window_note(window + 1, windows_total, &files_window_path(manifest, window)));
        }
        prompt
    };
    let launched = run_critic(runtime, &Launch { tripwire, critic, critic_dir: &critic_dir, prompt: &prompt, retry_of, tools: &wave.tools })?;
    let context = InvocationContext {
        flow: manifest.flow.clone(),
        repository: manifest.repository.clone(),
        round: manifest.round,
        run_id: manifest.run_id.clone(),
        stage: manifest.stage.clone(),
    };
    let _one_at_a_time = wave.ledger.lock().unwrap_or_else(PoisonError::into_inner);
    let ledger_warning = FlowBudget::new(runtime).log_invocation(&context, &LedgerRun::of(&launched.run), &LedgerClient::of(&critic.client_config), Some(&spec_reference(manifest)))?;
    Ok(Attempt { findings: launched.findings, run: launched.run, checks, ledger_warning })
}

/// The checks each role and lens file of the run's critics declares, by file, in roster order: the files whose checks the
/// critics' prompts declare, so the skipped list and the needs-tree hint agree.
fn check_sources(runtime: &Runtime, manifest: &RunManifest) -> Result<Vec<(String, Vec<DeclaredCheck>)>, CritiqueError> {
    let mut files: Vec<String> = Vec::new();
    for critic in &manifest.critics {
        for file in std::iter::once(format!("roles/{}", critic.role)).chain(critic.lenses.iter().map(|name| format!("lenses/{name}"))) {
            if !files.contains(&file) {
                files.push(file);
            }
        }
    }
    files
        .iter()
        .map(|file| {
            let text = read_asset(runtime, &format!("{file}.md"))?;
            let from = match file.strip_prefix("roles/") {
                Some(role) => format!("role {role}"),
                None => format!("lens {}", file.strip_prefix("lenses/").unwrap_or(file)),
            };
            Ok((from, declared_checks(&[&text])))
        })
        .collect()
}
