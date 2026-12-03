//! Tests for the `run` command through fakes for the client program and for git, so the branches the
//! node goldens do not reach (a worktree that cannot be added or removed, a workflow that cannot be
//! joined, a client that cannot start, a writing run) are pinned too.

use super::machine::{Machine, DEFAULTS};
use crate::adapters::clock::SystemClock;
use crate::adapters::fs::SystemFiles;
use crate::adapters::git::{SystemGit, TIMEOUT_MS};
use crate::error::GatewayError;
use crate::escalation_run::{AttemptError, AttemptedRun};
use crate::json::{parse, Value};
use crate::ports::{Clock, FileStamp, Files, FsError, Git, GitRemote, LockTimings, ProcessResult};
use crate::run_command::{RunCommand, RunResult};
use crate::run::{RunMode, RunTokens};
use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering};

/// A git whose answers the test chooses; the repository it finds is a private one whose allowlist entry permits
/// every family.
struct FakeGit {
    common: Result<String, String>,
    add: Result<(), String>,
    remove: Result<(), String>,
}

impl Git for FakeGit {
    fn root(&self, path: &str) -> Result<Option<String>, String> {
        Ok(Some(path.to_string()))
    }
    fn remotes(&self, _path: &str) -> Result<Vec<GitRemote>, String> {
        Ok(vec![GitRemote { name: "origin".into(), url: "git@github.com:acme/x.git".into() }])
    }
    fn remove_worktree(&self, _repo: &str, _path: &str) -> Result<(), String> {
        self.remove.clone()
    }
    fn delete_branch(&self, _repo: &str, _branch: &str) -> Result<(), String> {
        Ok(())
    }
    fn common_dir(&self, _path: &str) -> Result<String, String> {
        self.common.clone()
    }
    fn add_worktree(&self, _repo: &str, _path: &str) -> Result<(), String> {
        self.add.clone()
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

fn git(common: Result<String, String>, add: Result<(), String>, remove: Result<(), String>) -> Box<FakeGit> {
    Box::new(FakeGit { common, add, remove })
}

const CLAUDE_ANSWER: &str = r#"{"type":"result","result":"done\nSUMMARY: fine","usage":{"input_tokens":10,"output_tokens":5}}"#;

/// What a LiteLLM deployment in cooldown makes OpenCode print: one `retry` line, and then nothing while it waits.
const OPENCODE_COOLDOWN: &str = "{\"type\":\"step_start\"}\n{\"type\":\"retry\",\"attempt\":1,\"error\":{\"name\":\"ProviderResponseError\",\"data\":{\"message\":\"litellm: all_deployments_in_cooldown for provider.rate-limit (HTTP 429)\",\"isRetryable\":true,\"statusCode\":429}},\"retryAfterMs\":900000}\n";

fn answer(stdout: &str) -> Result<ProcessResult, String> {
    Ok(ProcessResult { stdout: stdout.to_string(), stderr: String::new(), exit_code: 0, timed_out: false })
}

/// A machine with the claude client installed and answering, and a repository in its work directory.
fn machine() -> Machine {
    let machine = Machine::new(DEFAULTS);
    machine.process.install("claude");
    machine.process.install("vibe");
    machine.process.answer("claude", answer(CLAUDE_ANSWER));
    std::fs::create_dir_all(format!("{}/tmp", machine.sandbox.text())).expect("tmp");
    machine.allow_everything("github.com/acme/x");
    machine
}

fn with_tmp(mut machine: Machine) -> Machine {
    let tmp = format!("{}/tmp", machine.sandbox.text());
    machine.runtime.env.insert("TMPDIR".to_string(), tmp);
    machine
}

fn run(machine: &Machine, input: &str) -> Result<Value, GatewayError> {
    let _held = super::scenarios::EXEC_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    RunCommand { runtime: &machine.runtime }.run(&parse(input).expect("JSON"))
}

fn repo_run(extra: &str) -> String {
    format!(r#"{{"workflow":"w","client":"claude","mode":"read-only","model":"claude-sonnet-5-5","prompt":"p","repo":"/repo","escalate":false{extra}}}"#)
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.as_object().and_then(|object| object.get(key)).and_then(Value::as_str).unwrap_or_default()
}

#[test]
fn a_client_the_configuration_does_not_declare_is_refused() {
    let machine = machine();
    let error = run(&machine, r#"{"workflow":"w","client":"agy","mode":"read-only","model":"m","prompt":"p","escalate":false}"#).expect_err("unknown");
    assert_eq!((error.code.as_str(), error.message.as_str()), ("unknown-model", "the gateway knows no client agy"));
}

/// The shipped defaults with OpenCode's own free model in the catalogue, and OpenCode installed.
fn zen_machine() -> Machine {
    let defaults = DEFAULTS.replace(
        r#"{"client": "opencode", "family": "moonshot""#,
        r#"{"client": "opencode", "family": "opencode", "model": "opencode/zen-free", "notes": "n", "tier": "routine"},
    {"client": "opencode", "family": "moonshot""#,
    );
    let machine = Machine::new(&defaults);
    machine.process.install("opencode");
    std::fs::create_dir_all(format!("{}/tmp", machine.sandbox.text())).expect("tmp");
    machine
}

/// An OpenCode run whose deployment is in cooldown: the client's own retry line ends the attempt as `rate-limited`
/// with the provider's words, rather than being waited out until the stall policy cancels the run (#1113).
#[test]
fn an_opencode_run_whose_deployment_is_in_cooldown_ends_rate_limited_with_the_providers_words() {
    let machine = with_tmp(zen_machine());
    machine.process.answer("opencode", answer(OPENCODE_COOLDOWN));
    let input = r#"{"workflow":"w","client":"opencode","mode":"read-only","model":"opencode/zen-free","prompt":"p","escalate":false}"#;
    let result = run(&machine, input).expect("a result");
    assert_eq!((text(&result, "status"), text(&result, "reason")), ("failed", "rate-limited"));
    assert_eq!(text(&result, "client"), "opencode");
    let failure = result.as_object().and_then(|object| object.get("failure")).and_then(Value::as_object).expect("a failure");
    assert_eq!(failure.get("kind").and_then(Value::as_str), Some("harness-error"));
    let reason = failure.get("reason").and_then(Value::as_str).unwrap_or_default();
    assert!(reason.contains("all_deployments_in_cooldown"), "{reason}");
    // The run is remembered as rate-limited, so the next attempt of a chain moves on rather than waiting.
    let ledger = machine.ledger_text();
    assert!(ledger.contains("\"reason\":\"rate-limited\"") && ledger.contains("\"outcome\":\"failed\""), "{ledger}");
    assert!(events_of(&machine, &result).contains("\"type\":\"stop\""), "the log says the client was stopped");
}

#[test]
fn a_provider_client_with_no_provider_configured_is_refused_whichever_provider_it_names() {
    let machine = machine();
    let hermes = |extra: &str| format!(r#"{{"workflow":"w","client":"hermes","mode":"read-only","model":"hermes-hard","prompt":"p","escalate":false{extra}}}"#);
    let error = run(&machine, &hermes("")).expect_err("no provider named");
    assert_eq!((error.code.as_str(), error.message.as_str()), ("provider-not-allowed", "a hermes run must name its provider: this machine allows no provider"));
    machine.write_override(r#"{"clients":{"hermes":{"providers":[]}}}"#);
    let error = run(&machine, &hermes(r#","provider":"anthropic""#)).expect_err("no provider allowed");
    assert_eq!((error.code.as_str(), error.message.as_str()), ("provider-not-allowed", "hermes may not run on anthropic: this machine allows no provider"));
}

/// The real files, except that nothing can be removed.
struct Unremovable(SystemFiles);

impl Files for Unremovable {
    fn read_text(&self, path: &str) -> Result<String, FsError> {
        self.0.read_text(path)
    }
    fn write_atomic(&self, path: &str, content: &str) -> Result<(), FsError> {
        self.0.write_atomic(path, content)
    }
    fn mkdir_all(&self, path: &str) -> Result<(), FsError> {
        self.0.mkdir_all(path)
    }
    fn create_exclusive(&self, path: &str) -> Result<bool, FsError> {
        self.0.create_exclusive(path)
    }
    fn remove_file(&self, path: &str) -> Result<(), FsError> {
        self.0.remove_file(path)
    }
    fn modified_ms(&self, path: &str) -> Option<i64> {
        self.0.modified_ms(path)
    }
    fn exists(&self, path: &str) -> Result<bool, FsError> {
        self.0.exists(path)
    }
    fn append(&self, path: &str, content: &str) -> Result<(), FsError> {
        self.0.append(path, content)
    }
    fn stamp(&self, path: &str) -> Option<FileStamp> {
        self.0.stamp(path)
    }
    fn write_private(&self, path: &str, content: &str) -> Result<(), FsError> {
        self.0.write_private(path, content)
    }
    fn write_text(&self, path: &str, content: &str) -> Result<(), FsError> {
        self.0.write_text(path, content)
    }
    fn temp_dir(&self, parent: &str, prefix: &str) -> Result<String, FsError> {
        self.0.temp_dir(parent, prefix)
    }
    fn remove(&self, _path: &str) -> Result<(), FsError> {
        Err(FsError { code: "EBUSY".into(), message: "EBUSY: resource busy or locked".into() })
    }
}

#[test]
fn a_throwaway_directory_that_cannot_be_removed_is_a_warning_on_a_run_that_finished() {
    let mut machine = with_tmp(machine());
    machine.runtime.files = Box::new(Unremovable(SystemFiles { cwd: machine.sandbox.text() }));
    let result = run(&machine, r#"{"workflow":"w","client":"claude","mode":"read-only","model":"claude-sonnet-5-5","prompt":"p","escalate":false}"#).expect("the run finishes");
    assert_eq!(text(&result, "status"), "ok", "{result:?}");
    let warning = text(&result, "cleanup_warning");
    assert!(warning.starts_with(&format!("cannot remove the throwaway worktree {}/tmp/", machine.sandbox.text())), "{warning}");
    assert!(warning.ends_with(": EBUSY: resource busy or locked"), "{warning}");
}

#[test]
fn a_throwaway_worktree_that_cannot_be_added_is_a_worktree_failure_and_leaves_no_directory() {
    let mut machine = with_tmp(machine());
    machine.runtime.git = git(Ok(format!("{}/common", machine.sandbox.text())), Err("no room".into()), Ok(()));
    let error = run(&machine, &repo_run("")).expect_err("worktree failure");
    assert_eq!((error.code.as_str(), error.message.as_str()), ("worktree-failed", "/repo: cannot add a throwaway worktree: no room"));
    let left: Vec<_> = std::fs::read_dir(format!("{}/tmp", machine.sandbox.text())).expect("tmp").flatten().collect();
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn a_throwaway_worktree_that_cannot_be_removed_is_a_warning_on_a_run_that_finished() {
    let mut machine = with_tmp(machine());
    machine.runtime.git = git(Ok(format!("{}/common", machine.sandbox.text())), Ok(()), Err("busy".into()));
    let result = run(&machine, &repo_run("")).expect("the run finishes");
    assert_eq!(text(&result, "status"), "ok");
    assert!(text(&result, "cleanup_warning").starts_with("cannot remove the throwaway worktree "), "{result:?}");
    assert!(text(&result, "cleanup_warning").ends_with(": busy"));
    let saved = std::fs::read_to_string(format!("{}/common/model-gateway/runs/{}/result.json", machine.sandbox.text(), text(&result, "run_id"))).expect("result.json");
    assert!(saved.contains("cleanup_warning"));
}

#[test]
fn a_repository_whose_common_directory_cannot_be_read_is_unreadable() {
    let mut machine = with_tmp(machine());
    machine.runtime.git = git(Err("bad".into()), Ok(()), Ok(()));
    let error = run(&machine, &repo_run("")).expect_err("unreadable");
    assert_eq!((error.code.as_str(), error.message.as_str()), ("repository-unreadable", "/repo: bad"));
}

#[test]
fn a_client_that_cannot_start_is_a_failed_run_with_the_platforms_words() {
    let machine = with_tmp(machine());
    machine.process.answer("claude", Err("spawn claude ENOENT".to_string()));
    let result = run(&machine, r#"{"workflow":"w","client":"claude","mode":"read-only","model":"claude-sonnet-5-5","prompt":"p","escalate":false}"#).expect("a result");
    assert_eq!((text(&result, "status"), text(&result, "reason")), ("failed", "launch-failed"));
    let stderr = std::fs::read_to_string(format!("{}/state/agent-kit/model-gateway/runs/{}/stderr.txt", machine.sandbox.text(), text(&result, "run_id"))).expect("stderr");
    assert_eq!(stderr, "spawn claude ENOENT");
}

/// A clock that moves 100 ms with every reading, so a wait with a deadline ends.
struct Ticking(AtomicI64);

impl Clock for Ticking {
    fn now_ms(&self) -> i64 {
        self.0.fetch_add(100, Ordering::SeqCst) + 100
    }
    fn monotonic_ms(&self) -> f64 {
        0.0
    }
}

#[test]
fn a_workflow_that_cannot_be_joined_gives_back_the_reservation_and_fails_with_the_platforms_words() {
    let mut machine = with_tmp(machine());
    machine.write_override(r#"{"clients":{"hermes":{"providers":["anthropic"]}}}"#);
    machine.process.install("hermes");
    machine.process.answer("hermes", answer("ok"));
    machine.runtime.clock = Box::new(Ticking(AtomicI64::new(super::machine::now_ms())));
    machine.runtime.lock = LockTimings { retry_ms: 1, stale_ms: 600_000_000, timeout_ms: 300 };
    let lock = format!("{}/state/agent-kit/model-gateway/workflows.json.lock", machine.sandbox.text());
    machine.write_at(&lock, "");
    let held = r#"{"workflow":"w","client":"hermes","mode":"read-only","model":"hermes-hard","provider":"anthropic","prompt":"p","escalate":false}"#;
    let error = run(&machine, held).expect_err("the lock is held");
    assert_eq!(error.code, "unexpected");
    assert!(error.message.contains("workflows lock"), "{}", error.message);
    assert!(machine.ledger_text().contains(r#""reason":"not-started""#), "{}", machine.ledger_text());
}

#[test]
fn a_run_result_says_what_the_escalation_asks_and_prints_every_optional_member_in_order() {
    let mut result = RunResult {
        ok: false,
        run_id: "r".into(),
        workflow: "w".into(),
        client: "claude".into(),
        model: "m".into(),
        family: "anthropic".into(),
        mode: RunMode::ReadOnly,
        tokens: RunTokens { cached: 0.0, input: 1.0, output: 2.0 },
        cost_usd: 0.5,
        output_path: "/o".into(),
        summary: "s".into(),
        reason: Some("exit-1".into()),
        unavailable_until: Some("2026-11-04T10:00:00.000Z".into()),
        write: None,
        attempt: Some(2),
        attempt_of: Some("r0".into()),
        exit_code: None,
        signal: Some(9),
        stderr_tail: Some("killed".into()),
        failure: Some(crate::run_failure::Failure { kind: crate::run_failure::FailureKind::Signalled, reason: "the client was ended by SIGKILL".into(), output_tail: None }),
        cleanup_warning: Some("w".into()),
        warnings: vec!["l".into()],
        fallback: None,
        retry: None,
        rewrite: None,
        routing: crate::routing::Routing::unseen("claude"),
        effort: None,
        rating: None,
        over_tier_reason: None,
        chain: None,
        repair: None,
        lsp: None,
    };
    assert!(!result.is_ok() && result.check_output_path().is_none());
    assert_eq!((result.family(), result.summary()), (Some("anthropic"), Some("s")));
    result.set_summary("t".into());
    // What the run said when no free copy was available is what the fallback reads.
    assert_eq!(result.free_refusal(), None);
    result.stderr_tail = Some("free limits [limiter refusal, no provider was called]: back in 90s".into());
    assert_eq!(result.free_refusal().as_deref(), Some("free limits [limiter refusal, no provider was called]: back in 90s"));
    result.stderr_tail = Some("killed".into());
    let keys: Vec<String> = match result.to_json() {
        Value::Obj(object) => object.entries().into_iter().map(|(key, _)| key.to_string()).collect(),
        other => panic!("{other:?}"),
    };
    assert_eq!(
        keys.join(","),
        "client,cost_usd,family,mode,model,output_path,run_id,status,summary,tokens,workflow,reason,unavailable_until,exit_code,signal,stderr_tail,failure,attempt,attempt_of,cleanup_warning,warnings"
    );
}

#[test]
fn a_platform_failure_is_what_went_wrong_and_a_refusal_stays_a_refusal() {
    assert_eq!(AttemptError::from(GatewayError::new("unexpected", "disk")), AttemptError::Other("disk".into()));
    let refused = GatewayError::new("no-grant", "m");
    assert_eq!(AttemptError::from(refused.clone()), AttemptError::Refused(refused));
}

#[test]
fn the_real_clock_reads_a_monotonic_time_that_does_not_go_back() {
    let first = SystemClock.monotonic_ms();
    assert!(SystemClock.monotonic_ms() >= first);
}

#[test]
fn the_real_files_write_text_make_temporary_directories_and_remove_what_is_there() {
    let sandbox = super::scenarios::Sandbox::new();
    let files = SystemFiles { cwd: sandbox.text() };
    files.write_text("a/b/c.txt", "hi").expect("write");
    assert_eq!(files.read_text("a/b/c.txt"), Ok("hi".to_string()));
    let dir = files.temp_dir("tmpparent", "model-gateway-run-").expect_err("the parent is not there");
    assert_eq!(dir.code, "ENOENT");
    files.mkdir_all("tmpparent").expect("mkdir");
    let made = files.temp_dir("tmpparent", "model-gateway-run-").expect("a directory");
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&made).expect("made").permissions().mode() & 0o777, 0o700);
    }
    let name = made.rsplit('/').next().expect("a name");
    assert!(name.starts_with("model-gateway-run-") && name.len() == "model-gateway-run-".len() + 6 && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'));
    assert!(std::path::Path::new(&made).is_dir());
    files.remove("tmpparent").expect("a directory goes");
    files.remove("a/b/c.txt").expect("a file goes");
    files.remove("a/b/c.txt").expect("a missing path is already gone");
    // A path below a file cannot be looked at.
    files.write_text("plain", "x").expect("write");
    assert_eq!(files.remove("plain/below").expect_err("not a directory").code, "ENOTDIR");
}

#[test]
fn the_real_git_answers_for_the_common_directory_and_a_worktree_and_fails_in_words_outside_one() {
    let sandbox = super::scenarios::Sandbox::new();
    let env = HashMap::from([("PATH".to_string(), std::env::var("PATH").unwrap_or_default()), ("HOME".to_string(), sandbox.text())]);
    let real = SystemGit { env, timeout_ms: TIMEOUT_MS };
    let outside = format!("{}/outside", sandbox.text());
    std::fs::create_dir_all(&outside).expect("outside");
    assert!(real.common_dir(&outside).is_err());
    assert!(real.add_worktree(&outside, &format!("{outside}/wt")).is_err());
}

#[test]
fn the_real_git_adds_a_worktree_of_head_and_names_the_common_directory() {
    let sandbox = super::scenarios::Sandbox::new();
    let env = HashMap::from([("PATH".to_string(), std::env::var("PATH").unwrap_or_default()), ("HOME".to_string(), sandbox.text())]);
    let real = SystemGit { env, timeout_ms: TIMEOUT_MS };
    let repo = format!("{}/repo", sandbox.text());
    std::fs::create_dir_all(&repo).expect("repo");
    let git = |args: &[&str]| {
        let status = std::process::Command::new("git")
            .args(["-c", "user.name=T", "-c", "user.email=t@example.invalid", "-c", "commit.gpgsign=false", "-C", &repo])
            .args(args)
            .env("HOME", sandbox.text())
            .status()
            .expect("git");
        assert!(status.success(), "{args:?}");
    };
    git(&["init", "-q"]);
    git(&["commit", "-q", "--allow-empty", "-m", "x"]);
    assert_eq!(real.common_dir(&repo).expect("common dir"), format!("{repo}/.git"));
    let tree = format!("{}/tree", sandbox.text());
    real.add_worktree(&repo, &tree).expect("added");
    assert!(std::path::Path::new(&tree).join(".git").exists());
}

#[test]
fn temporary_directories_go_where_tmpdir_names_else_tmp_and_a_trailing_slash_is_dropped() {
    // No TMPDIR: the system's own, which the run leaves empty again.
    let machine = machine();
    let result = run(&machine, r#"{"workflow":"w","client":"claude","mode":"read-only","model":"claude-sonnet-5-5","prompt":"p","escalate":false}"#).expect("a result");
    assert_eq!(text(&result, "status"), "ok");
    let mut slashed = with_tmp(self::machine());
    let tmp = format!("{}/tmp/", slashed.sandbox.text());
    slashed.runtime.env.insert("TMPDIR".to_string(), tmp);
    run(&slashed, r#"{"workflow":"w","client":"claude","mode":"read-only","model":"claude-sonnet-5-5","prompt":"p","escalate":false}"#).expect("a result");
    // The root names itself.
    let mut root = self::machine();
    root.runtime.env.insert("TMPDIR".to_string(), "///".to_string());
    root.runtime.env.insert("TMP".to_string(), "/never".to_string());
    let error = run(&root, r#"{"workflow":"w","client":"claude","mode":"read-only","model":"claude-sonnet-5-5","prompt":"p","escalate":false}"#);
    if let Err(error) = error {
        assert!(error.message.contains("mkdtemp '/model-gateway-"), "{}", error.message);
    }
}

#[test]
fn a_client_a_run_cannot_launch_is_a_launch_failure() {
    let machine = machine();
    let input = crate::run::read_run_input(&parse(r#"{"workflow":"w","client":"claude","mode":"read-only","model":"m","prompt":"p"}"#).expect("JSON")).expect("input");
    let input = crate::run::RunInput { client: "foo".into(), ..input };
    let paths = crate::launchers::LaunchPaths::default();
    let ((result, ending), _output, failure, _warnings, routing) = RunCommand { runtime: &machine.runtime }.launch("foo", &input, &paths, "p", Default::default(), &crate::ports::Unwatched, (None, None, 0, None));
    assert_eq!(ending, crate::ports::Ending::default());
    assert_eq!((failure.as_deref(), result.exit_code), (Some("launch-failed"), 1));
    assert_eq!(result.stderr, "foo is not a client a run can launch");
    assert_eq!(routing.capture, crate::routing::Capture::Hidden);
}

#[test]
fn write_text_fails_in_the_platforms_words_below_a_file_and_on_a_directory() {
    let sandbox = super::scenarios::Sandbox::new();
    let files = SystemFiles { cwd: sandbox.text() };
    files.write_text("plain", "x").expect("write");
    assert_eq!(files.write_text("plain/below", "y").expect_err("not a directory").code, "EEXIST");
    files.mkdir_all("dir").expect("dir");
    assert_eq!(files.write_text("dir", "y").expect_err("a directory").code, "EISDIR");
}

/// A metered-employer run's input, as a batch's dependent sends it.
fn codex_input(time_limit_s: u32) -> crate::run::RunInput {
    let raw = format!(r#"{{"workflow":"w","client":"codex","mode":"read-only","model":"gpt-5.5","prompt":"p","time_limit_s":{time_limit_s}}}"#);
    crate::run::read_run_input(&parse(&raw).expect("JSON")).expect("an input")
}

#[test]
fn a_dependent_that_starts_later_needs_its_grant_to_still_stand_and_is_held_to_what_is_left() {
    let machine = machine();
    let command = RunCommand { runtime: &machine.runtime };

    // Every grant lapsed, or there never was one.
    assert_eq!(command.within_grant(&codex_input(900)).expect_err("no grant").code, "no-grant");

    // Under a minute left on it.
    machine.write_grants(&[super::machine::grant(5.0, 30.0)]);
    let error = command.within_grant(&codex_input(900)).expect_err("expiring");
    assert_eq!(error.code, "grant-expiring");
    assert!(error.message.contains("has 30 seconds left, under the 60 a run needs"), "{}", error.message);

    // More time than the run asks for: it keeps its own limit.
    machine.write_grants(&[super::machine::grant(5.0, 7200.0)]);
    assert_eq!(command.within_grant(&codex_input(900)).expect("held").time_limit_s, 900.0);

    // Less than the run asks for: it is held to what is left.
    machine.write_grants(&[super::machine::grant(5.0, 120.0)]);
    assert_eq!(command.within_grant(&codex_input(900)).expect("held").time_limit_s, 120.0);
}

/// A machine on the shipped defaults whose repository `/work/x` is a nedap checkout, opted in for `opt_in` (or not).
fn nedap_machine(opt_in: Option<&str>) -> Machine {
    let mut machine = Machine::new(crate::SHIPPED_DEFAULTS);
    { let mut git = super::config::StubGit::new(Some("/work/x"), &[("origin", "git@github.com:nedap/x.git")]); git.inside = Some("/work/".to_string()); machine.runtime.git = Box::new(git); }
    if let Some(clients) = opt_in {
        machine.write_override(&format!(r#"{{"settings":{{"employer_repositories":{{"nedap":{{"clients":[{clients}],"code":true}}}}}}}}"#));
    }
    machine
}

fn nedap_input(client: &str, model: &str) -> crate::run::RunInput {
    let raw = format!(r#"{{"workflow":"w","client":"{client}","mode":"read-only","model":"{model}","prompt":"p","repo":"/work/x"}}"#);
    crate::run::read_run_input(&parse(&raw).expect("JSON")).expect("an input")
}

/// The code a placement is refused with, or `None` when the data policy and the rest of `place` let it through.
fn placed(machine: &Machine, client: &str, model: &str) -> Option<String> {
    (RunCommand { runtime: &machine.runtime }).place(&nedap_input(client, model), None, false).err().map(|error| error.code)
}

#[test]
fn in_a_nedap_checkout_the_policy_refuses_every_client_until_the_machine_opts_in_and_then_only_the_employer_ones() {
    let closed = nedap_machine(None);
    for (client, model) in [("codex", "gpt-5.5"), ("claude", "claude-sonnet-5-5"), ("claude-personal", "claude-sonnet-5-5"), ("vibe", "glm-5-3")] {
        assert_eq!(placed(&closed, client, model).as_deref(), Some("policy-refused"), "{client}");
    }
    let open = nedap_machine(Some(r#""codex","claude""#));
    assert_eq!(placed(&open, "codex", "gpt-5.5"), None);
    assert_eq!(placed(&open, "claude", "claude-sonnet-5-5"), None);
    for (client, model) in [("claude-personal", "claude-sonnet-5-5"), ("vibe", "glm-5-3")] {
        let refused = (RunCommand { runtime: &open.runtime }).place(&nedap_input(client, model), None, false).err().expect("refused");
        assert_eq!(refused.code, "policy-refused", "{client}");
        assert!(refused.message.ends_with("is not permitted: a nedap repository: only the employer's clients (codex, claude)"), "{}", refused.message);
    }
}

#[test]
fn a_codex_run_from_an_opted_in_nedap_checkout_still_needs_a_live_grant_and_a_claude_run_does_not() {
    let machine = nedap_machine(Some(r#""codex","claude""#));
    let command = RunCommand { runtime: &machine.runtime };
    let codex = nedap_input("codex", "gpt-5.5");
    // The data policy lets it through; the grant check refuses it.
    assert!(command.place(&codex, None, false).is_ok());
    assert_eq!(command.cap_source(crate::config::CostClass::MeteredEmployer, &codex).err().map(|error| error.code).as_deref(), Some("no-grant"));
    assert_eq!(command.within_grant(&codex).err().map(|error| error.code).as_deref(), Some("no-grant"));
    machine.write_grants(&[super::machine::grant(5.0, 7200.0)]);
    assert!(command.cap_source(crate::config::CostClass::MeteredEmployer, &codex).is_ok());
    // Claude Code on the employer's account is subsidised: no grant is asked for.
    assert!(command.cap_source(crate::config::CostClass::Subsidised, &nedap_input("claude", "claude-sonnet-5-5")).is_ok());
}

#[test]
fn an_advisor_in_a_nedap_checkout_is_held_to_the_same_policy_as_the_run() {
    let machine = nedap_machine(Some(r#""claude""#));
    let command = RunCommand { runtime: &machine.runtime };
    let advised = |client: &str| {
        let mut input = nedap_input("claude", "claude-sonnet-5-5");
        input.advisor = Some(crate::advisor::Advisor { client: client.to_string(), model: "claude-haiku-5-5".to_string(), effort: "low".to_string(), max_output_tokens: 600 });
        command.place_advisor(&input).err().map(|error| error.code)
    };
    assert_eq!(advised("claude-personal").as_deref(), Some("policy-refused"), "the personal account never advises on nedap code");
    assert_eq!(advised("claude"), None);
}

/// A machine with OpenCode installed and listing the proxy's paid and free models, on the shipped defaults, which state the
/// `cheap-research` profile.
fn opencode_machine() -> Machine {
    let mut machine = Machine::new(crate::SHIPPED_DEFAULTS);
    machine.process.install("opencode");
    machine.process.answer("opencode", answer("litellm-paid/paid/ministral-8b\nlitellm-free/free/mistral-small\n"));
    std::fs::create_dir_all(format!("{}/tmp", machine.sandbox.text())).expect("tmp");
    machine.runtime.env.insert("TMPDIR".to_string(), format!("{}/tmp", machine.sandbox.text()));
    machine.runtime.env.insert("AGENT_KIT_SANDBOX".to_string(), "host".to_string());
    machine.allow_everything("github.com/acme/x");
    machine
}

fn paid_run(extra: &str) -> String {
    format!(r#"{{"workflow":"w","client":"opencode","mode":"read-only","model":"litellm-paid/paid/ministral-8b","prompt":"p","escalate":false,"profile":"cheap-research"{extra}}}"#)
}

fn ledger_of(machine: &Machine) -> String {
    std::fs::read_to_string(format!("{}/state/agent-kit/model-gateway/ledger.jsonl", machine.sandbox.text())).expect("ledger")
}

#[test]
fn a_run_under_a_profile_writes_the_profile_and_its_tool_scope_on_its_ledger_line() {
    let machine = opencode_machine();
    run(&machine, &paid_run("")).expect("the run");
    assert!(ledger_of(&machine).contains(r#""profile":"cheap-research","tool_scope":{"mcp":[],"plugins":[],"skills":[]}"#), "{}", ledger_of(&machine));
}

#[test]
fn a_free_only_run_on_a_model_that_is_not_free_is_refused_before_anything_runs() {
    let machine = opencode_machine();
    with_litellm_catalogue(&machine, false);
    let error = run(&machine, &free_run(r#","free_only":true"#)).expect_err("a model that is not free");
    assert_eq!(error.code, "free-only-refused");
    assert!(error.message.starts_with("opencode:litellm-free/free/mistral-small"), "{}", error.message);
    assert!(!std::path::Path::new(&format!("{}/state/agent-kit/model-gateway/ledger.jsonl", machine.sandbox.text())).exists());
    // The same refusal where no catalogue says anything of the model: it is not free until something says it is.
    let unread = opencode_machine();
    assert_eq!(run(&unread, &free_run("")).expect_err("not free").code, "free-only-refused");
}

fn free_run(extra: &str) -> String {
    format!(r#"{{"workflow":"w","client":"opencode","mode":"read-only","model":"litellm-free/free/mistral-small","prompt":"p","escalate":false{extra}}}"#)
}

fn with_litellm_catalogue(machine: &Machine, free: bool) {
    let dir = format!("{}/home/.cache/agent-kit", machine.sandbox.text());
    std::fs::create_dir_all(&dir).expect("cache");
    std::fs::write(
        format!("{dir}/litellm-catalogue.json"),
        format!(
            r#"{{"updated_at":"2026-11-03T11:17:01Z","providers":{{"vibe":{{"models":[{{"id":"vibe/mistral-small","metadata":{{"status":"usable","free":{free},"modality":"chat"}}}}]}}}},"groups":{{"free/mistral-small":{{"modality":"chat","deployments":[{{"route":"vibe","upstream_id":"mistral-small","order":1}}]}},"paid/ministral-8b":{{"modality":"chat","deployments":[{{"route":"vibe","upstream_id":"mistral-small","order":1}}]}}}}}}"#
        ),
    )
    .expect("catalogue");
}

#[test]
fn a_free_only_run_follows_the_catalogues_free_flag_and_a_run_that_does_not_ask_is_unchanged() {
    // Free by the catalogue: it is not refused for being billed.
    let flagged = opencode_machine();
    with_litellm_catalogue(&flagged, true);
    let refused = run(&flagged, &free_run(r#","free_only":true"#));
    assert!(refused.as_ref().err().is_none_or(|error| error.code != "free-only-refused"), "{refused:?}");
    // A run that does not ask for free-only is not held to it by the flag, and the flag must be a flag.
    let billed = opencode_machine();
    with_litellm_catalogue(&billed, false);
    assert!(run(&billed, &paid_run("")).as_ref().err().is_none_or(|error| error.code != "free-only-refused"));
    assert_eq!(run(&billed, &paid_run(r#","free_only":"yes""#)).expect_err("not a flag").code, "invalid-input");
}

#[test]
fn openrouter_stays_refused_on_every_client() {
    let machine = machine();
    let other = |client: &str, model: &str, extra: &str| {
        format!(r#"{{"workflow":"w","client":"{client}","mode":"read-only","model":"{model}","prompt":"p","escalate":false{extra}}}"#)
    };
    let hermes = run(&machine, &other("hermes", "m", r#","provider":"openrouter""#)).expect_err("hermes on openrouter");
    assert_eq!(hermes.code, "provider-not-allowed");
    assert!(hermes.message.starts_with("openrouter is not allowed on hermes: a free model runs only as free/<model> on litellm-free"), "{}", hermes.message);
    let named = run(&machine, &other("claude", "openrouter/free", "")).expect_err("a model named openrouter/");
    assert_eq!(named.code, "provider-not-allowed");
}

#[test]
fn the_free_route_runs_free_models_only() {
    let machine = opencode_machine();
    with_litellm_catalogue(&machine, false);
    assert_eq!(run(&machine, &free_run("")).expect_err("billed").code, "free-only-refused");
    with_litellm_catalogue(&machine, true);
    assert!(run(&machine, &free_run("")).as_ref().err().is_none_or(|error| error.code != "free-only-refused"));
}

fn events_of(machine: &Machine, result: &Value) -> String {
    std::fs::read_to_string(format!("{}/state/agent-kit/model-gateway/runs/{}/events.jsonl", machine.sandbox.text(), text(result, "run_id"))).expect("events")
}

#[test]
fn a_direct_go_model_runs_as_the_litellm_one_and_the_result_and_events_say_so() {
    let machine = with_tmp(machine());
    machine.process.install("opencode");
    machine.write_override(r#"{"clients": {"opencode": {"provider_cost_classes": {"litellm-opencode-go": "subsidised"}}}}"#);
    machine.process.answer("opencode", answer("opencode-go/glm-5.3-flash\nlitellm-opencode-go/glm-5.3-flash\n"));
    let result = run(&machine, r#"{"workflow":"w","client":"opencode","mode":"read-only","model":"opencode-go/glm-5.3-flash","prompt":"p","escalate":false}"#).expect("a result");
    assert_eq!(text(&result, "model"), "litellm-opencode-go/glm-5.3-flash");
    let rewritten = result.as_object().and_then(|object| object.get("rewritten")).and_then(Value::as_object).expect("rewritten");
    assert_eq!(rewritten.get("from").and_then(Value::as_str), Some("opencode-go/glm-5.3-flash"));
    assert_eq!(rewritten.get("to").and_then(Value::as_str), Some("litellm-opencode-go/glm-5.3-flash"));
    assert!(events_of(&machine, &result).contains(r#""type":"route.rewritten""#));
}

#[test]
fn a_direct_go_model_with_no_litellm_copy_is_refused_before_anything_runs() {
    let machine = with_tmp(machine());
    machine.process.install("opencode");
    machine.process.answer("opencode", answer("opencode-go/glm-5.3-flash\n"));
    let refused = run(&machine, r#"{"workflow":"w","client":"opencode","mode":"read-only","model":"opencode-go/glm-5.3-flash","prompt":"p","escalate":false}"#).expect_err("refused");
    assert_eq!(refused.code, "provider-not-allowed");
    assert!(refused.message.contains("litellm-opencode-go/glm-5.3-flash"));
}

#[test]
fn a_batch_plan_checks_a_direct_go_model_as_the_litellm_one() {
    let machine = with_tmp(machine());
    machine.process.install("opencode");
    machine.write_override(r#"{"clients": {"opencode": {"provider_cost_classes": {"litellm-opencode-go": "subsidised"}}}}"#);
    machine.process.answer("opencode", answer("litellm-opencode-go/glm-5.3-flash\n"));
    let input = crate::run::read_run_input(&parse(r#"{"workflow":"w","client":"opencode","mode":"read-only","model":"opencode-go/glm-5.3-flash","prompt":"p"}"#).expect("JSON")).expect("input");
    let checked = RunCommand { runtime: &machine.runtime }.check(&input).expect("checked");
    assert_eq!(checked.family, "zhipu");
}

#[test]
fn the_free_fallback_an_attempt_is_handed_is_in_its_events_and_its_result() {
    let machine = with_tmp(machine());
    let fallback = crate::free_fallback::FallbackReport {
        from: "opencode litellm-free/free/x".into(),
        to: "claude claude-sonnet-5-5".into(),
        reason: "limiter refusal, back in 90s".into(),
        from_run_id: "r0".into(),
        available_again_in_s: Some(90),
        available_at: Some("2026-11-04T10:01:30.000Z".into()),
        recommendation: "name tier-free".into(),
    };
    let input = crate::run::read_run_input(&parse(r#"{"workflow":"w","client":"claude","mode":"read-only","model":"claude-sonnet-5-5","prompt":"p","escalate":false}"#).expect("JSON")).expect("input");
    let options = super::super::run_command::RunOptions { link: None, start_check: None, reservation: None, tag: None, fallback: Some(fallback), retry: None, chain: None, family: None, shared: None, ladder: false };
    let result = {
        let _held = super::scenarios::EXEC_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        RunCommand { runtime: &machine.runtime }.run_once(&input, &options).expect("a run")
    };
    let json = result.to_json();
    assert!(text(&json, "summary").starts_with("fell back from opencode litellm-free/free/x to claude claude-sonnet-5-5: "));
    let object = json.as_object().expect("an object");
    assert_eq!(object.get("available_again_in_s"), Some(&Value::Num(90.0)));
    assert_eq!(object.get("recommendation").and_then(Value::as_str), Some("name tier-free"));
    assert!(object.get("fallback").is_some());
    let events = events_of(&machine, &json);
    assert!(events.contains(r#""type":"fallback""#) && events.contains("limiter refusal, back in 90s"));
}

#[test]
fn a_retry_an_attempt_is_handed_is_in_its_events_and_its_result() {
    let machine = with_tmp(machine());
    let report = crate::retry_wait::Waiter::new(crate::retry_wait::RetryWaitSettings::default())
        .next("r0", "429: every free deployment of x is limited; the first is back in 5s", 0)
        .expect("a wait")
        .report;
    let input = crate::run::read_run_input(&parse(r#"{"workflow":"w","client":"claude","mode":"read-only","model":"claude-sonnet-5-5","prompt":"p","escalate":false}"#).expect("JSON")).expect("input");
    let options = super::super::run_command::RunOptions { link: None, start_check: None, reservation: None, tag: None, fallback: None, retry: Some(report), chain: None, family: None, shared: None, ladder: false };
    let result = {
        let _held = super::scenarios::EXEC_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        RunCommand { runtime: &machine.runtime }.run_once(&input, &options).expect("a run")
    };
    let json = result.to_json();
    let retry = json.as_object().and_then(|object| object.get("retry")).and_then(Value::as_object).expect("the retry object");
    assert_eq!(retry.get("retry"), Some(&Value::Num(1.0)));
    assert_eq!(retry.get("of_run_id").and_then(Value::as_str), Some("r0"));
    let events = events_of(&machine, &json);
    assert!(events.contains(r#""type":"retry""#) && events.contains("back in 5s"), "{events}");
    // No routing was seen of a stub client, so the result has none to say.
    assert!(json.as_object().is_some_and(|object| object.get("routing").is_none()));
}

#[test]
fn a_result_whose_route_the_gateway_never_saw_has_no_routing_member() {
    let result = RunResult { routing: crate::routing::Routing::unseen("claude"), ..a_result() };
    assert!(result.to_json().as_object().is_some_and(|object| object.get("routing").is_none()));
}

pub(super) fn a_result() -> RunResult {
    RunResult {
        ok: true,
        run_id: "r".into(),
        workflow: "w".into(),
        client: "opencode".into(),
        model: "free/m".into(),
        family: "x".into(),
        mode: RunMode::ReadOnly,
        tokens: RunTokens { cached: 0.0, input: 1.0, output: 2.0 },
        cost_usd: 0.0,
        output_path: "/o".into(),
        summary: "s".into(),
        reason: None,
        unavailable_until: None,
        write: None,
        attempt: None,
        attempt_of: None,
        exit_code: Some(0),
        signal: None,
        stderr_tail: Some(String::new()),
        failure: None,
        cleanup_warning: None,
        warnings: Vec::new(),
        fallback: None,
        retry: None,
        rewrite: None,
        routing: crate::routing::Routing::unseen("opencode"),
        effort: None,
        rating: None,
        over_tier_reason: None,
        chain: None,
        repair: None,
        lsp: None,
    }
}

fn run_command_line(machine: &Machine, json: &str) -> crate::cli::CliResult {
    let argv: Vec<String> = ["run", "--json", json].iter().map(|word| (*word).to_string()).collect();
    crate::cli::run_cli(&argv, &machine.runtime)
}

#[test]
fn a_tier_stands_where_the_model_stands_and_names_nothing_else() {
    let machine = machine();
    let base = r#""workflow":"w","mode":"read-only","prompt":"p","rating":{"tier":"frontier","reason":"a tier is all this test names"}"#;
    for (extra, why) in [
        (r#","tier":5"#, "tier must be a non-empty string"),
        (r#","tier":"""#, "tier must be a non-empty string"),
        (r#","tier":"tier-review","model":"x""#, "name tier alone"),
        (r#","tier":"tier-review","profile":"research""#, "name tier alone"),
    ] {
        let result = run_command_line(&machine, &format!("{{{base}{extra}}}"));
        assert_ne!(result.exit_code, 0, "{extra}");
        assert!(format!("{}{}", result.stdout, result.stderr).contains(why), "{extra}: {}{}", result.stdout, result.stderr);
    }
    // A tier the defaults do not state is a model the gateway cannot place, as any other name would be.
    let named = run_command_line(&machine, &format!(r#"{{{base},"tier":"tier-nowhere"}}"#));
    assert_ne!(named.exit_code, 0);
    assert!(!format!("{}{}", named.stdout, named.stderr).contains("name tier alone"), "{}{}", named.stdout, named.stderr);
}

/// The workflows file this machine keeps, with one workflow under the spend cap `budget_usd`.
fn with_budget(machine: &Machine, budget_usd: f64) {
    let path = crate::state_file::workflows_path(&machine.runtime.env).expect("the workflows path");
    let text = format!(r#"{{"version":1,"workflows":[{{"budget_usd":{budget_usd},"name":"w","started_at":"2026-11-04T09:00:00.000Z"}}]}}"#);
    machine.write_at(&path, &text);
}

#[test]
fn a_run_of_a_workflow_that_spent_its_budget_is_refused_before_anything_launches() {
    let mut machine = with_tmp(machine());
    machine.runtime.git = git(Ok(format!("{}/common", machine.sandbox.text())), Ok(()), Ok(()));
    with_budget(&machine, 2.0);
    // The ledger says the workflow's runs cost $2.35, more than the cap: rounds and a pricier model counted, as a
    // caller's own tally missed them.
    machine.write_ledger(&[r#"{"at":"2026-11-04T09:30:00.000Z","client":"claude","cost_class":"metered-personal","cost_usd":1.5,"model":"claude-sonnet-5-5","outcome":"ok","run_id":"first","workflow":"w"}"#.to_string(), r#"{"at":"2026-11-04T09:45:00.000Z","client":"claude","cost_class":"metered-personal","cost_usd":0.85,"model":"claude-opus-5","outcome":"ok","run_id":"second","workflow":"w"}"#.to_string()]);

    let error = run(&machine, &repo_run("")).expect_err("refused");
    assert_eq!(
        (error.code.as_str(), error.message.as_str()),
        ("budget-exceeded", "workflow w has spent $2.35 of its $2.00 budget: no run, retry, climb or repair round of it starts once the cap is reached")
    );
    // Nothing was launched, and the ledger holds only what was there already.
    assert!(machine.ledger_text().contains("\"run_id\":\"second\""), "{}", machine.ledger_text());
    assert_eq!(machine.ledger().len(), 2, "{}", machine.ledger_text());
}

#[test]
fn a_run_that_names_no_budget_is_held_to_none() {
    let mut machine = with_tmp(machine());
    machine.runtime.git = git(Ok(format!("{}/common", machine.sandbox.text())), Ok(()), Ok(()));
    machine.write_ledger(&[r#"{"at":"2026-11-04T09:30:00.000Z","client":"claude","cost_usd":9,"model":"claude-sonnet-5-5","outcome":"ok","run_id":"first","workflow":"w"}"#.to_string()]);
    let result = run(&machine, &repo_run("")).expect("the run finishes");
    assert_eq!(text(&result, "status"), "ok", "{result:?}");
}

#[test]
fn a_run_that_names_a_budget_puts_it_on_the_workflow_it_starts() {
    let mut machine = with_tmp(machine());
    machine.runtime.git = git(Ok(format!("{}/common", machine.sandbox.text())), Ok(()), Ok(()));
    let result = run(&machine, &repo_run(r#","budget_usd":5"#)).expect("the run finishes");
    assert_eq!(text(&result, "status"), "ok", "{result:?}");
    let written = std::fs::read_to_string(crate::state_file::workflows_path(&machine.runtime.env).expect("the workflows path")).expect("the workflows file");
    assert!(written.contains("\"budget_usd\": 5"), "{written}");
    // A later run of the workflow is held to the cap it took, not to one of its own.
    let error = run(&machine, &repo_run(r#","budget_usd":9"#)).expect_err("refused");
    assert_eq!(
        (error.code.as_str(), error.message.as_str()),
        ("invalid-input", "workflow w runs under a budget of $5.00, so $9.00 may not be named: name the same budget or none")
    );
}

/// A read-only Claude input with `extra` members added: the model is `claude-sonnet-5-5`, which the catalogue rates hard.
fn rated_input(extra: &str) -> crate::run::RunInput {
    let raw = format!(r#"{{"workflow":"w","client":"claude","mode":"read-only","model":"claude-sonnet-5-5","prompt":"p","escalate":false{extra}}}"#);
    crate::run::read_run_input(&parse(&raw).expect("JSON")).expect("an input")
}

#[test]
fn a_model_above_the_tasks_rating_is_refused_unless_the_caller_says_why_it_may_run() {
    let machine = machine();
    let runs = RunCommand { runtime: &machine.runtime };
    let routine = r#","rating":{"tier":"routine","reason":"one flag, with its tests"}"#;
    let refused = runs.place(&rated_input(routine), None, false).err().expect("over-tier");
    assert_eq!(refused.code, "over-tier");
    assert_eq!(
        refused.message,
        "claude:claude-sonnet-5-5 is hard, above the task's rating routine: pick a model of that tier, or give over_tier_reason"
    );
    // The reason the caller gives is the one the rating could not see, and it lets the model run.
    assert!(runs.place(&rated_input(&format!(r#"{routine},"over_tier_reason":"the flag is the hard part""#)), None, false).is_ok());
    // A model of the rating's tier, or below it, stands.
    assert!(runs.place(&rated_input(r#","rating":{"tier":"hard","reason":"crosses modules"}"#), None, false).is_ok());
    assert!(runs.place(&rated_input(r#","rating":{"tier":"frontier","reason":"open ended"}"#), None, false).is_ok());
    // A run the gateway builds itself carries no rating, and a chain's own step is the chain's choice.
    assert!(runs.place(&rated_input(""), None, false).is_ok());
    assert!(runs.place(&rated_input(routine), None, true).is_ok());
}

#[test]
fn the_run_and_its_ledger_line_carry_the_rating_and_the_reason_a_model_above_it_was_allowed() {
    let machine = machine();
    let result = run(
        &machine,
        r#"{"workflow":"w","client":"claude","mode":"read-only","model":"claude-haiku-5","prompt":"p","escalate":false,"rating":{"tier":"trivial","reason":"a rename"},"over_tier_reason":"the interface is the patient here"}"#,
    )
    .expect("a run");
    assert_eq!(text(&result, "status"), "ok");
    let rating = result.as_object().and_then(|object| object.get("rating")).map(crate::json::compact).expect("the rating");
    assert_eq!(rating, r#"{"tier":"trivial","reason":"a rename"}"#);
    assert_eq!(text(&result, "over_tier_reason"), "the interface is the patient here");
    let ledger = machine.ledger_text();
    assert!(ledger.contains(r#""rating":{"tier":"trivial","reason":"a rename"}"#), "{ledger}");
    assert!(ledger.contains(r#""over_tier_reason":"the interface is the patient here""#), "{ledger}");
}

#[test]
fn a_run_on_the_command_line_must_carry_the_rating_the_delegate_skills_rating_step_gives() {
    let machine = machine();
    let base = r#""workflow":"w","client":"claude","mode":"read-only","model":"claude-sonnet-5-5","prompt":"p""#;
    let refused = run_command_line(&machine, &format!("{{{base}}}"));
    assert_eq!(refused.exit_code, 1);
    assert!(refused.stdout.contains(r#""code":"rating-required""#), "{}", refused.stdout);
    assert!(refused.stdout.contains("rate the task first (the delegate skill's rating step)"), "{}", refused.stdout);
    // A rating of the wrong type is malformed input, not a missing one.
    let malformed = run_command_line(&machine, &format!(r#"{{{base},"rating":"routine"}}"#));
    assert_eq!(malformed.exit_code, 1);
    assert!(malformed.stdout.contains(r#""code":"invalid-input""#), "{}", malformed.stdout);
    // With the rating, the run it names goes ahead.
    let rated = run_command_line(&machine, &format!(r#"{{{base},"rating":{{"tier":"hard","reason":"crosses modules"}}}}"#));
    assert_eq!(rated.exit_code, 0, "{} {}", rated.stdout, rated.stderr);
}
