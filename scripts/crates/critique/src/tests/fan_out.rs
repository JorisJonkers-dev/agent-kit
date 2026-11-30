//! The fan-out's own choices: which failed critics are retried through which fallback, and the branch the goldens cannot
//! reach, a gateway ledger that will not take a critic's record.

use super::cold_read::Refusing;
use super::manifest::manifest_text;
use super::refute_round::full_run;
use super::scenarios::Sandbox;
use super::tripwire::Status;
use crate::critic::CriticRun;
use crate::fan_out_command::{retries_through, run, tasks};
use crate::manifest::parse_manifest;
use crate::Runtime;
use model_gateway::adapters::fs::SystemFiles;
use model_gateway::json::{parse, Value};
use model_gateway::ports::{Process, ProcessCommand, ProcessResult};
use std::collections::HashMap;
use std::sync::Mutex;

fn client(kind: &str) -> String {
    match kind {
        "vibe" => r#"{"kind":"vibe","binary":"vibe","agent":"critic-x","model":"m","family":"mistral"}"#.to_string(),
        "agy" => r#"{"kind":"agy","binary":"agy","model":"gemini-3","family":"google"}"#.to_string(),
        "codex" => r#"{"kind":"codex","binary":"codex","model":"gpt-5","family":"openai"}"#.to_string(),
        _ => r#"{"kind":"vibe","binary":"vibe","agent":"critic-y","model":"n","family":"zhipu"}"#.to_string(),
    }
}

/// A manifest whose one critic runs through agy and may be retried through each of `fallbacks`, a kind and a name.
fn manifest_with(distinct: bool, fallbacks: &[(&str, &str)]) -> crate::manifest::RunManifest {
    let list: Vec<String> = fallbacks.iter().map(|(name, kind)| format!(r#"{{"client":"{name}","client_config":{}}}"#, client(kind))).collect();
    let critic = format!(
        r#"[{{"client":"agy-main","role":"critic","lenses":[],"max_price_usd":1,"time_limit_s":60,"critic_id":"c1","client_config":{},"fallbacks":[{}]}}]"#,
        client("agy"),
        list.join(",")
    );
    let text = manifest_text(&[("critics", &critic), ("distinct_families", if distinct { "true" } else { "false" })]);
    parse_manifest(&text).expect("a manifest")
}

fn fallback_retries(manifest: &crate::manifest::RunManifest, first: &[&CriticRun], blocked: (bool, bool)) -> Vec<(crate::roster::RosterCritic, String)> {
    retries_through(&manifest.critics, manifest.distinct_families, first, blocked)
}

fn run_of(status: &str, family: &str) -> CriticRun {
    CriticRun { status: status.to_string(), family: family.to_string(), ..full_run() }
}

fn names(retries: &[(crate::roster::RosterCritic, String)]) -> Vec<(String, String)> {
    retries.iter().map(|(critic, of)| (critic.critic_id.clone(), of.clone())).collect()
}

#[test]
fn a_failed_critic_is_retried_through_the_first_fallback_that_may_run() {
    let manifest = manifest_with(true, &[("agy-b", "agy"), ("vibe-x", "vibe"), ("codex-w", "codex"), ("vibe-y", "other")]);
    let failed = [&run_of("failed", "google")];
    // Nothing blocks the first fallback, and the retry has no fallbacks of its own.
    let retries = fallback_retries(&manifest, &failed, (false, false));
    assert_eq!(names(&retries), [("c1-retry-agy-b".to_string(), "c1".to_string())]);
    assert!(retries[0].0.fallbacks.is_empty());
    // agy at its quota is passed over, then Vibe at its plan limit, then Codex runs.
    assert_eq!(names(&fallback_retries(&manifest, &failed, (true, false))), [("c1-retry-vibe-x".to_string(), "c1".to_string())]);
    assert_eq!(names(&fallback_retries(&manifest, &failed, (true, true))), [("c1-retry-codex-w".to_string(), "c1".to_string())]);
    // A critic that violated read-only, was never launched or reviewed is not retried.
    for status in ["violated-readonly", "budget-skip", "ok"] {
        assert!(fallback_retries(&manifest, &[&run_of(status, "google")], (false, false)).is_empty());
    }
}

#[test]
fn a_retry_brings_no_family_that_already_reviewed() {
    let manifest = manifest_with(true, &[("vibe-x", "vibe"), ("vibe-y", "other")]);
    let (reviewer, failed) = (run_of("ok", "mistral"), run_of("failed", "google"));
    assert_eq!(names(&fallback_retries(&manifest, &[&failed, &reviewer], (false, false))), [("c1-retry-vibe-y".to_string(), "c1".to_string())]);
    // The stage that does not need distinct families takes the first fallback whatever reviewed.
    let relaxed = manifest_with(false, &[("vibe-x", "vibe"), ("vibe-y", "other")]);
    assert_eq!(names(&fallback_retries(&relaxed, &[&failed, &reviewer], (false, false))), [("c1-retry-vibe-x".to_string(), "c1".to_string())]);
    // With every fallback's family taken there is no retry.
    let only = manifest_with(true, &[("vibe-x", "vibe")]);
    assert!(fallback_retries(&only, &[&failed, &reviewer], (false, false)).is_empty());
}

/// An `agy` that answers every launch with a review that finds nothing.
struct Reviewing(Mutex<Vec<ProcessCommand>>);

impl Process for Reviewing {
    fn resolve(&self, _binary: &str) -> Option<String> {
        None
    }

    fn exec(&self, _command: &str, _args: &[&str], _timeout_ms: Option<u64>) -> Result<ProcessResult, String> {
        Err("no keyring".to_string())
    }

    fn run(&self, command: &ProcessCommand) -> Result<ProcessResult, String> {
        self.0.lock().map_err(|error| error.to_string())?.push(super::vibe_client::unwrapped(command));
        let result = r#"{"event":"result","result":{"response":"x","structured_output":{"findings":[],"no_findings_reason":"clean"}}}"#;
        Ok(ProcessResult { stdout: format!("{result}\n"), stderr: String::new(), exit_code: 0, timed_out: false })
    }
}

#[test]
fn a_gateway_ledger_that_will_not_take_a_record_is_a_warning_in_the_result() {
    ledger_refusing_fan_out(&[]);
}

#[test]
fn a_manifest_with_a_ticket_check_fans_out_the_same_way() {
    ledger_refusing_fan_out(&[("ticket_check", TICKET_CHECK)]);
}

/// The ticket check a tickets-stage manifest carries.
pub const TICKET_CHECK: &str = r#"{"cycles":[],"dangling_blockers":[],"status":"passed","ticket_ids":["T1"],"uncited_stories":[]}"#;

/// One fan-out over a manifest with `extra` fields, through a gateway ledger that refuses every record.
fn ledger_refusing_fan_out(extra: &[(&str, &str)]) {
    let sandbox = Sandbox::new();
    let root = sandbox.text();
    let write = |path: &str, text: &str| {
        let target = sandbox.path.join(path);
        assert!(std::fs::create_dir_all(target.parent().unwrap_or(&sandbox.path)).is_ok());
        assert!(std::fs::write(target, text).is_ok());
    };
    let critic = format!(
        r#"[{{"client":"agy-main","role":"spec-redteam","lenses":[],"max_price_usd":1,"time_limit_s":60,"critic_id":"c1","client_config":{},"fallbacks":[]}}]"#,
        client("agy")
    );
    let (packet_dir, repo_root, run_dir) = (format!("\"{root}/run/packet\""), format!("\"{root}/repo\""), format!("\"{root}/run\""));
    let mut fields = vec![("critics", critic.as_str()), ("packet_dir", packet_dir.as_str()), ("repo_root", repo_root.as_str()), ("run_dir", run_dir.as_str())];
    fields.extend_from_slice(extra);
    let text = manifest_text(&fields);
    write("run/manifest.json", &text);
    let mut runtime: Runtime = super::cli::runtime("");
    runtime.env = HashMap::from([("HOME".to_string(), format!("{root}/home")), ("PATH".to_string(), format!("{root}/bin")), ("XDG_STATE_HOME".to_string(), format!("{root}/state"))]);
    runtime.files = Box::new(SystemFiles { cwd: root.clone() });
    runtime.git = Box::new(Status(Mutex::new(Ok(Vec::new()))));
    runtime.gateway.env = runtime.env.clone();
    runtime.gateway.env.insert("AGENT_KIT_SANDBOX".to_string(), "host".to_string());
    runtime.gateway.files = Box::new(Refusing(SystemFiles { cwd: root.clone() }));
    runtime.gateway.process = Box::new(Reviewing(Mutex::new(Vec::new())));
    runtime.assets_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../skills/workstation/critique").to_string_lossy().into_owned();
    let input = parse(&format!(r#"{{"run_dir":"{root}/run"}}"#)).unwrap_or(Value::Null);
    let result = run(&input, &runtime).unwrap_or_else(|error| panic!("{}", error.message));
    let warnings = match result.as_object().and_then(|result| result.get("ledger_warnings")) {
        Some(Value::Arr(items)) => items.iter().filter_map(Value::as_str).map(str::to_string).collect::<Vec<_>>(),
        _ => Vec::new(),
    };
    assert_eq!(warnings.len(), 1, "{}", model_gateway::json::pretty(&result));
    assert!(warnings[0].contains("EACCES"), "{warnings:?}");
    assert!(std::fs::read_to_string(format!("{root}/run/findings.json")).is_ok_and(|text| text.contains("\"ledger_warnings\"")));
}

/// The packet files and `code` section of a ticket-review manifest whose diff came in two windows.
fn windowed_fields() -> (String, String) {
    let file = |path: &str, text: &str| format!(r#"{{"kind":"diff","path":"{path}","sha256":"{}","source":"a..b"}}"#, model_gateway::sha256::sha256_hex(text.as_bytes()));
    let files = format!("[{},{}]", file("diff/part-01.diff", "ONE"), file("diff/part-02.diff", "TWO"));
    let code = r#"{"base":"main","base_commit":"abc","head":"feat","head_commit":"def","changed_files":[],"windows":["diff/part-01.diff","diff/part-02.diff"],"since":"abc"}"#.to_string();
    (files, code)
}

/// Every launch answers a review that finds nothing, except a first try on window one, which fails.
struct FailingWindowOne(Mutex<Vec<String>>);

impl Process for FailingWindowOne {
    fn resolve(&self, _binary: &str) -> Option<String> {
        None
    }

    fn exec(&self, _command: &str, _args: &[&str], _timeout_ms: Option<u64>) -> Result<ProcessResult, String> {
        Err("no keyring".to_string())
    }

    fn run(&self, command: &ProcessCommand) -> Result<ProcessResult, String> {
        let command = super::vibe_client::unwrapped(command);
        let at = command.cwd.clone().unwrap_or_default();
        self.0.lock().map_err(|error| error.to_string())?.push(at.clone());
        if at.contains("c1-w1/") {
            return Ok(ProcessResult { stdout: String::new(), stderr: "overloaded".to_string(), exit_code: 1, timed_out: false });
        }
        let result = r#"{"event":"result","result":{"response":"x","structured_output":{"findings":[],"no_findings_reason":"clean"}}}"#;
        Ok(ProcessResult { stdout: format!("{result}\n"), stderr: String::new(), exit_code: 0, timed_out: false })
    }
}

#[test]
fn a_diff_in_windows_is_reviewed_window_by_window_and_a_failed_window_is_retried_on_its_own() {
    let sandbox = Sandbox::new();
    let root = sandbox.text();
    let write = |path: &str, text: &str| {
        let target = sandbox.path.join(path);
        assert!(std::fs::create_dir_all(target.parent().unwrap_or(&sandbox.path)).is_ok());
        assert!(std::fs::write(target, text).is_ok());
    };
    write("run/packet/diff/part-01.diff", "ONE");
    write("run/packet/diff/part-02.diff", "TWO");
    let fallbacks = format!(r#"[{{"client":"agy-b","client_config":{}}}]"#, client("agy"));
    let critic = format!(
        r#"[{{"client":"agy-main","role":"diff-reviewer","lenses":[],"max_price_usd":1,"time_limit_s":900,"critic_id":"c1","client_config":{},"fallbacks":{fallbacks}}}]"#,
        client("agy")
    );
    let (files, code) = windowed_fields();
    let (packet_dir, repo_root, run_dir) = (format!("\"{root}/run/packet\""), format!("\"{root}/repo\""), format!("\"{root}/run\""));
    write("run/manifest.json", &manifest_text(&[
        ("code", &code),
        ("critics", &critic),
        ("distinct_families", "false"),
        ("packet_dir", &packet_dir),
        ("packet_files", &files),
        ("repo_root", &repo_root),
        ("run_dir", &run_dir),
        ("stage", r#""ticket-review""#),
    ]));
    let mut runtime: Runtime = super::cli::runtime("");
    runtime.env = HashMap::from([("HOME".to_string(), format!("{root}/home")), ("PATH".to_string(), format!("{root}/bin")), ("XDG_STATE_HOME".to_string(), format!("{root}/state"))]);
    runtime.files = Box::new(SystemFiles { cwd: root.clone() });
    runtime.git = Box::new(Status(Mutex::new(Ok(Vec::new()))));
    runtime.gateway.env = runtime.env.clone();
    runtime.gateway.env.insert("AGENT_KIT_SANDBOX".to_string(), "host".to_string());
    runtime.gateway.files = Box::new(SystemFiles { cwd: root.clone() });
    runtime.gateway.process = Box::new(FailingWindowOne(Mutex::new(Vec::new())));
    runtime.assets_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../skills/workstation/critique").to_string_lossy().into_owned();
    let input = parse(&format!(r#"{{"run_dir":"{root}/run"}}"#)).unwrap_or(Value::Null);
    let result = run(&input, &runtime).unwrap_or_else(|error| panic!("{}", error.message));
    let critics = match result.as_object().and_then(|result| result.get("critics")) {
        Some(Value::Arr(items)) => items.iter().filter_map(|item| item.as_object()).map(|item| (item.get("critic_id").and_then(Value::as_str).unwrap_or_default().to_string(), item.get("retry_of").and_then(Value::as_str).map(str::to_string))).collect::<Vec<_>>(),
        _ => Vec::new(),
    };
    // One run per window in order, then the retry of the window that failed.
    assert_eq!(
        critics,
        [("c1-w1".to_string(), None), ("c1-w2".to_string(), None), ("c1-w1-retry-agy-b".to_string(), Some("c1-w1".to_string()))],
        "{}",
        model_gateway::json::pretty(&result)
    );
    let held = |critic: &str, window: &str| std::path::Path::new(&format!("{root}/run/critics/{critic}/packet/diff/{window}")).exists();
    assert!(held("c1-w1", "part-01.diff") && !held("c1-w1", "part-02.diff"));
    assert!(held("c1-w2", "part-02.diff") && !held("c1-w2", "part-01.diff"));
    assert!(held("c1-w1-retry-agy-b", "part-01.diff") && !held("c1-w1-retry-agy-b", "part-02.diff"));
    let prompt = std::fs::read_to_string(format!("{root}/run/critics/c1-w2/prompt.md")).expect("a prompt");
    assert!(prompt.contains("## Part 2 of 2") && prompt.contains("`diff/part-02.diff`") && !prompt.contains("`diff/part-01.diff`"));
    // The run's own packet still holds every window.
    assert!(std::path::Path::new(&format!("{root}/run/packet/diff/part-01.diff")).exists() && std::path::Path::new(&format!("{root}/run/packet/diff/part-02.diff")).exists());
}

#[test]
fn a_code_stage_critic_is_held_to_one_short_try_and_another_stage_keeps_its_limit() {
    let critic = |limit: u32| format!(r#"[{{"client":"agy-main","role":"critic","lenses":[],"max_price_usd":1,"time_limit_s":{limit},"critic_id":"c1","client_config":{},"fallbacks":[]}}]"#, client("agy"));
    let limits = |stage: &str, limit: u32, ask: Option<f64>| {
        let text = manifest_text(&[("critics", &critic(limit)), ("stage", &format!("\"{stage}\""))]);
        tasks(&parse_manifest(&text).expect("a manifest"), ask).iter().map(|task| task.critic.time_limit_s).collect::<Vec<_>>()
    };
    assert_eq!(limits("ticket-review", 1800, None), [300.0]);
    assert_eq!(limits("feature-review", 1800, Some(120.0)), [120.0]);
    // A limit already shorter stays, and a stage that is not code keeps what routing gives it.
    assert_eq!(limits("ticket-review", 60, None), [60.0]);
    assert_eq!(limits("spec", 1800, None), [1800.0]);
}

#[test]
fn the_windows_of_one_critic_each_get_a_retry_through_the_same_fallback_under_the_try_limit() {
    let fallbacks = format!(r#"[{{"client":"agy-b","client_config":{}}}]"#, client("agy"));
    let critic = format!(
        r#"[{{"client":"agy-main","role":"critic","lenses":[],"max_price_usd":1,"time_limit_s":1800,"critic_id":"c1","client_config":{},"fallbacks":{fallbacks}}}]"#,
        client("vibe")
    );
    let code = r#"{"base":"main","base_commit":"abc","head":"feat","head_commit":"def","changed_files":[],"windows":["diff/part-01.diff","diff/part-02.diff"]}"#;
    let text = manifest_text(&[("code", code), ("critics", &critic), ("stage", r#""ticket-review""#), ("distinct_families", "true")]);
    let manifest = parse_manifest(&text).expect("a manifest");
    let critics: Vec<_> = tasks(&manifest, None).into_iter().map(|task| task.critic).collect();
    let (one, two) = (run_of("failed", "mistral"), run_of("failed", "mistral"));
    let retries = retries_through(&critics, true, &[&one, &two], (false, false));
    // Both windows are retried, each under its own id, and the retry keeps the try limit.
    assert_eq!(names(&retries), [("c1-w1-retry-agy-b".to_string(), "c1-w1".to_string()), ("c1-w2-retry-agy-b".to_string(), "c1-w2".to_string())]);
    assert!(retries.iter().all(|(critic, _)| critic.time_limit_s == 300.0));
    // A second critic's failed window may not take a family another critic's retry took.
    let mut both = critics.clone();
    both.push(crate::roster::RosterCritic { critic_id: "c2-w1".to_string(), ..critics[0].clone() });
    let three = run_of("failed", "mistral");
    assert_eq!(names(&retries_through(&both, true, &[&one, &two, &three], (false, false))).len(), 2);
}
