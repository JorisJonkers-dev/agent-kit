//! Asking a question by gateway address: how routing names it, which step the chain plans for it, what a run of that step
//! says, and how the shipped addresses are held to the OpenCode launch.

use crate::clients::{ModelAnswer, ModelQuestion};
use crate::gateway_ask::{ask_step, plan_ask, report_of, route_via, too_long_to_read, AskStep, Barred, Planned, Via, READ_BYTES, READ_LINES};
use crate::merge_patch::merge_patch;
use crate::routing::{parse_routing, AskRoute, GatewayAddresses, Routing};
use model_gateway::json::{parse, Value};
use model_gateway::ports::ProcessResult;

use super::vibe_client::{exit, fake_runtime, vibe_config, FakeFiles, FakeProcess};

fn addresses(private: &str, public: &str) -> GatewayAddresses {
    GatewayAddresses { private: private.to_string(), public: public.to_string() }
}

fn shipped() -> Value {
    parse(model_gateway::SHIPPED_ROUTING).expect("shipped routing is JSON")
}

/// The shipped routing with a merge patch over it, as an owner's override applies.
fn routed(patch: &str) -> Result<Routing, String> {
    parse_routing(&merge_patch(&shipped(), &parse(patch).expect("patch is JSON"))).map_err(|error| error.0)
}

#[test]
fn the_shipped_routing_asks_triage_and_the_cold_read_by_address() {
    let routing = routed("{}").expect("shipped routing");
    let (triage, cold_read) = (routing.triage.expect("triage"), routing.cold_read.expect("cold read"));
    let want = AskRoute::Gateway(addresses("paid/qwen3.8-flash", "auto/deepseek-flash"));
    assert_eq!((triage.model.route, cold_read.route), (want.clone(), want));
}

#[test]
fn a_public_repository_is_asked_at_its_own_address_and_a_private_one_at_the_other() {
    let both = addresses("paid/a", "auto/b");
    assert_eq!((both.for_repository(true), both.for_repository(false)), ("auto/b", "paid/a"));
}

#[test]
fn an_override_that_names_a_vibe_client_sends_the_question_through_vibe_and_nothing_else_does() {
    let routing = routed(r#"{"triage":{"model":{"client":"vibe-mistral-small"}},"cold_read":{"client":"vibe-glm-flash"}}"#).expect("routing");
    match (&routing.triage.expect("triage").model.route, &routing.cold_read.expect("cold read").route) {
        (AskRoute::Vibe { client: triage, .. }, AskRoute::Vibe { client: cold, .. }) => assert_eq!((triage.as_str(), cold.as_str()), ("vibe-mistral-small", "vibe-glm-flash")),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_client_that_is_not_a_defined_vibe_client_is_refused() {
    let undefined = routed(r#"{"cold_read":{"client":"vibe-nothing"}}"#).expect_err("an undefined client");
    assert_eq!(undefined, "cold_read.client must name a vibe client of clients; vibe-nothing is not defined");
    let agy = routed(r#"{"triage":{"model":{"client":"agy-gemini-flash-high"}}}"#).expect_err("an agy client");
    assert!(agy.starts_with("triage.model.client must name a vibe client of clients; agy-gemini-flash-high is an "), "{agy}");
}

#[test]
fn an_address_is_a_pricing_and_a_model_and_a_public_address_defaults_to_it() {
    let routing = routed(r#"{"cold_read":{"address":"free/glm-flash","public_address":null}}"#).expect("routing");
    assert_eq!(routing.cold_read.expect("cold read").route, AskRoute::Gateway(addresses("free/glm-flash", "free/glm-flash")));
    for patch in [r#"{"cold_read":{"address":"glm-flash"}}"#, r#"{"triage":{"model":{"public_address":"vibe:paid/x"}}}"#] {
        let message = routed(patch).expect_err("an address that is not one");
        assert!(message.contains("must be a gateway address, <pricing>/<model> with the pricing one of free, paid, auto"), "{message}");
    }
}

#[test]
fn a_route_is_labelled_by_its_client_or_by_its_addresses() {
    let routing = routed("{}").expect("routing");
    assert_eq!(routing.cold_read.expect("cold read").route.label(), "paid/qwen3.8-flash or auto/deepseek-flash");
    assert_eq!(AskRoute::Gateway(addresses("paid/a", "paid/a")).label(), "paid/a");
    let vibe = routed(r#"{"cold_read":{"client":"vibe-glm-flash"}}"#).expect("routing");
    assert_eq!(vibe.cold_read.expect("cold read").route.label(), "vibe-glm-flash");
}

fn runtime() -> crate::runtime::Runtime {
    fake_runtime(&FakeFiles::default(), &FakeProcess::answering(exit(0)), &[("HOME", "/home/owner")])
}

fn step(address: &str, model: &str) -> AskStep {
    AskStep { address: address.to_string(), step: "go".to_string(), model: model.to_string(), family: "alibaba".to_string() }
}

#[test]
fn a_private_repository_is_asked_on_go_and_a_public_one_on_the_free_proxy() {
    let runtime = runtime();
    let shipped = addresses("paid/qwen3.8-flash", "auto/deepseek-flash");
    assert_eq!(plan_ask(&runtime, &shipped, false), Planned::Step(step("paid/qwen3.8-flash", "litellm-opencode-go/qwen3.8-flash")));
    let Planned::Step(public) = plan_ask(&runtime, &shipped, true) else { panic!("a step") };
    assert_eq!((public.step.as_str(), public.model.as_str(), public.family.as_str()), ("free-proxy", "litellm-free/free/deepseek-v4.1-flash", "deepseek"));
}

#[test]
fn an_address_with_no_step_that_may_run_is_unavailable_with_the_chain_in_the_words() {
    let runtime = runtime();
    let Planned::Unavailable(reason) = plan_ask(&runtime, &addresses("free/deepseek-flash", "free/deepseek-flash"), false) else { panic!("a step") };
    assert_eq!(reason, "no step of the chain can ask: free/deepseek-flash: free-proxy (data-scope) → free-zen (data-scope)");
    let Planned::Unavailable(reason) = plan_ask(&runtime, &addresses("paid/nothing-like-it", "paid/nothing-like-it"), false) else { panic!("a step") };
    assert!(reason.starts_with("paid/nothing-like-it: ") && reason.contains("nothing-like-it"), "{reason}");
}

#[test]
fn only_the_family_the_repository_allows_is_asked() {
    let runtime = runtime();
    let route = AskRoute::Gateway(addresses("paid/qwen3.8-flash", "auto/deepseek-flash"));
    let barred = route_via(&runtime, &route, &["mistral".to_string()], false).expect("planned");
    assert_eq!(barred.err(), Some((Barred::Family, "alibaba".to_string())));
    let nothing = AskRoute::Gateway(addresses("paid/nothing-like-it", "paid/nothing-like-it"));
    let unplanned = route_via(&runtime, &nothing, &["alibaba".to_string()], false).expect("planned");
    assert_eq!(unplanned.err().map(|(barred, _)| barred), Some(Barred::Unavailable));
}

#[test]
fn a_route_is_named_by_its_address_and_a_vibe_route_by_its_client() {
    let gateway = Via::Gateway(step("paid/a", "litellm-opencode-go/a"));
    assert_eq!((gateway.name(), gateway.model(), gateway.family(), gateway.step()), ("paid/a", "litellm-opencode-go/a", "alibaba", Some("go".to_string())));
    let config = vibe_config();
    let vibe = Via::Vibe { client: "vibe-m", config: &config };
    assert_eq!((vibe.name(), vibe.model(), vibe.family(), vibe.step()), ("vibe-m", "mistral-medium-3", "mistral", None));
    assert_eq!(vibe.ledger_client().kind, "vibe");
    let client = gateway.ledger_client();
    assert_eq!((client.kind.as_str(), client.gateway.map(|gateway| (gateway.client, gateway.model))), ("opencode", Some(("opencode".to_string(), "litellm-opencode-go/a".to_string()))));
}

#[test]
fn only_a_vibe_route_has_a_vibe_cost() {
    let report = report_of(&exit(0), 60.0);
    let config = vibe_config();
    assert_eq!((Via::Gateway(step("a", "m")).vibe_cost(&report), Via::Vibe { client: "v", config: &config }.vibe_cost(&report)), (None, Some(None)));
}

#[test]
fn a_file_is_asked_about_only_when_one_read_shows_all_of_it() {
    assert!(!too_long_to_read(&"x".repeat(READ_BYTES)));
    assert!(too_long_to_read(&"x".repeat(READ_BYTES + 1)));
    assert!(!too_long_to_read(&"x\n".repeat(READ_LINES - 1)));
    assert!(too_long_to_read(&"\n".repeat(READ_LINES)));
}

fn result(stdout: &str, code: i32, stderr: &str, timed_out: bool) -> ProcessResult {
    ProcessResult { stdout: stdout.to_string(), stderr: stderr.to_string(), exit_code: code, timed_out }
}

const ANSWER: &str = concat!(
    r#"{"type":"step_start","part":{}}"#,
    "\n",
    r#"{"type":"text","part":{"text":"yes"}}"#,
    "\n",
    r#"{"type":"step_finish","part":{"cost":0.002,"tokens":{"input":100,"output":10,"reasoning":5,"cache":{"read":40,"write":0}}}}"#,
    "\n"
);

fn failure(report: &crate::clients::ModelAnswerReport) -> (String, String) {
    match &report.answer {
        ModelAnswer::Failed { failure, detail, .. } => (failure.clone(), detail.clone()),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_run_that_ended_in_a_message_is_answered_with_its_price_and_tokens_and_no_charge_to_vibe() {
    let report = report_of(&result(ANSWER, 0, "", false), 60.0);
    assert_eq!(report.answer, ModelAnswer::Answered { text: "yes".to_string(), cost_usd: Some(0.002) });
    assert_eq!((report.charged_usd, report.vibe_cost_usd, report.exit_code), (0.0, None, 0));
    let tokens = report.tokens.expect("tokens");
    assert_eq!((tokens.input, tokens.output, tokens.cached), (140.0, 15.0, 40.0));
    assert_eq!(report.stdout, ANSWER);
}

#[test]
fn a_run_that_gave_no_answer_says_why() {
    assert_eq!(failure(&report_of(&result(ANSWER, 0, "", true), 60.0)), ("timeout".to_string(), "opencode did not return within 60s, so the outer timer killed it".to_string()));
    assert_eq!(failure(&report_of(&result("", 3, "\n boom \nmore", false), 60.0)), ("exit-3".to_string(), "opencode exited 3: boom".to_string()));
    let errored = result(r#"{"type":"error","error":{"name":"APIError","data":{"message":"no","statusCode":500}}}"#, 0, "", false);
    assert_eq!(failure(&report_of(&errored, 60.0)), ("client-error".to_string(), "opencode reported an error: APIError".to_string()));
    assert_eq!(failure(&report_of(&result(r#"{"type":"error"}"#, 0, "", false), 60.0)).0, "client-error");
    let empty = report_of(&result("", 0, "", false), 60.0);
    assert_eq!(failure(&empty), ("empty-output".to_string(), "opencode ended without a final message".to_string()));
    assert_eq!(empty.tokens, None);
}

fn question() -> ModelQuestion {
    ModelQuestion { work_dir: "/packet".to_string(), prompt_path: "/packet/prompt.md".to_string(), output_dir: "/packet".to_string(), max_price_usd: 0.03, time_limit_s: 60.0 }
}

const PROVIDERS: &str = r#"{"provider":{"litellm-opencode-go":{"npm":"@ai-sdk/openai-compatible","options":{"baseURL":"http://127.0.0.1:4000/v1"},"models":{"qwen3.8-flash":{"name":"qwen3.8-flash"}}}}}"#;

fn launched_files() -> FakeFiles {
    let files = FakeFiles::default();
    files.put("/packet/prompt.md", "is this risky?");
    files.put("/home/owner/.config/opencode/opencode.json", PROVIDERS);
    files
}

#[test]
fn the_step_is_launched_on_opencode_in_the_questions_directory() {
    let process = FakeProcess::answering(result(ANSWER, 0, "", false));
    let runtime = fake_runtime(&launched_files(), &process, &[("HOME", "/home/owner")]);
    let report = ask_step(&runtime, &question(), &step("paid/qwen3.8-flash", "litellm-opencode-go/qwen3.8-flash")).unwrap_or_else(|error| panic!("{}", error.message));
    assert_eq!(report.answer, ModelAnswer::Answered { text: "yes".to_string(), cost_usd: Some(0.002) });
    let commands = process.commands();
    let launch = commands.last().expect("a launch");
    assert_eq!(launch.cwd.as_deref(), Some("/packet"));
    let words = std::iter::once(launch.command.as_str()).chain(launch.args.iter().map(String::as_str)).collect::<Vec<_>>().join(" ");
    assert!(words.contains("opencode run --standalone --model litellm-opencode-go/qwen3.8-flash --format json -- is this risky?"), "{words}");
}

#[test]
fn a_step_that_cannot_be_started_is_an_error_for_the_caller_to_report() {
    let runtime = fake_runtime(&launched_files(), &FakeProcess::refusing("no such program"), &[("HOME", "/home/owner")]);
    let error = ask_step(&runtime, &question(), &step("paid/a", "litellm-opencode-go/qwen3.8-flash")).expect_err("a launch that cannot start");
    assert!(error.message.contains("no such program"), "{}", error.message);
}
