//! Tests for the reasoning effort of a run: the levels each client model is known to accept and the ones the gateway
//! can set, every refusal that needs no program, the arguments each client is given, and what a request without an
//! effort does not change.

use super::effort_image::{machine, machine_for, FakeSbx, DIGEST};
use super::machine::{Machine, DEFAULTS};
use crate::config::ModelSource;
use crate::effort::{annotate, basis_text, in_image, knowledge_json, levels_of, named_by_id, of_models, option_args, option_text, refusal, require, static_refusal, summary, Knowledge, Requested, ORG_LIMIT_NOTICE, REFUSED};
use crate::json::{parse, Value};
use crate::launchers::{launcher, LaunchExtras, LaunchPaths, LaunchRequest, CLAUDE_EFFORT_ENV};
use crate::extras::SandboxProfile;
use crate::run::{read_run_input, RunClient, RunInput, RunMode};
use std::collections::BTreeMap;

fn strings(words: &[&str]) -> Vec<String> {
    words.iter().map(|word| (*word).to_string()).collect()
}

fn unknown_reason(knowledge: Knowledge) -> String {
    match knowledge {
        Knowledge::Unknown { reason } => reason,
        other => panic!("not unknown: {other:?}"),
    }
}

#[test]
fn the_declared_claude_models_know_all_five_levels_and_the_source_names_the_version_and_the_organization_limit_once() {
    for model in ["claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-5-5"] {
        let Knowledge::Known(levels) = levels_of("claude", model) else { panic!("{model}") };
        assert_eq!(levels.accepted, strings(&["low", "medium", "high", "xhigh", "max"]), "{model}");
        assert_eq!((levels.default.as_deref(), levels.source, levels.basis), (Some("medium"), ModelSource::Declared, "claude-model-config"), "{model}");
        for level in ["low", "medium", "high", "xhigh", "max"] {
            assert_eq!(static_refusal("claude", model, level), None, "{model} {level}");
        }
    }
    let text = basis_text("claude-model-config");
    assert!(text.contains("code.claude.com/docs/en/model-config") && text.contains("2.1.280") && text.contains("2.1.293") && text.contains("2.1.332") && text.contains("image's own --help"), "{text}");
    assert!(ORG_LIMIT_NOTICE.contains("Enterprise per-role limit") && ORG_LIMIT_NOTICE.contains("maxEffortLevel") && ORG_LIMIT_NOTICE.contains("cannot see that limit") && ORG_LIMIT_NOTICE.contains("never what the provider used"));
    assert_eq!(basis_text("nothing"), "");
    assert!(unknown_reason(levels_of("claude", "claude-opus-5")).contains("claude-opus-5-5"));
}

#[test]
fn vibe_and_opencode_levels_are_unknown_because_nothing_verified_says_a_model_behind_the_proxy_takes_them() {
    assert!(unknown_reason(levels_of("vibe", "glm-5-3")).contains("`off` is not shown to switch reasoning off"));
    assert!(unknown_reason(levels_of("opencode", "litellm-vibe/glm-5.3")).contains("variant"));
    assert!(unknown_reason(levels_of("mystery", "m")).contains("mystery"));
    // No level is listed anywhere: not `off`, and not a model's own list.
    for (client, model) in [("vibe", "m"), ("opencode", "a/b")] {
        assert!(matches!(levels_of(client, model), Knowledge::Unknown { .. }), "{client}");
    }
}

#[test]
fn codex_takes_the_levels_its_launch_has_always_passed_through_its_configuration_override() {
    for model in ["gpt-5.5", "gpt-6.2-sol", "gpt-6-luna"] {
        let Knowledge::Known(levels) = levels_of("codex", model) else { panic!("{model}") };
        assert_eq!(levels.accepted, strings(&["low", "medium", "high"]), "{model}");
        assert_eq!((levels.default.as_deref(), levels.source, levels.basis), (Some("medium"), ModelSource::Declared, "codex-config"), "{model}");
        for level in ["low", "medium", "high"] {
            assert_eq!(static_refusal("codex", model, level), None, "{model} {level}");
        }
    }
    let refused = static_refusal("codex", "gpt-6.2-sol", "xhigh").expect("not a level");
    assert!(refused.contains("is not a level codex:gpt-6.2-sol accepts; it accepts: low, medium, high (source: declared)"), "{refused}");
    let text = basis_text("codex-config");
    assert!(text.contains("model_reasoning_effort") && text.contains("-c model_reasoning_effort=<level>") && text.contains("image's own --help must name -c"), "{text}");
}

#[test]
fn hermes_and_antigravity_take_no_effort_and_antigravity_says_it_cannot_run_at_all() {
    for (client, why) in [("hermes", "no effort option"), ("agy", "cannot run through the gateway")] {
        match levels_of(client, "any") {
            Knowledge::Unsupported { reason } => assert!(reason.contains(why), "{client}: {reason}"),
            other => panic!("{client}: {other:?}"),
        }
    }
}

#[test]
fn a_models_id_that_names_an_effort_contradicting_the_request_is_refused_first_and_says_so() {
    assert_eq!(named_by_id("agy", "gemini-3.8-flash-high"), Some("high"));
    assert_eq!(named_by_id("codex", "gpt-5.5-low"), Some("low"));
    assert_eq!(named_by_id("agy", "gemini-3.8-flash"), None);
    assert_eq!(named_by_id("claude", "gemini-3.8-flash-high"), None);
    let message = static_refusal("agy", "gemini-3.8-flash-high", "low").expect("a refusal");
    assert!(message.starts_with("effort low contradicts the effort the model id names (high): drop effort or name another model"), "{message}");
    // The one the id names is not contradicted, and is then refused for what the client is.
    assert!(static_refusal("agy", "gemini-3.8-flash-high", "high").expect("a refusal").contains("cannot run through the gateway"));
}

#[test]
fn an_effort_is_refused_for_every_reason_that_needs_no_program_and_the_error_names_the_levels() {
    let unknown = static_refusal("claude", "claude-opus-5", "low").expect("unknown");
    assert!(unknown.starts_with("effort low is refused for claude:claude-opus-5: its effort levels are unknown (") && unknown.contains("nothing is rounded, mapped or dropped"), "{unknown}");
    assert!(static_refusal("codex", "gpt-5.5-low", "high").expect("codex").starts_with("effort high contradicts the effort the model id names (low)"));
    assert!(static_refusal("hermes", "m", "low").expect("hermes").contains("until a supported way is shown"));
    for refused in ["ultra", "High", "", " low", "off", "none"] {
        let message = static_refusal("claude", "claude-sonnet-5-5", refused).unwrap_or_else(|| panic!("{refused:?} accepted"));
        assert!(message.contains("it accepts: low, medium, high, xhigh, max (source: declared)") && message.contains("nothing is rounded or mapped"), "{message}");
    }
}

fn input(extra: &str) -> RunInput {
    let text = format!(r#"{{"client":"claude","mode":"read-only","model":"claude-sonnet-5-5","prompt":"p","workflow":"w"{extra}}}"#);
    read_run_input(&parse(&text).expect("JSON")).expect("a run input")
}

#[test]
fn a_request_without_an_effort_serialises_the_bytes_it_did_before_and_one_with_it_writes_it_after_the_rest() {
    let plain = input(r#","escalate":false,"client_pinned":true"#);
    assert_eq!(plain.effort, None);
    let without = crate::json::compact(&crate::run::input_json(&plain));
    assert!(!without.contains("effort"), "{without}");
    assert!(without.ends_with(r#""escalate":false,"client_pinned":true}"#), "{without}");
    let asked = input(r#","escalate":false,"client_pinned":true,"effort":"low""#);
    assert_eq!(asked.effort.as_deref(), Some("low"));
    assert_eq!(crate::json::compact(&crate::run::input_json(&asked)), without.replace('}', r#","effort":"low"}"#));
}

#[test]
fn an_effort_must_be_a_non_empty_string() {
    for bad in ["\"\"", "3", "true", "null"] {
        let text = format!(r#"{{"client":"claude","mode":"read-only","model":"m","prompt":"p","workflow":"w","effort":{bad}}}"#);
        let error = read_run_input(&parse(&text).expect("JSON")).expect_err("refused");
        assert_eq!((error.code.as_str(), error.message.as_str()), ("invalid-input", "effort must be a non-empty string"), "{bad}");
    }
}

#[test]
fn require_passes_a_run_that_asks_for_no_effort_and_refuses_one_with_the_effort_refused_code() {
    assert_eq!(require(&input("")), Ok(()));
    assert_eq!(require(&input(r#","effort":"low""#)), Ok(()));
    assert_eq!(require(&input(r#","effort":"max""#)), Ok(()));
    let error = require(&input(r#","effort":"ultra""#)).expect_err("not a level");
    assert_eq!((error.code.as_str(), error.message.contains("is not a level")), (REFUSED, true));
}

#[test]
fn the_option_passed_is_claudes_and_codexs_and_every_other_client_gets_none() {
    assert_eq!(option_args("claude", "xhigh"), strings(&["--effort", "xhigh"]));
    assert_eq!(option_args("claude-personal", "low"), strings(&["--effort", "low"]));
    assert_eq!(option_args("codex", "high"), strings(&["-c", "model_reasoning_effort=\"high\""]));
    for client in ["agy", "vibe", "opencode", "hermes", "mystery"] {
        assert!(option_args(client, "high").is_empty(), "{client}");
    }
    assert_eq!(option_text("claude", "max"), "--effort max");
    assert_eq!(option_text("codex", "low"), "-c model_reasoning_effort=\"low\"");
    assert_eq!(Requested::of("codex", "medium").to_json(), parse(r#"{"option_passed":"-c model_reasoning_effort=\"medium\"","requested":"medium"}"#).expect("JSON"));
    assert_eq!(Requested::of("claude", "low").to_json(), parse(r#"{"option_passed":"--effort low","requested":"low"}"#).expect("JSON"));
    for client in ["claude", "vibe", "codex", "hermes", "opencode"] {
        assert!(in_image(client), "{client}");
    }
    assert!(!in_image("agy"));
}

fn request(model: &str, mode: Option<RunMode>, effort: Option<&str>) -> LaunchRequest {
    LaunchRequest { model: model.to_string(), time_limit_s: 900.0, max_price_usd: None, mode, provider: Some("litellm-vibe".to_string()), effort: effort.map(str::to_string) }
}

fn paths() -> LaunchPaths {
    LaunchPaths { export_dir: "/run/export".to_string(), prompt_path: "/run/prompt.md".to_string(), work_dir: "/run/work".to_string(), ..LaunchPaths::default() }
}

fn args_of(client: RunClient, request: &LaunchRequest, extras: Option<&LaunchExtras>) -> Vec<String> {
    (launcher(client).command)("bin", request, &paths(), "read this", extras).args
}

const LEVELS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

#[test]
fn claude_is_given_each_of_the_five_levels_on_each_of_the_three_models_and_nothing_else_of_its_launch_changes() {
    for model in ["claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-5-5"] {
        for mode in [Some(RunMode::ReadOnly), Some(RunMode::Write)] {
            let without = args_of(RunClient::Claude, &request(model, mode, None), None);
            for level in LEVELS {
                let with = args_of(RunClient::Claude, &request(model, mode, Some(level)), None);
                let at = with.iter().position(|word| word == "--effort").expect("the option is passed");
                assert_eq!(with[at..at + 2], strings(&["--effort", level]), "{model} {level}");
                let mut removed = with.clone();
                removed.drain(at..at + 2);
                assert_eq!(removed, without, "{model} {level}: an effort changes only its own option");
                assert!(with.iter().filter(|word| *word == "--effort").count() == 1);
            }
        }
    }
}

#[test]
fn every_other_launcher_is_the_same_with_or_without_an_effort_because_no_other_clients_levels_are_known() {
    let sandbox = LaunchExtras { sandbox: Some(SandboxProfile::ReadOnly), ..LaunchExtras::default() };
    for (client, model) in [(RunClient::Vibe, "glm-5-3"), (RunClient::Agy, "gemini-3.8-flash-high"), (RunClient::Opencode, "litellm-vibe/glm-5.3"), (RunClient::Hermes, "m"), (RunClient::Codex, "gpt-5.5")] {
        for mode in [None, Some(RunMode::ReadOnly), Some(RunMode::Write)] {
            for extras in [None, Some(&sandbox)] {
                assert_eq!(args_of(client, &request(model, mode, Some("high")), extras), args_of(client, &request(model, mode, None), extras), "{}", client.as_str());
            }
        }
    }
}

fn claude_env(effort: Option<&str>, caller: &[(&str, &str)], home: &[(&str, &str)]) -> BTreeMap<String, String> {
    let mut extras = LaunchExtras { env: caller.iter().map(|(name, value)| (name.to_string(), value.to_string())).collect(), ..LaunchExtras::default() };
    extras.home = Some(crate::run_home::RunHome { dir: "/home".into(), env: home.iter().map(|(name, value)| (name.to_string(), value.to_string())).collect(), reads: Vec::new(), writes: Vec::new(), login: None, ports: Vec::new(), loopback: false });
    (launcher(RunClient::Claude).command)("claude", &request("claude-sonnet-5-5", None, effort), &paths(), "p", Some(&extras)).env
}

#[test]
fn nothing_that_overrides_claudes_effort_reaches_a_run_that_sets_one_from_the_caller_or_the_run_home() {
    assert_eq!(CLAUDE_EFFORT_ENV, ["CLAUDE_CODE_EFFORT_LEVEL", "CLAUDE_CODE_EXTRA_BODY"]);
    let caller = [("CLAUDE_CODE_EFFORT_LEVEL", "max"), ("CLAUDE_CODE_EXTRA_BODY", r#"{"output_config":{"effort":"max"}}"#), ("KEPT", "1")];
    let home = [("CLAUDE_CODE_EFFORT_LEVEL", "xhigh"), ("HOME_KEPT", "1")];
    let with = claude_env(Some("low"), &caller, &home);
    for variable in CLAUDE_EFFORT_ENV {
        assert!(!with.contains_key(variable), "{variable}");
    }
    assert_eq!((with.get("KEPT").map(String::as_str), with.get("HOME_KEPT").map(String::as_str)), (Some("1"), Some("1")));
    // A request without an effort is not changed in any way: the variables stay as they were given.
    let without = claude_env(None, &caller, &home);
    assert_eq!(without.get("CLAUDE_CODE_EFFORT_LEVEL").map(String::as_str), Some("xhigh"), "the run home's value won, as before");
    assert!(without.contains_key("CLAUDE_CODE_EXTRA_BODY"));
}

// ---------------------------------------------------------------------------------------------------------------
// What `models` and `catalog` say

fn effort_of(value: &Value) -> &crate::json::Object {
    value.as_object().expect("an object")
}

#[test]
fn models_separate_the_levels_known_from_those_that_can_be_set_now_and_say_why_not() {
    let sbx = FakeSbx::new();
    let machine = machine(&sbx);
    let known = knowledge_json(&machine.runtime, "claude", "claude-sonnet-5-5", &levels_of("claude", "claude-sonnet-5-5"));
    let object = effort_of(&known);
    assert_eq!(object.get("levels"), parse(r#"["low","medium","high","xhigh","max"]"#).ok().as_ref());
    assert_eq!(object.get("settable_now"), parse("[]").ok().as_ref());
    assert_eq!(object.get("can_set_now"), Some(&Value::Bool(false)));
    assert_eq!((object.get("default").and_then(Value::as_str), object.get("source").and_then(Value::as_str), object.get("basis").and_then(Value::as_str)), (Some("medium"), Some("declared"), Some("claude-model-config")));
    assert_eq!(object.get("option").and_then(Value::as_str), Some("--effort <level>"));
    assert_eq!(object.get("image_check").and_then(Value::as_str), Some("not checked"));
    assert!(object.get("why_not").and_then(Value::as_str).is_some_and(|why| why.contains("no image of its client is recorded")));
    assert!(object.get("image_version").is_none() && object.get("settable").is_none() && object.get("unsettable").is_none());
    assert!(object.get("basis").and_then(Value::as_str).is_some_and(|basis| basis.len() < 30), "the long source note is not repeated per model");

    // After the image is recorded and checked, every level its own help lists is settable now, with the version found.
    crate::effort_image::ensure_checked(&machine.runtime, "claude", "claude-sonnet-5-5", "low").expect("passes");
    let ready = knowledge_json(&machine.runtime, "claude", "claude-sonnet-5-5", &levels_of("claude", "claude-sonnet-5-5"));
    let ready = effort_of(&ready);
    assert_eq!(ready.get("settable_now"), parse(r#"["low","medium","high","xhigh","max"]"#).ok().as_ref());
    assert_eq!((ready.get("can_set_now"), ready.get("image_check").and_then(Value::as_str), ready.get("image_version").and_then(Value::as_str)), (Some(&Value::Bool(true)), Some("passed"), Some("2.1.332")));
    assert!(ready.get("why_not").is_none());
}

#[test]
fn a_level_the_images_help_does_not_list_is_known_but_not_settable_now() {
    let sbx = FakeSbx::new();
    *sbx.help.lock().expect("the help") = "Usage: claude [options]\n  --effort <level>  Level (low, medium, high)\n".to_string();
    let machine = machine(&sbx);
    crate::effort_image::ensure_checked(&machine.runtime, "claude", "claude-sonnet-5-5", "low").expect("passes");
    let shown = knowledge_json(&machine.runtime, "claude", "claude-sonnet-5-5", &levels_of("claude", "claude-sonnet-5-5"));
    let shown = effort_of(&shown);
    assert_eq!(shown.get("levels"), parse(r#"["low","medium","high","xhigh","max"]"#).ok().as_ref());
    assert_eq!(shown.get("settable_now"), parse(r#"["low","medium","high"]"#).ok().as_ref());
    assert_eq!(shown.get("can_set_now"), Some(&Value::Bool(true)));
    // A help that lists none of the known levels leaves nothing to set now, and says so.
    let none = FakeSbx::new();
    *none.help.lock().expect("the help") = "Usage: claude [options]\n  --effort <level>  Level (a, b)\n".to_string();
    let other = machine_for(&none, DEFAULTS);
    let refused = crate::effort_image::ensure_checked(&other.runtime, "claude", "claude-sonnet-5-5", "low").expect_err("a word the help does not list");
    assert!(refused.message.contains("lists a, b for --effort, not low"), "{}", refused.message);
    let shown = knowledge_json(&other.runtime, "claude", "claude-sonnet-5-5", &levels_of("claude", "claude-sonnet-5-5"));
    let shown = effort_of(&shown);
    assert_eq!((shown.get("settable_now"), shown.get("can_set_now"), shown.get("image_check").and_then(Value::as_str)), (parse("[]").ok().as_ref(), Some(&Value::Bool(false)), Some("passed")));
    assert_eq!(shown.get("why_not").and_then(Value::as_str), Some("the image's own --help lists none of the levels"));
}

#[test]
fn unknown_and_unsupported_models_carry_no_option_and_say_why_and_antigravity_does_not_look_ready() {
    let machine = Machine::new(DEFAULTS);
    let unknown = knowledge_json(&machine.runtime, "opencode", "x/y", &levels_of("opencode", "x/y"));
    let unknown = effort_of(&unknown);
    assert_eq!((unknown.get("status").and_then(Value::as_str), unknown.get("can_set_now")), (Some("unknown"), Some(&Value::Bool(false))));
    assert!(unknown.get("levels").is_none() && unknown.get("option").is_none() && unknown.get("why_not").is_some());
    let agy = knowledge_json(&machine.runtime, "agy", "gemini-3.8-flash-high", &levels_of("agy", "gemini-3.8-flash-high"));
    let agy = effort_of(&agy);
    assert_eq!(agy.get("status").and_then(Value::as_str), Some("unsupported"));
    assert!(agy.get("option").is_none() && agy.get("runs_in").is_none());
    assert!(agy.get("why_not").and_then(Value::as_str).is_some_and(|why| why.contains("cannot run through the gateway")));
}

#[test]
fn the_models_result_gains_an_effort_member_on_every_model_the_sources_and_the_organization_limit_once() {
    let machine = Machine::new(DEFAULTS);
    let result = parse(r#"{"status":"ok","models":[{"client":"claude","model":"claude-haiku-5-5"},7,{"client":"claude","model":"claude-sonnet-5-5"},{"client":"codex","model":"gpt-5.5"}]}"#).expect("JSON");
    let annotated = annotate(&machine.runtime, result);
    let object = annotated.as_object().expect("an object");
    let models = match object.get("models") {
        Some(Value::Arr(models)) => models.clone(),
        other => panic!("{other:?}"),
    };
    let status = |at: usize| models[at].as_object().and_then(|model| model.get("effort")).and_then(Value::as_object).and_then(|effort| effort.get("status")).and_then(Value::as_str).map(str::to_string);
    assert_eq!((status(0), status(2), status(3)), (Some("known".to_string()), Some("known".to_string()), Some("known".to_string())));
    assert_eq!(models[1], Value::Num(7.0));
    let sources = object.get("effort_sources").and_then(Value::as_object).expect("the sources");
    assert_eq!(sources.entries().len(), 2, "two claude models and one codex model, one source note each");
    assert_eq!(sources.get("claude-model-config").and_then(Value::as_str), Some(basis_text("claude-model-config")));
    assert_eq!(sources.get("codex-config").and_then(Value::as_str), Some(basis_text("codex-config")));
    assert_eq!(object.get("effort_notice").and_then(Value::as_str), Some(ORG_LIMIT_NOTICE), "said once, for the whole result");
    assert_eq!(annotate(&machine.runtime, Value::Num(1.0)), Value::Num(1.0));
    // Codex alone: its source is named, and Claude Code's organization limit is not said.
    let codex = parse(r#"{"status":"ok","models":[{"client":"codex","model":"gpt-5.5"}]}"#).expect("JSON");
    let codex = annotate(&machine.runtime, codex);
    let codex = codex.as_object().expect("an object");
    assert!(codex.get("effort_sources").and_then(Value::as_object).is_some_and(|sources| sources.entries().len() == 1 && sources.get("codex-config").is_some()));
    assert!(codex.get("effort_notice").is_none());
    let none = parse(r#"{"status":"ok","models":[{"client":"opencode","model":"x/y"}]}"#).expect("JSON");
    assert!(annotate(&machine.runtime, none).as_object().is_some_and(|object| object.get("effort_sources").is_none() && object.get("effort_notice").is_none()));
    let no_models = parse(r#"{"status":"ok"}"#).expect("JSON");
    assert_eq!(annotate(&machine.runtime, no_models.clone()), no_models);
}

#[test]
fn a_catalog_row_names_what_each_client_knows_and_can_set_now_on_one_line() {
    let machine = Machine::new(DEFAULTS);
    let found = of_models(&machine.runtime, [("claude", "claude-sonnet-5-5"), ("codex", "gpt-5.5"), ("opencode", "x/y")].into_iter());
    let object = crate::json::object(found.iter().map(|((client, _), value)| (client.as_str(), value.clone())).collect());
    assert_eq!(
        summary(&object).expect("a line"),
        "claude knows low/medium/high/xhigh/max (default medium, declared), settable now none, cannot set now; codex knows low/medium/high (default medium, declared), settable now none, cannot set now; opencode unknown"
    );
    let odd = parse(r#"{"claude":{"status":"known","default":"medium","source":"declared","settable_now":["low","max"],"can_set_now":true}}"#).expect("JSON");
    assert_eq!(summary(&odd).as_deref(), Some("claude knows  (default medium, declared), settable now low/max, can set now"));
    assert_eq!(summary(&parse("{}").expect("JSON")), None);
    assert_eq!(summary(&Value::Null), None);
}

#[test]
fn a_candidate_is_passed_over_until_the_saved_check_of_its_image_lets_the_effort_through() {
    let sbx = FakeSbx::new();
    let machine = machine(&sbx);
    let before = refusal(&machine.runtime, "claude", "claude-sonnet-5-5", "low").expect("not checked");
    assert!(before.contains("image of its client is not checked") || before.contains("no image"), "{before}");
    crate::effort_image::ensure_checked(&machine.runtime, "claude", "claude-sonnet-5-5", "low").expect("passes");
    for level in LEVELS {
        assert_eq!(refusal(&machine.runtime, "claude", "claude-sonnet-5-5", level), None, "{level}");
    }
    assert!(refusal(&machine.runtime, "claude", "claude-sonnet-5-5", "ultra").is_some());
    assert!(DIGEST.starts_with("sha256:"));
}

/// The part of `codex --help` that names its configuration override, which carries `model_reasoning_effort`.
const CODEX_HELP: &str = "Codex CLI\n\nUsage: codex [OPTIONS] [PROMPT]\n\nOptions:\n  -c, --config <key=value>\n          Override a configuration value that would otherwise be loaded from `~/.codex/config.toml`\n\n  -m, --model <MODEL>\n          Model the agent should use\n";

#[test]
fn codex_can_set_an_effort_once_its_image_was_checked_to_take_its_configuration_override() {
    let sbx = FakeSbx::new();
    *sbx.version.lock().expect("the version") = "codex-cli 0.166.0\n".to_string();
    *sbx.help.lock().expect("the help") = CODEX_HELP.to_string();
    let machine = machine(&sbx);
    let before = knowledge_json(&machine.runtime, "codex", "gpt-6.2-sol", &levels_of("codex", "gpt-6.2-sol"));
    let before = effort_of(&before);
    assert_eq!((before.get("status").and_then(Value::as_str), before.get("can_set_now")), (Some("known"), Some(&Value::Bool(false))));
    assert_eq!(before.get("option").and_then(Value::as_str), Some("-c model_reasoning_effort=\"<level>\""));
    crate::effort_image::ensure_checked(&machine.runtime, "codex", "gpt-6.2-sol", "high").expect("passes");
    let ready = knowledge_json(&machine.runtime, "codex", "gpt-6.2-sol", &levels_of("codex", "gpt-6.2-sol"));
    let ready = effort_of(&ready);
    assert_eq!(ready.get("settable_now"), parse(r#"["low","medium","high"]"#).ok().as_ref());
    assert_eq!((ready.get("can_set_now"), ready.get("image_check").and_then(Value::as_str), ready.get("image_version").and_then(Value::as_str)), (Some(&Value::Bool(true)), Some("passed"), Some("0.166.0")));
    assert_eq!(refusal(&machine.runtime, "codex", "gpt-6.2-sol", "low"), None);
}
