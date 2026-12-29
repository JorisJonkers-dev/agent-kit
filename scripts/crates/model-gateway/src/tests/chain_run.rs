//! Tests for the chain runner (`chain_run`), the report it builds from the chain's events (`chain_report`), and the
//! bound-account filter of the escalation. The clients are scripted, so nothing is launched.

use super::machine::{sleeping, FakeProcess, Machine};
use crate::chain_report::{ChainReport, CHAIN_EVENTS};
use crate::chain_run::{ended, is_chain_address, names_a_chain, skip_reason, split_reason, start_check, Ended};
use crate::escalation_run::AttemptError;
use crate::ports::{Git, GitRemote};
use crate::config_parse::load_config;
use crate::error::GatewayError;
use crate::escalation::bound_client;
use crate::json::{parse, Object, Value};
use crate::ports::{Process, ProcessCommand, ProcessResult};
use crate::run_command::RunCommand;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

/// The programs of a machine: what is installed and answers a status command, and what each launch of a client comes to,
/// in order. What was launched is kept, as `<program> <model>`.
#[derive(Clone, Default)]
struct Scripted {
    fake: FakeProcess,
    launches: Arc<Mutex<HashMap<String, VecDeque<ProcessResult>>>>,
    seen: Arc<Mutex<Vec<String>>>,
    /// The key and the declared models each launch was handed, as `<key> <models>`.
    handed: Arc<Mutex<Vec<String>>>,
    /// The secrets the machine's store holds.
    secrets: Arc<Mutex<HashMap<String, String>>>,
}

impl Process for Scripted {
    fn resolve(&self, binary: &str) -> Option<String> {
        self.fake.resolve(binary)
    }

    fn exec(&self, command: &str, args: &[&str], timeout_ms: Option<u64>) -> Result<ProcessResult, String> {
        if let ("agent-kit-secret", ["get", name]) = (command, args) {
            return Ok(self.secrets.lock().expect("the secrets").get(*name).map_or(process_result("", "no such secret", 1), |value| process_result(value, "", 0)));
        }
        self.fake.exec(command, args, timeout_ms)
    }

    fn run(&self, command: &ProcessCommand) -> Result<ProcessResult, String> {
        let (command, _) = super::confined::unwrapped(command);
        let mut program = command.command.rsplit('/').next().unwrap_or_default().to_string();
        // OpenCode is launched through the wrapper that reads its key from the secret store.
        if program == "sh" && command.args.iter().any(|arg| arg == "opencode") {
            program = "opencode".to_string();
        }
        let model = command.args.iter().position(|arg| arg == "--model" || arg == "-m").and_then(|at| command.args.get(at + 1)).cloned().unwrap_or_default();
        self.seen.lock().expect("the launches").push(format!("{program} {model}"));
        let env = |name: &str| command.env.get(name).cloned().unwrap_or_else(|| "-".to_string());
        self.handed.lock().expect("the keys").push(format!("{} {}", env("MISTRAL_API_KEY"), env("VIBE_MODELS")));
        self.launches.lock().expect("the scripts").get_mut(&program).and_then(VecDeque::pop_front).ok_or_else(|| format!("no launch of {program} was scripted"))
    }
}

fn process_result(stdout: &str, stderr: &str, exit_code: i32) -> ProcessResult {
    ProcessResult { stdout: stdout.to_string(), stderr: stderr.to_string(), exit_code, timed_out: false }
}

const OPENCODE_ANSWER: &str = r#"{"type":"step_start","part":{}}
{"type":"text","part":{"text":"done\nSUMMARY: fine"}}
{"type":"step_finish","part":{"cost":0,"tokens":{"input":3,"output":2}}}"#;

fn limited(who: &str) -> ProcessResult {
    process_result("", &format!("{who}: 429 rate limit reached"), 1)
}

fn served() -> ProcessResult {
    process_result(OPENCODE_ANSWER, "", 0)
}

const VIBE_ANSWER: &str = r#"[{"content":[{"text":"done\nSUMMARY: fine"}],"role":"assistant","type":"message"}]"#;

fn vibe_served() -> ProcessResult {
    process_result(VIBE_ANSWER, "", 0)
}

struct Chain {
    machine: Machine,
    scripted: Scripted,
}

/// The secrets of the two Vibe plans.
const STUDY: (&str, &str) = ("MISTRAL_STUDY_API_KEY", "study-key");
const PERSONAL: (&str, &str) = ("MISTRAL_PERSONAL_API_KEY", "personal-key");

/// A machine on the shipped defaults, with Vibe and OpenCode installed and OpenCode signed in, a key for the personal
/// Vibe plan alone, and the launches of each program as the test scripts them.
fn chain(scripts: Vec<(&str, Vec<ProcessResult>)>) -> Chain {
    chain_with(&[PERSONAL], scripts)
}

fn chain_with(secrets: &[(&str, &str)], scripts: Vec<(&str, Vec<ProcessResult>)>) -> Chain {
    let chain = chain_without_secrets(scripts);
    chain.scripted.secrets.lock().expect("the secrets").extend(secrets.iter().map(|(name, value)| (name.to_string(), value.to_string())));
    chain
}

fn chain_without_secrets(scripts: Vec<(&str, Vec<ProcessResult>)>) -> Chain {
    let scripted = Scripted::default();
    for program in ["vibe", "opencode"] {
        scripted.fake.install(program);
    }
    scripted.fake.answer("opencode", Ok(process_result("litellm-opencode-go/deepseek-v4.1-flash\n", "", 0)));
    for (program, launches) in scripts {
        scripted.launches.lock().expect("the scripts").insert(program.to_string(), launches.into());
    }
    let machine = Machine::with_process(crate::SHIPPED_DEFAULTS, super::machine::now_ms(), scripted.fake.clone(), Box::new(scripted.clone()));
    std::fs::create_dir_all(format!("{}/tmp", machine.sandbox.text())).expect("tmp");
    let mut machine = machine;
    let tmp = format!("{}/tmp", machine.sandbox.text());
    machine.runtime.env.insert("TMPDIR".to_string(), tmp);
    owner_config(&machine);
    Chain { machine, scripted }
}

/// The OpenCode config setup writes: one provider for each route a step of the chains uses.
fn owner_config(machine: &Machine) {
    let provider = r#"{"npm":"@ai-sdk/openai-compatible","options":{"baseURL":"https://litellm.example/v1"},"models":{}}"#;
    machine.write_at(
        &format!("{}/home/.config/opencode/opencode.json", machine.sandbox.text()),
        &format!(r#"{{"provider":{{"litellm-opencode-go":{provider},"litellm-vibe-api":{provider},"litellm-free":{provider},"opencode":{provider}}}}}"#),
    );
}

fn run(chain: &Chain, model: &str, extra: &str) -> Result<Value, GatewayError> {
    let _held = super::scenarios::EXEC_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let input = format!(r#"{{"workflow":"w","mode":"read-only","model":"{model}","prompt":"p"{extra}}}"#);
    RunCommand { runtime: &chain.machine.runtime }.run(&parse(&input).expect("JSON"))
}

fn member<'a>(value: &'a Value, key: &str) -> &'a Value {
    value.as_object().and_then(|object| object.get(key)).unwrap_or(&Value::Null)
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    member(value, key).as_str().unwrap_or_default()
}

fn steps(result: &Value) -> Vec<(String, String, String)> {
    let Value::Arr(steps) = member(member(result, "chain"), "steps") else {
        panic!("the result has no chain steps");
    };
    steps.iter().map(|step| (text(step, "step").to_string(), text(step, "state").to_string(), text(step, "reason").to_string())).collect()
}

fn entry(step: &str, state: &str, reason: &str) -> (String, String, String) {
    (step.to_string(), state.to_string(), reason.to_string())
}

fn launched(chain: &Chain) -> Vec<String> {
    chain.scripted.seen.lock().expect("the launches").clone()
}

fn log_of(chain: &Chain, run_id: &str) -> Vec<Value> {
    let root = chain.machine.sandbox.text();
    let mut found = Vec::new();
    let mut pending = vec![std::path::PathBuf::from(&root)];
    while let Some(dir) = pending.pop() {
        for item in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = item.path();
            if path.is_dir() {
                pending.push(path);
            } else if path.ends_with("events.jsonl") && path.parent().and_then(|parent| parent.file_name()).is_some_and(|name| name.to_string_lossy() == run_id) {
                found.extend(std::fs::read_to_string(&path).expect("the log").lines().filter_map(|line| parse(line).ok()));
            }
        }
    }
    found
}

fn kinds(events: &[Value]) -> Vec<String> {
    events.iter().map(|event| text(event, "type").to_string()).collect()
}

#[test]
fn an_address_is_told_from_a_client_and_a_model() {
    for address in ["paid/deepseek-flash", "free/x", "auto/x", "local/x", "tier-review", "vibe:paid/x", "opencode:free/x"] {
        assert!(is_chain_address(address), "{address}");
    }
    for address in ["claude:free/x", "paid/", "cheap/x", "deepseek-flash", "claude-sonnet-5-5", "tier-x/y", "opencode:x"] {
        assert!(!is_chain_address(address), "{address}");
    }
    assert!(names_a_chain(&parse(r#"{"model":"paid/x"}"#).expect("JSON")));
    assert!(!names_a_chain(&parse(r#"{"client":"opencode","model":"paid/x"}"#).expect("JSON")));
    assert!(!names_a_chain(&parse(r#"[1]"#).expect("JSON")));
}

#[test]
fn a_step_that_is_rate_limited_is_recorded_and_the_next_step_serves() {
    let chain = chain(vec![("vibe", vec![limited("vibe")]), ("opencode", vec![served()])]);
    let result = run(&chain, "paid/deepseek-flash", "").expect("a result");
    assert_eq!(text(&result, "status"), "ok");
    assert_eq!(
        steps(&result),
        [entry("agy", "skipped", "not-served"), entry("vibe-study", "skipped", "not-signed-in"), entry("vibe-plan", "failed", "rate-limited"), entry("go", "served", ""), entry("vibe-api", "not-reached", "")]
    );
    assert_eq!(launched(&chain), ["vibe mistral/deepseek-v4-1-flash-1017", "opencode litellm-opencode-go/deepseek-v4.1-flash"]);
    let report = member(&result, "chain");
    assert_eq!(member(report, "fell_through"), &Value::Bool(true));
    assert_eq!(text(report, "summary"), "paid/deepseek-flash: vibe-study (not-signed-in) → vibe-plan (rate-limited) → go served");
    assert_eq!(text(member(report, "served"), "step"), "go");
    assert_eq!(text(member(report, "served"), "account"), "opencode-go");
    assert_eq!(text(report, "model"), "deepseek-v4.1-flash");
    assert!(text(&result, "summary").starts_with("paid/deepseek-flash: vibe-study (not-signed-in) → vibe-plan (rate-limited) → go served\n"));
    // The result on disk says the same as the result printed.
    let written = std::fs::read_to_string(format!("{}/result.json", std::path::Path::new(text(&result, "output_path")).parent().expect("a run directory").display())).expect("result.json");
    assert_eq!(parse(&written).expect("JSON"), result);
}

#[test]
fn the_logs_of_the_runs_hold_the_chain_events_and_status_reads_them_back() {
    let chain = chain(vec![("vibe", vec![limited("vibe")]), ("opencode", vec![served()])]);
    let result = run(&chain, "paid/deepseek-flash", "").expect("a result");
    let events = log_of(&chain, text(&result, "run_id"));
    let kinds = kinds(&events);
    let at = |kind: &str| kinds.iter().position(|found| found == kind).unwrap_or_else(|| panic!("{kind} is not in {kinds:?}"));
    assert!(at("run.started") < at("chain") && at("chain") < at("fallback") && at("fallback") < at("step.start") && at("step.start") < at("step.served"));
    assert!(kinds.contains(&"step.fail".to_string()), "the failed step is in the log of the run that served: {kinds:?}");
    // The first fallback leaves the Study plan, which this machine has no key for.
    let fallback = events.iter().filter(|event| text(event, "type") == "fallback").nth(1).expect("a second fallback");
    let data = member(fallback, "data");
    assert_eq!((text(data, "from"), text(data, "to"), text(data, "reason")), ("vibe-plan", "go", "rate-limited"));
    let status = crate::run_status::status(&parse(&format!(r#"{{"run":"{}"}}"#, text(&result, "run_id"))).expect("JSON").as_object().cloned().expect("an object"), &chain.machine.runtime).expect("a status");
    let shown = member(member(&status, "run"), "chain");
    assert_eq!(text(shown, "summary"), "paid/deepseek-flash: vibe-study (not-signed-in) → vibe-plan (rate-limited) → go served");
    assert_eq!(member(shown, "fell_through"), &Value::Bool(true));
    assert!(crate::run_status::status_text(&status).contains("chain: paid/deepseek-flash: vibe-study (not-signed-in) → vibe-plan (rate-limited) → go served\n"));
}

#[test]
fn a_chain_in_which_every_step_is_limited_fails_with_the_last_run_and_names_no_server() {
    let chain = chain(vec![("vibe", vec![limited("vibe")]), ("opencode", vec![limited("go"), limited("vibe-api")])]);
    let result = run(&chain, "paid/deepseek-flash", "").expect("a result");
    assert_eq!(text(&result, "status"), "failed");
    assert_eq!(text(&result, "reason"), "rate-limited");
    // The last step is metered and has no price, and its accounts' caps bound it, so it runs.
    assert_eq!(steps(&result)[1..], [entry("vibe-study", "skipped", "not-signed-in"), entry("vibe-plan", "failed", "rate-limited"), entry("go", "failed", "rate-limited"), entry("vibe-api", "failed", "rate-limited")]);
    assert_eq!(member(member(&result, "chain"), "served"), &Value::Null);
    assert_eq!(text(member(&result, "chain"), "summary"), "paid/deepseek-flash: vibe-study (not-signed-in) → vibe-plan (rate-limited) → go (rate-limited) → vibe-api (rate-limited) (none served)");
}

#[test]
fn a_spent_vibe_budget_and_a_spent_go_allowance_are_rate_limited() {
    let chain = chain(vec![("vibe", vec![process_result("", "Budget has been exceeded! Current cost: 255", 1)]), ("opencode", vec![process_result("", "Subscription usage limit reached for this month", 1), limited("vibe-api")])]);
    let result = run(&chain, "paid/deepseek-flash", "").expect("a result");
    assert_eq!(text(&result, "status"), "failed");
    assert_eq!(steps(&result)[1..], [entry("vibe-study", "skipped", "not-signed-in"), entry("vibe-plan", "failed", "rate-limited"), entry("go", "failed", "rate-limited"), entry("vibe-api", "failed", "rate-limited")]);
}

#[test]
fn a_failure_that_is_not_the_routes_ends_the_walk_where_it_happened() {
    let chain = chain(vec![("vibe", vec![process_result("", "the model said no", 3)]), ("opencode", vec![served()])]);
    let result = run(&chain, "paid/deepseek-flash", "").expect("a result");
    assert_eq!(text(&result, "status"), "failed");
    assert_eq!(text(&result, "reason"), "exit-3");
    assert_eq!(launched(&chain).len(), 1);
    assert_eq!(steps(&result)[1..], [entry("vibe-study", "skipped", "not-signed-in"), entry("vibe-plan", "failed", "exit-3"), entry("go", "not-reached", ""), entry("vibe-api", "not-reached", "")]);
}

/// What Vibe prints when the plan behind its key is used up.
fn plan_used_up() -> ProcessResult {
    process_result("", "Error: usage limit reached: your plan's monthly included Vibe usage is used up", 2)
}

#[test]
fn a_used_up_study_plan_moves_the_run_to_the_personal_plan_each_on_its_own_key() {
    let chain = chain_with(&[STUDY, PERSONAL], vec![("vibe", vec![plan_used_up(), vibe_served()])]);
    let result = run(&chain, "paid/deepseek-flash", "").expect("a result");
    assert_eq!(text(&result, "status"), "ok");
    assert_eq!(steps(&result)[1..3], [entry("vibe-study", "failed", "rate-limited"), entry("vibe-plan", "served", "")]);
    let model = "mistral/deepseek-v4-1-flash-1017";
    assert_eq!(launched(&chain), [format!("vibe {model}"), format!("vibe {model}")]);
    let declared = format!(r#"[{{"alias":"{model}","name":"deepseek-v4-1-flash-1017","provider":"mistral"}}]"#);
    assert_eq!(chain.scripted.handed.lock().expect("the keys").clone(), [format!("study-key {declared}"), format!("personal-key {declared}")]);
}

#[test]
fn a_plan_without_a_key_is_skipped_and_never_runs_on_another_account() {
    let chain = chain_with(&[STUDY], vec![("vibe", vec![plan_used_up()]), ("opencode", vec![served()])]);
    let result = run(&chain, "paid/deepseek-flash", "").expect("a result");
    assert_eq!(text(&result, "status"), "ok");
    assert_eq!(steps(&result)[1..4], [entry("vibe-study", "failed", "rate-limited"), entry("vibe-plan", "skipped", "not-signed-in"), entry("go", "served", "")]);
    assert_eq!(launched(&chain).iter().filter(|launch| launch.starts_with("vibe ")).count(), 1);
}

#[test]
fn a_short_wait_the_proxy_names_is_waited_out_inside_the_step_and_is_a_retry_event() {
    let refused = "429: free limits [limiter refusal, no provider was called]: every free deployment of deepseek-v4.1-flash is limited; the first is back in 5s";
    let chain = chain(vec![("opencode", vec![process_result("", refused, 1), served()])]);
    let (machine, slept) = sleeping(chain.machine);
    let chain = Chain { machine, scripted: chain.scripted };
    let result = run(&chain, "free/deepseek-flash", "").expect("a result");
    assert_eq!(text(&result, "status"), "ok");
    assert_eq!(slept.lock().expect("the sleeps").clone(), [6000]);
    assert_eq!(launched(&chain), ["opencode litellm-free/free/deepseek-v4.1-flash", "opencode litellm-free/free/deepseek-v4.1-flash"]);
    assert_eq!(steps(&result)[0], entry("free-proxy", "served", ""));
    assert!(member(&result, "retry").as_object().is_some());
    assert!(kinds(&log_of(&chain, text(&result, "run_id"))).contains(&"retry".to_string()));
}

#[test]
fn a_signed_out_client_skips_its_steps_and_a_chain_with_nothing_left_is_unavailable() {
    let chain = chain(vec![("vibe", vec![limited("vibe")])]);
    chain.scripted.fake.answer("opencode", Ok(process_result("", "", 0)));
    let result = run(&chain, "paid/deepseek-flash", "").expect("a result");
    // Vibe ran and was limited; both OpenCode steps are skipped for want of a sign-in, so the last run answers.
    assert_eq!(text(&result, "status"), "failed");
    assert_eq!(steps(&result)[1..], [entry("vibe-study", "skipped", "not-signed-in"), entry("vibe-plan", "failed", "rate-limited"), entry("go", "skipped", "not-signed-in"), entry("vibe-api", "skipped", "not-signed-in")]);
    // A chain whose only client is signed out never launches.
    let chain = self::chain(vec![]);
    chain.scripted.fake.answer("opencode", Ok(process_result("", "", 0)));
    let result = run(&chain, "paid/qwen3.8-flash", "").expect("a result");
    assert_eq!(text(&result, "status"), "unavailable");
    assert_eq!(text(&result, "model"), "paid/qwen3.8-flash");
    assert!(text(&result, "message").contains("go (not-signed-in)"), "{}", text(&result, "message"));
    assert!(launched(&chain).is_empty());
}

#[test]
fn a_client_that_is_not_installed_skips_its_step() {
    let scripted = Scripted::default();
    scripted.fake.install("opencode");
    scripted.fake.answer("opencode", Ok(process_result("x\n", "", 0)));
    scripted.launches.lock().expect("the scripts").insert("opencode".to_string(), vec![served()].into());
    let machine = Machine::with_process(crate::SHIPPED_DEFAULTS, super::machine::now_ms(), scripted.fake.clone(), Box::new(scripted.clone()));
    let tmp = format!("{}/tmp", machine.sandbox.text());
    std::fs::create_dir_all(&tmp).expect("tmp");
    let mut machine = machine;
    machine.runtime.env.insert("TMPDIR".to_string(), tmp);
    owner_config(&machine);
    let chain = Chain { machine, scripted };
    let result = run(&chain, "paid/deepseek-flash", "").expect("a result");
    assert_eq!(text(&result, "status"), "ok");
    assert_eq!(steps(&result)[1..], [entry("vibe-study", "skipped", "unavailable"), entry("vibe-plan", "skipped", "unavailable"), entry("go", "served", ""), entry("vibe-api", "not-reached", "")]);
    assert_eq!(member(member(&result, "chain"), "fell_through"), &Value::Bool(true));
}

#[test]
fn an_effort_on_steps_with_unknown_levels_is_passed_through_marked_unverified_and_a_bad_address_is_refused() {
    let chain = chain(vec![("vibe", vec![vibe_served()]), ("opencode", vec![served()])]);
    let result = run(&chain, "paid/deepseek-flash", r#","effort":"high""#).expect("a result");
    // The levels of these steps are unknown: the step is planned, the effort passed as asked and the report says it was not verified.
    assert_eq!(text(&result, "status"), "ok");
    assert_eq!(steps(&result)[1..], [entry("vibe-study", "skipped", "not-signed-in"), entry("vibe-plan", "served", ""), entry("go", "not-reached", ""), entry("vibe-api", "not-reached", "")]);
    assert_eq!(launched(&chain), ["vibe mistral/deepseek-v4-1-flash-1017"]);
    let report = member(&result, "chain");
    assert_eq!(text(report, "effort"), "high");
    let Value::Arr(listed) = member(report, "steps") else { panic!("no steps") };
    assert_eq!(member(&listed[2], "effort_unverified"), &Value::Bool(true));
    assert_eq!(text(&listed[2], "effort_passed"), "high");
    assert_eq!(member(&result, "effort").as_object().and_then(|effort| effort.get("requested")).and_then(Value::as_str), Some("high"));
    assert_eq!(run(&chain, "paid/nope", "").expect_err("unknown").code, "unknown-model");
}

#[test]
fn an_explicit_client_and_model_run_still_refuses_an_effort_whose_levels_are_unknown() {
    let chain = chain(vec![]);
    let refused = run(&chain, "deepseek-v4.1-flash", r#","client":"vibe","effort":"high""#).expect_err("refused");
    assert_eq!(refused.code, "effort-refused");
    assert!(launched(&chain).is_empty());
}

/// The ledger of a month in which the given accounts spent the given USD.
fn spent(chain: &Chain, accounts: &[(&str, f64)]) {
    let lines: Vec<String> = accounts
        .iter()
        .map(|(account, usd)| {
            format!(
                r#"{{"at":"{}","client":"opencode","cost_usd":0,"litellm_cost_usd":{usd},"litellm_model_id":"{account}/deepseek-v4.1-flash","model":"m","outcome":"ok","run_id":"r-{account}","workflow":"w"}}"#,
                crate::timestamps::to_iso(super::machine::now_ms() - 1)
            )
        })
        .collect();
    chain.machine.write_ledger(&lines);
}

#[test]
fn a_metered_step_whose_accounts_have_caps_serves_without_a_price_until_the_ledger_shows_the_caps_reached() {
    let all_limited = || chain(vec![("vibe", vec![limited("vibe")]), ("opencode", vec![limited("opencode"), served()])]);
    let walked = [entry("agy", "skipped", "not-served"), entry("vibe-study", "skipped", "not-signed-in"), entry("vibe-plan", "failed", "rate-limited"), entry("go", "failed", "rate-limited")];
    // No price and no estimate, and the step still serves: its accounts' caps bound it.
    let open = all_limited();
    let result = run(&open, "paid/deepseek-flash", "").expect("a result");
    assert_eq!(text(&result, "status"), "ok");
    assert_eq!(steps(&result), [walked.as_slice(), &[entry("vibe-api", "served", "")]].concat());
    assert_eq!(launched(&open).len(), 3);
    assert!(launched(&open)[2].starts_with("opencode litellm-vibe-api/"), "{:?}", launched(&open));
    assert_eq!(text(member(member(&result, "chain"), "served"), "step"), "vibe-api");
    // One account at its cap leaves the other to serve.
    let one = all_limited();
    spent(&one, &[("vibe-study-api", 12.7)]);
    assert_eq!(text(&run(&one, "paid/deepseek-flash", "").expect("a result"), "status"), "ok");
    // Both at their caps: the step is skipped as cap and nothing is launched on it.
    let spent_out = all_limited();
    spent(&spent_out, &[("vibe-study-api", 12.7), ("vibe-api", 25.5)]);
    let result = run(&spent_out, "paid/deepseek-flash", "").expect("a result");
    assert_eq!(text(&result, "status"), "failed");
    assert_eq!(steps(&result), [walked.as_slice(), &[entry("vibe-api", "skipped", "cap")]].concat());
    assert_eq!(launched(&spent_out).len(), 2);
}

#[test]
fn a_chain_the_chains_know_no_model_for_is_refused_before_anything_runs() {
    let chain = chain(vec![]);
    let error = run(&chain, "local/nothing-here", "").expect_err("the chains know no such model");
    assert_eq!(error.code, "unknown-model");
    assert!(launched(&chain).is_empty());
}

#[test]
fn a_filter_keeps_only_that_clients_steps() {
    let chain = chain(vec![("opencode", vec![limited("go"), limited("vibe-api")])]);
    let result = run(&chain, "opencode:paid/deepseek-flash", "").expect("a result");
    assert_eq!(text(&result, "status"), "failed");
    assert_eq!(steps(&result), [entry("go", "failed", "rate-limited"), entry("vibe-api", "failed", "rate-limited")]);
    assert_eq!(launched(&chain), ["opencode litellm-opencode-go/deepseek-v4.1-flash", "opencode litellm-vibe-api/deepseek-v4.1-flash"]);
}

#[test]
fn a_tier_walks_its_slots_and_each_slot_names_its_own_model() {
    let chain = chain_with(&[STUDY, PERSONAL], vec![("vibe", vec![limited("vibe"), vibe_served()])]);
    let result = run(&chain, "tier-vibe", "").expect("a result");
    assert_eq!(text(&result, "status"), "ok");
    let first = steps(&result);
    assert_eq!(first[0], entry("vibe-study", "failed", "rate-limited"));
    assert_eq!(first[1], entry("vibe-study", "served", ""));
    assert_eq!(member(member(&result, "chain"), "model"), &Value::Null);
    let Value::Arr(listed) = member(member(&result, "chain"), "steps") else { panic!("steps") };
    assert_eq!((text(&listed[0], "model"), text(&listed[1], "model")), ("deepseek-v4.1-flash", "glm-5.3-flash"));
    assert_eq!(member(member(&result, "chain"), "fell_through"), &Value::Bool(true));
}

fn events(text: &str) -> Vec<(String, Object)> {
    let Value::Arr(items) = parse(text).expect("JSON") else { panic!("an array") };
    items
        .iter()
        .map(|item| {
            let object = item.as_object().expect("an object");
            (object.get("kind").and_then(Value::as_str).expect("a kind").to_string(), object.get("data").and_then(Value::as_object).cloned().expect("data"))
        })
        .collect()
}

fn fold(text: &str) -> Option<ChainReport> {
    let events = events(text);
    let pairs: Vec<(&str, &Object)> = events.iter().map(|(kind, data)| (kind.as_str(), data)).collect();
    ChainReport::fold(&pairs)
}

const PLAN: &str = r#"{"kind":"chain","data":{"address":"paid/m","model":"m","mode":"write","effort":"high","steps":[
{"step":"a","client":"vibe","cost_class":"subsidised","state":"skipped","reason":"not-served"},
{"step":"b","client":"vibe","account":"x","route":"proxy:vibe/m","cost_class":"subsidised","state":"not-reached","effort_unverified":true},
{"step":"b","client":"opencode","cost_class":"metered-personal","state":"not-reached"},
{"nonsense":true}]}}"#;

#[test]
fn the_report_is_folded_from_the_events_by_the_step_index() {
    let report = fold(&format!(
        r#"[{PLAN},
{{"kind":"step.start","data":{{"index":1,"step":"b","run_id":"r1"}}}},
{{"kind":"step.fail","data":{{"index":1,"step":"b","run_id":"r1","reason":"auth","detail":"signed out"}}}},
{{"kind":"fallback","data":{{"from":"b","to":"b","reason":"auth"}}}},
{{"kind":"step.start","data":{{"index":2,"step":"b"}}}},
{{"kind":"step.served","data":{{"index":2,"step":"b","run_id":"r2","effort_passed":"high"}}}},
{{"kind":"step.served","data":{{"index":9,"step":"zz"}}}},
{{"kind":"step.served","data":{{"step":"no index"}}}},
{{"kind":"retry","data":{{}}}},
{{"kind":"step.skip","data":{{"index":0,"step":"a","reason":"mode","detail":"d"}}}}]"#
    ))
    .expect("a report");
    assert_eq!(report.served, Some(2));
    assert!(report.fell_through);
    let json = report.to_json();
    assert_eq!(text(&json, "summary"), "paid/m: a (mode) → b (auth) → b served");
    let Value::Arr(listed) = member(&json, "steps") else { panic!("steps") };
    assert_eq!((text(&listed[1], "state"), text(&listed[1], "reason"), text(&listed[1], "detail"), text(&listed[1], "account")), ("failed", "auth", "signed out", "x"));
    assert_eq!((text(&listed[2], "state"), text(&listed[2], "run_id"), text(&listed[2], "effort_passed")), ("served", "r2", "high"));
    assert_eq!(member(&listed[1], "effort_unverified"), &Value::Bool(true));
    assert_eq!(text(member(&json, "served"), "step"), "b");
    assert_eq!((text(&json, "mode"), text(&json, "effort")), ("write", "high"));
}

#[test]
fn a_report_without_a_plan_is_none_and_a_legacy_fallback_event_does_not_fall_through() {
    assert!(fold(r#"[{"kind":"step.start","data":{"index":0,"step":"a"}},{"kind":"fallback","data":{}}]"#).is_none());
    let report = fold(&format!(r#"[{PLAN},{{"kind":"fallback","data":{{"model":"x"}}}}]"#)).expect("a report");
    assert!(!report.fell_through);
    let report = fold(&format!(r#"[{PLAN},{{"kind":"step.start","data":{{"index":1,"step":"b"}}}}]"#)).expect("a report");
    assert_eq!(report.summary(), "paid/m: b running");
    assert_eq!(fold(r#"[{"kind":"chain","data":{"address":"x"}}]"#), None);
    let bare = fold(r#"[{"kind":"chain","data":{"address":"x","steps":[]}}]"#).expect("a report");
    assert_eq!(bare.summary(), "x: no step ran");
    assert_eq!(text(&bare.to_json(), "address"), "x");
    assert!(CHAIN_EVENTS.contains(&"step.served"));
}

#[test]
fn a_model_on_a_bound_account_stays_on_the_client_that_account_is_bound_to() {
    let machine = Machine::new(crate::SHIPPED_DEFAULTS);
    let config = load_config(&machine.runtime).expect("the shipped defaults");
    assert_eq!(bound_client(&config, "vibe", "deepseek-v4-1-flash-1017"), Some("vibe"));
    assert_eq!(bound_client(&config, "opencode", "litellm-opencode-go/qwen3.8-flash"), Some("opencode"));
    assert_eq!(bound_client(&config, "opencode", "opencode-go/qwen3.8-flash"), Some("opencode"));
    assert_eq!(bound_client(&config, "opencode", "litellm-vibe-api/glm-5.3"), None);
    assert_eq!(bound_client(&config, "opencode", "no-provider"), None);
    assert_eq!(bound_client(&config, "claude", "claude-sonnet-5-5"), None);
    assert_eq!(bound_client(&crate::config::GatewayConfig { chains: Default::default(), ..config.clone() }, "vibe", "x"), None);
}

#[test]
fn the_swap_and_the_climb_never_move_a_plan_model_off_vibe_or_a_go_model_off_opencode() {
    use crate::escalation::candidate_pool;
    use crate::policy::{decide_policy, resolve_scope, PolicySubject};
    let machine = Machine::new(crate::SHIPPED_DEFAULTS);
    let config = load_config(&machine.runtime).expect("the shipped defaults");
    let scope = resolve_scope(&machine.runtime, None).expect("a scope");
    let subjects: Vec<PolicySubject> = config.models.iter().map(|model| PolicySubject { client: model.client.clone(), model: model.model.clone(), family: model.family.clone() }).collect();
    let decision = decide_policy(&config, &scope, &subjects);
    let input = |client: &str, model: &str| {
        crate::run::read_run_input(&parse(&format!(r#"{{"workflow":"w","client":"{client}","mode":"read-only","model":"{model}","prompt":"p"}}"#)).expect("JSON")).expect("an input")
    };
    let granted = Default::default();
    let from_vibe = candidate_pool(&config, &input("vibe", "deepseek-v4-1-flash-1017"), &decision.permissions, &granted);
    assert!(!from_vibe.is_empty() && from_vibe.iter().all(|candidate| candidate.client == "vibe"));
    let from_go = candidate_pool(&config, &input("opencode", "litellm-opencode-go/qwen3.8-flash"), &decision.permissions, &granted);
    assert!(from_go.iter().all(|candidate| candidate.client == "opencode"));
    let from_claude = candidate_pool(&config, &input("claude", "claude-sonnet-5-5"), &decision.permissions, &granted);
    assert!(from_claude.iter().any(|candidate| candidate.client == "vibe") && from_claude.iter().any(|candidate| candidate.client == "claude"));
}

#[test]
fn a_swap_or_a_climb_never_crosses_from_one_claude_account_to_the_other() {
    use crate::escalation::candidate_pool;
    use crate::policy::{decide_policy, resolve_scope, PolicySubject};
    let machine = Machine::new(crate::SHIPPED_DEFAULTS);
    let config = load_config(&machine.runtime).expect("the shipped defaults");
    assert!(config.clients.contains_key("claude-personal"));
    let scope = resolve_scope(&machine.runtime, None).expect("a scope");
    let subjects: Vec<PolicySubject> = config.models.iter().map(|model| PolicySubject { client: model.client.clone(), model: model.model.clone(), family: model.family.clone() }).collect();
    let decision = decide_policy(&config, &scope, &subjects);
    let input = |client: &str, model: &str| {
        crate::run::read_run_input(&parse(&format!(r#"{{"workflow":"w","client":"{client}","mode":"read-only","model":"{model}","prompt":"p"}}"#)).expect("JSON")).expect("an input")
    };
    let granted = Default::default();
    let from_personal = candidate_pool(&config, &input("claude-personal", "claude-sonnet-5-5"), &decision.permissions, &granted);
    assert!(from_personal.iter().any(|candidate| candidate.client == "claude-personal"));
    assert!(!from_personal.iter().any(|candidate| candidate.client == "claude"), "the work account is never a fallback of the personal one");
    for from in [input("claude", "claude-sonnet-5-5"), input("vibe", "deepseek-v4-1-flash-1017")] {
        let pool = candidate_pool(&config, &from, &decision.permissions, &granted);
        assert!(!pool.iter().any(|candidate| candidate.client == "claude-personal"), "the personal account is only reached when named");
    }
}

/// A git that finds the private repository `acme/x`, whose allowlist entry lets every family read it.
struct PrivateRepository;

impl Git for PrivateRepository {
    fn root(&self, path: &str) -> Result<Option<String>, String> {
        Ok(Some(path.to_string()))
    }
    fn remotes(&self, _path: &str) -> Result<Vec<GitRemote>, String> {
        Ok(vec![GitRemote { name: "origin".into(), url: "git@github.com:acme/x.git".into() }])
    }
    fn common_dir(&self, path: &str) -> Result<String, String> {
        Ok(format!("{path}/.git"))
    }
    fn remove_worktree(&self, _repo: &str, _path: &str) -> Result<(), String> {
        Ok(())
    }
    fn delete_branch(&self, _repo: &str, _branch: &str) -> Result<(), String> {
        Ok(())
    }
    fn add_worktree(&self, _repo: &str, _path: &str) -> Result<(), String> {
        unreachable!("the test adds no worktree")
    }
    fn git_dir(&self, _path: &str) -> Result<String, String> {
        unreachable!("the test asks for no git directory")
    }
    fn create_worktree(&self, _repo: &str, _path: &str, _branch: &str, _base: &str) -> Result<(), String> {
        unreachable!("the test creates no worktree")
    }
    fn stage_all(&self, _path: &str) -> Result<(), String> {
        unreachable!("the test stages nothing")
    }

    fn added_files(&self, _path: &str, _base: &str) -> Result<Vec<String>, String> {
        unreachable!("the test adds no file")
    }

    fn staged_files(&self, _path: &str, _base: Option<&str>) -> Result<Vec<String>, String> {
        unreachable!("the test lists nothing")
    }
    fn list_worktrees(&self, _repo: &str) -> Result<Vec<String>, String> {
        unreachable!("the test watches no worktree")
    }
    fn status(&self, _path: &str) -> Result<String, String> {
        unreachable!("the test reads no status")
    }
}

#[test]
fn a_private_repository_skips_every_free_step_and_a_chain_with_no_step_is_refused_with_its_plan() {
    let mut chain = chain(vec![]);
    chain.machine.runtime.git = Box::new(PrivateRepository);
    chain.machine.allow_everything("github.com/acme/x");
    let error = run(&chain, "free/deepseek-flash", r#","repo":"/repo""#).expect_err("nothing can run it");
    assert_eq!(error.code, "no-step");
    assert!(error.message.contains("free-proxy (data-scope) → free-zen (data-scope)"), "{}", error.message);
    assert!(launched(&chain).is_empty());
}

#[test]
fn an_error_of_a_launch_is_a_skip_a_stop_or_a_refusal_of_the_run() {
    let refused = |code: &str| AttemptError::Refused(GatewayError::new(code, "why"));
    for (code, reason) in [("effort-refused", "effort"), ("policy-refused", "data-scope"), ("provider-not-allowed", "data-scope"), ("cap-exceeded", "cap"), ("no-estimate", "cap"), ("unknown-model", "not-served"), ("model-not-usable", "not-served")] {
        assert_eq!(skip_reason(code), Some(reason));
        assert_eq!(ended(refused(code), false), Ended::Skip(reason.to_string(), "why".to_string()));
    }
    assert_eq!(skip_reason("nested-delegation"), None);
    assert_eq!(ended(refused("nested-delegation"), false), Ended::Refuse("nested-delegation".to_string(), "why".to_string()));
    assert_eq!(ended(refused("nested-delegation"), true), Ended::Stop("nested-delegation".to_string(), "why".to_string()));
    assert_eq!(ended(AttemptError::Other("boom".to_string()), false), Ended::Refuse("unexpected".to_string(), "boom".to_string()));
    assert_eq!(ended(AttemptError::CannotStart("not-signed-in: opencode auth list: none".to_string()), true), Ended::Skip("not-signed-in".to_string(), "opencode auth list: none".to_string()));
    assert_eq!(split_reason("plain words"), ("unavailable".to_string(), "plain words".to_string()));
}

#[test]
fn a_client_the_configuration_does_not_know_has_nothing_to_check() {
    let chain = chain(vec![]);
    let input = crate::run::read_run_input(&parse(r#"{"workflow":"w","client":"claude","mode":"read-only","model":"m","prompt":"p"}"#).expect("JSON")).expect("an input");
    let unknown = crate::run::RunInput { client: "nobody".to_string(), ..input };
    assert_eq!(start_check(&chain.machine.runtime, &unknown), Ok(None));
}

#[test]
fn a_step_that_served_says_the_effort_it_was_given_and_a_failed_one_says_why() {
    use crate::run_command::ChainLink;
    let link = ChainLink { before: Vec::new(), index: 2, step: "go".to_string(), effort_passed: Some("high".to_string()), account_capped: false };
    let mut result = super::run_command::a_result();
    let (kind, data) = link.outcome(&result);
    assert_eq!((kind, text(&data, "effort_passed"), text(&data, "step")), ("step.served", "high", "go"));
    result.ok = false;
    result.reason = Some("auth".to_string());
    let (kind, data) = link.outcome(&result);
    assert_eq!((kind, text(&data, "reason")), ("step.fail", "auth"));
}
