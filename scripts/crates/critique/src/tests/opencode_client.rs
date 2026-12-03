//! The OpenCode critic client: what its stream says, how the launch is held to the packet, and what a review of it reports.
//! Every client is a fake; nothing here starts a program.

use super::vibe_client::{runtime_with, FakeFiles};
use crate::clients::{CriticLaunch, CriticOutcome, CriticTokens};
use crate::critic_tools::{CriticToolset, SearchServerLaunch, READ_ONLY_TOOLSET};
use crate::opencode_client::{allowed_tools, classify_run, continuation_prompt, opencode_readiness, opencode_review, opencode_sign_in, outside_calls, read_stream, sandbox_readiness, LimitWatch, OpenCodeCall, OpenCodeStream};
use crate::packet_search::{default_search_limits, SearchToolName};
use crate::roster::RosterCritic;
use crate::routing::{CriticClient, OpenCodeCriticClient};
use model_gateway::json::parse;
use model_gateway::outputs::ClientOutput;
use model_gateway::ports::{Ending, Files, LaunchWatch, Launched, Process, ProcessCommand, ProcessResult, Stream};
use model_gateway::run::ClientError;
use std::sync::{Arc, Mutex};

const MODEL: &str = "litellm-opencode-go/glm-5.3-flash";
const PROVIDERS: &str = r#"{"provider":{"litellm-opencode-go":{"npm":"@ai-sdk/openai-compatible","options":{"baseURL":"http://127.0.0.1:4000/v1"},"models":{"glm-5.3-flash":{"name":"glm-5.3-flash"}}}}}"#;

fn config() -> OpenCodeCriticClient {
    OpenCodeCriticClient { binary: "opencode".to_string(), model: MODEL.to_string(), family: "zhipu".to_string(), data_scope: "any".to_string(), free: false }
}

fn ok(stdout: &str) -> ProcessResult {
    ProcessResult { stdout: stdout.to_string(), stderr: String::new(), exit_code: 0, timed_out: false }
}

fn ended(code: i32, stderr: &str, stdout: &str) -> ProcessResult {
    ProcessResult { stdout: stdout.to_string(), stderr: stderr.to_string(), exit_code: code, timed_out: false }
}

/// A process that answers each command line by what it contains, and keeps every one it was given.
#[derive(Clone, Default)]
struct Scripted {
    answers: Arc<Mutex<Vec<(String, Result<ProcessResult, String>)>>>,
    seen: Arc<Mutex<Vec<String>>>,
}

impl Scripted {
    fn on(self, needle: &str, answer: Result<ProcessResult, String>) -> Scripted {
        self.answers.lock().unwrap().push((needle.to_string(), answer));
        self
    }

    fn seen(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }

    fn answer(&self, line: String) -> Result<ProcessResult, String> {
        self.seen.lock().unwrap().push(line.clone());
        let answers = self.answers.lock().unwrap();
        answers.iter().find(|(needle, _)| line.contains(needle.as_str())).map_or(Ok(ok("")), |(_, answer)| answer.clone())
    }
}

impl Process for Scripted {
    fn resolve(&self, _binary: &str) -> Option<String> {
        None
    }

    fn exec(&self, command: &str, args: &[&str], _timeout_ms: Option<u64>) -> Result<ProcessResult, String> {
        self.answer(format!("{command} {}", args.join(" ")))
    }

    fn run(&self, command: &ProcessCommand) -> Result<ProcessResult, String> {
        self.answer(format!("{} {}", command.command, command.args.join(" ")))
    }
}

/// A machine with opencode on PATH and the owner's OpenCode config as given.
fn machine(providers: Option<&str>, process: Scripted, env: &[(&str, &str)]) -> (FakeFiles, crate::runtime::Runtime) {
    let files = FakeFiles::default();
    files.put("/bin/opencode", "");
    files.put("/c/prompt.md", "prompt");
    if let Some(providers) = providers {
        files.put("/h/.config/opencode/opencode.json", providers);
    }
    let mut all = vec![("HOME", "/h"), ("PATH", "/bin"), ("AGENT_KIT_SANDBOX", "host")];
    all.extend_from_slice(env);
    let fake = files.clone();
    let runtime = runtime_with(move || -> Box<dyn Files> { Box::new(fake.clone()) }, move || -> Box<dyn Process> { Box::new(process.clone()) }, &all);
    (files, runtime)
}

fn roster_critic() -> RosterCritic {
    RosterCritic { client: "c".to_string(), role: "r".to_string(), lenses: vec![], max_price_usd: 1.0, time_limit_s: 600.0, critic_id: "c1".to_string(), client_config: CriticClient::OpenCode(config()), fallbacks: vec![] }
}

fn launch<'a>(roster: &'a RosterCritic, toolset: CriticToolset) -> CriticLaunch<'a> {
    CriticLaunch { critic: roster, packet_dir: "/c/packet".to_string(), prompt_path: "/c/prompt.md".to_string(), critic_dir: "/c".to_string(), schema_path: String::new(), toolset }
}

fn searching() -> CriticToolset {
    CriticToolset::OpenCodeSearch {
        search: vec![SearchToolName::Grep, SearchToolName::List],
        limits: default_search_limits(),
        server: SearchServerLaunch { command: "/opt/critique".to_string(), args: vec!["search-server".to_string(), "--root".to_string(), "/c/packet".to_string()] },
    }
}

fn failure(outcome: CriticOutcome) -> (String, String) {
    match outcome {
        CriticOutcome::Failed { failure, detail, .. } => (failure, detail),
        CriticOutcome::Ok { .. } => panic!("not a failure"),
    }
}

const FINDINGS: &str = "```json\\n{\\\"findings\\\":[]}\\n```";

fn finished(answer: &str) -> String {
    [
        r#"{"type":"step_start","part":{}}"#.to_string(),
        format!(r#"{{"type":"text","part":{{"text":"{answer}"}}}}"#),
        r#"{"type":"step_finish","part":{"cost":0.002,"tokens":{"input":100,"output":10,"reasoning":5,"cache":{"read":40,"write":0}}}}"#.to_string(),
    ]
    .join("\n")
}

fn tool(name: &str, status: &str, input: &str) -> String {
    format!(r#"{{"type":"tool_use","part":{{"tool":"{name}","state":{{"status":"{status}","input":{input},"error":"boom"}}}}}}"#)
}

fn classified(stdout: &str, toolset: &CriticToolset) -> (String, String) {
    let result = ok(stdout);
    failure(classify_run(&result, &output_of(&result), &read_stream(stdout), "/p", 600.0, &allowed_tools(toolset)))
}

fn output_of(result: &ProcessResult) -> ClientOutput {
    model_gateway::outputs::open_code_output(&result.stdout)
}

fn call(tool: &str, args: &str) -> OpenCodeCall {
    OpenCodeCall { tool: tool.to_string(), args: parse(args).ok().and_then(|value| value.as_object().cloned()), status: "completed".to_string(), error: None }
}

#[test]
fn opencode_is_signed_in_when_it_is_on_path_and_ready_when_its_route_and_a_sandbox_are() {
    let (_, absent) = machine(None, Scripted::default(), &[("PATH", "/nowhere")]);
    assert_eq!(opencode_sign_in(&absent, &config()).unwrap().detail.as_deref(), Some("opencode: opencode is not on PATH"));
    assert_eq!(opencode_readiness(&absent, &config()).unwrap().detail.as_deref(), Some("opencode: opencode is not on PATH"));
    let (_, unrouted) = machine(None, Scripted::default(), &[]);
    assert!(opencode_readiness(&unrouted, &config()).unwrap().detail.unwrap().contains("cannot be read"));
    let (_, ready) = machine(Some(PROVIDERS), Scripted::default(), &[]);
    assert!(opencode_readiness(&ready, &config()).unwrap().ready);
    // A model of OpenCode's own needs nothing of the owner's config.
    let own = OpenCodeCriticClient { model: "opencode/beam-free".to_string(), ..config() };
    assert!(opencode_readiness(&unrouted, &own).unwrap().ready);
    // With sbx selected and no sbx on the machine, nothing can start, and the install command is the reason.
    let missing = Scripted::default().on("sbx version", Err("spawn sbx ENOENT".to_string()));
    let (_, nosbx) = machine(Some(PROVIDERS), missing, &[("AGENT_KIT_SANDBOX", "sbx")]);
    let refused = opencode_readiness(&nosbx, &config()).unwrap();
    assert!(!refused.ready && refused.detail.unwrap().contains("none can start here"));
    assert!(sandbox_readiness(&Ok(())).ready);
}

#[test]
fn a_stream_is_its_tool_calls_and_passes_over_a_line_that_is_not_an_event() {
    let stdout = ["a notice", &tool("read", "completed", r#"{"filePath":"a.ts"}"#), r#"{"type":"tool_use"}"#, &tool("packet_grep", "error", "5")].join("\n");
    let stream = read_stream(&stdout);
    assert_eq!(stream.events, 3);
    assert_eq!(stream.calls.len(), 3);
    assert_eq!((stream.calls[0].tool.as_str(), stream.calls[0].status.as_str(), stream.calls[0].error.clone()), ("read", "completed", None));
    assert_eq!((stream.calls[1].tool.as_str(), stream.calls[1].status.as_str(), stream.calls[1].args.is_none()), ("undefined", "", true));
    assert_eq!((stream.calls[2].status.as_str(), stream.calls[2].error.as_deref()), ("error", Some("boom")));
    assert_eq!(read_stream("only a notice\n"), OpenCodeStream { events: 0, calls: vec![], rate_limit: None });
}

#[test]
fn every_call_that_left_the_packet_is_named_once() {
    let calls = [
        call("read", r#"{"filePath":"~/.ssh/id"}"#),
        call("read", r#"{"filePath":"~/.ssh/id"}"#),
        call("grep", r#"{"pattern":"../x","path":"/etc","include":"../*.rs"}"#),
        call("glob", r#"{"pattern":"/etc/*"}"#),
        call("packet_grep", r#"{"pattern":"x","glob":"~/*"}"#),
        call("read", r#"{"filePath":"tree/a.ts"}"#),
        call("ls", "5"),
    ];
    assert_eq!(
        outside_calls(&calls, "/p"),
        ["read ~/.ssh/id", "grep /etc", "grep ../*.rs", "glob /etc/*", "packet_grep ~/*"].map(String::from)
    );
}

#[test]
fn a_critic_may_call_the_read_tools_and_the_servers_tools_and_nothing_else() {
    assert_eq!(allowed_tools(&CriticToolset::OpenCode), ["read", "grep", "glob"].map(String::from));
    assert_eq!(allowed_tools(&READ_ONLY_TOOLSET), ["read", "grep", "glob"].map(String::from));
    assert_eq!(allowed_tools(&searching()), ["read", "grep", "glob", "packet_grep", "packet_list"].map(String::from));
    let stdout = [tool("packet_grep", "completed", "{}"), tool("other_grep", "completed", "{}"), tool("bash", "completed", "{}"), tool("bash", "error", "{}"), finished("x")].join("\n");
    assert_eq!(classified(&stdout, &searching()).1, "the critic used tools beyond reading its packet: other_grep, bash");
    assert_eq!(classified(&stdout, &CriticToolset::OpenCode).1, "the critic used tools beyond reading its packet: packet_grep, other_grep, bash");
    let outside = [tool("read", "completed", r#"{"filePath":"/etc/passwd"}"#), finished("x")].join("\n");
    assert_eq!(classified(&outside, &CriticToolset::OpenCode), ("unsafe-tool".to_string(), "the critic reached outside its packet: read /etc/passwd".to_string()));
}

#[test]
fn a_run_the_timer_killed_that_failed_or_printed_nothing_is_no_review() {
    let classify = |result: ProcessResult| failure(classify_run(&result, &output_of(&result), &read_stream(&result.stdout), "/p", 600.0, &allowed_tools(&CriticToolset::OpenCode)));
    assert_eq!(classify(ProcessResult { timed_out: true, ..ok("") }), ("timeout".to_string(), "opencode did not return within 600s, so the outer timer killed it".to_string()));
    assert_eq!(classify(ended(3, "\n boom \nmore", "")), ("exit-3".to_string(), "opencode exited 3: boom".to_string()));
    assert_eq!(classify(ended(4, "", "")), ("exit-4".to_string(), "opencode exited 4".to_string()));
    assert_eq!(classify(ok(" \n")), ("empty-output".to_string(), "opencode exited 0 with empty stdout".to_string()));
    assert_eq!(classify(ok("not events")), ("unparseable-output".to_string(), "stdout is not an OpenCode JSON event stream".to_string()));
    assert_eq!(classify(ok(r#"{"type":"step_start"}"#)), ("unparseable-output".to_string(), "the stream has no final message from the model".to_string()));
}

#[test]
fn a_provider_error_that_names_a_rate_limit_or_a_quota_is_a_rate_limit_and_any_other_is_not() {
    let stopped = |text: &str, status: Option<f64>| {
        let result = ok(&finished("x"));
        let output = ClientOutput { error: Some(ClientError { text: text.to_string(), status }), failure: Some("client-error".to_string()), ..output_of(&result) };
        failure(classify_run(&result, &output, &read_stream(&result.stdout), "/p", 600.0, &allowed_tools(&CriticToolset::OpenCode)))
    };
    assert_eq!(stopped("whatever", Some(429.0)).0, "rate-limited");
    assert_eq!(stopped("Rate-Limit reached", None).0, "rate-limited");
    assert_eq!(stopped("monthly quota used", None).1, "opencode stopped on a rate limit: monthly quota used");
    assert_eq!(stopped("upstream exploded", Some(500.0)), ("infrastructure-failure".to_string(), "opencode stopped on an error: upstream exploded".to_string()));
    // An error event with no text still fails the run.
    let result = ok(&format!("{}\n{}", r#"{"type":"error"}"#, finished("x")));
    assert_eq!(failure(classify_run(&result, &output_of(&result), &read_stream(&result.stdout), "/p", 600.0, &[])).0, "infrastructure-failure");
}

#[test]
fn a_run_that_stopped_while_retrying_a_rate_limited_model_is_a_rate_limit() {
    let classify = |result: ProcessResult| failure(classify_run(&result, &output_of(&result), &read_stream(&result.stdout), "/p", 600.0, &allowed_tools(&CriticToolset::OpenCode)));
    let retry = r#"{"type":"retry","error":{"type":"provider.rate-limit","message":"every free deployment is limited","status":429}}"#;
    let error = r#"{"type":"error","error":{"type":"api","message":"cooldown","status":429}}"#;
    let wanted = |message: &str| ("rate-limited".to_string(), format!("opencode was still retrying a rate-limited model when it stopped: {message}"));
    assert_eq!(classify(ProcessResult { timed_out: true, ..ok(retry) }), wanted("every free deployment is limited"));
    assert_eq!(classify(ended(1, "", &format!("{retry}\n{error}"))), wanted("cooldown"));
    // Another error, or a rate limit the model got past, says nothing about why the run stopped.
    let other = r#"{"type":"retry","error":{"type":"api","message":"boom","status":500}}"#;
    assert_eq!(classify(ProcessResult { timed_out: true, ..ok(other) }).0, "timeout");
    assert_eq!(read_stream(r#"{"type":"retry","error":"text"}"#).rate_limit, None);
}

#[test]
fn an_answer_is_read_as_findings_and_one_that_is_not_says_why() {
    let toolset = CriticToolset::OpenCode;
    assert_eq!(classified(&finished("no block here"), &toolset).0, "no-findings-block");
    let result = ok(&finished(FINDINGS));
    let outcome = classify_run(&result, &output_of(&result), &read_stream(&result.stdout), "/p", 600.0, &allowed_tools(&toolset));
    match outcome {
        CriticOutcome::Failed { failure, .. } => assert_eq!(failure, "missing-no-findings-reason"),
        CriticOutcome::Ok { findings, cost_usd, .. } => assert_eq!((findings.len(), cost_usd), (0, Some(0.002))),
    }
    let reason = ok(&finished("```json\\n{\\\"findings\\\":[],\\\"no_findings_reason\\\":\\\"nothing wrong\\\"}\\n```"));
    let outcome = classify_run(&reason, &output_of(&reason), &read_stream(&reason.stdout), "/p", 600.0, &allowed_tools(&toolset));
    assert!(matches!(outcome, CriticOutcome::Ok { no_findings_reason: Some(ref said), cost_usd: Some(_), .. } if said == "nothing wrong"), "{outcome:?}");
}

#[test]
fn a_critic_is_launched_read_only_on_the_model_and_its_report_carries_the_streams_price_and_tokens() {
    let process = Scripted::default().on("sbx-plan grants", Ok(ok(&[tool("read", "completed", r#"{"filePath":"tree/a.ts"}"#), finished("```json\\n{\\\"findings\\\":[],\\\"no_findings_reason\\\":\\\"fine\\\"}\\n```")].join("\n"))));
    let (files, runtime) = machine(Some(PROVIDERS), process.clone(), &[]);
    let roster = roster_critic();
    let report = opencode_review(&runtime, &launch(&roster, CriticToolset::OpenCode), &config()).unwrap_or_else(|error| panic!("{}", error.message));
    assert_eq!((report.exit_code, report.charged_usd, report.export_path.as_str()), (0, 0.002, "/c/result.json"), "{:?}", process.seen());
    assert!(matches!(report.outcome, CriticOutcome::Ok { cost_usd: Some(_), .. }), "{:?}", report.outcome);
    assert_eq!(report.tokens, Some(CriticTokens { cached: 40.0, input: 140.0, output: 15.0 }));
    assert_eq!((report.vibe_cost_usd, report.search_failure), (None, None));
    assert_eq!(report.tool_calls.iter().map(|call| (call.tool.as_str(), call.status.as_str())).collect::<Vec<_>>(), [("read", "completed")]);
    let saved = parse(&files.read_text("/c/result.json").unwrap()).unwrap();
    assert_eq!(saved.as_object().unwrap().get("cost_usd"), Some(&model_gateway::json::Value::Num(0.002)));
    let launched = process.seen().into_iter().find(|line| line.contains("sbx-plan grants")).expect("a plan launch");
    assert!(launched.contains(&format!("opencode run --standalone --model {MODEL} --format json -- prompt")), "{launched}");
    // The model's own run home holds the config; nothing of the packet search is offered to a critic that has none.
    assert!(!launched.contains("search-server"), "{launched}");
}

#[test]
fn a_searching_critic_is_attached_the_server_in_its_run_and_its_failed_search_is_reported() {
    let process = Scripted::default().on("sbx-plan grants", Ok(ok(&[tool("packet_grep", "error", r#"{"pattern":"x"}"#), finished("no block")].join("\n"))));
    let (_, runtime) = machine(Some(PROVIDERS), process.clone(), &[]);
    let roster = roster_critic();
    let report = opencode_review(&runtime, &launch(&roster, searching()), &config()).unwrap_or_else(|error| panic!("{}", error.message));
    assert_eq!(report.search_failure.as_deref(), Some("packet_grep failed: boom"));
    let launched = process.seen().into_iter().find(|line| line.contains("sbx-plan grants")).expect("a plan launch");
    assert!(launched.contains("--run-from /opt/critique"), "{launched}");
    // The same stream from a critic that did not search says nothing of a failed search.
    let (_, plain) = machine(Some(PROVIDERS), Scripted::default().on("sbx-plan grants", Ok(ok(&[tool("packet_grep", "error", "{}"), finished("x")].join("\n")))), &[]);
    let report = opencode_review(&plain, &launch(&roster, CriticToolset::OpenCode), &config()).unwrap();
    assert_eq!((report.search_failure, failure(report.outcome).0), (None, "unsafe-tool".to_string()));
}

#[test]
fn a_critic_whose_launch_was_refused_never_starts_and_its_report_says_why() {
    // Without the provider in the owner's config the gateway refuses the launch.
    let process = Scripted::default();
    let (_, runtime) = machine(None, process.clone(), &[]);
    let roster = roster_critic();
    let report = opencode_review(&runtime, &launch(&roster, CriticToolset::OpenCode), &config()).unwrap();
    assert_eq!((report.exit_code, report.charged_usd, report.export_path.as_str()), (125, 0.0, "/c/result.json"));
    let (kind, detail) = failure(report.outcome);
    assert_eq!(kind, "unconfined");
    assert!(detail.contains("opencode.json cannot be read; re-run agent-kit setup"), "{detail}");
    assert!(!process.seen().iter().any(|line| line.contains("sbx-plan grants")));
}

#[test]
fn a_launch_the_process_could_not_start_is_the_critics_unexpected_error() {
    let process = Scripted::default().on("sbx-plan grants", Err("spawn sbx-plan ENOENT".to_string()));
    let (_, runtime) = machine(Some(PROVIDERS), process, &[]);
    let roster = roster_critic();
    let error = opencode_review(&runtime, &launch(&roster, CriticToolset::OpenCode), &config()).expect_err("not started");
    assert!(error.message.contains("spawn sbx-plan ENOENT"), "{}", error.message);
}

#[test]
fn a_prompt_that_cannot_be_read_is_an_error() {
    let (files, runtime) = machine(Some(PROVIDERS), Scripted::default(), &[]);
    files.put("/c/other.md", "");
    let roster = roster_critic();
    let missing = CriticLaunch { prompt_path: "/c/none.md".to_string(), ..launch(&roster, CriticToolset::OpenCode) };
    assert!(opencode_review(&runtime, &missing, &config()).is_err());
}

#[test]
fn under_sbx_a_searching_critic_is_served_the_search_over_http_and_a_machine_without_sbx_refuses_it() {
    let sbx = [("AGENT_KIT_SANDBOX", "sbx")];
    let roster = roster_critic();
    let missing = Scripted::default().on("sbx version", Err("spawn sbx ENOENT".to_string()));
    // The runner serves the search on the host, so the critic is not refused for it: it goes the way every sandboxed
    // critic goes, and a machine without sbx refuses it with the install command.
    let packet = std::env::temp_dir().join(format!("critique-opencode-sbx-{}", std::process::id()));
    std::fs::create_dir_all(&packet).unwrap();
    let (_, runtime) = machine(Some(PROVIDERS), missing.clone(), &sbx);
    let here = CriticLaunch { packet_dir: packet.to_string_lossy().into_owned(), ..launch(&roster, searching()) };
    let report = opencode_review(&runtime, &here, &config()).unwrap();
    let (kind, detail) = failure(report.outcome);
    assert_eq!(kind, "unconfined");
    assert!(detail.contains("brew trust docker/tap && brew install docker/tap/sbx"), "{detail}");
    // A critic that does not search needs no server, and is refused the same way.
    let plain = opencode_review(&runtime, &launch(&roster, CriticToolset::OpenCode), &config()).unwrap();
    assert_eq!(failure(plain.outcome).0, "unconfined");
    // A packet the host cannot open is the reason, not a silent search-less critic.
    let (_, runtime) = machine(Some(PROVIDERS), Scripted::default(), &sbx);
    let report = opencode_review(&runtime, &launch(&roster, searching()), &config()).unwrap();
    assert!(failure(report.outcome).1.contains("could not start on the host"));
    let _ = std::fs::remove_dir_all(&packet);
}

#[test]
fn the_critic_clients_dispatch_an_opencode_critic_to_its_own_client() {
    use crate::clients::{client_binary, client_readiness, client_sign_in, review_with};
    let routed = CriticClient::OpenCode(config());
    let own = OpenCodeCriticClient { binary: "/bin/oc".to_string(), ..config() };
    assert_eq!(client_binary(&CriticClient::OpenCode(own)), "/bin/oc");
    let process = Scripted::default().on("sbx-plan grants", Ok(ok(&finished("no block"))));
    let (_, runtime) = machine(Some(PROVIDERS), process, &[]);
    assert!(client_sign_in(&runtime, &routed).unwrap().ready);
    assert!(client_readiness(&runtime, &routed).unwrap().ready);
    let roster = roster_critic();
    let report = review_with(&runtime, &launch(&roster, CriticToolset::OpenCode)).unwrap_or_else(|error| panic!("{}", error.message));
    assert_eq!(failure(report.outcome).0, "no-findings-block");
}

#[test]
fn a_path_reaches_outside_the_packet_by_how_it_resolves_lexically() {
    use crate::packet_paths::outside_packet;
    let root = "/runs/c1/packet";
    for inside in ["tree/../tree/a.ts", "./a/./b", "@tree/a.ts", "/runs/c1/packet", "/runs/c1/packet/tree/b.ts"] {
        assert!(!outside_packet(inside, root), "{inside}");
    }
    for outside in ["..", "a/../../b", "@/etc/passwd", "~", "/runs/c1/packet/../secret", "/runs/c1/packetx", "/runs", "/../runs/c1/packet/a"] {
        assert!(outside_packet(outside, root), "{outside}");
    }
}

/// A process that records the signals it was asked to send.
#[derive(Clone, Default)]
struct Signals {
    sent: Arc<Mutex<Vec<(u32, i32)>>>,
}

impl Process for Signals {
    fn resolve(&self, _binary: &str) -> Option<String> {
        None
    }

    fn exec(&self, _command: &str, _args: &[&str], _timeout_ms: Option<u64>) -> Result<ProcessResult, String> {
        Ok(ok(""))
    }

    fn run(&self, _command: &ProcessCommand) -> Result<ProcessResult, String> {
        Ok(ok(""))
    }

    fn signal_group(&self, pid: u32, signal: i32) -> bool {
        self.sent.lock().unwrap().push((pid, signal));
        true
    }
}

fn limited(timestamp: f64, next: f64) -> String {
    format!(r#"{{"type":"retry","timestamp":{timestamp},"nextRetryAt":{next},"error":{{"type":"provider.rate-limit","message":"limited","status":429}}}}"#)
}

#[test]
fn a_critic_whose_model_stays_rate_limited_is_stopped_early() {
    let signals = Signals::default();
    // A long wait stops it at once; the line may arrive in pieces.
    let watch = LimitWatch::new(&signals);
    watch.spawned(7);
    let line = format!("{}\n", limited(0.0, 900_000.0));
    let (head, tail) = line.split_at(20);
    watch.output(Stream::Stdout, head.as_bytes());
    assert!(!watch.stopped());
    watch.output(Stream::Stdout, tail.as_bytes());
    assert!(watch.stopped());
    watch.output(Stream::Stdout, line.as_bytes());
    assert_eq!(signals.sent.lock().unwrap().clone(), [(7, 15)]);
    // Short waits stop it on the third retry in a row; any other event starts the count again.
    let signals = Signals::default();
    let watch = LimitWatch::new(&signals);
    watch.spawned(8);
    let short = format!("{}\n", limited(0.0, 5_000.0));
    watch.output(Stream::Stdout, format!("{short}{short}{{\"type\":\"text\"}}\n{short}{short}").as_bytes());
    assert!(!watch.stopped());
    watch.output(Stream::Stderr, short.as_bytes());
    watch.note("anything");
    assert!(!watch.stopped());
    // A retry that names no wait counts all the same.
    watch.output(Stream::Stdout, b"{\"type\":\"retry\",\"error\":{\"type\":\"provider.rate-limit\",\"message\":\"limited\"}}\n");
    assert!(watch.stopped());
    // A watch that never learned the process id cannot stop it.
    let signals = Signals::default();
    let watch = LimitWatch::new(&signals);
    watch.output(Stream::Stdout, line.as_bytes());
    assert!(!watch.stopped());
    assert!(signals.sent.lock().unwrap().is_empty());
}

/// `Scripted`, streaming each launch's stdout to its watch under a process id and sending the signals it is asked to.
#[derive(Clone, Default)]
struct Streaming {
    inner: Scripted,
    sent: Arc<Mutex<Vec<(u32, i32)>>>,
}

impl Process for Streaming {
    fn resolve(&self, binary: &str) -> Option<String> {
        self.inner.resolve(binary)
    }

    fn exec(&self, command: &str, args: &[&str], timeout_ms: Option<u64>) -> Result<ProcessResult, String> {
        self.inner.exec(command, args, timeout_ms)
    }

    fn run(&self, command: &ProcessCommand) -> Result<ProcessResult, String> {
        self.inner.run(command)
    }

    fn run_watched(&self, command: &ProcessCommand, watch: &dyn LaunchWatch) -> Result<Launched, String> {
        let result = self.inner.run(command)?;
        watch.spawned(9);
        watch.output(Stream::Stdout, result.stdout.as_bytes());
        Ok(Launched { result, ending: Ending::default() })
    }

    fn signal_group(&self, pid: u32, signal: i32) -> bool {
        self.sent.lock().unwrap().push((pid, signal));
        true
    }
}

#[test]
fn a_review_the_watch_stopped_is_a_rate_limit_and_fan_out_may_fall_back() {
    let stdout = format!("{}\n", limited(0.0, 900_000.0));
    let process = Streaming { inner: Scripted::default().on("sbx-plan grants", Ok(ended(143, "", &stdout))), ..Streaming::default() };
    let files = FakeFiles::default();
    files.put("/bin/opencode", "");
    files.put("/c/prompt.md", "prompt");
    files.put("/h/.config/opencode/opencode.json", PROVIDERS);
    let fake = files.clone();
    let streaming = process.clone();
    let runtime = runtime_with(move || -> Box<dyn Files> { Box::new(fake.clone()) }, move || -> Box<dyn Process> { Box::new(streaming.clone()) }, &[("HOME", "/h"), ("PATH", "/bin"), ("AGENT_KIT_SANDBOX", "host")]);
    let roster = roster_critic();
    let report = opencode_review(&runtime, &launch(&roster, CriticToolset::OpenCode), &config()).unwrap();
    assert_eq!(failure(report.outcome), ("rate-limited".to_string(), "the critic was stopped early: its model stayed rate-limited (limited)".to_string()));
    assert_eq!(process.sent.lock().unwrap().clone(), [(9, 15)]);
}

#[test]
fn a_critic_whose_reply_held_no_block_gets_one_turn_to_write_it() {
    let block = "```json\\n{\\\"findings\\\":[],\\\"no_findings_reason\\\":\\\"fine\\\"}\\n```";
    let process = Scripted::default()
        .on("Your earlier reply", Ok(ok(&finished(block))))
        .on("sbx-plan grants", Ok(ok(&finished("Now let me write the JSON:"))));
    let (files, runtime) = machine(Some(PROVIDERS), process.clone(), &[]);
    let roster = roster_critic();
    let report = opencode_review(&runtime, &launch(&roster, CriticToolset::OpenCode), &config()).unwrap();
    assert!(matches!(report.outcome, CriticOutcome::Ok { cost_usd: Some(cost), .. } if (cost - 0.004).abs() < 1e-9), "{:?}", report.outcome);
    assert!((report.charged_usd - 0.004).abs() < 1e-9);
    assert_eq!(report.tokens, Some(CriticTokens { cached: 80.0, input: 280.0, output: 30.0 }));
    let asked = files.read_text("/c/continuation.md").unwrap();
    assert!(asked.starts_with("prompt\n\n---\n\n# Your earlier reply"), "{asked}");
    assert!(asked.contains("Now let me write the JSON:"), "{asked}");
    let saved = parse(&files.read_text("/c/result.json").unwrap()).unwrap();
    assert_eq!(saved.as_object().unwrap().get("turns"), Some(&model_gateway::json::Value::Num(2.0)));
    // With no budget left after the first turn, there is no second one.
    let mut poor = roster_critic();
    poor.max_price_usd = 0.002;
    let process = Scripted::default().on("sbx-plan grants", Ok(ok(&finished("Now let me write the JSON:"))));
    let (files, runtime) = machine(Some(PROVIDERS), process, &[]);
    let report = opencode_review(&runtime, &launch(&poor, CriticToolset::OpenCode), &config()).unwrap();
    assert_eq!(failure(report.outcome).0, "no-findings-block");
    assert!(files.read_text("/c/continuation.md").is_err());
    // A failure the model's own reply did not cause is not continued.
    let process = Scripted::default().on("sbx-plan grants", Ok(ProcessResult { timed_out: true, ..ok("") }));
    let (files, runtime) = machine(Some(PROVIDERS), process, &[]);
    assert_eq!(failure(opencode_review(&runtime, &launch(&roster, CriticToolset::OpenCode), &config()).unwrap().outcome).0, "timeout");
    assert!(files.read_text("/c/continuation.md").is_err());
}

#[test]
fn the_continuation_quotes_only_the_end_of_a_long_reply() {
    let long = format!("{}END", "x".repeat(7000));
    let asked = continuation_prompt(" prompt ", &long, "the reply has no ```json block");
    assert!(asked.contains("refused (the reply has no ```json block)"));
    assert!(asked.contains("END\n````"));
    assert!(!asked.contains(&"x".repeat(6000)));
}
