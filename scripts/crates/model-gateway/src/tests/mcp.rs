//! Tests for the model gateway's MCP server: it answers from the run index and result files the command line writes,
//! and starts runs and batches as detached gateways that it names the ids of.

use super::machine::{Machine, DEFAULTS};
use crate::json::{parse, Value};
use crate::mcp::{handle, run, serve, DEFAULT_LINES};
use crate::ports::{Process, ProcessCommand, ProcessResult};
use crate::run_events::{RunEvents, RunIdentity, RunStart};
use crate::tests::machine::{now_ms, sleeping, FakeProcess};
use std::sync::{Arc, Mutex};

fn start<'a>(machine: &'a Machine, id: &str, workflow: &str) -> RunEvents<'a> {
    start_as(machine, id, workflow, "pi")
}

fn run_dir(machine: &Machine, id: &str) -> String {
    format!("{}/state/agent-kit/model-gateway/runs/{id}", machine.sandbox.text())
}

fn start_as<'a>(machine: &'a Machine, id: &str, workflow: &str, client: &str) -> RunEvents<'a> {
    let dir = run_dir(machine, id);
    std::fs::create_dir_all(&dir).expect("run dir");
    let identity = RunIdentity { run_id: id.into(), workflow: workflow.into(), client: client.into(), model: "free/hy4-flash".into(), family: "tencent".into() };
    let index = crate::locations::run_index_path(&machine.runtime.env).expect("index path");
    RunEvents::start(machine.runtime.files.as_ref(), machine.runtime.clock.as_ref(), &dir, identity, &RunStart { mode: "read-only", time_limit_s: 900.0 }).indexed(Some(&index))
}

fn two_runs(machine: &Machine) {
    let first = start(machine, "r-one", "a");
    for n in 0..60 {
        first.diagnostic("stderr", "info", &format!("line {n}"));
    }
    first.finish(parse(r#"{"status":"ok","reason":null,"exit_code":0}"#).expect("JSON"));
    start(machine, "r-two", "b").finish(parse(r#"{"status":"failed","reason":"boom"}"#).expect("JSON"));
}

fn ask(machine: &Machine, request: &str) -> Value {
    parse(&handle(&machine.runtime, request).expect("a reply")).expect("JSON reply")
}

fn call(machine: &Machine, name: &str, arguments: &str) -> (bool, String) {
    let reply = ask(machine, &format!(r#"{{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{{"name":"{name}","arguments":{arguments}}}}}"#));
    let result = reply.as_object().and_then(|reply| reply.get("result")).and_then(Value::as_object).cloned().expect("a result");
    let text = match result.get("content") {
        Some(Value::Arr(blocks)) => blocks[0].as_object().and_then(|block| block.get("text")).and_then(Value::as_str).unwrap_or_default().to_string(),
        _ => String::new(),
    };
    (result.get("isError") == Some(&Value::Bool(true)), text)
}

#[test]
fn it_introduces_itself_lists_every_tool_with_both_schemas_and_ignores_notifications() {
    let machine = Machine::new(DEFAULTS);
    let init = ask(&machine, r#"{"jsonrpc":"2.0","id":"a","method":"initialize","params":{"protocolVersion":"2025-03-26"}}"#);
    let text = crate::json::compact(&init);
    assert!(text.contains(r#""id":"a""#) && text.contains("2025-03-26") && text.contains(r#""name":"model-gateway""#), "{text}");
    assert!(text.contains(r#""instructions":"Choose the cheapest worker"#), "{text}");
    assert!(crate::json::compact(&ask(&machine, r#"{"id":1,"method":"initialize"}"#)).contains("2024-11-05"));
    assert!(crate::json::compact(&ask(&machine, r#"{"id":2,"method":"ping"}"#)).contains(r#""result":{}"#));
    let listed = ask(&machine, r#"{"id":3,"method":"tools/list"}"#);
    let tools = match listed.as_object().and_then(|reply| reply.get("result")).and_then(Value::as_object).and_then(|result| result.get("tools")) {
        Some(Value::Arr(tools)) => tools.clone(),
        other => panic!("no tools: {other:?}"),
    };
    let names: Vec<&str> = tools.iter().filter_map(|tool| tool.as_object().and_then(|tool| tool.get("name")).and_then(Value::as_str)).collect();
    assert_eq!(names, ["models", "catalog", "usage", "run", "batch", "result", "answer", "cancel", "workflow", "worktrees_clean", "ps", "status", "logs", "tail"]);
    for tool in &tools {
        let tool = tool.as_object().expect("a tool");
        for schema in ["inputSchema", "outputSchema"] {
            let schema = tool.get(schema).and_then(Value::as_object).unwrap_or_else(|| panic!("{:?} has no {schema}", tool.get("name")));
            assert_eq!(schema.get("type").and_then(Value::as_str), Some("object"));
        }
        assert!(tool.get("description").and_then(Value::as_str).is_some_and(|text| text.len() > 40));
    }
    assert!(handle(&machine.runtime, r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#).is_none());
}

#[test]
fn bad_requests_get_the_json_rpc_errors() {
    let machine = Machine::new(DEFAULTS);
    for (request, code) in [("[1]", "-32600"), ("{nope", "-32700"), (r#"{"id":1}"#, "-32600"), (r#"{"id":1,"method":"nope"}"#, "-32601")] {
        let reply = crate::json::compact(&ask(&machine, request));
        assert!(reply.contains(code), "{request}: {reply}");
    }
}

#[test]
fn ps_status_and_logs_answer_what_the_command_line_prints() {
    let machine = Machine::new(DEFAULTS);
    two_runs(&machine);
    let (error, table) = call(&machine, "ps", "{}");
    assert!(!error && table.contains("r-one") && table.contains("r-two"), "{table}");
    let (_, table) = call(&machine, "ps", r#"{"workflow":"b","state":"failed","all":true,"limit":5,"ignored":1}"#);
    assert!(table.contains("r-two") && !table.contains("r-one"), "{table}");
    let (_, status) = call(&machine, "status", r#"{"run":"r-tw"}"#);
    assert!(status.contains("run_id: r-two") && status.contains("state: failed"), "{status}");
    let (_, logs) = call(&machine, "logs", r#"{"run":"r-one"}"#);
    assert_eq!(logs.lines().count(), DEFAULT_LINES);
    assert!(logs.contains("run.finished"), "the newest lines are kept");
    let (_, logs) = call(&machine, "logs", r#"{"run":"r-one","types":"run.finished","limit":999}"#);
    assert_eq!(logs.lines().count(), 1);
    let (_, logs) = call(&machine, "logs", r#"{"run":"r-one","limit":2}"#);
    assert_eq!(logs.lines().count(), 2);
    let (_, logs) = call(&machine, "logs", r#"{"run":"r-one","limit":0}"#);
    assert_eq!(logs.lines().count(), DEFAULT_LINES);
}

#[test]
fn tail_returns_the_latest_events_with_the_filters_and_never_follows() {
    let machine = Machine::new(DEFAULTS);
    two_runs(&machine);
    let (error, text) = call(&machine, "tail", r#"{"types":"run.finished","workflow":"a","run":"r-one","limit":3}"#);
    assert!(!error, "{text}");
    assert_eq!(text.lines().count(), 1);
    assert!(text.contains("r-one run.finished"), "{text}");
    let (_, text) = call(&machine, "tail", "{}");
    assert_eq!(text.lines().count(), crate::tail::LINES);
}

#[test]
fn a_failed_ask_is_a_tool_error_not_a_protocol_error() {
    let machine = Machine::new(DEFAULTS);
    let (error, text) = call(&machine, "status", r#"{"run":"nothing"}"#);
    assert!(error && text.contains("unknown-run"), "{text}");
    let (error, text) = call(&machine, "status", "{}");
    assert!(error && text.contains("invalid-input"), "{text}");
    let (error, text) = call(&machine, "nothing", r#"{}"#);
    assert!(error && text.contains("unknown tool: nothing"), "{text}");
    // The runs of a window that has none are an empty answer.
    let reply = ask(&machine, r#"{"id":1,"method":"tools/call"}"#);
    assert!(crate::json::compact(&reply).contains("unknown tool"));
}

#[test]
fn a_tail_that_the_command_refuses_is_a_tool_error() {
    let mut machine = Machine::new(DEFAULTS);
    machine.runtime.env.remove("HOME");
    machine.runtime.env.remove("XDG_STATE_HOME");
    let (error, text) = call(&machine, "tail", "{}");
    assert!(error && !text.is_empty(), "{text}");
}

#[test]
fn serve_answers_each_line_until_the_input_ends_and_run_refuses_arguments() {
    let machine = Machine::new(DEFAULTS);
    two_runs(&machine);
    let mut input = "\n{\"id\":1,\"method\":\"ping\"}\n{\"method\":\"notifications/initialized\"}\n{\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"ps\"}}\n".as_bytes();
    let mut out = Vec::new();
    assert_eq!(run(&[], &machine.runtime, &mut input, &mut out, &mut Vec::new()), 0);
    let lines: Vec<String> = String::from_utf8(out).expect("utf8").lines().map(str::to_string).collect();
    assert_eq!(lines.len(), 2);
    assert!(lines[1].contains("r-one"), "{}", lines[1]);
    let mut err = Vec::new();
    assert_eq!(run(&["--x".to_string()], &machine.runtime, &mut "".as_bytes(), &mut Vec::new(), &mut err), 1);
    assert!(String::from_utf8(err).expect("utf8").contains("takes no arguments"));
}

struct Broken;
impl std::io::Read for Broken {
    fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
        Err(std::io::Error::other("gone"))
    }
}
impl std::io::Write for Broken {
    fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
        Err(std::io::Error::other("closed"))
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn a_broken_pipe_ends_the_server_with_a_message() {
    let machine = Machine::new(DEFAULTS);
    assert!(serve(&machine.runtime, &mut std::io::BufReader::new(Broken), &mut Vec::new()).expect_err("read fails").starts_with("read:"));
    let mut err = Vec::new();
    assert_eq!(run(&[], &machine.runtime, &mut std::io::BufReader::new(Broken), &mut Vec::new(), &mut err), 1);
    assert!(String::from_utf8(err).expect("utf8").contains("read: gone"));
    assert!(serve(&machine.runtime, &mut "{\"id\":1,\"method\":\"ping\"}\n".as_bytes(), &mut Broken).expect_err("write fails").starts_with("write:"));
}

// ---- Starting runs and batches, and reading what they came to ----

/// A process port that starts nothing: it records each detached start, and answers for the program as a test scripts it.
#[derive(Clone, Default)]
struct Spawner {
    programs: FakeProcess,
    started: Arc<Mutex<Vec<(ProcessCommand, String, String)>>>,
    /// What the started program prints on stdout the moment it starts, and whether it is still alive afterwards.
    prints: Arc<Mutex<Option<String>>>,
    alive: Arc<Mutex<bool>>,
    /// Whether starting a program fails, as a machine out of processes would.
    fails: Arc<Mutex<bool>>,
}

impl Process for Spawner {
    fn spawn_detached(&self, command: &ProcessCommand, stdout: &str, stderr: &str) -> Result<u32, String> {
        if *self.fails.lock().expect("fails") {
            // The real runner opens its two files before it starts the program, so a failed start leaves them.
            std::fs::write(stdout, "").expect("the program's stdout");
            std::fs::write(stderr, "").expect("the program's stderr");
            return Err("no process left".to_string());
        }
        self.started.lock().expect("starts").push((command.clone(), stdout.to_string(), stderr.to_string()));
        std::fs::write(stdout, self.prints.lock().expect("prints").clone().unwrap_or_default()).expect("the program's stdout");
        std::fs::write(stderr, "").expect("the program's stderr");
        Ok(4242)
    }

    fn is_alive(&self, _pid: u32) -> bool {
        *self.alive.lock().expect("alive")
    }

    fn resolve(&self, binary: &str) -> Option<String> {
        self.programs.resolve(binary)
    }

    fn exec(&self, command: &str, args: &[&str], timeout_ms: Option<u64>) -> Result<ProcessResult, String> {
        self.programs.exec(command, args, timeout_ms)
    }

    fn run(&self, command: &ProcessCommand) -> Result<ProcessResult, String> {
        self.programs.run(command)
    }
}

fn spawning(alive: bool) -> (Machine, Spawner) {
    let spawner = Spawner { alive: Arc::new(Mutex::new(alive)), ..Spawner::default() };
    let machine = Machine::with_process(DEFAULTS, now_ms(), FakeProcess::default(), Box::new(spawner.clone()));
    (machine, spawner)
}

fn data(machine: &Machine, name: &str, arguments: &str) -> crate::json::Object {
    let reply = ask(machine, &format!(r#"{{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{{"name":"{name}","arguments":{arguments}}}}}"#));
    let result = reply.as_object().and_then(|reply| reply.get("result")).and_then(Value::as_object).cloned().expect("a result");
    assert_eq!(result.get("isError"), Some(&Value::Bool(false)), "{}", crate::json::compact(&Value::Obj(result.clone())));
    result.get("structuredContent").and_then(Value::as_object).cloned().expect("structured content")
}

fn text_of(object: &crate::json::Object, key: &str) -> String {
    object.get(key).and_then(Value::as_str).unwrap_or_default().to_string()
}

const RUN_INPUT: &str = r#"{"workflow":"w","client":"vibe","model":"glm-5-3","mode":"read-only","prompt":"read this","repo":"/r","rating":{"tier":"hard","reason":"a read across one repository"}}"#;

/// The same run without the rating every delegation a caller sends must carry.
const UNRATED_RUN_INPUT: &str = r#"{"workflow":"w","client":"vibe","model":"glm-5-3","mode":"read-only","prompt":"read this","repo":"/r"}"#;

#[test]
fn run_starts_a_detached_gateway_and_answers_with_the_id_it_named_within_the_settle_wait() {
    let (machine, spawner) = spawning(true);
    let (machine, slept) = sleeping(machine);
    let started = data(&machine, "run", RUN_INPUT);
    // The wait is the settle wait and no more: measured on the clock the machine keeps, not on the wall clock.
    assert_eq!(slept.lock().expect("sleeps").iter().sum::<u64>(), crate::mcp_spawn::SETTLE_MS);
    assert_eq!(text_of(&started, "status"), "started");
    assert_eq!(started.get("pid"), Some(&Value::Num(4242.0)));
    let id = text_of(&started, "run_id");
    let starts = spawner.started.lock().expect("starts");
    assert_eq!(starts.len(), 1);
    let (command, stdout, _) = &starts[0];
    // The same run the command line makes, with the id it names, and the input it was given: in a private file, never on the command line.
    assert_eq!(&command.args[..2], ["run", "--input"]);
    assert_eq!(command.args.len(), 3);
    assert!(!command.args.iter().any(|arg| arg.contains("read this")), "the prompt is on the command line: {:?}", command.args);
    assert_eq!(parse(&std::fs::read_to_string(&command.args[2]).expect("the input file")).expect("the input"), parse(RUN_INPUT).expect("the input"));
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&command.args[2]).expect("input file").permissions().mode() & 0o777, 0o600);
    }
    assert_eq!(command.env.get("MODEL_GATEWAY_RUN_ID"), Some(&id));
    assert_eq!(command.env.get("MODEL_GATEWAY_REMOVE_INPUT").map(String::as_str), Some("1"));
    assert!(stdout.ends_with(&format!("mcp-spawns/{id}.json")), "{stdout}");
}

#[test]
fn a_started_run_the_gateway_refuses_comes_back_as_its_refusal() {
    let (machine, spawner) = spawning(false);
    *spawner.prints.lock().expect("prints") = Some(r#"{"status":"error","code":"policy-refused","message":"no code may go to that family"}"#.to_string());
    let (error, text) = call(&machine, "run", RUN_INPUT);
    assert!(error && text.starts_with("policy-refused: no code may go"), "{text}");
}

#[test]
fn run_and_batch_need_their_essentials_before_anything_starts() {
    let (machine, spawner) = spawning(true);
    for (tool, arguments) in [("run", r#"{"workflow":"w"}"#), ("run", r#"{"prompt":"p"}"#), ("batch", r#"{"workflow":"w"}"#), ("batch", r#"{"workflow":"w","delegations":[]}"#), ("batch", r#"{"delegations":[{"id":"a"}]}"#)] {
        let (error, text) = call(&machine, tool, arguments);
        assert!(error && text.starts_with("invalid-input"), "{tool} {arguments}: {text}");
    }
    assert!(spawner.started.lock().expect("starts").is_empty());
}

#[test]
fn batch_starts_a_detached_gateway_and_answers_with_the_batch_id_and_the_delegations() {
    let (machine, spawner) = spawning(true);
    let plan = r#"{"workflow":"w","delegations":[{"id":"a","prompt":"x","client":"vibe","model":"m","rating":{"tier":"hard","reason":"a"}},{"id":"b","depends_on":["a"],"prompt":"y","rating":{"tier":"routine","reason":"b"}}]}"#;
    let started = data(&machine, "batch", plan);
    assert_eq!(text_of(&started, "status"), "started");
    let id = text_of(&started, "batch_id");
    assert!(id.starts_with("batch-"));
    assert_eq!(started.get("delegations"), Some(&parse(r#"["a","b"]"#).expect("ids")));
    let starts = spawner.started.lock().expect("starts");
    assert_eq!(&starts[0].0.args[..2], ["batch", "--input"]);
    assert_eq!(starts[0].0.env.get("MODEL_GATEWAY_BATCH_ID"), Some(&id));
    assert!(!starts[0].0.env.contains_key("MODEL_GATEWAY_RUN_ID"));
}

#[test]
fn result_gives_the_result_document_of_a_finished_run_and_nothing_yet_for_one_that_goes() {
    let machine = Machine::new(DEFAULTS);
    let finished = start_as(&machine, "r-write", "w", "claude");
    let document = r#"{"status":"ok","run_id":"r-write","summary":"done","write":{"worktree":"/wt","branch":"b","staged_files":["a.rs"],"check":{"command":"cargo test","exit_code":0},"inner_check":{"rounds":2},"brief":{"file":"delegate-brief.md"}}}"#;
    machine.write_at(&format!("{}/result.json", run_dir(&machine, "r-write")), document);
    finished.finish(parse(r#"{"status":"ok","reason":null,"exit_code":0}"#).expect("JSON"));
    let _going = start_as(&machine, "r-going", "w", "claude");
    let done = data(&machine, "result", r#"{"run":"r-wr"}"#);
    assert_eq!((text_of(&done, "state").as_str(), done.get("finished")), ("ok", Some(&Value::Bool(true))));
    assert_eq!(done.get("result"), Some(&parse(document).expect("document")));
    assert_eq!(done.get("run").and_then(Value::as_object).map(|run| text_of(run, "run_id")).as_deref(), Some("r-write"));
    let going = data(&machine, "result", r#"{"run":"r-going"}"#);
    assert_eq!((text_of(&going, "state").as_str(), going.get("finished"), going.get("result")), ("running", Some(&Value::Bool(false)), Some(&Value::Null)));
    let (error, text) = call(&machine, "result", r#"{"run":"nothing"}"#);
    assert!(error && text.contains("unknown-run"), "{text}");
    let (error, text) = call(&machine, "result", "{}");
    assert!(error && text.contains("invalid-input"), "{text}");
}

#[test]
fn result_of_a_run_that_has_not_written_yet_is_starting_and_of_a_refused_one_is_the_refusal() {
    let (machine, spawner) = spawning(true);
    let started = data(&machine, "run", RUN_INPUT);
    let id = text_of(&started, "run_id");
    let starting = data(&machine, "result", &format!(r#"{{"run":"{id}"}}"#));
    assert_eq!((text_of(&starting, "state").as_str(), starting.get("finished")), ("starting", Some(&Value::Bool(false))));
    let out = spawner.started.lock().expect("starts")[0].1.clone();
    std::fs::write(&out, r#"{"status":"error","code":"cap-exceeded","message":"over the cap"}"#).expect("the refusal");
    let refused = data(&machine, "result", &format!(r#"{{"run":"{id}"}}"#));
    assert_eq!(text_of(&refused, "state"), "refused");
    let result = refused.get("result").and_then(Value::as_object).expect("the refusal");
    assert_eq!((text_of(result, "code").as_str(), text_of(result, "message").as_str()), ("cap-exceeded", "over the cap"));
}

#[test]
fn result_of_a_batch_is_its_document_once_printed_and_its_runs_while_it_goes() {
    let (machine, spawner) = spawning(true);
    let id = text_of(&data(&machine, "batch", r#"{"workflow":"w","delegations":[{"id":"a","prompt":"x","rating":{"tier":"routine","reason":"a"}}]}"#), "batch_id");
    let member = start(&machine, "r-member", "w");
    member.record("batch", parse(&format!(r#"{{"batch_id":"{id}","delegation":"a"}}"#)).expect("JSON"));
    start(&machine, "r-other", "w");
    let going = data(&machine, "result", &format!(r#"{{"batch":"{id}"}}"#));
    assert_eq!((text_of(&going, "state").as_str(), going.get("result")), ("running", Some(&Value::Null)));
    let Some(Value::Arr(runs)) = going.get("runs") else { panic!("no runs") };
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].as_object().map(|run| text_of(run, "run_id")).as_deref(), Some("r-member"));
    let out = spawner.started.lock().expect("starts")[0].1.clone();
    std::fs::write(&out, format!("{{\n  \"batch_id\": \"{id}\",\n  \"status\": \"ok\"\n}}\n")).expect("the batch");
    let done = data(&machine, "result", &format!(r#"{{"batch":"{id}"}}"#));
    assert_eq!(text_of(&done, "state"), "finished");
    assert_eq!(done.get("result").and_then(Value::as_object).map(|result| text_of(result, "status")).as_deref(), Some("ok"));
    let (error, text) = call(&machine, "result", r#"{"batch":"batch-unknown"}"#);
    assert!(error && text.contains("unknown-batch"), "{text}");
}

const VIBE_JOURNAL: &str = r#"[{"content":[{"text":"vibe says done"}],"role":"assistant","type":"message"}]"#;
const CLAUDE_RESULT: &str = r#"{"is_error":false,"result":"claude says fine","total_cost_usd":0.042,"type":"result","usage":{"input_tokens":10,"output_tokens":40}}"#;
const CODEX_STREAM: &str = r#"{"item":{"id":"item_0","text":"codex says so","type":"agent_message"},"type":"item.completed"}
{"type":"turn.completed","usage":{"cached_input_tokens":1,"input_tokens":10,"output_tokens":2}}"#;

#[test]
fn answer_is_just_the_final_text_from_the_output_stream_of_vibe_claude_and_codex() {
    let machine = Machine::new(DEFAULTS);
    for (client, output, answer) in [("vibe", VIBE_JOURNAL, "vibe says done"), ("claude", CLAUDE_RESULT, "claude says fine"), ("codex", CODEX_STREAM, "codex says so")] {
        let run = start_as(&machine, &format!("r-{client}"), "w", client);
        machine.write_at(&format!("{}/output.json", run_dir(&machine, &format!("r-{client}"))), output);
        run.finish(parse(r#"{"status":"ok","reason":null,"exit_code":0}"#).expect("JSON"));
        let reply = data(&machine, "answer", &format!(r#"{{"run":"r-{client}"}}"#));
        assert_eq!(text_of(&reply, "answer"), answer, "{client}");
        assert_eq!((text_of(&reply, "client"), text_of(&reply, "state")), (client.to_string(), "ok".to_string()));
        let (error, text) = call(&machine, "answer", &format!(r#"{{"run":"r-{client}"}}"#));
        assert!(!error && text == answer, "{client}: {text}");
    }
}

#[test]
fn answer_is_null_while_the_run_goes_and_when_its_output_holds_none() {
    let machine = Machine::new(DEFAULTS);
    let going = start_as(&machine, "r-going", "w", "claude");
    machine.write_at(&format!("{}/output.json", run_dir(&machine, "r-going")), CLAUDE_RESULT);
    let reply = data(&machine, "answer", r#"{"run":"r-going"}"#);
    assert_eq!((reply.get("answer"), reply.get("finished")), (Some(&Value::Null), Some(&Value::Bool(false))));
    going.finish(parse(r#"{"status":"failed","reason":"boom"}"#).expect("JSON"));
    machine.write_at(&format!("{}/output.json", run_dir(&machine, "r-going")), "not a stream");
    let reply = data(&machine, "answer", r#"{"run":"r-going"}"#);
    assert_eq!((reply.get("answer"), text_of(&reply, "state").as_str()), (Some(&Value::Null), "failed"));
    let (error, text) = call(&machine, "answer", r#"{"run":"nothing"}"#);
    assert!(error && text.contains("unknown-run"), "{text}");
}

#[test]
fn ps_and_status_filter_by_workflow_state_and_batch() {
    let machine = Machine::new(DEFAULTS);
    let first = start(&machine, "r-one", "a");
    first.record("batch", parse(r#"{"batch_id":"batch-1","delegation":"x"}"#).expect("JSON"));
    first.finish(parse(r#"{"status":"ok","reason":null,"exit_code":0}"#).expect("JSON"));
    let second = start(&machine, "r-two", "a");
    second.record("batch", parse(r#"{"batch_id":"batch-1","delegation":"y"}"#).expect("JSON"));
    start(&machine, "r-three", "b").finish(parse(r#"{"status":"failed","reason":"boom"}"#).expect("JSON"));
    let (_, table) = call(&machine, "ps", r#"{"batch":"batch-1"}"#);
    assert!(table.contains("r-one") && table.contains("r-two") && !table.contains("r-three"), "{table}");
    let (_, table) = call(&machine, "ps", r#"{"batch":"batch-1","state":"running"}"#);
    assert!(table.contains("r-two") && !table.contains("r-one"), "{table}");
    let ps = data(&machine, "ps", r#"{"workflow":"b"}"#);
    let Some(Value::Arr(runs)) = ps.get("runs") else { panic!("no runs") };
    assert_eq!(runs.len(), 1);
    let by_batch = data(&machine, "status", r#"{"batch":"batch-1"}"#);
    let counts = by_batch.get("counts").and_then(Value::as_object).expect("counts");
    assert_eq!((counts.get("ok"), counts.get("running")), (Some(&Value::Num(1.0)), Some(&Value::Num(1.0))));
    assert_eq!(by_batch.get("runs").and_then(|runs| if let Value::Arr(runs) = runs { Some(runs.len()) } else { None }), Some(2));
    let one = data(&machine, "status", r#"{"run":"r-three"}"#);
    assert_eq!(one.get("run").and_then(Value::as_object).map(|run| text_of(run, "state")).as_deref(), Some("failed"));
    let (error, text) = call(&machine, "status", "{}");
    assert!(error && text.contains("invalid-input"), "{text}");
}

#[test]
fn logs_and_tail_answer_with_their_lines_as_structured_content_too() {
    let machine = Machine::new(DEFAULTS);
    two_runs(&machine);
    let logs = data(&machine, "logs", r#"{"run":"r-one","limit":3}"#);
    let Some(Value::Arr(lines)) = logs.get("lines") else { panic!("no lines") };
    assert_eq!(lines.len(), 3);
    let tail = data(&machine, "tail", r#"{"run":"r-two","types":"run.finished"}"#);
    let Some(Value::Arr(lines)) = tail.get("lines") else { panic!("no lines") };
    assert_eq!(lines.len(), 1);
}

#[test]
fn workflow_start_list_and_end_and_worktrees_clean_answer_as_the_command_line_does() {
    let machine = Machine::new(DEFAULTS);
    let started = data(&machine, "workflow", r#"{"action":"start","name":"w-mcp"}"#);
    assert_eq!(started.get("workflow").and_then(Value::as_object).map(|workflow| text_of(workflow, "name")).as_deref(), Some("w-mcp"));
    let listed = data(&machine, "workflow", r#"{"action":"list"}"#);
    let Some(Value::Arr(workflows)) = listed.get("workflows") else { panic!("no workflows") };
    assert_eq!(workflows.len(), 1);
    let ended = data(&machine, "workflow", r#"{"action":"end","name":"w-mcp"}"#);
    assert!(ended.get("workflow").and_then(Value::as_object).is_some_and(|workflow| workflow.get("ended_at").is_some() || workflow.get("ended").is_some()), "{}", crate::json::compact(&Value::Obj(ended)));
    let (error, text) = call(&machine, "workflow", r#"{"action":"dance"}"#);
    assert!(error && text.contains("invalid-input"), "{text}");
    for arguments in [r#"{"all":true}"#, r#"{"all":true,"confirm":false}"#, r#"{"all":true,"confirm":"yes"}"#] {
        let (error, text) = call(&machine, "worktrees_clean", arguments);
        assert!(error && text.starts_with("confirmation-required"), "{arguments}: {text}");
    }
    let cleaned = data(&machine, "worktrees_clean", r#"{"all":true,"confirm":true}"#);
    assert_eq!(text_of(&cleaned, "status"), "ok");
    let (error, text) = call(&machine, "worktrees_clean", "{}");
    assert!(error && text.contains("invalid-input"), "{text}");
}

#[test]
fn cancel_of_a_finished_run_says_it_had_finished_and_of_an_unknown_one_is_an_error() {
    let machine = Machine::new(DEFAULTS);
    two_runs(&machine);
    let (error, text) = call(&machine, "cancel", r#"{"run":"r-one"}"#);
    assert!(error && text.starts_with("confirmation-required"), "{text}");
    let cancelled = data(&machine, "cancel", r#"{"run":"r-one","confirm":true}"#);
    assert!(crate::json::compact(&Value::Obj(cancelled)).contains("finished"));
    let (error, text) = call(&machine, "cancel", r#"{"run":"nothing","confirm":true}"#);
    assert!(error && text.contains("unknown-run"), "{text}");
}

#[test]
fn models_catalog_and_usage_answer_with_the_documents_the_command_line_prints() {
    let machine = Machine::new(DEFAULTS);
    let usage = data(&machine, "usage", r#"{"days":3}"#);
    assert!(usage.get("clients").is_some() || usage.get("days").is_some(), "{}", crate::json::compact(&Value::Obj(usage)));
    let models = data(&machine, "models", r#"{"free":true}"#);
    assert!(models.get("models").is_some() || models.get("policy").is_some(), "{}", crate::json::compact(&Value::Obj(models)));
    // The catalogue needs the proxy; without one the tool reports why instead of failing the protocol.
    let reply = ask(&machine, r#"{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"catalog","arguments":{}}}"#);
    assert!(crate::json::compact(&reply).contains(r#""result""#));
}

#[test]
fn the_server_will_not_start_in_a_delegates_environment() {
    let mut machine = Machine::new(DEFAULTS);
    machine.runtime.env.insert(crate::launchers::DELEGATION_MARK.to_string(), "1".to_string());
    let mut err = Vec::new();
    let mut out = Vec::new();
    assert_eq!(run(&[], &machine.runtime, &mut "{\"id\":1,\"method\":\"ping\"}\n".as_bytes(), &mut out, &mut err), 1);
    assert!(out.is_empty());
    assert!(String::from_utf8(err).expect("utf8").contains("gateway-mcp-in-sandbox"));
}

// ---- Ids that lead to the outcome, states of starts that went wrong, and the files a start leaves ----

fn spawn_file(machine: &Machine, id: &str, ending: &str) -> String {
    format!("{}/state/agent-kit/model-gateway/mcp-spawns/{id}.{ending}", machine.sandbox.text())
}

#[test]
fn plain_id_rejects_dots_slashes_the_empty_id_and_the_long_id() {
    use crate::mcp_spawn::plain_id;
    for good in ["r-1", "batch-20261103T120000Z-ab12", "a.b_c-D9", "x"] {
        assert!(plain_id(good), "{good}");
    }
    for bad in ["", ".", "..", ".hidden", "../x", "a/b", "a b", "a\\b", "é", &"x".repeat(97)] {
        assert!(!plain_id(bad), "{bad:?}");
    }
    assert!(plain_id(&"x".repeat(96)));
}

#[test]
fn result_and_answer_follow_the_id_run_answered_with_to_the_last_attempt_of_an_escalated_delegation() {
    let (machine, _spawner) = spawning(true);
    let id = text_of(&data(&machine, "run", RUN_INPUT), "run_id");
    // The first attempt got the named id and failed; the escalation ran a second under a fresh id, which the first is linked to.
    let first = start_as(&machine, &id, "w", "claude");
    first.finish(parse(r#"{"status":"failed","reason":"boom"}"#).expect("JSON"));
    let second = start_as(&machine, "r-second", "w", "claude");
    machine.write_at(&format!("{}/output.json", run_dir(&machine, "r-second")), CLAUDE_RESULT);
    // While the second goes, the client's id shows the second, running, and not the first attempt's failure.
    crate::mcp_spawn::note_attempt(&machine.runtime, &id, "r-second");
    let going = data(&machine, "result", &format!(r#"{{"run":"{id}"}}"#));
    assert_eq!((text_of(&going, "run_id").as_str(), text_of(&going, "state").as_str(), text_of(&going, "requested")), ("r-second", "running", id.clone()));
    second.finish(parse(r#"{"status":"ok","reason":null,"exit_code":0}"#).expect("JSON"));
    let done = data(&machine, "result", &format!(r#"{{"run":"{id}"}}"#));
    assert_eq!((text_of(&done, "run_id").as_str(), text_of(&done, "state").as_str(), done.get("finished")), ("r-second", "ok", Some(&Value::Bool(true))));
    let answer = data(&machine, "answer", &format!(r#"{{"run":"{id}"}}"#));
    assert_eq!((text_of(&answer, "answer").as_str(), text_of(&answer, "run_id").as_str()), ("claude says fine", "r-second"));
    let status = data(&machine, "status", &format!(r#"{{"run":"{id}"}}"#));
    assert_eq!(status.get("run").and_then(Value::as_object).map(|run| text_of(run, "run_id")).as_deref(), Some("r-second"));
    // A finished run's document names its last attempt too, with no link file.
    std::fs::remove_file(spawn_file(&machine, &id, "last")).expect("the link");
    std::fs::write(spawn_file(&machine, &id, "json"), r#"{"status":"ok","run_id":"r-second","attempts":2}"#).expect("the document");
    assert_eq!(text_of(&data(&machine, "result", &format!(r#"{{"run":"{id}"}}"#)), "run_id"), "r-second");
}

#[test]
fn a_later_attempt_is_linked_to_the_id_the_client_holds_by_allot() {
    let (mut machine, _spawner) = spawning(true);
    machine.runtime.env.insert("MODEL_GATEWAY_RUN_ID".to_string(), "r-named".to_string());
    let runs = crate::run_command::RunCommand { runtime: &machine.runtime };
    let (_, first) = runs.allot(None, now_ms()).expect("the named id");
    assert_eq!(first, "r-named");
    std::fs::create_dir_all(run_dir(&machine, "r-named")).expect("the first attempt's directory");
    let (_, second) = runs.allot(None, now_ms()).expect("a fresh id");
    assert_ne!(second, "r-named");
    assert_eq!(crate::mcp_spawn::latest_attempt(&machine.runtime, "r-named"), second);
}

#[test]
fn a_delegation_that_ends_unavailable_is_reported_as_unavailable_not_starting() {
    let (machine, spawner) = spawning(true);
    let id = text_of(&data(&machine, "run", RUN_INPUT), "run_id");
    let out = spawner.started.lock().expect("starts")[0].1.clone();
    std::fs::write(&out, r#"{"status":"unavailable","reason":"no permitted client model could start"}"#).expect("the document");
    let result = data(&machine, "result", &format!(r#"{{"run":"{id}"}}"#));
    assert_eq!((text_of(&result, "state").as_str(), result.get("finished")), ("unavailable", Some(&Value::Bool(true))));
    assert_eq!(result.get("result").and_then(Value::as_object).map(|document| text_of(document, "status")).as_deref(), Some("unavailable"));
    let answer = data(&machine, "answer", &format!(r#"{{"run":"{id}"}}"#));
    assert_eq!((text_of(&answer, "state").as_str(), answer.get("answer")), ("unavailable", Some(&Value::Null)));
}

#[test]
fn a_started_run_that_dies_without_a_document_is_lost_and_one_that_goes_is_starting() {
    let (machine, spawner) = spawning(true);
    let id = text_of(&data(&machine, "run", RUN_INPUT), "run_id");
    let starting = data(&machine, "result", &format!(r#"{{"run":"{id}"}}"#));
    assert_eq!(text_of(&starting, "state"), "starting");
    // Killed by a signal: no document, nothing on stderr.
    *spawner.alive.lock().expect("alive") = false;
    let lost = data(&machine, "result", &format!(r#"{{"run":"{id}"}}"#));
    assert_eq!((text_of(&lost, "state").as_str(), lost.get("finished")), ("lost", Some(&Value::Bool(true))));
    // Dead with a message on stderr: the message is in the result, as a state and not as an error.
    let err = spawner.started.lock().expect("starts")[0].2.clone();
    std::fs::write(&err, "thread main panicked\n").expect("stderr");
    let lost = data(&machine, "result", &format!(r#"{{"run":"{id}"}}"#));
    let message = lost.get("result").and_then(Value::as_object).map(|document| text_of(document, "message")).unwrap_or_default();
    assert!(text_of(&lost, "state") == "lost" && message.contains("panicked"), "{message}");
    // The pending run answers `status`, `logs` and `answer` too, instead of an unknown run.
    let status = data(&machine, "status", &format!(r#"{{"run":"{id}"}}"#));
    assert_eq!(status.get("run").and_then(Value::as_object).map(|run| text_of(run, "state")).as_deref(), Some("lost"));
    let logs = data(&machine, "logs", &format!(r#"{{"run":"{id}"}}"#));
    assert_eq!((logs.get("lines"), text_of(&logs, "state").as_str()), (Some(&Value::Arr(Vec::new())), "lost"));
    let answer = data(&machine, "answer", &format!(r#"{{"run":"{id}"}}"#));
    assert_eq!((answer.get("answer"), text_of(&answer, "state").as_str()), (Some(&Value::Null), "lost"));
}

#[test]
fn a_run_that_is_alive_and_unlisted_is_starting_for_status_logs_and_answer_and_an_empty_run_is_an_error() {
    let (machine, _spawner) = spawning(true);
    let id = text_of(&data(&machine, "run", RUN_INPUT), "run_id");
    for tool in ["status", "logs", "answer"] {
        let reply = data(&machine, tool, &format!(r#"{{"run":"{id}"}}"#));
        let state = reply.get("state").cloned().or_else(|| reply.get("run").and_then(Value::as_object).and_then(|run| run.get("state")).cloned());
        assert_eq!(state, Some(Value::str("starting")), "{tool}");
    }
    for tool in ["logs", "answer", "result"] {
        let (error, text) = call(&machine, tool, r#"{"run":""}"#);
        assert!(error && text.starts_with("invalid-input"), "{tool}: {text}");
    }
    // An empty `run` is no run: the filters of the same call decide, and with none the call is refused.
    let (error, text) = call(&machine, "status", r#"{"run":""}"#);
    assert!(error && text.starts_with("invalid-input"), "{text}");
    two_runs(&machine);
    let by_workflow = data(&machine, "status", r#"{"run":"","workflow":"a"}"#);
    assert_eq!(by_workflow.get("runs").map(|runs| matches!(runs, Value::Arr(items) if items.len() == 1)), Some(true));
}

#[test]
fn a_batch_that_dies_or_is_refused_is_a_document_with_a_state_and_reads_stderr_too() {
    let (machine, spawner) = spawning(true);
    let id = text_of(&data(&machine, "batch", r#"{"workflow":"w","delegations":[{"id":"a","prompt":"x","rating":{"tier":"routine","reason":"a"}}]}"#), "batch_id");
    *spawner.alive.lock().expect("alive") = false;
    let (out, err) = {
        let starts = spawner.started.lock().expect("starts");
        (starts[0].1.clone(), starts[0].2.clone())
    };
    let lost = data(&machine, "result", &format!(r#"{{"batch":"{id}"}}"#));
    assert_eq!((text_of(&lost, "state").as_str(), lost.get("finished")), ("lost", Some(&Value::Bool(true))));
    std::fs::write(&err, "out of memory\n").expect("stderr");
    let lost = data(&machine, "result", &format!(r#"{{"batch":"{id}"}}"#));
    assert!(lost.get("result").and_then(Value::as_object).is_some_and(|document| text_of(document, "message").contains("out of memory")));
    // A refused batch has the shape of a refused run: a document with state refused and the refusal as its result.
    std::fs::write(&out, r#"{"status":"error","code":"plan-invalid","message":"depends_on names nothing"}"#).expect("the refusal");
    let refused = data(&machine, "result", &format!(r#"{{"batch":"{id}"}}"#));
    assert_eq!((text_of(&refused, "state").as_str(), refused.get("finished")), ("refused", Some(&Value::Bool(true))));
    assert_eq!(refused.get("result").and_then(Value::as_object).map(|document| text_of(document, "code")).as_deref(), Some("plan-invalid"));
}

#[test]
fn status_counts_every_run_the_filter_selects_and_cuts_only_the_list_to_the_limit() {
    let machine = Machine::new(DEFAULTS);
    for n in 0..3 {
        start(&machine, &format!("r-{n}"), "w").finish(parse(r#"{"status":"ok","reason":null,"exit_code":0}"#).expect("JSON"));
    }
    let status = data(&machine, "status", r#"{"workflow":"w","limit":1}"#);
    assert_eq!(status.get("runs").map(|runs| matches!(runs, Value::Arr(items) if items.len() == 1)), Some(true));
    assert_eq!(status.get("counts").and_then(Value::as_object).and_then(|counts| counts.get("ok")), Some(&Value::Num(3.0)));
    assert_eq!(status.get("total"), Some(&Value::Num(3.0)));
}

#[test]
fn a_batch_older_than_a_day_is_still_found_by_status() {
    let machine = Machine::new(DEFAULTS);
    let old = start(&machine, "r-old", "w");
    old.record("batch", parse(r#"{"batch_id":"batch-old","delegation":"x"}"#).expect("JSON"));
    old.finish(parse(r#"{"status":"ok","reason":null,"exit_code":0}"#).expect("JSON"));
    let found = data(&machine, "status", r#"{"batch":"batch-old"}"#);
    assert_eq!(found.get("runs").map(|runs| matches!(runs, Value::Arr(items) if items.len() == 1)), Some(true));
}

#[test]
fn a_failed_start_and_a_refused_start_leave_no_files_and_a_finished_result_clears_the_rest() {
    let (machine, spawner) = spawning(true);
    *spawner.fails.lock().expect("fails") = true;
    let (error, text) = call(&machine, "run", RUN_INPUT);
    assert!(error && text.contains("could not be started"), "{text}");
    let dir = format!("{}/state/agent-kit/model-gateway/mcp-spawns", machine.sandbox.text());
    assert!(std::fs::read_dir(&dir).map_or(true, |mut entries| entries.next().is_none()), "a failed start left files in {dir}");
    *spawner.fails.lock().expect("fails") = false;
    // A refusal the program printed within the wait is returned as the error, and its files go.
    *spawner.prints.lock().expect("prints") = Some(r#"{"status":"error","code":"policy-refused","message":"no"}"#.to_string());
    *spawner.alive.lock().expect("alive") = false;
    let (error, _) = call(&machine, "run", RUN_INPUT);
    assert!(error);
    assert!(std::fs::read_dir(&dir).map_or(true, |mut entries| entries.next().is_none()), "a refused start left files in {dir}");
    // A run that went: its input, stderr and pid files go once its result has been read finished.
    *spawner.prints.lock().expect("prints") = None;
    *spawner.alive.lock().expect("alive") = true;
    let id = text_of(&data(&machine, "run", RUN_INPUT), "run_id");
    for ending in ["in", "err", "pid"] {
        assert!(std::path::Path::new(&spawn_file(&machine, &id, ending)).exists(), "{ending}");
    }
    start_as(&machine, &id, "w", "claude").finish(parse(r#"{"status":"ok","reason":null,"exit_code":0}"#).expect("JSON"));
    data(&machine, "result", &format!(r#"{{"run":"{id}"}}"#));
    for ending in ["in", "err", "pid"] {
        assert!(!std::path::Path::new(&spawn_file(&machine, &id, ending)).exists(), "{ending} outlived the read");
    }
}

#[test]
fn gc_and_worktrees_clean_remove_what_the_starts_left_past_the_retention() {
    let (machine, _spawner) = spawning(true);
    let id = text_of(&data(&machine, "run", RUN_INPUT), "run_id");
    let dir = format!("{}/state/agent-kit/model-gateway/mcp-spawns", machine.sandbox.text());
    // Fresh files are kept by a sweep with the retention's cutoff, and removed by one that is past them.
    let cutoff = now_ms() - 30 * 86_400_000;
    assert!(crate::mcp_spawn::sweep(&machine.runtime, cutoff, false).is_empty());
    let would = crate::mcp_spawn::sweep(&machine.runtime, i64::MAX, true);
    assert!(!would.is_empty() && std::path::Path::new(&spawn_file(&machine, &id, "in")).exists(), "a dry sweep removes nothing");
    let gc = crate::run_status::gc(&crate::json::Object::new(), &machine.runtime).expect("gc");
    assert!(gc.as_object().is_some_and(|object| object.get("spawn_files_removed").is_some()));
    let removed = crate::mcp_spawn::sweep(&machine.runtime, i64::MAX, false);
    assert!(removed.len() >= 3, "{removed:?}");
    assert!(std::fs::read_dir(&dir).map_or(true, |mut entries| entries.next().is_none()));
}

// ---- The server inside a delegation ----

#[test]
fn the_server_refuses_inside_a_run_home_though_the_mark_is_unset() {
    let mut machine = Machine::new(DEFAULTS);
    let run = format!("{}/state/agent-kit/model-gateway/runs/r-in", machine.sandbox.text());
    std::fs::create_dir_all(format!("{run}/client-home/.config")).expect("a run home");
    crate::gateway_mcp::mark_run(machine.runtime.files.as_ref(), &run).expect("the marker");
    // `env -u AGENT_KIT_DELEGATION`: the mark is gone, HOME or any other variable still names the home (or a directory below it).
    for variable in ["HOME", "VIBE_HOME", "XDG_CONFIG_HOME"] {
        machine.runtime.env.insert(variable.to_string(), format!("{run}/client-home/.config"));
        let mut err = Vec::new();
        assert_eq!(run_mcp(&machine, &mut err), 1, "{variable}");
        let err = String::from_utf8(err).expect("utf8");
        assert!(err.contains("gateway-mcp-in-sandbox") && err.contains("run home"), "{variable}: {err}");
        machine.runtime.env.remove(variable);
        machine.runtime.env.insert("HOME".to_string(), format!("{}/home", machine.sandbox.text()));
    }
    // Once the launch has ended the marker is gone and the same environment serves again.
    machine.runtime.env.insert("HOME".to_string(), format!("{run}/client-home"));
    crate::gateway_mcp::unmark_run(machine.runtime.files.as_ref(), &run);
    assert_eq!(run_mcp(&machine, &mut Vec::new()), 0);
}

fn run_mcp(machine: &Machine, err: &mut Vec<u8>) -> i32 {
    run(&[], &machine.runtime, &mut "{\"id\":1,\"method\":\"ping\"}\n".as_bytes(), &mut Vec::new(), err)
}

/// A process port that answers `ps` for a process tree.
struct Tree(&'static str);

impl Process for Tree {
    fn resolve(&self, _binary: &str) -> Option<String> {
        None
    }
    fn exec(&self, command: &str, args: &[&str], _timeout_ms: Option<u64>) -> Result<ProcessResult, String> {
        assert_eq!(command, "/bin/ps");
        assert!(args.contains(&"-p"));
        Ok(ProcessResult { stdout: format!("{}\n", self.0), stderr: String::new(), exit_code: 0, timed_out: false })
    }
    fn run(&self, _command: &ProcessCommand) -> Result<ProcessResult, String> {
        Err("no".to_string())
    }
}

#[test]
fn the_server_refuses_below_a_gateway_that_runs_delegations_and_serves_below_anything_else() {
    // Every process of the fake tree has parent 777 and this command line, so the walk meets it at the first parent.
    let delegating = Machine::with_process(DEFAULTS, now_ms(), FakeProcess::default(), Box::new(Tree("777 /usr/local/bin/model-gateway run --input /x/y.in")));
    let mut err = Vec::new();
    assert_eq!(run_mcp(&delegating, &mut err), 1);
    assert!(String::from_utf8(err).expect("utf8").contains("running delegations"));
    for line in ["777 /usr/local/bin/claude --resume", "777 /usr/local/bin/model-gateway mcp", "777 /usr/bin/zsh -l"] {
        let owner = Machine::with_process(DEFAULTS, now_ms(), FakeProcess::default(), Box::new(Tree(line)));
        assert_eq!(run_mcp(&owner, &mut Vec::new()), 0, "{line}");
    }
}

#[test]
fn a_gateway_the_server_started_deletes_its_input_file_after_reading_it_and_any_other_leaves_it() {
    let mut machine = Machine::new(DEFAULTS);
    let file = format!("{}/input.json", machine.sandbox.text());
    let args = ["workflow".to_string(), "list".to_string(), "--input".to_string(), file.clone()];
    std::fs::write(&file, "{}").expect("input");
    crate::cli::run_cli(&args, &machine.runtime);
    assert!(std::path::Path::new(&file).exists(), "a command line input is the owner's file");
    machine.runtime.env.insert("MODEL_GATEWAY_REMOVE_INPUT".to_string(), "1".to_string());
    crate::cli::run_cli(&args, &machine.runtime);
    assert!(!std::path::Path::new(&file).exists(), "the private input outlived the read");
}

#[test]
fn a_runner_that_cannot_detach_says_so() {
    let error = Tree("1 x").spawn_detached(&ProcessCommand::new("x", &[]), "/out", "/err").expect_err("no detach");
    assert_eq!(error, "this runner cannot start a detached program");
}

#[test]
fn a_runner_that_cannot_attach_says_so() {
    let error = Tree("1 x").attach(&ProcessCommand::new("x", &[])).expect_err("no attach");
    assert_eq!(error, "this runner cannot attach a program to the terminal");
}

#[test]
fn a_run_that_never_wrote_its_pid_but_left_a_message_is_an_error_and_without_one_is_starting() {
    let (machine, spawner) = spawning(true);
    let id = text_of(&data(&machine, "run", RUN_INPUT), "run_id");
    std::fs::remove_file(spawn_file(&machine, &id, "pid")).expect("the pid file");
    let starting = data(&machine, "result", &format!(r#"{{"run":"{id}"}}"#));
    assert_eq!(text_of(&starting, "state"), "starting");
    let err = spawner.started.lock().expect("starts")[0].2.clone();
    std::fs::write(&err, "cannot start\n").expect("stderr");
    let (failed, message) = call(&machine, "result", &format!(r#"{{"run":"{id}"}}"#));
    assert!(failed && message.starts_with("start-failed") && message.contains("cannot start"), "{message}");
}

#[test]
fn an_id_that_is_not_plain_links_to_nothing_and_clears_nothing() {
    let machine = Machine::new(DEFAULTS);
    crate::mcp_spawn::note_attempt(&machine.runtime, "a/b", "later");
    assert_eq!(crate::mcp_spawn::latest_attempt(&machine.runtime, "a/b"), "a/b");
    crate::mcp_spawn::finished(&machine.runtime, "a/b");
}

#[test]
fn the_gateway_a_run_starts_is_the_one_the_environment_names_else_this_executable() {
    let (mut machine, spawner) = spawning(true);
    machine.runtime.env.insert(crate::mcp_spawn::PROGRAM_VARIABLE.to_string(), String::new());
    data(&machine, "run", RUN_INPUT);
    assert!(spawner.started.lock().expect("starts")[0].0.command.contains("model_gateway"), "an empty name is no name");
    machine.runtime.env.insert(crate::mcp_spawn::PROGRAM_VARIABLE.to_string(), "/opt/gateway".to_string());
    data(&machine, "run", RUN_INPUT);
    assert_eq!(spawner.started.lock().expect("starts")[1].0.command, "/opt/gateway");
}

#[test]
fn an_id_the_server_cannot_keep_a_file_under_is_refused_before_anything_starts() {
    let (machine, spawner) = spawning(true);
    let input = parse(RUN_INPUT).expect("input");
    let error = crate::mcp_spawn::start(&machine.runtime, "run", input.as_object().expect("object"), crate::mcp_spawn::RUN_ID_VARIABLE, "a/b").err().expect("refused");
    assert_eq!(error.code, "invalid-input");
    assert!(spawner.started.lock().expect("starts").is_empty());
}

#[test]
fn a_batch_that_cannot_start_and_a_run_index_that_cannot_be_read_are_tool_errors() {
    let (machine, spawner) = spawning(true);
    *spawner.fails.lock().expect("fails") = true;
    let (error, text) = call(&machine, "batch", r#"{"workflow":"w","delegations":[{"id":"a","prompt":"x","rating":{"tier":"routine","reason":"a"}}]}"#);
    assert!(error && text.contains("could not be started"), "{text}");
    let mut machine = Machine::new(DEFAULTS);
    machine.runtime.env.remove("HOME");
    machine.runtime.env.remove("XDG_STATE_HOME");
    for arguments in [r#"{"workflow":"w"}"#, r#"{"batch":"batch-x"}"#] {
        let (error, text) = call(&machine, if arguments.contains("batch-x") { "result" } else { "status" }, arguments);
        assert!(error && !text.is_empty(), "{arguments}: {text}");
    }
}

#[test]
fn run_and_batch_refuse_a_delegation_without_the_rating_the_delegate_skills_step_gives() {
    let (machine, spawner) = spawning(false);
    let (error, text) = call(&machine, "run", UNRATED_RUN_INPUT);
    assert!(error && text.starts_with("rating-required: rate the task first (the delegate skill's rating step)"), "{text}");
    // A batch names the delegation the caller has to rate, and the run it would start is the command line's own.
    let unrated = r#"{"workflow":"w","delegations":[{"id":"a","prompt":"x","rating":{"tier":"routine","reason":"a"}},{"id":"b","prompt":"y"}]}"#;
    let (error, text) = call(&machine, "batch", unrated);
    assert!(error && text.starts_with("rating-required: delegation b: rate the task first"), "{text}");
    assert!(spawner.started.lock().expect("starts").is_empty());
    // A rating of the wrong type is the run's own refusal, once it reads its input.
    *spawner.prints.lock().expect("prints") = Some(r#"{"status":"error","code":"invalid-input","message":"rating must be an object naming its tier and its reason"}"#.to_string());
    let malformed = UNRATED_RUN_INPUT.replace(r#""repo":"/r""#, r#""repo":"/r","rating":"routine""#);
    let (error, text) = call(&machine, "run", &malformed);
    assert!(error && text.starts_with("invalid-input: rating must be an object"), "{text}");
}
