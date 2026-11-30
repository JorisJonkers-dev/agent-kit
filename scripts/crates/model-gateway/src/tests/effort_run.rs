//! Tests for the effort of a run through the whole `run` and `batch` paths: it is refused before anything is
//! reserved, started or spent, the image's check is made only for a request that asks for one, the effort is passed
//! to the client as asked and recorded without being presented as what the provider used. Every program is a fake.

use super::effort_image::{machine, FakeSbx};
use super::machine::Machine;
use super::sandbox::{answer, gateway_code, healthy, pi_request, sbx_env, Disk, Fixed, Sbx};
use crate::batch_command::BatchCommand;
use crate::client_run::ClientRun;
use crate::effort_image::record_path;
use crate::error::GatewayError;
use crate::json::{parse, Value};
use crate::run::{RunClient, RunMode};
use crate::run_command::RunCommand;
use crate::run_status::status;

fn run(machine: &Machine, input: &str) -> Result<Value, GatewayError> {
    let _held = super::scenarios::EXEC_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    RunCommand { runtime: &machine.runtime, decision: None }.run(&parse(input).expect("JSON"))
}

fn claude_run(extra: &str) -> String {
    format!(r#"{{"workflow":"w","client":"claude","mode":"read-only","model":"claude-sonnet-5-5","prompt":"p","escalate":false{extra}}}"#)
}

fn field<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    value.as_object().and_then(|object| object.get(key))
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    field(value, key).and_then(Value::as_str).unwrap_or_default()
}

/// A fake machine whose clients are installed, with the shipped test defaults.
fn setup() -> (Machine, FakeSbx) {
    let sbx = FakeSbx::new();
    let machine = machine(&sbx);
    machine.process.install("claude");
    (machine, sbx)
}

/// What the gateway kept of the machine: its state files, which a refusal leaves without a ledger or a run.
fn state_files(machine: &Machine) -> Vec<String> {
    fn walk(dir: &std::path::Path, base: &std::path::Path, out: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, base, out);
            } else {
                out.push(path.strip_prefix(base).expect("under the base").to_string_lossy().into_owned());
            }
        }
    }
    let root = format!("{}/state", machine.sandbox.text());
    let mut out = Vec::new();
    walk(std::path::Path::new(&root), std::path::Path::new(&root), &mut out);
    out.sort();
    out
}

fn assert_nothing_taken(machine: &Machine, sbx: &FakeSbx) {
    assert!(sbx.launched.lock().expect("the launches").is_empty());
    assert!(machine.ledger_text().is_empty(), "{}", machine.ledger_text());
    assert!(machine.reservations().is_empty());
    assert!(state_files(machine).iter().all(|file| !file.contains("runs/") && !file.contains("ledger") && !file.contains("workflows")), "{:?}", state_files(machine));
}

#[test]
fn an_effort_that_can_be_set_is_checked_once_passed_as_asked_and_recorded_as_asked_and_passed_not_as_what_the_provider_used() {
    let (machine, sbx) = setup();
    let result = run(&machine, &claude_run(r#","effort":"low""#)).expect("the run");
    assert_eq!(text(&result, "status"), "ok", "{result:?}");

    // The image was checked before the client was launched, and the launch carries exactly the option.
    let calls = sbx.calls.lock().expect("the calls").clone();
    let create = calls.iter().position(|call| call[0] == "create").expect("a check sandbox");
    let launch = calls.iter().position(|call| call[0] == "<launch>").expect("the run");
    assert!(create < launch, "{calls:?}");
    let args = sbx.launched.lock().expect("the launches")[0].args.clone();
    assert_eq!(args.iter().filter(|word| *word == "--effort").count(), 1);
    assert!(args.windows(2).any(|pair| pair == ["--effort", "low"]), "{args:?}");

    let recorded = field(&result, "effort").expect("the result names the effort");
    assert_eq!((text(recorded, "requested"), text(recorded, "option_passed")), ("low", "--effort low"));
    assert_eq!(recorded.as_object().expect("an object").entries().len(), 2, "nothing says what the provider used");
    let run_dir = std::path::Path::new(text(&result, "output_path")).parent().expect("a run directory").to_string_lossy().into_owned();
    assert!(std::fs::read_to_string(format!("{run_dir}/input.json")).expect("input.json").contains(r#""effort": "low""#));
    assert!(machine.ledger_text().contains(r#""effort":{"option_passed":"--effort low","requested":"low"}"#), "{}", machine.ledger_text());
    let events = std::fs::read_to_string(format!("{run_dir}/events.jsonl")).expect("the event log");
    assert!(events.lines().any(|line| line.contains(r#""type":"effort""#) && line.contains("--effort low")), "{events}");
    let shown = status(&parse(&format!(r#"{{"run":"{}"}}"#, text(&result, "run_id"))).expect("JSON").as_object().cloned().unwrap_or_default(), &machine.runtime).expect("status");
    let effort = field(field(&shown, "run").expect("the run"), "effort").expect("status shows the effort");
    assert_eq!((text(effort, "requested"), text(effort, "option_passed")), ("low", "--effort low"));
    assert!(crate::run_status::status_text(&shown).contains(r#"effort: {"option_passed":"--effort low","requested":"low"}"#));

    // A second run with an effort reads the saved check: nothing is made again.
    run(&machine, &claude_run(r#","effort":"low""#)).expect("the second run");
    assert_eq!(sbx.calls_of("create").len(), 1);
}

#[test]
fn a_run_that_asks_for_no_effort_starts_and_reads_nothing_for_it_and_records_none() {
    let (machine, sbx) = setup();
    let result = run(&machine, &claude_run("")).expect("the run");
    assert_eq!(field(&result, "effort"), None);
    assert!(sbx.calls.lock().expect("the calls").iter().all(|call| call[0] == "<launch>"), "no sbx call, no registry call: {:?}", sbx.calls);
    assert!(!sbx.launched.lock().expect("the launches")[0].args.contains(&"--effort".to_string()));
    assert!(state_files(&machine).iter().all(|file| !file.contains("effort-images") && !file.contains("sbx-images")), "{:?}", state_files(&machine));
    let run_dir = std::path::Path::new(text(&result, "output_path")).parent().expect("a run directory").to_string_lossy().into_owned();
    assert!(!std::fs::read_to_string(format!("{run_dir}/input.json")).expect("input.json").contains("effort"));
    assert!(!machine.ledger_text().contains("\"effort\""));
    assert!(!std::fs::read_to_string(format!("{run_dir}/events.jsonl")).expect("the event log").contains(r#""type":"effort""#));
    let shown = status(&parse(&format!(r#"{{"run":"{}"}}"#, text(&result, "run_id"))).expect("JSON").as_object().cloned().unwrap_or_default(), &machine.runtime).expect("status");
    assert_eq!(field(field(&shown, "run").expect("the run"), "effort"), None);
}

#[test]
fn an_effort_that_cannot_be_set_is_refused_before_anything_is_checked_reserved_or_started() {
    let (machine, sbx) = setup();
    for (extra, why) in [
        (r#","effort":"ultra""#, "is not a level"),
        (r#","effort":"High""#, "is not a level"),
        (r#","effort":"off""#, "is not a level"),
        (r#","model":"claude-opus-5","effort":"low""#, "levels are unknown"),
    ] {
        let input = claude_run(extra);
        let input = if extra.contains("claude-opus-5") { input.replace(r#""model":"claude-sonnet-5-5","#, "") } else { input };
        let error = run(&machine, &input).expect_err("refused");
        assert_eq!(error.code, "effort-refused", "{extra}");
        assert!(error.message.contains(why), "{extra}: {}", error.message);
        assert!(sbx.calls.lock().expect("the calls").is_empty(), "no check was made for {extra}");
        assert_nothing_taken(&machine, &sbx);
    }
}

#[test]
fn antigravity_cannot_run_so_an_effort_on_it_is_refused_and_says_so() {
    let (machine, sbx) = setup();
    let agy = r#"{"workflow":"w","client":"agy","mode":"read-only","model":"gemini-3.8-flash-high","prompt":"p","escalate":false,"effort":"high"}"#;
    // The shipped defaults know the client; the test defaults do not, so the refusal is the client's own.
    let error = run(&machine, agy).expect_err("refused");
    assert!(error.code == "unknown-model" || error.code == "effort-refused", "{}: {}", error.code, error.message);
    assert_nothing_taken(&machine, &sbx);
}

#[test]
fn an_image_check_that_found_no_option_or_could_not_be_made_refuses_the_run_before_it_reserves_anything() {
    let (machine, sbx) = setup();
    *sbx.help.lock().expect("the help") = "Usage: claude [options]\nOptions:\n  --model <m>  The model\n".to_string();
    let error = run(&machine, &claude_run(r#","effort":"low""#)).expect_err("refused");
    assert_eq!(error.code, "effort-refused");
    assert!(error.message.contains("has no entry for --effort in its --help"), "{}", error.message);
    assert_nothing_taken(&machine, &sbx);
    assert!(sbx.calls_of("rm").len() == 1, "the check sandbox was removed");

    let (machine, sbx) = setup();
    sbx.failing.lock().expect("the list").push("create".to_string());
    let error = run(&machine, &claude_run(r#","effort":"low""#)).expect_err("refused");
    assert!(error.message.contains("its image could not be checked"), "{}", error.message);
    assert_nothing_taken(&machine, &sbx);
    assert!(!state_files(&machine).iter().any(|file| file.contains("effort-images")), "nothing saved for a check that did not run");
}

#[test]
fn every_check_that_needs_no_program_comes_first_so_an_effort_never_relaxes_the_policy_or_the_free_only_rule() {
    let (machine, sbx) = setup();
    let error = run(&machine, &claude_run(r#","effort":"low","free_only":true"#)).expect_err("refused");
    assert_eq!(error.code, "free-only-refused", "{}", error.message);
    assert!(sbx.calls.lock().expect("the calls").is_empty(), "the image was not checked for a request already refused");
    let error = run(&machine, &claude_run(r#","effort":"low","carries":{"code":true,"history":true},"model":"x""#).replace(r#""model":"claude-sonnet-5-5","#, "")).expect_err("refused");
    assert_ne!(error.code, "effort-refused", "{}", error.message);
    assert!(sbx.calls.lock().expect("the calls").is_empty());
}

fn batch(machine: &Machine, input: &str) -> Result<Value, GatewayError> {
    let _held = super::scenarios::EXEC_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let runs = RunCommand { runtime: &machine.runtime, decision: None };
    BatchCommand { runtime: &machine.runtime, runs: &runs, progress: &|_| {} }.run(&parse(input).expect("JSON"))
}

fn delegation(id: &str, model: &str, effort: &str) -> String {
    format!(r#"{{"id":"{id}","client":"claude","model":"{model}","mode":"read-only","prompt":"TASK-{id}","escalate":false{effort}}}"#)
}

#[test]
fn a_batch_checks_every_delegations_effort_and_every_image_once_before_any_of_them_starts() {
    let (machine, sbx) = setup();
    let plan = format!(r#"{{"workflow":"w","delegations":[{},{},{}]}}"#, delegation("a", "claude-sonnet-5-5", r#","effort":"low""#), delegation("b", "claude-haiku-5-5", r#","effort":"low""#), delegation("c", "claude-sonnet-5-5", ""));
    let result = batch(&machine, &plan).expect("the batch");
    assert_eq!(text(&result, "status"), "ok", "{result:?}");
    let calls = sbx.calls.lock().expect("the calls").clone();
    assert_eq!(sbx.calls_of("create").len(), 1, "one check for the one client and digest");
    let last_create = calls.iter().rposition(|call| call[0] == "create").expect("a check");
    let first_launch = calls.iter().position(|call| call[0] == "<launch>").expect("a launch");
    assert!(last_create < first_launch, "the plan's checks all come before the first start");
    let launches = sbx.launched.lock().expect("the launches");
    assert_eq!(launches.len(), 3);
    assert_eq!(launches.iter().filter(|launch| launch.args.contains(&"--effort".to_string())).count(), 2, "the delegation with no effort has none");
}

#[test]
fn a_batch_with_one_effort_that_cannot_be_set_or_checked_is_refused_whole_and_starts_nothing() {
    let (machine, sbx) = setup();
    let plan = format!(r#"{{"workflow":"w","delegations":[{},{}]}}"#, delegation("a", "claude-sonnet-5-5", r#","effort":"low""#), delegation("b", "claude-sonnet-5-5", r#","effort":"ultra""#));
    let error = batch(&machine, &plan).expect_err("refused");
    assert_eq!(error.code, "plan-refused");
    let problems: Vec<String> = error.problems.iter().map(|problem| format!("{}:{}", problem.id, problem.code)).collect();
    assert_eq!(problems, ["b:effort-refused"]);
    assert_nothing_taken(&machine, &sbx);

    let (machine, sbx) = setup();
    sbx.failing.lock().expect("the list").push("create".to_string());
    let plan = format!(r#"{{"workflow":"w","delegations":[{}]}}"#, delegation("a", "claude-sonnet-5-5", r#","effort":"low""#));
    let error = batch(&machine, &plan).expect_err("refused");
    assert_eq!((error.code.as_str(), error.problems[0].code.as_str()), ("plan-refused", "effort-refused"));
    assert_nothing_taken(&machine, &sbx);
}

fn cli(machine: &Machine, args: &[&str]) -> crate::cli::CliResult {
    let _held = super::scenarios::EXEC_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    crate::cli::run_cli(&args.iter().map(|word| word.to_string()).collect::<Vec<_>>(), &machine.runtime)
}

#[test]
fn a_run_by_profile_and_harness_keeps_the_model_the_gateway_picks_and_refuses_clearly_when_it_does_not_accept_the_effort() {
    let (mut machine, sbx) = setup();
    machine.runtime.defaults = crate::SHIPPED_DEFAULTS.to_string();
    let body = |effort: &str| format!(r#"{{"workflow":"w","mode":"read-only","prompt":"p","escalate":false,"effort":"{effort}"}}"#);
    let accepted = cli(&machine, &["run", "--profile", "implement", "--harness", "claude", "--json", &body("low")]);
    assert_eq!(accepted.exit_code, 0, "{} {}", accepted.stdout, accepted.stderr);
    let result = parse(&accepted.stdout).expect("JSON");
    assert_eq!((text(&result, "model"), text(field(&result, "effort").expect("recorded"), "option_passed")), ("claude-sonnet-5-5", "--effort low"));
    let refused = cli(&machine, &["run", "--profile", "implement", "--harness", "claude", "--json", &body("ultra")]);
    assert_eq!(refused.exit_code, 1);
    assert!(refused.stdout.contains("effort-refused") && refused.stdout.contains("claude:claude-sonnet-5-5") && refused.stdout.contains("is not a level"), "{}", refused.stdout);
    assert_eq!(sbx.launched.lock().expect("the launches").len(), 1);
}

#[test]
fn the_usage_text_describes_the_effort_field_and_how_to_list_the_levels() {
    let (machine, _) = setup();
    let help = cli(&machine, &["--help"]);
    for want in ["\"effort\"", "\"settable_now\"", "\"effort_notice\"", "\"effort-refused\"", "\"option_passed\"", "\"can_set_now\""] {
        assert!(help.stdout.contains(want) || help.stderr.contains(want), "{want}");
    }
}

// ---------------------------------------------------------------------------------------------------------------
// The launch: the digest that runs is the digest that was checked

const PI_DIGEST: &str = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn pi_disk() -> Disk {
    let disk = Disk::default();
    disk.files.lock().expect("files").insert("/home/me/.pi/agent/models.json".to_string(), r#"{"providers":{"litellm-vibe":{"api":"openai-completions","apiKey":"literal-key","baseUrl":"http://localhost:4000/v1","models":[{"id":"glm-5.3"}]}}}"#.to_string());
    disk
}

/// A saved check of `client` at `digest`, as the gateway writes one.
fn saved(disk: &Disk, client: &str, digest: &str, found: bool) {
    let env = sbx_env();
    let path = record_path(&env, client, digest).expect("a path");
    let body = format!(r#"{{"checked_at":1,"checker":2,"client":"{client}","digest":"{digest}","format":1,"found":{found},"option":"--effort","version":"2.1.332","words":[]}}"#);
    disk.files.lock().expect("files").insert(path, body);
}

/// A Claude launch that asks for `effort`, on the image the Docker Hub listing resolves to (`PI_DIGEST`'s digest).
fn with_effort() -> crate::client_run::ClientRunRequest {
    let mut request = pi_request(RunClient::Claude, Some(RunMode::ReadOnly));
    request.binary = "claude".to_string();
    request.launch.model = "claude-sonnet-5-5".to_string();
    request.launch.provider = None;
    request.launch.effort = Some("low".to_string());
    request
}

#[test]
fn an_effort_goes_only_to_the_image_digest_that_was_checked_and_nothing_is_made_for_any_other() {
    // A synthetic login token in the environment is Claude Code's credential here; the keychain has none to give.
    let mut env = sbx_env();
    env.insert("CLAUDE_CODE_OAUTH_TOKEN".to_string(), "synthetic-token-for-the-test".to_string());
    // The image a refresh picked is the checked one: the client is given the option.
    let disk = pi_disk();
    saved(&disk, "claude", PI_DIGEST, true);
    let sbx = Sbx::new(healthy);
    let launched = ClientRun { process: &sbx, files: &disk, clock: &Fixed, env: &env }.launch(&with_effort());
    let calls = sbx.calls();
    let exec = calls.iter().find(|call| call.starts_with("sbx exec ")).unwrap_or_else(|| panic!("the client ran: {calls:?} {:?}", launched.err()));
    assert!(exec.contains(" claude ") && exec.contains(" --effort low"), "{exec}");

    // A digest nobody checked, a check that found no option, and no check at all are refused before sbx makes anything.
    for (digest, found) in [("sha256:fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210", true), (PI_DIGEST, false)] {
        let disk = pi_disk();
        saved(&disk, "claude", digest, found);
        let sbx = Sbx::new(healthy);
        let (code, message) = gateway_code(ClientRun { process: &sbx, files: &disk, clock: &Fixed, env: &env }.launch(&with_effort()).expect_err("refused"));
        assert_eq!(code, "effort-refused");
        assert!(message.contains("effort low is refused for claude:claude-sonnet-5-5"), "{message}");
        assert!(sbx.calls().iter().all(|call| !call.starts_with("sbx create ") && !call.starts_with("sbx exec ")), "{:?}", sbx.calls());
    }
    let disk = pi_disk();
    let sbx = Sbx::new(healthy);
    let (code, message) = gateway_code(ClientRun { process: &sbx, files: &disk, clock: &Fixed, env: &env }.launch(&with_effort()).expect_err("refused"));
    assert_eq!(code, "effort-refused");
    assert!(message.contains("is not the one that was checked"), "{message}");
    assert!(sbx.calls().iter().all(|call| !call.starts_with("sbx create ")));

    // A launch that asks for no effort reads no check at all.
    let disk = pi_disk();
    let sbx = Sbx::new(healthy);
    ClientRun { process: &sbx, files: &disk, clock: &Fixed, env: &env }.launch(&pi_request(RunClient::Pi, Some(RunMode::ReadOnly))).expect("a run");
    let _ = answer("", "", 0);
}

// ---------------------------------------------------------------------------------------------------------------
// The sandbox backend decides first

fn backend(machine: &mut Machine, name: &str) {
    machine.runtime.env.insert("AGENT_KIT_SANDBOX".to_string(), name.to_string());
}

#[test]
fn a_dry_run_starts_nothing_reads_only_files_writes_nothing_and_takes_an_effort_only_from_a_saved_pass() {
    let (mut machine, sbx) = setup();
    backend(&mut machine, "sbx-dry-run");
    let before = state_files(&machine);
    // No image recorded and no saved result: refused clearly, with no process call (not even the registry) and no write.
    let error = run(&machine, &claude_run(r#","effort":"low""#)).expect_err("refused");
    assert_eq!(error.code, "effort-refused");
    assert!(error.message.contains("a dry run makes no check and no image is recorded yet"), "{}", error.message);
    assert!(sbx.calls.lock().expect("the calls").is_empty());
    assert_eq!(state_files(&machine), before);
    assert_nothing_taken(&machine, &sbx);

    // A real check made earlier (the sbx backend) is read by the dry run, which then starts and writes nothing.
    backend(&mut machine, "sbx");
    crate::effort_image::ensure_checked(&machine.runtime, "claude", "claude-sonnet-5-5", "low").expect("checked");
    sbx.calls.lock().expect("the calls").clear();
    backend(&mut machine, "sbx-dry-run");
    let written = state_files(&machine);
    crate::effort_image::ensure_checked(&machine.runtime, "claude", "claude-sonnet-5-5", "low").expect("a saved pass is enough");
    let other = crate::effort_image::ensure_checked(&machine.runtime, "claude", "claude-sonnet-5-5", "max");
    assert!(other.is_ok(), "the word is judged by the saved entry, the level by the static checks that ran before");
    assert!(sbx.calls.lock().expect("the calls").is_empty() && state_files(&machine) == written);

    // The saved result goes: the recorded digest has none, and the dry run still makes none.
    let digest = crate::sbx_images::read_records(machine.runtime.files.as_ref(), &crate::sbx_images::records_path(&machine.runtime.env).expect("a path")).expect("records")["claude"].digest.clone();
    std::fs::remove_file(format!("{}/state/agent-kit/model-gateway/effort-images/claude-{}.json", machine.sandbox.text(), digest.trim_start_matches("sha256:"))).expect("remove the record");
    let error = crate::effort_image::ensure_checked(&machine.runtime, "claude", "claude-sonnet-5-5", "low").expect_err("refused");
    assert!(error.message.contains("a dry run makes no check, and the recorded image") && error.message.contains(&digest), "{}", error.message);
    assert!(sbx.calls.lock().expect("the calls").is_empty());

    // A run without an effort is not touched by any of this: no check, no call, no record read.
    let plain = run(&machine, &claude_run("")).expect("a dry run ends the launch with its plan as the failure");
    assert_eq!((text(&plain, "reason"), field(&plain, "effort")), ("launch-failed", None));
    assert!(text(&plain, "stderr_tail").contains("\"template\":\"docker.io/sbx/claude-image\""), "the plan names the image without a digest: it never asks the registry");
    assert!(sbx.calls.lock().expect("the calls").is_empty());
}

#[test]
fn an_invalid_backend_is_refused_with_its_own_error_before_anything_is_asked_of_anything() {
    let (mut machine, sbx) = setup();
    backend(&mut machine, "confine");
    let before = state_files(&machine);
    let error = run(&machine, &claude_run(r#","effort":"low""#)).expect_err("refused");
    assert_eq!(error.code, "sandbox-unknown", "{}", error.message);
    assert!(sbx.calls.lock().expect("the calls").is_empty(), "no registry call, no sbx call");
    assert_eq!(state_files(&machine), before);
    assert_nothing_taken(&machine, &sbx);
    backend(&mut machine, "bogus");
    assert_eq!(crate::effort_image::ensure_checked(&machine.runtime, "claude", "claude-sonnet-5-5", "low").expect_err("refused").code, "sandbox-unknown");
}

#[test]
fn a_release_that_fails_never_hides_the_refusal_it_follows() {
    let refusal = GatewayError::new("effort-refused", "effort low is refused");
    assert_eq!(crate::run_command::with_release_note(refusal.clone(), Ok(())), refusal);
    let both = crate::run_command::with_release_note(refusal, Err(GatewayError::new("unexpected", "ledger locked")));
    assert_eq!((both.code.as_str(), both.message.as_str()), ("effort-refused", "effort low is refused; the reservation it held was not released: ledger locked"));
}

// ---------------------------------------------------------------------------------------------------------------
// Every level of every declared model, as far as the image's own help lists it

fn claude_55_machine(sbx: &FakeSbx) -> Machine {
    let machine = super::effort_image::machine_for(sbx, &super::machine::DEFAULTS.replace("claude-opus-5\"", "claude-opus-5-5\"").replace("claude-haiku-5\"", "claude-haiku-5-5\""));
    machine.process.install("claude");
    machine
}

#[test]
fn all_five_levels_run_on_all_three_models_and_each_is_passed_to_claude_exactly_as_asked() {
    let sbx = FakeSbx::new();
    let machine = claude_55_machine(&sbx);
    let mut asked = 0;
    for model in ["claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-5-5"] {
        for level in ["low", "medium", "high", "xhigh", "max"] {
            let input = claude_run(&format!(r#","effort":"{level}""#)).replace("claude-sonnet-5-5", model);
            let result = run(&machine, &input).unwrap_or_else(|error| panic!("{model} {level}: {error:?}"));
            assert_eq!(text(&result, "status"), "ok", "{model} {level}");
            let recorded = field(&result, "effort").expect("recorded");
            assert_eq!((text(recorded, "requested"), text(recorded, "option_passed")), (level, format!("--effort {level}").as_str()), "{model} {level}");
            asked += 1;
            let args = sbx.launched.lock().expect("the launches").last().expect("a launch").args.clone();
            assert_eq!(args.iter().filter(|word| *word == "--effort").count(), 1, "{model} {level}");
            assert!(args.windows(2).any(|pair| pair == ["--effort", level]), "{model} {level}: {args:?}");
        }
    }
    assert_eq!((asked, sbx.launched.lock().expect("the launches").len()), (15, 15));
    assert_eq!(sbx.calls_of("create").len(), 1, "one check serves every model and level of that digest");
}

#[test]
fn a_level_the_images_own_help_does_not_list_is_refused_before_anything_starts_whatever_the_model_declares() {
    let sbx = FakeSbx::new();
    *sbx.help.lock().expect("the help") = "Usage: claude [options]\n  --effort <level>  Level (low, medium, high)\n".to_string();
    let machine = claude_55_machine(&sbx);
    for level in ["xhigh", "max"] {
        let error = run(&machine, &claude_run(&format!(r#","effort":"{level}""#))).expect_err("refused");
        assert_eq!(error.code, "effort-refused");
        assert!(error.message.contains(&format!("lists low, medium, high for --effort, not {level}")), "{}", error.message);
        assert_nothing_taken(&machine, &sbx);
    }
    assert_eq!(text(&run(&machine, &claude_run(r#","effort":"high""#)).expect("a listed level runs"), "status"), "ok");
}

#[test]
fn a_dry_run_refuses_a_word_the_saved_check_does_not_list_and_an_image_that_is_not_pinned_is_refused() {
    let sbx = FakeSbx::new();
    *sbx.help.lock().expect("the help") = "Usage: claude [options]\n  --effort <level>  Level (medium, high)\n".to_string();
    let mut machine = machine(&sbx);
    machine.process.install("claude");
    backend(&mut machine, "sbx");
    crate::effort_image::ensure_checked(&machine.runtime, "claude", "claude-sonnet-5-5", "high").expect("checked and saved");
    backend(&mut machine, "sbx-dry-run");
    let error = crate::effort_image::ensure_checked(&machine.runtime, "claude", "claude-sonnet-5-5", "low").expect_err("not listed");
    assert!(error.message.contains("lists medium, high for --effort, not low"), "{}", error.message);

    // A record whose digest is not a sha256 one names an image that cannot be told apart from another.
    backend(&mut machine, "sbx");
    let path = crate::sbx_images::records_path(&machine.runtime.env).expect("a path");
    let records = std::fs::read_to_string(&path).expect("the records");
    std::fs::write(&path, records.replace("sha256:", "md5:")).expect("rewrite");
    let error = crate::effort_image::ensure_checked(&machine.runtime, "claude", "claude-sonnet-5-5", "high").expect_err("not pinned");
    assert!(error.message.contains("is not pinned by digest"), "{}", error.message);
}
