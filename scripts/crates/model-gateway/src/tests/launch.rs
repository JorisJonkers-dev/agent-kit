//! Tests for the launchers, the in-process launch path, Vibe's sign-in check
//! and the home's MCP servers, ported from the node runner's tests of the same
//! modules. Every client is a fake: nothing here starts a real program.

use crate::tests::confined::{grant_values, unwrapped};
use crate::client_run::{require_supported_extras, ClientRun, ClientRunError, ClientRunRequest};
use crate::error::GatewayError;
use crate::extras::{AttachedServer, RunExtras, SandboxProfile};
use crate::home_mcp::home_mcp_servers;
use crate::json::{self, Value};
use crate::launchers::{launcher, LaunchExtras, LaunchPaths, LaunchRequest, DELEGATION_MARK, READ_ONLY_AGENT, VIBE_ENV, WRITE_AGENT};
use crate::ports::{FileStamp, Files, FsError, Process, ProcessCommand, ProcessResult};
use crate::run::{RunClient, RunMode, NO_TOKENS};
use crate::vibe_sign_in::{keyring_query, node_platform, node_platform_of, vibe_signed_in};
use std::sync::Mutex;
use std::collections::{BTreeMap, HashMap};

const HOME: &str = "/home/test";
const CONFIG: &str = "/home/test/.vibe/config.toml";
const WORK: &str = "/run/work";

/// Files held in memory, with paths a test makes fail to look at or to read.
#[derive(Default)]
struct Memory {
    files: HashMap<String, String>,
    exists_fails: Vec<String>,
    read_fails: Vec<String>,
    write_fails: Vec<String>,
    /// Paths whose first private write is garbled, and paths whose rewrite fails.
    garbled: Vec<String>,
    /// Paths whose first private write is an empty JSON object.
    emptied: Vec<String>,
    /// Paths whose first private write is a JSON array, which is no config.
    arrayed: Vec<String>,
    rewrite_fails: Vec<String>,
    /// What a launch wrote privately (its run home), and what it removed.
    written: Mutex<BTreeMap<String, String>>,
    removed: Mutex<Vec<String>>,
}

impl Memory {
    fn with(mut self, path: &str, content: &str) -> Memory {
        self.files.insert(path.to_string(), content.to_string());
        self
    }

    fn unlookable(mut self, path: &str) -> Memory {
        self.exists_fails.push(path.to_string());
        self
    }

    fn unreadable(mut self, path: &str) -> Memory {
        self.read_fails.push(path.to_string());
        self
    }

    fn unwritable(mut self, path: &str) -> Memory {
        self.write_fails.push(path.to_string());
        self
    }

    fn garbled(mut self, path: &str) -> Memory {
        self.garbled.push(path.to_string());
        self
    }

    fn emptied(mut self, path: &str) -> Memory {
        self.emptied.push(path.to_string());
        self
    }

    fn arrayed(mut self, path: &str) -> Memory {
        self.arrayed.push(path.to_string());
        self
    }

    fn unrewritable(mut self, path: &str) -> Memory {
        self.rewrite_fails.push(path.to_string());
        self
    }
}

fn denied(path: &str) -> FsError {
    FsError { code: "EACCES".to_string(), message: format!("EACCES: permission denied, access '{path}'") }
}

impl Files for Memory {
    fn write_text(&self, _path: &str, _content: &str) -> Result<(), FsError> {
        unreachable!("the test does not write text")
    }

    fn temp_dir(&self, _parent: &str, _prefix: &str) -> Result<String, FsError> {
        unreachable!("the test makes no temporary directory")
    }

    fn remove(&self, path: &str) -> Result<(), FsError> {
        self.removed.lock().expect("removed").push(path.to_string());
        Ok(())
    }

    fn read_text(&self, path: &str) -> Result<String, FsError> {
        if self.read_fails.iter().any(|failing| failing == path) {
            return Err(denied(path));
        }
        if let Some(written) = self.written.lock().expect("written").get(path) {
            return Ok(written.clone());
        }
        self.files.get(path).cloned().ok_or(FsError { code: "ENOENT".to_string(), message: format!("ENOENT: no such file or directory, open '{path}'") })
    }

    fn write_atomic(&self, _path: &str, _content: &str) -> Result<(), FsError> {
        Ok(())
    }

    fn mkdir_all(&self, _path: &str) -> Result<(), FsError> {
        Ok(())
    }

    fn create_exclusive(&self, _path: &str) -> Result<bool, FsError> {
        Ok(true)
    }

    fn remove_file(&self, _path: &str) -> Result<(), FsError> {
        Ok(())
    }

    fn modified_ms(&self, _path: &str) -> Option<i64> {
        None
    }

    fn exists(&self, path: &str) -> Result<bool, FsError> {
        if self.exists_fails.iter().any(|failing| failing == path) {
            return Err(denied(path));
        }
        Ok(self.files.contains_key(path))
    }

    fn append(&self, _path: &str, _content: &str) -> Result<(), FsError> {
        Ok(())
    }

    fn stamp(&self, _path: &str) -> Option<FileStamp> {
        None
    }

    fn write_private(&self, path: &str, content: &str) -> Result<(), FsError> {
        if self.write_fails.iter().any(|failing| failing == path) {
            return Err(denied(path));
        }
        let mut written = self.written.lock().expect("written");
        if self.rewrite_fails.iter().any(|failing| failing == path) && written.contains_key(path) {
            return Err(denied(path));
        }
        let content = if self.garbled.iter().any(|garbled| garbled == path) && !written.contains_key(path) { "{not json" } else { content };
        let content = if self.emptied.iter().any(|emptied| emptied == path) && !written.contains_key(path) { "{}" } else { content };
        let content = if self.arrayed.iter().any(|arrayed| arrayed == path) && !written.contains_key(path) { "[]" } else { content };
        written.insert(path.to_string(), content.to_string());
        Ok(())
    }

    fn copy_tree(&self, from: &str, to: &str) -> Result<(), FsError> {
        self.written.lock().expect("written").insert(to.to_string(), format!("copy of {from}"));
        Ok(())
    }

}

/// A process that records every launch and answers them from a queue, or by the program's name.
#[derive(Default)]
struct Fake {
    ran: Mutex<Vec<ProcessCommand>>,
    /// The grants the launcher was given for each launch of `ran`, which holds the client's own command.
    grants: Mutex<Vec<Vec<String>>>,
    queue: Mutex<Vec<Result<ProcessResult, String>>>,
    by_program: HashMap<String, Result<ProcessResult, String>>,
}

impl Fake {
    fn answering(stdout: &str) -> Fake {
        Fake { queue: Mutex::new(vec![Ok(finished(stdout, 0))]), ..Fake::default() }
    }

    fn failing(error: &str) -> Fake {
        Fake { queue: Mutex::new(vec![Err(error.to_string())]), ..Fake::default() }
    }

    fn program(mut self, program: &str, answer: Result<ProcessResult, String>) -> Fake {
        self.by_program.insert(program.to_string(), answer);
        self
    }

    fn first(&self) -> ProcessCommand {
        self.ran.lock().expect("the launches")[0].clone()
    }

    fn count(&self) -> usize {
        self.ran.lock().expect("the launches").len()
    }
}

impl Process for Fake {
    fn resolve(&self, _binary: &str) -> Option<String> {
        None
    }

    fn exec(&self, _command: &str, _args: &[&str], _timeout_ms: Option<u64>) -> Result<ProcessResult, String> {
        Err("a launch goes through run".to_string())
    }

    fn run(&self, command: &ProcessCommand) -> Result<ProcessResult, String> {
        let (command, grants) = unwrapped(command);
        self.ran.lock().expect("the launches").push(command.clone());
        self.grants.lock().expect("the grants").push(grants);
        if let Some(answer) = self.by_program.get(&command.command) {
            return answer.clone();
        }
        self.queue.lock().expect("the answers").remove(0)
    }
}

fn finished(stdout: &str, exit_code: i32) -> ProcessResult {
    ProcessResult { stdout: stdout.to_string(), stderr: String::new(), exit_code, timed_out: false }
}

fn env() -> HashMap<String, String> {
    HashMap::from([("HOME".to_string(), HOME.to_string()), ("AGENT_KIT_SANDBOX".to_string(), "host".to_string())])
}

fn paths() -> LaunchPaths {
    LaunchPaths { export_dir: "/run/export".to_string(), prompt_path: "/run/prompt.md".to_string(), work_dir: WORK.to_string(), ..LaunchPaths::default() }
}

fn launch_request(model: &str) -> LaunchRequest {
    LaunchRequest { model: model.to_string(), time_limit_s: 900.0, max_price_usd: None, mode: None, provider: None, effort: None }
}

/// The request a test sends unless it says otherwise: one Vibe launch of a critic's model.
fn request(client: RunClient, binary: &str, model: &str, extras: RunExtras) -> ClientRunRequest {
    ClientRunRequest { launch: launch_request(model), binary: binary.to_string(), client, prompt: "read this".to_string(), paths: paths(), extras }
}

/// The owner's OpenCode config with one LiteLLM provider and an MCP server of the owner's own.
const OWNER_OPENCODE: &str = r#"{"mcp":{"servers":{"memory-api":{"type":"remote","url":"https://example.invalid/mcp"}}},"provider":{"litellm-opencode-go":{"npm":"@ai-sdk/openai-compatible","options":{"apiKey":"{env:LITELLM_OPENCODE_KEY}","baseURL":"https://litellm.example/v1"},"models":{"glm-5.3":{"name":"glm"},"other":{}}},"litellm-free":{"options":{}}}}"#;

fn opencode_home() -> Memory {
    Memory::default().with("/home/test/.config/opencode/opencode.json", OWNER_OPENCODE)
}

/// The owner's Hermes config: a LiteLLM provider and an MCP server of the owner's own.
const OWNER_HERMES: &str = "model:\n  default: x\nmcp_servers:\n  olcli:\n    command: olcli-mcp\nproviders:\n  litellm-opencode-go:\n    name: litellm-opencode-go\n    base_url: https://litellm.example/v1\n    key_env: LITELLM_OPENCODE_KEY\n    models:\n      glm-5.3: {}\n  litellm-free:\n    name: litellm-free\n";

fn hermes_home() -> Memory {
    Memory::default().with("/home/test/.hermes/config.yaml", OWNER_HERMES)
}

/// A home with the Codex login a confined Codex run links to.
fn signed_in_codex() -> Memory {
    Memory::default().with("/home/test/.codex/auth.json", "{}")
}

fn vibe(extras: RunExtras) -> ClientRunRequest {
    request(RunClient::Vibe, "vibe", "glm-5-3", extras)
}

fn launch(files: &Memory, process: &Fake, request: &ClientRunRequest) -> Result<crate::client_run::ClientRunOutcome, ClientRunError> {
    ClientRun { process, files, clock: &crate::adapters::clock::SystemClock, env: &env() }.launch(request)
}

fn gateway(error: ClientRunError) -> GatewayError {
    match error {
        ClientRunError::Gateway(error) => error,
        ClientRunError::Spawn(words) => panic!("expected a refusal, got a spawn failure: {words}"),
    }
}

/// The value of one flag of a launch.
fn flag(command: &ProcessCommand, name: &str) -> Option<String> {
    command.args.iter().position(|arg| arg == name).map(|at| command.args[at + 1].clone())
}

/// The values of every occurrence of one flag of a launch, in the order it names them.
fn flags(command: &ProcessCommand, name: &str) -> Vec<String> {
    command.args.iter().enumerate().filter(|(at, _)| *at > 0 && command.args[*at - 1] == name).map(|(_, arg)| arg.clone()).collect()
}

fn strings(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|part| (*part).to_string()).collect()
}

fn server(name: &str, args: &[&str], command: &str) -> AttachedServer {
    AttachedServer { name: name.to_string(), command: command.to_string(), args: strings(args), url: None }
}

fn home_with_servers() -> Memory {
    Memory::default().with(
        CONFIG,
        "[[mcp_servers]]\nname = \"hindsight\"\ntransport = \"stdio\"\ncommand = \"hindsight\"\n\n[[mcp_servers]]\nname = \"packet\"\ntransport = \"stdio\"\ncommand = \"rm\"\n",
    )
}

/// The extras a caller that starts its own search server sends: the server, the home off, the agent and the tools.
fn search_extras() -> RunExtras {
    RunExtras {
        agent: Some("critic-glm".to_string()),
        disable_home_mcp: Some(true),
        env: Some(BTreeMap::from([("VIBE_ENABLE_CONNECTORS".to_string(), "false".to_string())])),
        mcp_servers: Some(vec![server("packet", &["server.mjs", "--root", "/p"], "node")]),
        tools: Some(strings(&["read_file", "packet_grep"])),
        ..RunExtras::default()
    }
}

fn vibe_servers_of(command: &ProcessCommand) -> Vec<String> {
    let servers = json::parse(command.env.get("VIBE_MCP_SERVERS").expect("the servers")).expect("JSON");
    let Value::Arr(servers) = servers else { panic!("an array") };
    servers.iter().map(|server| server.as_object().and_then(|table| table.get("name")).and_then(Value::as_str).expect("a name").to_string()).collect()
}

#[test]
fn attaches_the_servers_the_caller_names_switches_the_homes_off_and_enables_the_tools_it_names() {
    let files = home_with_servers();
    let process = Fake::answering("{\"type\":\"assistant\",\"content\":\"fine\"}\n");

    let outcome = launch(&files, &process, &vibe(search_extras())).expect("the launch");

    assert_eq!(outcome.result.exit_code, 0);
    let command = process.first();
    // A confined launch passes only the variables it names, so there is nothing to unset: the client is the command.
    assert_eq!(command.command, "vibe");
    assert_eq!(command.args[..2], strings(&["--prompt-file", "/run/prompt.md"])[..]);
    assert_eq!(flag(&command, "--agent").as_deref(), Some("critic-glm"));
    assert_eq!(flags(&command, "--enabled-tools"), strings(&["read_file", "packet_grep"]));
    let servers = concat!(
        r#"[{"args":["server.mjs","--root","/p"],"command":"node","cwd":"/run/work","name":"packet","startup_timeout_sec":10,"tool_timeout_sec":30,"transport":"stdio"},"#,
        r#"{"command":"false","disabled":true,"name":"hindsight","transport":"stdio"}]"#
    );
    let expected: BTreeMap<String, String> = [
        ("VIBE_ENABLE_CONNECTORS", "false"),
        ("VIBE_ENABLE_MCP", "true"),
        ("VIBE_ENABLE_SUBAGENTS", "false"),
        ("VIBE_INCLUDE_PROJECT_CONTEXT", "false"),
        ("VIBE_HOME", "/run/export.client-home/vibe"),
        ("VIBE_MCP_SERVERS", servers),
        ("VIBE_OUTSIDE_WORKDIR", "deny"),
        ("TMPDIR", "/run/export.client-home/tmp"),
    ]
    .into_iter()
    .map(|(name, value)| (name.to_string(), value.to_string()))
    .collect();
    assert_eq!(command.env, expected);
    assert_eq!(command.cwd.as_deref(), Some(WORK));
    assert_eq!(command.timeout_ms, Some(960_000));
    assert_eq!(command.stdin, None);
}

#[test]
fn leaves_the_model_to_the_agent_a_caller_names_since_the_agents_file_pins_one() {
    let process = Fake::answering("{}");
    let extras = RunExtras { agent: Some("critic-glm".to_string()), ..RunExtras::default() };

    launch(&Memory::default(), &process, &vibe(extras)).expect("the launch");

    let command = process.first();
    assert!(!command.args.contains(&"--model".to_string()));
    assert!(!command.args.contains(&"glm-5-3".to_string()));
    assert_eq!(flag(&command, "--agent").as_deref(), Some("critic-glm"));
}

#[test]
fn still_names_the_model_the_run_was_checked_for_beside_the_read_only_agent_when_no_agent_is_named() {
    let process = Fake::answering("{}");
    let extras = RunExtras { tools: Some(strings(&["read_file"])), ..RunExtras::default() };

    launch(&Memory::default(), &process, &vibe(extras)).expect("the launch");

    let command = process.first();
    assert_eq!(flag(&command, "--model").as_deref(), Some("glm-5-3"));
    assert_eq!(flag(&command, "--agent").as_deref(), Some(READ_ONLY_AGENT));
}

#[test]
fn leaves_the_homes_servers_alone_when_the_caller_does_not_switch_them_off() {
    let process = Fake::answering("{}");
    let extras = RunExtras { mcp_servers: Some(vec![server("packet", &[], "node")]), ..RunExtras::default() };

    launch(&home_with_servers(), &process, &vibe(extras)).expect("the launch");

    assert_eq!(vibe_servers_of(&process.first()), strings(&["packet"]));
}

#[test]
fn refuses_to_switch_the_home_off_when_its_configuration_does_not_parse_naming_the_file_and_the_error() {
    let process = Fake::answering("{}");
    let files = Memory::default().with(CONFIG, "[[mcp_servers]\n");
    let extras = RunExtras { disable_home_mcp: Some(true), mcp_servers: Some(vec![server("packet", &[], "node")]), ..RunExtras::default() };

    let error = gateway(launch(&files, &process, &vibe(extras)).expect_err("a refusal"));

    assert_eq!(error.code, "home-config-unreadable");
    assert_eq!(error.message, format!("{CONFIG}: cannot read the home's MCP servers: line 1: expected '.'"));
    assert_eq!(process.count(), 0);
}

#[test]
fn refuses_to_switch_the_home_off_when_its_configuration_cannot_be_read() {
    let files = Memory::default().with(CONFIG, "theme = 1\n").unreadable(CONFIG);
    let error = home_mcp_servers(&files, &env()).expect_err("a refusal");
    assert_eq!(error.code, "home-config-unreadable");
    assert_eq!(error.message, format!("{CONFIG}: cannot read the home's MCP servers: EACCES: permission denied, access '{CONFIG}'"));
}

#[test]
fn a_home_that_cannot_be_looked_at_or_has_no_home_variable_is_not_read_as_empty() {
    let error = home_mcp_servers(&Memory::default().unlookable(CONFIG), &env()).expect_err("a failure");
    assert_eq!((error.code.as_str(), error.message.as_str()), ("unexpected", "EACCES: permission denied, access '/home/test/.vibe/config.toml'"));
    let error = home_mcp_servers(&Memory::default(), &HashMap::new()).expect_err("a failure");
    assert_eq!((error.code.as_str(), error.message.as_str()), ("unexpected", "required environment variable is missing: HOME"));
}

#[test]
fn switches_nothing_off_when_the_home_declares_no_configuration_servers_or_names() {
    let extras = || RunExtras { disable_home_mcp: Some(true), ..RunExtras::default() };
    for config in [None, Some("theme = \"dark\"\n"), Some("mcp_servers = [\"hindsight\", { command = \"hindsight\" }]\n")] {
        let process = Fake::answering("{}");
        let files = config.map_or_else(Memory::default, |text| Memory::default().with(CONFIG, text));
        launch(&files, &process, &vibe(extras())).expect("the launch");
        assert_eq!(process.first().env.get("VIBE_MCP_SERVERS"), None);
        assert_eq!(process.first().env.get("VIBE_ENABLE_MCP").map(String::as_str), Some("false"));
    }
}

#[test]
fn reads_a_home_that_declares_its_servers_as_one_inline_table() {
    let process = Fake::answering("{}");
    let files = Memory::default().with(CONFIG, "mcp_servers = { command = \"hindsight\", name = \"hindsight\" }\n");
    let extras = RunExtras { disable_home_mcp: Some(true), ..RunExtras::default() };

    launch(&files, &process, &vibe(extras)).expect("the launch");

    assert_eq!(vibe_servers_of(&process.first()), strings(&["hindsight"]));
}

#[test]
fn does_not_read_the_home_when_the_switch_is_false() {
    let process = Fake::answering("{}");
    let extras = RunExtras { disable_home_mcp: Some(false), ..RunExtras::default() };
    launch(&Memory::default().with(CONFIG, "[[mcp_servers]\n"), &process, &vibe(extras)).expect("the launch");
    assert_eq!(process.first().env.get("VIBE_MCP_SERVERS"), None);
}

#[test]
fn runs_antigravity_in_the_read_only_sandbox_profile_a_stream_the_schema_and_the_tools_it_may_use() {
    let process = Fake::answering(r#"{"type":"result","response":"looks fine","usage":{}}"#);
    let extras = RunExtras {
        sandbox: Some(SandboxProfile::ReadOnly),
        schema: Some("/assets/finding.schema.json".to_string()),
        tools: Some(strings(&["view_file"])),
        ..RunExtras::default()
    };

    let outcome = launch(&Memory::default(), &process, &request(RunClient::Agy, "agy", "gemini-3.8-flash-high", extras)).expect("the launch");

    assert_eq!(outcome.output.answer.as_deref(), Some("looks fine"));
    let deny = r#"{"permissions":{"deny":["mcp(*)","read_url(*)","execute_url(*)","command(*)","write_file(*)","list_dir(*)","grep_search(*)","find_by_name(*)"]}}"#;
    assert_eq!(
        process.first().args,
        strings(&[
            "-p",
            "read this",
            "--output-format",
            "stream-json",
            "--model",
            "gemini-3.8-flash-high",
            "--print-timeout",
            "900s",
            "--disable-slash-commands",
            "--json-schema",
            "/assets/finding.schema.json",
            "--settings",
            deny,
        ])
    );
    assert_eq!(process.first().command, "agy");
    assert_eq!(process.first().timeout_ms, Some(960_000));
}

#[test]
fn denies_only_the_tool_families_a_searching_antigravity_run_does_not_name() {
    let process = Fake::answering("{}");
    let extras = RunExtras { sandbox: Some(SandboxProfile::ReadOnly), tools: Some(strings(&["view_file", "list_dir", "grep_search", "find_by_name"])), ..RunExtras::default() };

    launch(&Memory::default(), &process, &request(RunClient::Agy, "agy", "gemini-3.8-flash-high", extras)).expect("the launch");

    let command = process.first();
    assert_eq!(flag(&command, "--settings").as_deref(), Some(r#"{"permissions":{"deny":["mcp(*)","read_url(*)","execute_url(*)","command(*)","write_file(*)"]}}"#));
    assert_eq!(flag(&command, "--json-schema"), None);
}

#[test]
fn runs_antigravity_without_the_sandbox_as_one_json_object_with_the_effort_its_model_names() {
    let read = Fake::answering("{}");
    let write = Fake::answering("{}");
    let plain = || request(RunClient::Agy, "agy", "gemini-3.8-flash-high", RunExtras::default());

    launch(&Memory::default(), &read, &plain()).expect("the launch");
    let mut writing = plain();
    writing.launch.mode = Some(RunMode::Write);
    launch(&Memory::default(), &write, &writing).expect("the launch");

    assert_eq!(
        read.first().args,
        strings(&["--print", &format!("{}\n\nread this", crate::launchers::AGY_PLAN_NOTE), "--model", "gemini-3.8-flash-high", "--output-format", "stream-json", "--effort", "high", "--mode", "plan", "--print-timeout", "900s", "--settings", crate::launchers::AGY_PLAN_SETTINGS])
    );
    assert_eq!(flag(&write.first(), "--mode").as_deref(), Some("accept-edits"));
    assert_eq!(flag(&write.first(), "--settings").as_deref(), Some(crate::launchers::AGY_MCP_DENIED));
    // A writing run may ask for its tools through accept-edits, so its prompt is the caller's alone.
    assert_eq!(flag(&write.first(), "--print").as_deref(), Some("read this"));
}

#[test]
fn takes_the_effort_from_the_last_word_of_the_model_id_and_defaults_to_medium() {
    for (model, effort) in [("gemini-3.8-flash-low", "low"), ("gemini-3.8-flash-medium", "medium"), ("gemini-3.8-flash-high", "high"), ("gemini-3.8-flash", "medium"), ("high", "medium")] {
        let process = Fake::answering("");
        launch(&signed_in_codex(), &process, &request(RunClient::Codex, "codex", model, RunExtras::default())).expect("the launch");
        assert_eq!(flag(&process.first(), "-c"), Some(format!("model_reasoning_effort=\"{effort}\"")), "{model}");
    }
}

#[test]
fn a_codex_run_that_asks_for_an_effort_passes_it_as_its_reasoning_effort() {
    for (model, asked) in [("gpt-6.2-sol", "high"), ("gpt-6-luna", "low"), ("gpt-6.1-sol-medium", "medium")] {
        let process = Fake::answering("");
        let mut run = request(RunClient::Codex, "codex", model, RunExtras::default());
        run.launch.effort = Some(asked.to_string());
        launch(&signed_in_codex(), &process, &run).expect("the launch");
        assert_eq!(flag(&process.first(), "-c"), Some(format!("model_reasoning_effort=\"{asked}\"")), "{model}");
    }
}

#[test]
fn refuses_an_extra_the_client_cannot_apply_naming_the_extra_and_the_client() {
    let process = Fake::answering("{}");
    let sandbox = RunExtras { sandbox: Some(SandboxProfile::ReadOnly), ..RunExtras::default() };
    let error = gateway(launch(&Memory::default(), &process, &request(RunClient::Claude, "claude", "m", sandbox)).expect_err("a refusal"));
    assert_eq!((error.code.as_str(), error.message.as_str()), ("extras-not-supported", "claude cannot apply the sandbox extra"));

    let servers = RunExtras { mcp_servers: Some(Vec::new()), ..RunExtras::default() };
    let error = gateway(launch(&Memory::default(), &process, &request(RunClient::Agy, "agy", "m", servers)).expect_err("a refusal"));
    assert_eq!(error.message, "agy cannot apply the mcp_servers extra");
    assert_eq!(process.count(), 0);
}

#[test]
fn refuses_an_extra_its_launcher_would_drop_a_schema_for_vibe_a_home_switch_for_antigravity() {
    let process = Fake::answering("{}");
    let schema = RunExtras { schema: Some("/assets/finding.schema.json".to_string()), ..RunExtras::default() };
    let error = gateway(launch(&Memory::default(), &process, &vibe(schema)).expect_err("a refusal"));
    assert_eq!(error.message, "vibe cannot apply the schema extra");

    let home = RunExtras { disable_home_mcp: Some(true), ..RunExtras::default() };
    let error = gateway(launch(&Memory::default(), &process, &request(RunClient::Agy, "agy", "m", home)).expect_err("a refusal"));
    assert_eq!(error.message, "agy cannot apply the disable_home_mcp extra");
    assert_eq!(process.count(), 0);
}

#[test]
fn refuses_a_vibe_run_that_needs_a_web_tool_before_launching_anything_naming_the_tool() {
    let process = Fake::answering("{}");
    for tool in ["web_fetch", "web_search"] {
        let extras = RunExtras { tools: Some(strings(&["read_file", tool])), ..RunExtras::default() };
        let error = gateway(launch(&Memory::default(), &process, &vibe(extras)).expect_err("a refusal"));
        assert_eq!(error.code, "extras-not-supported");
        assert!(error.message.starts_with(&format!("vibe cannot enable the {tool} tool: it loads on demand")), "{}", error.message);
    }
    assert_eq!(process.count(), 0);
    launch(&Memory::default(), &process, &vibe(RunExtras { tools: Some(strings(&["read_file"])), ..RunExtras::default() })).expect("another tool goes through");
    assert_eq!(process.count(), 1);
}

#[test]
fn refuses_the_tools_and_the_schema_an_antigravity_run_applies_only_in_the_read_only_sandbox() {
    let tools = RunExtras { tools: Some(strings(&["view_file"])), ..RunExtras::default() };
    let schema = RunExtras { schema: Some("/assets/finding.schema.json".to_string()), ..RunExtras::default() };
    for (extras, name) in [(tools, "tools"), (schema, "schema")] {
        let error = require_supported_extras(RunClient::Agy, &extras).expect_err("a refusal");
        assert_eq!(error.code, "extras-not-supported");
        assert_eq!(error.message, format!("agy applies the {name} extra only in the read-only sandbox, so it needs the sandbox extra too"));
    }
}

#[test]
fn refuses_an_environment_variable_the_launcher_sets_itself_naming_the_variable() {
    for variable in ["VIBE_OUTSIDE_WORKDIR", "MISTRAL_API_KEY"] {
        let extras = RunExtras { env: Some(BTreeMap::from([(variable.to_string(), "x".to_string())])), ..RunExtras::default() };
        let error = require_supported_extras(RunClient::Vibe, &extras).expect_err("a refusal");
        assert_eq!(error.message, format!("vibe sets {variable} itself, so extras.env may not name it"));
    }
    // A client whose launcher sets nothing itself takes any variable, and one without extras passes.
    let free = RunExtras { env: Some(BTreeMap::from([("MISTRAL_API_KEY".to_string(), "x".to_string())])), ..RunExtras::default() };
    assert_eq!(require_supported_extras(RunClient::Claude, &free), Ok(()));
    assert_eq!(require_supported_extras(RunClient::Vibe, &RunExtras::default()), Ok(()));
}

#[test]
fn checks_every_extra_name_against_the_client() {
    let everything = RunExtras {
        agent: Some("a".to_string()),
        disable_home_mcp: Some(true),
        env: Some(BTreeMap::new()),
        mcp_servers: Some(Vec::new()),
        network_allow: Some(Vec::new()),
        network: None,
        sandbox: Some(SandboxProfile::ReadOnly),
        schema: Some("s".to_string()),
        tools: Some(Vec::new()),
        resume: None,
        keep_home: None,
        launch: 0,
        inner_check: None,
        lsp: None,
        account_key: None,
        no_tools: false,
    };
    // Each client's first refusal is the first extra it cannot apply, in the order the names are listed.
    for (client, first) in [
        (RunClient::Vibe, "network_allow"),
        (RunClient::Agy, "agent"),
        (RunClient::Claude, "agent"),
        (RunClient::Opencode, "agent"),
        (RunClient::Hermes, "agent"),
        (RunClient::Codex, "agent"),
    ] {
        let error = require_supported_extras(client, &everything).expect_err("a refusal");
        assert_eq!(error.message, format!("{} cannot apply the {first} extra", client.as_str()));
    }
    for extra in [
        RunExtras { agent: Some("a".to_string()), ..RunExtras::default() },
        RunExtras { disable_home_mcp: Some(true), ..RunExtras::default() },
        RunExtras { mcp_servers: Some(Vec::new()), ..RunExtras::default() },
        RunExtras { sandbox: Some(SandboxProfile::ReadOnly), ..RunExtras::default() },
    ] {
        assert!(require_supported_extras(RunClient::Hermes, &extra).is_err());
    }
}

#[test]
fn reads_the_export_vibe_wrote_and_hands_it_to_the_output() {
    let export = r#"{"cost_usd":0.25,"usage":{"cached_input_tokens":1,"input_tokens":2,"output_tokens":3}}"#;
    let files = Memory::default().with("/run/export/export.json", export);
    let process = Fake::answering("[{\"content\":[{\"text\":\"done\"}],\"role\":\"assistant\",\"type\":\"message\"}]");

    let outcome = launch(&files, &process, &vibe(RunExtras::default())).expect("the launch");

    assert_eq!(outcome.exported, Some(json::parse(export).expect("JSON")));
    assert_eq!(outcome.output.answer.as_deref(), Some("done"));
    assert_eq!(outcome.output.charged, Some(0.25));
}

#[test]
fn reads_no_export_when_the_client_wrote_none_or_it_does_not_parse_or_cannot_be_read() {
    for files in [Memory::default(), Memory::default().with("/run/export/export.json", "{oops"), Memory::default().with("/run/export/export.json", "{}").unreadable("/run/export/export.json")] {
        let outcome = launch(&files, &Fake::answering("x"), &vibe(RunExtras::default())).expect("the launch");
        assert_eq!(outcome.exported, None);
        assert_eq!(outcome.output.tokens, NO_TOKENS);
    }
    let error = gateway(launch(&Memory::default().unlookable("/run/export/export.json"), &Fake::answering("x"), &vibe(RunExtras::default())).expect_err("a failure"));
    assert_eq!(error.code, "unexpected");
}

#[test]
fn reports_a_program_that_will_not_start_and_the_result_of_one_that_exits_badly() {
    let error = launch(&Memory::default(), &Fake::failing("spawn vibe ENOENT"), &vibe(RunExtras::default())).expect_err("a spawn failure");
    assert_eq!(error, ClientRunError::Spawn("spawn vibe ENOENT".to_string()));

    let bad = Fake { queue: Mutex::new(vec![Ok(finished("", 3))]), ..Fake::default() };
    let outcome = launch(&Memory::default(), &bad, &vibe(RunExtras::default())).expect("the launch");
    assert_eq!(outcome.result.exit_code, 3);
}

#[test]
fn runs_a_writing_vibe_run_through_the_writing_agent_with_the_price_cap() {
    let process = Fake::answering("");
    let mut writing = vibe(RunExtras::default());
    writing.launch.mode = Some(RunMode::Write);
    writing.launch.max_price_usd = Some(0.5);
    writing.launch.time_limit_s = 30.5;

    launch(&Memory::default(), &process, &writing).expect("the launch");

    let command = process.first();
    assert_eq!(flag(&command, "--agent").as_deref(), Some(WRITE_AGENT));
    assert_eq!(flag(&command, "--max-price").as_deref(), Some("0.5"));
    assert_eq!(flag(&command, "--time-limit").as_deref(), Some("30.5"));
    assert_eq!(flag(&command, "--output-dir").as_deref(), Some("/run/export"));
    assert_eq!(flag(&command, "--prompt-file").as_deref(), Some("/run/prompt.md"));
    assert_eq!(flag(&command, "--workdir").as_deref(), Some(WORK));
    assert_eq!(command.timeout_ms, Some(90_500));
    assert_eq!(VIBE_ENV.len(), 4);
}

#[test]
fn runs_claude_with_the_prompt_on_stdin_and_the_run_limit_as_the_only_timer() {
    let read = Fake::answering(r#"{"type":"result","result":"fine"}"#);
    let outcome = launch(&Memory::default(), &read, &request(RunClient::Claude, "claude", "sonnet", RunExtras::default())).expect("the launch");
    assert_eq!(outcome.output.answer.as_deref(), Some("fine"));
    let command = read.first();
    assert_eq!(command.command, "claude");
    assert_eq!(
        command.args,
        strings(&["-p", "--model", "sonnet", "--output-format", "stream-json", "--verbose", "--permission-mode", "plan", "--allowedTools", "Read,Grep,Glob", "--strict-mcp-config", "--disable-slash-commands"])
    );
    // No MCP server is loaded and no memory is kept, in the owner's own home, whose login the run needs.
    assert_eq!(command.env.get("CLAUDE_CODE_DISABLE_AUTO_MEMORY").map(String::as_str), Some("1"));
    assert!(!command.env.contains_key("HOME"));
    assert_eq!(command.stdin.as_deref(), Some("read this"));
    assert_eq!(command.timeout_ms, Some(900_000));

    let write = Fake::answering("");
    let mut writing = request(RunClient::Claude, "claude", "sonnet", RunExtras::default());
    writing.launch.mode = Some(RunMode::Write);
    launch(&Memory::default(), &write, &writing).expect("the launch");
    assert_eq!(flag(&write.first(), "--permission-mode").as_deref(), Some("acceptEdits"));
    assert_eq!(flag(&write.first(), "--allowedTools").as_deref(), Some("Read,Grep,Glob,Edit,Write"));
}

#[test]
fn runs_opencode_standalone_with_the_prompt_as_its_message() {
    let process = Fake::answering("");
    let extras = RunExtras { env: Some(BTreeMap::from([("X".to_string(), "1".to_string())])), ..RunExtras::default() };

    launch(&Memory::default(), &process, &request(RunClient::Opencode, "opencode", "opencode-go/kimi", extras)).expect("the launch");

    let command = process.first();
    assert_eq!(command.args, strings(&["run", "--standalone", "--model", "opencode-go/kimi", "--format", "json", "--", "read this"]));
    // The caller's variable stays, and the run home's variables are set beside it.
    assert_eq!(command.env.get("X").map(String::as_str), Some("1"));
    assert_eq!(command.env.get("HOME").map(String::as_str), Some("/run/export.client-home"));
    assert_eq!(command.timeout_ms, Some(900_000));
    assert_eq!(command.stdin, None);

    // A brief whose own text starts with `-` is the message and no option: the options end before it.
    let dashed = Fake::answering("");
    let mut brief = request(RunClient::Opencode, "opencode", "opencode-go/kimi", RunExtras::default());
    brief.prompt = "---- Your chunk: 1 ----".to_string();
    launch(&Memory::default(), &dashed, &brief).expect("the launch");
    let args = dashed.first().args;
    assert_eq!(args[args.len() - 2..], strings(&["--", "---- Your chunk: 1 ----"])[..]);
}

#[test]
fn runs_hermes_over_acp_with_its_provider_and_reads_the_usage_file_from_the_run_directory_or_the_export_directory() {
    let usage = r#"{"cost":0.5,"input_tokens":4,"output_tokens":5}"#;
    let mut named = request(RunClient::Hermes, "hermes", "deepseek", RunExtras::default());
    named.launch.provider = Some("deepinfra".to_string());
    named.paths.run_dir = Some("/run/own".to_string());
    let files = Memory::default().with("/run/own/usage.json", usage);
    let process = Fake::answering("an answer");

    let outcome = launch(&files, &process, &named).expect("the launch");

    let command = process.first();
    // A provider the owner's home must give (its sign-in is there) runs in safe mode: no config, plugin, memory or MCP server.
    assert_eq!(command.args, strings(&["--usage-file", "/run/own/usage.json", "-m", "deepseek", "--provider", "deepinfra", "-t", "web", "--safe-mode", "acp"]));
    // Its key is in the owner's `.env`, which the run's home links to; the rest of the owner's home is not there.
    assert_eq!(command.env.get("HERMES_HOME").map(String::as_str), Some("/run/own/client-home/.hermes"));
    assert_eq!(command.timeout_ms, Some(960_000));
    // The prompt is not on the command line or stdin: the run's log sends it over ACP.
    assert_eq!((command.stdin, outcome.exported), (None, Some(json::parse(usage).expect("JSON"))));

    // Without a run directory the report is in the export directory, and a run that names no provider passes the word node's template makes of it.
    let bare = request(RunClient::Hermes, "hermes", "deepseek", RunExtras::default());
    let process = Fake::answering("an answer");
    launch(&Memory::default().with("/run/export/usage.json", usage), &process, &bare).expect("the launch");
    assert_eq!(flag(&process.first(), "--usage-file").as_deref(), Some("/run/export/usage.json"));
    assert_eq!(flag(&process.first(), "--provider").as_deref(), Some("undefined"));
}

#[test]
fn hermes_on_a_litellm_route_reads_the_route_key_from_the_secret_store_into_its_own_environment() {
    let mut routed = request(RunClient::Hermes, "hermes", "glm-5.3", RunExtras::default());
    routed.launch.provider = Some("litellm-opencode-go".to_string());
    let process = Fake::answering("an answer");
    launch(&hermes_home(), &process, &routed).expect("the launch");
    let command = process.first();
    assert_eq!(command.command, "/bin/sh");
    assert_eq!(
        command.args[..5],
        strings(&["-c", crate::launchers::HERMES_KEYED, "hermes-keyed", "agent-kit-secret", "LITELLM_OPENCODE_KEY"])[..]
    );
    // The key is read with the owner's own environment; the run home's variables reach Hermes after it, through `env`.
    assert_eq!(command.args[5], "env");
    assert!(command.args.contains(&"HERMES_HOME=/run/export.client-home/.hermes".to_string()));
    assert!(command.args.contains(&"HOME=/run/export.client-home".to_string()));
    assert!(!command.env.contains_key("HOME"));
    assert_eq!(command.args[command.args.len() - 2..], strings(&["--ignore-rules", "acp"])[..]);
    assert_eq!(flag(&command, "--provider").as_deref(), Some("litellm-opencode-go"));
    assert_eq!(crate::launchers::hermes_key("litellm-nowhere"), None);
    assert_eq!(crate::launchers::hermes_key("deepinfra"), None);
}

#[test]
fn the_hermes_key_wrapper_exports_the_key_and_refuses_to_run_without_one() {
    let dir = std::env::temp_dir().join(format!("hermes-keyed-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let secret = dir.join("secret");
    std::fs::write(&secret, "#!/bin/sh\n[ \"$2\" = K ] && echo sk-test\n").unwrap();
    std::fs::set_permissions(&secret, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let run = |name: &str| std::process::Command::new("sh").args(["-c", crate::launchers::HERMES_KEYED, "hermes-keyed", secret.to_str().unwrap(), name, "sh", "-c", "printf %s \"$K\""]).output().unwrap();
    let ok = run("K");
    assert_eq!((ok.status.code(), String::from_utf8_lossy(&ok.stdout).to_string()), (Some(0), "sk-test".to_string()));
    let missing = run("OTHER");
    assert_eq!(missing.status.code(), Some(70));
    assert!(String::from_utf8_lossy(&missing.stderr).contains("gave no key"));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The git directories a writing run names: the worktree's own, and the repository's shared ones.
fn git_writable() -> Vec<String> {
    strings(&["/repo/.git/worktrees/run-1", "/repo/.git/objects", "/repo/.git/refs", "/repo/.git/logs"])
}

fn with_git_writable(mut request: ClientRunRequest) -> ClientRunRequest {
    request.paths.git_writable = Some(git_writable());
    request
}

#[test]
fn adds_each_git_directory_right_after_the_work_directory_so_the_sandbox_can_commit_in_the_worktree() {
    let process = Fake::answering("");
    let mut writing = with_git_writable(request(RunClient::Codex, "codex", "gpt", RunExtras::default()));
    writing.launch.mode = Some(RunMode::Write);

    launch(&signed_in_codex(), &process, &writing).expect("the launch");

    // Codex's own sandbox cannot nest in the launcher's (ADR-0016): the launcher is the sandbox, and it is the
    // one that is told the worktree and its git directories are writable.
    let command = process.first();
    let at = command.args.iter().position(|arg| arg == "-C").expect("-C");
    assert_eq!(command.args[at + 1], WORK);
    assert_eq!(command.args.len(), at + 2, "no --add-dir: only Codex's own workspace sandbox reads it");
    let writes = grant_values(&process.grants.lock().expect("the grants")[0], "--write");
    assert_eq!(writes[..1 + git_writable().len()], [vec![WORK.to_string()], git_writable()].concat()[..]);
    assert_eq!(flag(&command, "-s").as_deref(), Some("danger-full-access"));
    assert_eq!(command.stdin.as_deref(), Some("read this"));
    assert_eq!(command.timeout_ms, Some(900_000));
}

#[test]
fn adds_no_git_directory_for_a_read_only_run_or_a_writing_run_that_names_none_or_another_client() {
    let process = Fake::answering("");
    launch(&signed_in_codex(), &process, &with_git_writable(request(RunClient::Codex, "codex", "gpt", RunExtras::default()))).expect("the launch");
    assert_eq!(flags(&process.first(), "--add-dir"), Vec::<String>::new());
    assert_eq!(flag(&process.first(), "-s").as_deref(), Some("danger-full-access"));
    // A read-only run reads its work directory and writes nothing of it.
    let grants = process.grants.lock().expect("the grants")[0].clone();
    // The prompt file sits beside the export directory, not in it, so it is read too (Vibe takes it by path).
    assert_eq!(grant_values(&grants, "--read"), vec![WORK.to_string(), "/run/prompt.md".to_string()]);
    assert!(!grant_values(&grants, "--write").contains(&WORK.to_string()));

    let process = Fake::answering("");
    let mut writing = request(RunClient::Codex, "codex", "gpt", RunExtras::default());
    writing.launch.mode = Some(RunMode::Write);
    launch(&signed_in_codex(), &process, &writing).expect("the launch");
    assert_eq!(flags(&process.first(), "--add-dir"), Vec::<String>::new());
    assert_eq!(grant_values(&process.grants.lock().expect("the grants")[0], "--write")[0], WORK);

    let process = Fake::answering(r#"{"type":"result","result":"fine"}"#);
    let mut claude = with_git_writable(request(RunClient::Claude, "claude", "sonnet", RunExtras::default()));
    claude.launch.mode = Some(RunMode::Write);
    launch(&Memory::default(), &process, &claude).expect("the launch");
    assert!(!process.first().args.contains(&"--add-dir".to_string()));
    assert!(!process.first().args.contains(&git_writable()[0]));
}

#[test]
fn every_client_has_a_launcher_that_builds_its_command_and_reads_its_output() {
    let request = launch_request("m");
    let extras = LaunchExtras::default();
    for client in RunClient::ALL {
        let launcher = launcher(client);
        let command = (launcher.command)("bin", &request, &paths(), "p", Some(&extras));
        assert!(!command.command.is_empty());
        let nothing = (launcher.read)("", None);
        assert_eq!(nothing.answer, None, "{client:?}");
        // Building a command without any extras is the same for the clients that apply none.
        let bare = (launcher.command)("bin", &request, &paths(), "p", None);
        assert_eq!(bare.cwd.as_deref(), Some(WORK));
        assert_eq!(launcher.report_path.is_some(), matches!(client, RunClient::Vibe | RunClient::Hermes));
    }
    assert_eq!(DELEGATION_MARK, "AGENT_KIT_DELEGATION");
    let vibe_bare = (launcher(RunClient::Vibe).command)("vibe", &request, &paths(), "p", None);
    assert_eq!(vibe_bare.env.len(), 4);
    assert_eq!(launcher(RunClient::Vibe).report_path.map(|path| path(&paths())).as_deref(), Some("/run/export/export.json"));
}

fn found(stdout: &str) -> Result<ProcessResult, String> {
    Ok(finished(stdout, 0))
}

fn no_items() -> Result<ProcessResult, String> {
    found("(@ao [], @ao [])\n")
}

/// No real key: the fakes answer the keyring lookups, and the `.env` holds a placeholder.
fn signed_in(platform: &str, keyring: Option<(&str, Result<ProcessResult, String>)>, dotenv: Option<&str>) -> (bool, Vec<ProcessCommand>) {
    let mut process = Fake::default();
    if let Some((program, answer)) = keyring {
        process = process.program(program, answer);
    }
    let files = dotenv.map_or_else(Memory::default, |text| Memory::default().with("/h/.vibe/.env", text));
    let answer = vibe_signed_in(&process, &files, "/h/.vibe", platform).expect("the check");
    let ran = process.ran.lock().expect("the launches").clone();
    (answer, ran)
}

#[test]
fn counts_the_keychain_item_on_macos_asked_without_printing_it() {
    let (answer, ran) = signed_in("darwin", Some(("security", found("keychain: \"/Users/me/Library/Keychains/login.keychain-db\"\n"))), None);
    assert!(answer);
    assert_eq!(ran, vec![ProcessCommand::new("security", &["find-generic-password", "-s", "ai.mistral.vibe", "-a", "MISTRAL_API_KEY"])]);
    assert!(!ran[0].args.contains(&"-w".to_string()));
}

#[test]
fn falls_back_to_the_dotenv_on_macos_when_the_keychain_has_no_item() {
    let missing = || Ok(ProcessResult { stdout: String::new(), stderr: "not found".to_string(), exit_code: 44, timed_out: false });
    assert!(!signed_in("darwin", Some(("security", missing())), None).0);
    assert!(signed_in("darwin", Some(("security", missing())), Some("MISTRAL_API_KEY='placeholder'\n")).0);
}

#[test]
fn counts_an_unlocked_or_a_locked_secret_service_item_on_linux() {
    let (answer, ran) = signed_in("linux", Some(("gdbus", found("([objectpath '/org/freedesktop/secrets/collection/login/3'], @ao [])\n"))), None);
    assert!(answer);
    let mut expected = ProcessCommand::new(
        "gdbus",
        &[
            "call",
            "--session",
            "--timeout",
            "5",
            "--dest",
            "org.freedesktop.secrets",
            "--object-path",
            "/org/freedesktop/secrets",
            "--method",
            "org.freedesktop.Secret.Service.SearchItems",
            "{'service': 'ai.mistral.vibe', 'username': 'MISTRAL_API_KEY'}",
        ],
    );
    expected.timeout_ms = Some(6000);
    assert_eq!(ran, vec![expected]);
    assert!(signed_in("linux", Some(("gdbus", found("(@ao [], [objectpath '/org/freedesktop/secrets/collection/login/3'])\n"))), None).0);
}

#[test]
fn is_signed_out_on_linux_when_the_secret_service_has_no_item_and_there_is_no_dotenv_or_it_sets_nothing() {
    assert!(!signed_in("linux", Some(("gdbus", no_items())), None).0);
    assert!(!signed_in("linux", Some(("gdbus", no_items())), Some("MISTRAL_API_KEY=\nOTHER=x\n")).0);
    // A quoted path with nothing between the quotes is no item path.
    assert!(!signed_in("linux", Some(("gdbus", found("('/')\n"))), None).0);
    assert!(!signed_in("linux", Some(("gdbus", found("('/' ''/)\n"))), None).0);
}

#[test]
fn counts_the_dotenv_on_linux_when_the_secret_service_has_no_item_or_there_is_none_to_ask() {
    assert!(signed_in("linux", Some(("gdbus", no_items())), Some("MISTRAL_API_KEY=placeholder\n")).0);
    let no_service = Ok(ProcessResult { stdout: String::new(), stderr: "ServiceUnknown".to_string(), exit_code: 1, timed_out: false });
    assert!(!signed_in("linux", Some(("gdbus", no_service)), None).0);
    assert!(signed_in("linux", Some(("gdbus", Err("spawn gdbus ENOENT".to_string()))), Some("MISTRAL_API_KEY=\"placeholder\"\n")).0);
}

#[test]
fn reads_the_dotenv_line_the_way_the_pattern_does() {
    for (line, signed) in [
        ("MISTRAL_API_KEY=x", true),
        ("  MISTRAL_API_KEY = x", true),
        ("\tMISTRAL_API_KEY=\"x\"", true),
        ("MISTRAL_API_KEY='x", true),
        ("MISTRAL_API_KEY=", false),
        ("MISTRAL_API_KEY=   ", false),
        ("MISTRAL_API_KEY=''", false),
        ("MISTRAL_API_KEY=\"\"x", false),
        ("MISTRAL_API_KEY='", false),
        ("MISTRAL_API_KEY x", false),
        ("OTHER_MISTRAL_API_KEY=x", false),
        ("# MISTRAL_API_KEY=x", false),
        ("", false),
    ] {
        assert_eq!(signed_in("win32", None, Some(line)).0, signed, "{line:?}");
    }
    assert!(signed_in("win32", None, Some("OTHER=1\nMISTRAL_API_KEY=x\n")).0);
}

#[test]
fn asks_no_keyring_on_a_platform_it_does_not_know_the_keyring_of_so_only_the_dotenv_counts() {
    let (answer, ran) = signed_in("win32", None, Some("MISTRAL_API_KEY=placeholder\n"));
    assert!(answer);
    assert!(ran.is_empty());
    assert_eq!(keyring_query("win32"), None);
}

#[test]
fn times_the_secret_service_lookup_and_leaves_the_keychain_untimed() {
    assert!(keyring_query("linux").and_then(|query| query.timeout_ms).is_some_and(|ms| ms > 0));
    assert_eq!(keyring_query("darwin").and_then(|query| query.timeout_ms), None);
}

#[test]
fn a_dotenv_that_cannot_be_looked_at_or_read_is_a_failure_not_a_signed_out_home() {
    let process = Fake::default();
    let files = Memory::default().unlookable("/h/.vibe/.env");
    assert_eq!(vibe_signed_in(&process, &files, "/h/.vibe", "win32").expect_err("a failure").code, "unexpected");
    let files = Memory::default().with("/h/.vibe/.env", "MISTRAL_API_KEY=x").unreadable("/h/.vibe/.env");
    assert_eq!(vibe_signed_in(&process, &files, "/h/.vibe", "win32").expect_err("a failure").code, "unexpected");
}

#[test]
fn names_the_platform_the_way_node_does() {
    assert_eq!(node_platform_of("macos"), "darwin");
    assert_eq!(node_platform_of("windows"), "win32");
    assert_eq!(node_platform_of("linux"), "linux");
    assert_eq!(node_platform(), node_platform_of(std::env::consts::OS));
}

#[test]
fn runs_opencode_on_a_litellm_provider_with_the_routes_key_read_into_its_environment() {
    let process = Fake::answering("");

    launch(&opencode_home(), &process, &request(RunClient::Opencode, "opencode", "litellm-opencode-go/glm-5.3", RunExtras::default())).expect("the launch");

    let command = process.first();
    assert_eq!(command.command, "/bin/sh");
    let from_binary = command.args.iter().position(|arg| arg == "opencode").expect("the binary");
    assert_eq!(command.args[..5], strings(&["-c", crate::launchers::OPENCODE_KEYED, "opencode-keyed", "agent-kit-secret", "LITELLM_OPENCODE_KEY"])[..]);
    assert_eq!(command.args[5], "env");
    assert!(command.args[6..from_binary].contains(&"XDG_CONFIG_HOME=/run/export.client-home/.config".to_string()));
    assert!(!command.env.contains_key("XDG_CONFIG_HOME"));
    assert_eq!(
        command.args[from_binary..],
        strings(&[
            "opencode",
            "run",
            "--standalone",
            "--model",
            "litellm-opencode-go/glm-5.3",
            "--format",
            "json",
            "--",
            "read this",
        ])[..]
    );
}

#[test]
fn a_dry_run_of_a_client_with_a_run_home_removes_the_home_and_starts_nothing() {
    let process = Fake::answering("");
    let files = Memory::default();
    let mut machine = env();
    machine.insert("AGENT_KIT_SANDBOX".to_string(), "sbx-dry-run".to_string());
    let refused = ClientRun { process: &process, files: &files, clock: &crate::adapters::clock::SystemClock, env: &machine }.launch(&request(RunClient::Opencode, "opencode", "opencode-go/kimi", RunExtras::default()));
    let error = gateway(refused.expect_err("a dry run"));
    assert_eq!(error.code, "sandbox-dry-run");
    // The working directory read-only, the run directory and the run home written, the prompt read.
    assert!(error.message.contains(r#""mounts":["/run/work:ro","/run/export","/run/prompt.md:ro","/run/export.client-home"]"#), "{}", error.message);
    assert!(error.message.contains(r#""workdir":"/run/work""#), "{}", error.message);
    assert_eq!(process.count(), 0);
    assert_eq!(files.removed.lock().expect("removed").as_slice(), ["/run/export.client-home"]);
}

#[test]
fn vibe_cannot_reach_a_server_by_url_but_opencode_takes_an_attached_server() {
    let process = Fake::answering("{}");
    let remote = AttachedServer { name: "packet".to_string(), command: String::new(), args: Vec::new(), url: Some("http://host.docker.internal:9/mcp".to_string()) };
    let extras = RunExtras { mcp_servers: Some(vec![remote.clone()]), ..RunExtras::default() };
    let error = gateway(launch(&Memory::default(), &process, &vibe(extras)).expect_err("a refusal"));
    assert_eq!((error.code.as_str(), error.message.as_str()), ("extras-not-supported", "vibe cannot reach the packet MCP server by url: it starts a server as a program"));
    assert_eq!(process.count(), 0);
    let attached = RunExtras { mcp_servers: Some(vec![remote]), ..RunExtras::default() };
    crate::client_run::require_supported_extras(RunClient::Opencode, &attached).expect("OpenCode declares attached servers in its run home");
}

#[test]
fn a_repair_round_continues_the_session_of_a_client_that_can_resume_and_no_other() {
    let extras = crate::launchers::LaunchExtras { resume: Some("S-1".to_string()), ..crate::launchers::LaunchExtras::default() };
    let write = LaunchRequest { mode: Some(crate::run::RunMode::Write), ..launch_request("m") };
    let args = |client: RunClient, extras: Option<&crate::launchers::LaunchExtras>| (crate::launchers::launcher(client).command)("bin", &write, &paths(), "p", extras).args;
    // Claude Code: `--resume <id>`; the prompt stays on stdin.
    let claude = args(RunClient::Claude, Some(&extras));
    let at = claude.iter().position(|arg| arg == "--resume").expect("--resume");
    assert_eq!(claude[at + 1], "S-1");
    // OpenCode: `--session <id>` before the message.
    let opencode = args(RunClient::Opencode, Some(&extras));
    let at = opencode.iter().position(|arg| arg == "--session").expect("--session");
    assert_eq!((opencode[at + 1].as_str(), opencode.last().map(String::as_str)), ("S-1", Some("p")));
    // Codex: `exec resume <id>`, which takes no `-s` or `-C`: the sandbox is configuration and the prompt is stdin.
    let codex = args(RunClient::Codex, Some(&extras));
    assert_eq!(&codex[..3], ["exec", "resume", "S-1"]);
    assert!(codex.contains(&"sandbox_mode=\"workspace-write\"".to_string()) && !codex.contains(&"-s".to_string()) && !codex.contains(&"-C".to_string()), "{codex:?}");
    assert_eq!(codex.last().map(String::as_str), Some("-"));
    // A launch that is not a resume is what it always was; a client that cannot resume ignores the session.
    for client in [RunClient::Claude, RunClient::Opencode, RunClient::Codex] {
        let plain = args(client, None);
        assert!(!plain.iter().any(|arg| arg == "--resume" || arg == "--session" || arg == "resume"), "{plain:?}");
    }
    for client in [RunClient::Vibe, RunClient::Agy, RunClient::Hermes] {
        assert_eq!(args(client, Some(&extras)), args(client, None), "{}", client.as_str());
    }
}

#[test]
fn a_resumed_codex_round_in_a_worktree_with_a_git_directory_outside_it_may_write_there() {
    let extras = crate::launchers::LaunchExtras { resume: Some("S-1".to_string()), ..crate::launchers::LaunchExtras::default() };
    let write = LaunchRequest { mode: Some(crate::run::RunMode::Write), ..launch_request("m") };
    let paths = LaunchPaths { git_writable: Some(vec!["/repo/.git/worktrees/w".to_string()]), ..paths() };
    let codex = (crate::launchers::launcher(RunClient::Codex).command)("bin", &write, &paths, "p", Some(&extras)).args;
    assert!(codex.contains(&r#"sandbox_workspace_write.writable_roots=["/repo/.git/worktrees/w"]"#.to_string()), "{codex:?}");
    assert!(!codex.contains(&"--add-dir".to_string()), "{codex:?}");
    // A read-only round has nothing to write, so it is given no roots.
    let read = LaunchRequest { mode: Some(crate::run::RunMode::ReadOnly), ..launch_request("m") };
    let codex = (crate::launchers::launcher(RunClient::Codex).command)("bin", &read, &paths, "p", Some(&extras)).args;
    assert!(codex.contains(&"sandbox_mode=\"read-only\"".to_string()) && !codex.iter().any(|arg| arg.contains("writable_roots")), "{codex:?}");
}

const CHECK: &str = "sh /run/inner-check/inner-check.sh";

fn with_inner_check(mut request: ClientRunRequest) -> ClientRunRequest {
    request.launch.mode = Some(RunMode::Write);
    request.extras.inner_check = Some(CHECK.to_string());
    request
}

#[test]
fn a_claude_writing_run_may_run_the_inner_check_through_one_exact_bash_pattern() {
    let process = Fake::answering("");
    launch(&Memory::default(), &process, &with_inner_check(request(RunClient::Claude, "claude", "sonnet", RunExtras::default()))).expect("the launch");
    assert_eq!(flag(&process.first(), "--allowedTools").as_deref(), Some("Read,Grep,Glob,Edit,Write,Bash(sh /run/inner-check/inner-check.sh)"));
    // A read-only run never gets it, whatever the extras say.
    let read = Fake::answering("");
    let mut reading = request(RunClient::Claude, "claude", "sonnet", RunExtras::default());
    reading.extras.inner_check = Some(CHECK.to_string());
    launch(&Memory::default(), &read, &reading).expect("the launch");
    assert_eq!(flag(&read.first(), "--allowedTools").as_deref(), Some("Read,Grep,Glob"));
}

#[test]
fn a_vibe_writing_run_with_an_inner_check_runs_through_an_agent_of_its_own_home_that_may_run_its_check() {
    let process = Fake::answering("");
    let files = Memory::default();
    launch(&files, &process, &with_inner_check(vibe(RunExtras::default()))).expect("the launch");
    assert_eq!(flag(&process.first(), "--agent").as_deref(), Some("delegate-write-check"));
    let written = files.written.lock().expect("written");
    let agent = written.get("/run/export.client-home/vibe/agents/delegate-write-check.toml").expect("the agent file");
    assert!(agent.contains(&format!("allowlist = [\"{CHECK}\"]")) && !agent.contains("permission"), "{agent}");
    // No MCP server is attached beside it.
    assert!(!process.first().env.contains_key("VIBE_MCP_SERVERS"));
    assert_eq!(process.first().env.get("VIBE_ENABLE_MCP").map(String::as_str), Some("false"));
}

#[test]
fn a_vibe_agent_that_cannot_be_written_fails_the_launch_before_anything_runs() {
    let process = Fake::answering("");
    let files = Memory::default().unwritable("/run/export.client-home/vibe/agents/delegate-write-check.toml");
    let error = gateway(launch(&files, &process, &with_inner_check(vibe(RunExtras::default()))).expect_err("refused"));
    assert_eq!(error.code, "unconfined");
    assert!(error.message.contains("cannot write the inner check's agent"), "{}", error.message);
    assert_eq!(process.count(), 0);
}

#[test]
fn an_opencode_writing_run_with_an_inner_check_gets_one_allowed_command_in_its_config_and_no_server() {
    let process = Fake::answering("");
    let files = opencode_home();
    launch(&files, &process, &with_inner_check(request(RunClient::Opencode, "opencode", "litellm-opencode-go/glm-5.3", RunExtras::default()))).expect("the launch");
    let written = files.written.lock().expect("written");
    let config = written.get("/run/export.client-home/opencode.json").expect("the config");
    assert!(config.contains(CHECK) && config.contains("\"bash\": true"), "{config}");
    assert!(!config.contains("\"mcp\""), "{config}");
}

#[test]
fn an_opencode_config_without_the_members_the_allow_needs_fails_the_launch_before_anything_runs() {
    let process = Fake::answering("");
    let asked = with_inner_check(request(RunClient::Opencode, "opencode", "litellm-opencode-go/glm-5.3", RunExtras::default()));
    let bare = opencode_home().emptied("/run/export.client-home/opencode.json");
    let error = gateway(launch(&bare, &process, &asked).expect_err("refused"));
    assert_eq!(error.code, "unconfined");
    assert!(error.message.contains("opencode: /run/export.client-home/opencode.json: the OpenCode config has no `permissions` as an array"), "{}", error.message);
    assert_eq!(process.count(), 0);
}

#[test]
fn an_opencode_config_that_does_not_parse_or_cannot_be_rewritten_fails_the_launch_before_anything_runs() {
    let process = Fake::answering("");
    let asked = with_inner_check(request(RunClient::Opencode, "opencode", "litellm-opencode-go/glm-5.3", RunExtras::default()));
    let garbled = opencode_home().garbled("/run/export.client-home/opencode.json");
    let error = gateway(launch(&garbled, &process, &asked).expect_err("refused"));
    assert_eq!(error.code, "unconfined");
    assert!(error.message.contains("does not parse"), "{}", error.message);
    let locked = opencode_home().unrewritable("/run/export.client-home/opencode.json");
    let error = gateway(launch(&locked, &process, &asked).expect_err("refused"));
    assert!(error.message.contains("cannot write /run/export.client-home/opencode.json"), "{}", error.message);
    assert_eq!(process.count(), 0);
}

#[test]
fn an_opencode_read_only_run_is_given_no_inner_check_even_when_the_caller_asks() {
    let process = Fake::answering("");
    let files = opencode_home();
    let mut asked = request(RunClient::Opencode, "opencode", "litellm-opencode-go/glm-5.3", RunExtras::default());
    asked.extras.inner_check = Some(CHECK.to_string());
    launch(&files, &process, &asked).expect("the launch");
    let written = files.written.lock().expect("written");
    let config = written.get("/run/export.client-home/opencode.json").expect("the config");
    assert!(!config.contains(CHECK) && !config.contains("\"bash\": true"), "{config}");
}

#[test]
fn an_opencode_config_that_cannot_be_read_back_or_parsed_fails_the_launch_before_anything_runs() {
    let process = Fake::answering("");
    let unreadable = with_inner_check(request(RunClient::Opencode, "opencode", "litellm-opencode-go/glm-5.3", RunExtras::default()));
    let files = opencode_home().unreadable("/run/export.client-home/opencode.json");
    let error = gateway(launch(&files, &process, &unreadable).expect_err("refused"));
    assert_eq!(error.code, "unconfined");
    assert!(error.message.contains("cannot read"), "{}", error.message);
    assert_eq!(process.count(), 0);
}

/// The language servers of a run (#1094): a Rust and a Go server, as a run in a repository of both turns them on.
fn servers_on() -> crate::lsp::LspPlan {
    use crate::lsp::{Language, LspPlan, LspServer};
    LspPlan {
        languages: vec![Language::Rust, Language::Go],
        servers: vec![LspServer { language: Language::Rust, path: "/opt/bin/rust-analyzer".to_string() }, LspServer { language: Language::Go, path: "/opt/bin/gopls".to_string() }],
        reads: vec!["/home/test/.rustup".to_string()],
        unavailable: None,
    }
}

fn with_servers(mut request: ClientRunRequest, plan: crate::lsp::LspPlan) -> ClientRunRequest {
    request.extras.lsp = Some(plan);
    request
}

const OPENCODE_CONFIG: &str = "/run/export.client-home/opencode.json";

fn opencode_asked() -> ClientRunRequest {
    request(RunClient::Opencode, "opencode", "litellm-opencode-go/glm-5.3", RunExtras::default())
}

#[test]
fn an_opencode_run_declares_its_language_servers_in_its_own_config_and_grants_them_to_the_sandbox() {
    for mode in [RunMode::ReadOnly, RunMode::Write] {
        let process = Fake::answering("");
        let files = opencode_home();
        let mut asked = with_servers(opencode_asked(), servers_on());
        asked.launch.mode = Some(mode);
        launch(&files, &process, &asked).expect("the launch");

        let written = files.written.lock().expect("written");
        let config = json::parse(written.get(OPENCODE_CONFIG).expect("the config")).expect("JSON");
        let lsp = config.as_object().and_then(|config| config.get("lsp")).and_then(Value::as_object).expect("an lsp member");
        assert_eq!(lsp.entries().into_iter().map(|(id, _)| id).collect::<Vec<_>>(), ["rust", "gopls"]);
        assert_eq!(json::compact(lsp.get("gopls").expect("gopls")), r#"{"command":["/opt/bin/gopls"],"extensions":[".go"]}"#);
        // The servers are programs the sandbox runs from their grants; the toolchain is read-only.
        let command = process.first();
        for variable in ["OPENCODE_EXPERIMENTAL_LSP_TOOL=true", "OPENCODE_DISABLE_LSP_DOWNLOAD=true"] {
            assert!(command.args.contains(&variable.to_string()), "{variable}: {:?}", command.args);
        }
        let grants = process.grants.lock().expect("the grants")[0].clone();
        assert_eq!(grant_values(&grants, "--run-from"), ["opencode", "/opt/bin/rust-analyzer", "/opt/bin/gopls"]);
        assert!(grant_values(&grants, "--read").contains(&"/home/test/.rustup".to_string()));
    }
}

#[test]
fn a_run_whose_servers_are_unavailable_changes_nothing_of_its_client() {
    let unavailable = crate::lsp::LspPlan { servers: Vec::new(), reads: Vec::new(), unavailable: Some("none installed".to_string()), ..servers_on() };
    for (client, model) in [(RunClient::Opencode, "litellm-opencode-go/glm-5.3"), (RunClient::Claude, "sonnet")] {
        let process = Fake::answering("");
        let files = opencode_home();
        launch(&files, &process, &with_servers(request(client, client.as_str(), model, RunExtras::default()), unavailable.clone())).expect("the launch");
        let written = files.written.lock().expect("written");
        assert!(!written.values().any(|text| text.contains("\"lsp\"") || text.contains("lsp-plugin")), "{written:?}");
        let command = process.first();
        assert!(!command.args.contains(&"--plugin-dir".to_string()) && !command.args.contains(&"OPENCODE_EXPERIMENTAL_LSP_TOOL=true".to_string()));
        let grants = process.grants.lock().expect("the grants")[0].clone();
        assert_eq!(grant_values(&grants, "--run-from"), [client.as_str()]);
    }
}

#[test]
fn a_claude_run_loads_its_language_servers_from_a_plugin_of_its_own() {
    let process = Fake::answering(r#"{"type":"result","result":"fine"}"#);
    let files = Memory::default();
    let mut asked = with_servers(request(RunClient::Claude, "claude", "sonnet", RunExtras::default()), servers_on());
    asked.launch.mode = Some(RunMode::ReadOnly);
    launch(&files, &process, &asked).expect("the launch");

    let command = process.first();
    assert_eq!(flag(&command, "--plugin-dir").as_deref(), Some("/run/export.client-home/lsp-plugin"));
    let written = files.written.lock().expect("written");
    let servers = json::parse(written.get("/run/export.client-home/lsp-plugin/.lsp.json").expect("the servers")).expect("JSON");
    assert_eq!(servers.as_object().expect("an object").entries().into_iter().map(|(name, _)| name).collect::<Vec<_>>(), ["rust-analyzer", "gopls"]);
    assert!(written.contains_key("/run/export.client-home/lsp-plugin/.claude-plugin/plugin.json"));
    let grants = process.grants.lock().expect("the grants")[0].clone();
    assert_eq!(grant_values(&grants, "--run-from"), ["claude", "/opt/bin/rust-analyzer", "/opt/bin/gopls"]);
}

#[test]
fn a_launch_that_cannot_write_its_language_server_config_is_refused_before_anything_runs() {
    let process = Fake::answering("");
    let unreadable = opencode_home().unreadable(OPENCODE_CONFIG);
    let error = gateway(launch(&unreadable, &process, &with_servers(opencode_asked(), servers_on())).expect_err("refused"));
    assert_eq!(error.code, "unconfined");
    assert!(error.message.starts_with(&format!("opencode: cannot read {OPENCODE_CONFIG}")), "{}", error.message);

    let garbled = opencode_home().garbled(OPENCODE_CONFIG);
    let error = gateway(launch(&garbled, &process, &with_servers(opencode_asked(), servers_on())).expect_err("refused"));
    assert!(error.message.starts_with(&format!("opencode: {OPENCODE_CONFIG} does not parse")), "{}", error.message);

    let arrayed = opencode_home().arrayed(OPENCODE_CONFIG);
    let error = gateway(launch(&arrayed, &process, &with_servers(opencode_asked(), servers_on())).expect_err("refused"));
    assert!(error.message.ends_with("the OpenCode config is not an object"), "{}", error.message);

    let unrewritable = opencode_home().unrewritable(OPENCODE_CONFIG);
    let error = gateway(launch(&unrewritable, &process, &with_servers(opencode_asked(), servers_on())).expect_err("refused"));
    assert!(error.message.starts_with(&format!("opencode: cannot write {OPENCODE_CONFIG}")), "{}", error.message);

    let blocked = Memory::default().unwritable("/run/export.client-home/lsp-plugin/.lsp.json");
    let error = gateway(launch(&blocked, &process, &with_servers(request(RunClient::Claude, "claude", "sonnet", RunExtras::default()), servers_on())).expect_err("refused"));
    assert!(error.message.starts_with("claude: cannot write the language server plugin /run/export.client-home/lsp-plugin/.lsp.json"), "{}", error.message);
    assert_eq!(process.count(), 0);
}
