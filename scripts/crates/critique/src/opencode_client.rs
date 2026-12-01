//! The OpenCode critic client: one critic through OpenCode on a model named as OpenCode launches it
//! (`litellm-opencode-go/glm-5.3-flash`, `litellm-free/free/gemma-4-31b-it`, `opencode/beam-free`), launched through the
//! gateway's client run with the critic's copy of the packet as its working directory and the prompt as its message.
//! The launch is read-only by its tools: the run's own config denies everything and allows `read`, `grep` and `glob`,
//! with no web tool, no shell and no edit, and declares no MCP server but the runner's search server when the critic
//! has one. OpenCode runs in its own Docker Sandbox (ADR-0019) through the gateway's launch path, so it can read only its
//! packet copy and its run home; a critic whose sandbox cannot start does not start. In a sandbox the search server is
//! the runner's own, served over HTTP on the host's loopback for the length of the critic, since no sandbox image holds
//! its program. The stream is still checked afterwards as a second layer: any other tool, or a path outside the packet,
//! voids the review, and the tripwire catches a write. A Vibe plan account is never a route of this client.

use crate::clients::{ClientReadiness, CriticLaunch, CriticOutcome, CriticReport, CriticTokens};
use crate::critic_tools::{opencode_search_tool, CriticToolset, ToolCall, OPENCODE_TOOLS, VIBE_SEARCH_SERVER};
use crate::error::CritiqueError;
use crate::findings::{parse_findings, FindingsParse};
use crate::packet_paths::{glob_outside, outside_packet};
use crate::paths::{join, launch_paths};
use crate::routing::OpenCodeCriticClient;
use crate::runtime::Runtime;
use crate::search_server::serve_http;
use crate::vibe_client::{js_string, on_path};
use model_gateway::client_run::{ClientRun, ClientRunError, ClientRunRequest};
use model_gateway::extras::{AttachedServer, RunExtras};
use model_gateway::json::{self, Object, Value};
use model_gateway::launchers::LaunchRequest;
use model_gateway::outputs::ClientOutput;
use model_gateway::ports::{LaunchWatch, Process, ProcessResult, Stream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use model_gateway::run::{RunClient, RunMode};
use model_gateway::run_home::opencode_route_problem;
use model_gateway::sandbox::SandboxBackend;
use model_gateway::sbx_launch::HOST_FROM_SANDBOX;
use model_gateway::text::js_trim;

/// The failure a critic gets when its launch was refused, so nothing ran.
pub const UNCONFINED: &str = "unconfined";

/// `opencode` on `PATH`.
pub fn opencode_sign_in(runtime: &Runtime, config: &OpenCodeCriticClient) -> Result<ClientReadiness, CritiqueError> {
    if on_path(runtime, &config.binary) {
        return Ok(ClientReadiness { ready: true, detail: None });
    }
    Ok(ClientReadiness { ready: false, detail: Some(format!("opencode: {} is not on PATH", config.binary)) })
}

/// Signed in, the model's provider is in the owner's OpenCode config (which setup writes), and a sandbox can start.
pub fn opencode_readiness(runtime: &Runtime, config: &OpenCodeCriticClient) -> Result<ClientReadiness, CritiqueError> {
    let sign_in = opencode_sign_in(runtime, config)?;
    if !sign_in.ready {
        return Ok(sign_in);
    }
    if let Some(problem) = opencode_route_problem(runtime.gateway.files.as_ref(), &runtime.gateway.env, &config.model) {
        return Ok(ClientReadiness { ready: false, detail: Some(problem) });
    }
    Ok(sandbox_readiness(&ClientRun::sandbox_ready(runtime.gateway.process.as_ref(), &runtime.gateway.env)))
}

/// Whether a sandbox can start here: sbx answers, or why an OpenCode critic does not run.
pub fn sandbox_readiness(checked: &Result<(), model_gateway::error::GatewayError>) -> ClientReadiness {
    match checked {
        Ok(()) => ClientReadiness { ready: true, detail: None },
        Err(error) => ClientReadiness { ready: false, detail: Some(format!("opencode: an OpenCode critic only runs in a Docker Sandbox, and none can start here: {}", error.message)) },
    }
}

/// An OpenCode critic that never started because its launch was refused.
pub(crate) fn unconfined_report(launch: &CriticLaunch<'_>, detail: String) -> CriticReport {
    CriticReport {
        exit_code: 125,
        stdout: String::new(),
        stderr: String::new(),
        export_path: join(&[&launch.critic_dir, "result.json"]),
        outcome: CriticOutcome::Failed { failure: UNCONFINED.to_string(), detail, cost_usd: None },
        charged_usd: 0.0,
        vibe_cost_usd: None,
        tokens: None,
        search_failure: None,
        tool_calls: Vec::new(),
    }
}

/// How the critic reaches the runner's search server, and the hosts its sandbox may reach for it.
struct SearchAccess {
    server: AttachedServer,
    allow: Vec<String>,
}

/// The server a searching critic is attached: the runner's own program where the launch is not sandboxed, else the one
/// the runner serves on the host over HTTP, which is how a critic in a Docker Sandbox reaches it.
fn search_access(launch: &CriticLaunch<'_>, in_sandbox: bool) -> Result<Option<(SearchAccess, Option<crate::search_server::HttpSearch>)>, String> {
    let CriticToolset::OpenCodeSearch { limits, server, .. } = &launch.toolset else {
        return Ok(None);
    };
    let name = VIBE_SEARCH_SERVER.to_string();
    if !in_sandbox {
        return Ok(Some((SearchAccess { server: AttachedServer { name, command: server.command.clone(), args: server.args.clone(), url: None }, allow: Vec::new() }, None)));
    }
    let http = serve_http(&launch.packet_dir, limits.clone())?;
    let port = http.port();
    let url = Some(format!("http://{HOST_FROM_SANDBOX}:{port}/mcp"));
    let allow = vec![format!("{HOST_FROM_SANDBOX}:{port}"), format!("localhost:{port}")];
    Ok(Some((SearchAccess { server: AttachedServer { name, command: String::new(), args: Vec::new(), url }, allow }, Some(http))))
}

/// One tool call of the stream: its tool, its arguments and how it ended.
#[derive(Clone, Debug, PartialEq)]
pub struct OpenCodeCall {
    pub tool: String,
    pub args: Option<Object>,
    /// `completed` or `error`, as OpenCode writes the tool's state.
    pub status: String,
    /// What the tool said when it failed.
    pub error: Option<String>,
}

/// What OpenCode's JSON event stream held beyond what the gateway reads of it (the answer, the price and the tokens).
#[derive(Clone, Debug, PartialEq)]
pub struct OpenCodeStream {
    /// How many lines of stdout were JSON events; a stream with none is not one.
    pub events: usize,
    pub calls: Vec<OpenCodeCall>,
    /// The message of the last `retry` or `error` event that names a provider rate limit: OpenCode keeps retrying a
    /// limited model until the timer kills it, so this says why a run that timed out or exited did.
    pub rate_limit: Option<String>,
}

/// A JSON object, or none for any other value or text that does not parse.
fn parse_object(text: &str) -> Option<Object> {
    json::parse(text).ok().and_then(|value| value.as_object().cloned())
}

/// Reads the stream line by line: each `tool_use` event is a call, with the state it ended in. A line that is not a JSON
/// event is passed over, as OpenCode may print a notice before its events; it cannot be a tool call.
pub fn read_stream(stdout: &str) -> OpenCodeStream {
    let mut stream = OpenCodeStream { events: 0, calls: Vec::new(), rate_limit: None };
    for event in stdout.split('\n').filter_map(parse_object) {
        stream.events += 1;
        let kind = event.get("type").and_then(Value::as_str);
        if matches!(kind, Some("retry" | "error")) {
            if let Some(message) = rate_limit_message(&event) {
                stream.rate_limit = Some(message);
            }
        }
        if kind != Some("tool_use") {
            continue;
        }
        let part = event.get("part").and_then(Value::as_object).cloned().unwrap_or_default();
        let state = part.get("state").and_then(Value::as_object).cloned().unwrap_or_default();
        let status = state.get("status").and_then(Value::as_str).unwrap_or("").to_string();
        let error = (status == "error").then(|| js_string(state.get("error")));
        stream.calls.push(OpenCodeCall { tool: js_string(part.get("tool")), args: state.get("input").and_then(Value::as_object).cloned(), status, error });
    }
    stream
}

/// The message of a `retry` or `error` event whose error is a provider rate limit: its type says so, or its status is
/// 429.
fn rate_limit_message(event: &Object) -> Option<String> {
    let error = event.get("error").and_then(Value::as_object)?;
    let limited = error.get("type").and_then(Value::as_str) == Some("provider.rate-limit") || matches!(error.get("status"), Some(Value::Num(status)) if *status == 429.0);
    limited.then(|| js_string(error.get("message")))
}

/// Every call that reached outside the packet, as `<tool> <argument>`, in order and once each: a path argument that
/// leaves it, or a glob that can.
pub fn outside_calls(calls: &[OpenCodeCall], packet_dir: &str) -> Vec<String> {
    let mut outside: Vec<String> = Vec::new();
    for call in calls {
        let arg = |key: &str| call.args.as_ref().and_then(|args| args.get(key)).and_then(Value::as_str);
        let mut reached: Vec<&str> = Vec::new();
        reached.extend(["filePath", "path"].into_iter().filter_map(arg).filter(|path| outside_packet(path, packet_dir)));
        let pattern = if call.tool == "glob" { arg("pattern") } else { None };
        reached.extend([arg("include"), arg("glob"), pattern].into_iter().flatten().filter(|glob| glob_outside(glob)));
        for argument in reached {
            let shown = format!("{} {argument}", call.tool);
            if !outside.contains(&shown) {
                outside.push(shown);
            }
        }
    }
    outside
}

/// The tools an OpenCode critic may call: the read tools, and the search server's when it has them.
pub fn allowed_tools(toolset: &CriticToolset) -> Vec<String> {
    let mut allowed: Vec<String> = OPENCODE_TOOLS.iter().map(|tool| (*tool).to_string()).collect();
    if let CriticToolset::OpenCodeSearch { search, .. } = toolset {
        allowed.extend(search.iter().map(|tool| opencode_search_tool(*tool)));
    }
    allowed
}

/// The first non-blank line of a text.
fn first_line(text: &str) -> Option<String> {
    text.split('\n').map(|line| js_trim(line).to_string()).find(|line| !line.is_empty())
}

/// Whether a provider's error says the model is rate-limited or out of quota.
fn is_rate_limit(error: &model_gateway::run::ClientError) -> bool {
    let lower = error.text.to_ascii_lowercase();
    error.status == Some(429.0) || ["429", "rate limit", "rate-limit", "quota"].iter().any(|word| lower.contains(word))
}

/// OpenCode exits 0 after a provider error too, so the stream decides: it must hold events, its tools must be the read
/// tools (and the search server's) alone, every path they took must stay in the packet, its error events fail it, and
/// its final message's last ```json block must match the output contract.
pub fn classify_run(result: &ProcessResult, output: &ClientOutput, stream: &OpenCodeStream, packet_dir: &str, time_limit_s: f64, allowed: &[String]) -> CriticOutcome {
    let cost = output.charged;
    let failed = |failure: &str, detail: String| CriticOutcome::Failed { failure: failure.to_string(), detail, cost_usd: cost };
    if result.timed_out || result.exit_code != 0 {
        if let Some(message) = &stream.rate_limit {
            return failed("rate-limited", format!("opencode was still retrying a rate-limited model when it stopped: {message}"));
        }
    }
    if result.timed_out {
        return failed("timeout", format!("opencode did not return within {}s, so the outer timer killed it", json::number_text(time_limit_s)));
    }
    if result.exit_code != 0 {
        let said = first_line(&result.stderr).map_or_else(String::new, |said| format!(": {said}"));
        return failed(&format!("exit-{}", result.exit_code), format!("opencode exited {}{said}", result.exit_code));
    }
    if js_trim(&result.stdout).is_empty() {
        return failed("empty-output", "opencode exited 0 with empty stdout".to_string());
    }
    if stream.events == 0 {
        return failed("unparseable-output", "stdout is not an OpenCode JSON event stream".to_string());
    }
    let mut unsafe_tools: Vec<&str> = Vec::new();
    for call in stream.calls.iter().filter(|call| !allowed.contains(&call.tool)) {
        if !unsafe_tools.contains(&call.tool.as_str()) {
            unsafe_tools.push(&call.tool);
        }
    }
    if !unsafe_tools.is_empty() {
        return failed("unsafe-tool", format!("the critic used tools beyond reading its packet: {}", unsafe_tools.join(", ")));
    }
    let outside = outside_calls(&stream.calls, packet_dir);
    if !outside.is_empty() {
        return failed("unsafe-tool", format!("the critic reached outside its packet: {}", outside.join(", ")));
    }
    if let Some(error) = &output.error {
        return if is_rate_limit(error) { failed("rate-limited", format!("opencode stopped on a rate limit: {}", error.text)) } else { failed("infrastructure-failure", format!("opencode stopped on an error: {}", error.text)) };
    }
    if output.failure.is_some() {
        return failed("infrastructure-failure", "opencode reported an error".to_string());
    }
    let Some(answer) = &output.answer else {
        return failed("unparseable-output", "the stream has no final message from the model".to_string());
    };
    match parse_findings(answer) {
        FindingsParse::Failed { failure, detail } => failed(failure, detail),
        FindingsParse::Ok { findings, no_findings_reason } => CriticOutcome::Ok { findings, no_findings_reason, cost_usd: cost },
    }
}

/// The calls of the stream as a journal, and why a searching critic's search failed: the first call of the search
/// server's that ended in an error.
fn journal(stream: &OpenCodeStream, searching: bool) -> (Vec<ToolCall>, Option<String>) {
    let calls = stream.calls.iter().map(|call| ToolCall { tool: call.tool.clone(), status: call.status.clone(), code: None }).collect();
    let prefix = format!("{VIBE_SEARCH_SERVER}_");
    let failure = stream.calls.iter().filter(|call| searching && call.tool.starts_with(&prefix)).find_map(|call| call.error.as_ref().map(|error| format!("{} failed: {error}", call.tool)));
    (calls, failure)
}

/// How long a provider may ask OpenCode to wait before a retry before the critic stops waiting: past it, the route
/// is limited for longer than a critic should sit idle, and fan-out's fallback runs instead.
pub const LIMIT_WAIT_MS: f64 = 60_000.0;

/// How many rate-limit retries in a row, with no model output between them, stop the critic.
pub const LIMIT_RETRIES: u32 = 3;

/// The signal a limited critic is stopped with.
const SIGTERM: i32 = 15;

/// Watches an OpenCode critic's stream while it runs and stops it when its model is rate-limited for long: OpenCode
/// keeps retrying a limited model until the outer timer kills it, which costs a critic its whole time limit.
pub struct LimitWatch<'a> {
    process: &'a dyn Process,
    pid: Mutex<Option<u32>>,
    pending: Mutex<String>,
    retries: Mutex<u32>,
    stopped: AtomicBool,
}

impl<'a> LimitWatch<'a> {
    pub fn new(process: &'a dyn Process) -> LimitWatch<'a> {
        LimitWatch { process, pid: Mutex::new(None), pending: Mutex::new(String::new()), retries: Mutex::new(0), stopped: AtomicBool::new(false) }
    }

    /// Whether the watch stopped the critic.
    pub fn stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }

    /// One event of the stream: a rate-limit retry counts towards the stop, any other event resets the count.
    fn event(&self, event: &Object) {
        let mut retries = self.retries.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if event.get("type").and_then(Value::as_str) != Some("retry") || rate_limit_message(event).is_none() {
            *retries = 0;
            return;
        }
        *retries += 1;
        let number = |key: &str| match event.get(key) {
            Some(Value::Num(value)) => Some(*value),
            _ => None,
        };
        let wait = number("nextRetryAt").zip(number("timestamp")).map(|(next, now)| next - now);
        if *retries >= LIMIT_RETRIES || wait.is_some_and(|wait| wait > LIMIT_WAIT_MS) {
            self.stop();
        }
    }

    fn stop(&self) {
        let pid = *self.pid.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(pid) = pid {
            if !self.stopped.swap(true, Ordering::SeqCst) {
                self.process.signal_group(pid, SIGTERM);
            }
        }
    }
}

impl LaunchWatch for LimitWatch<'_> {
    fn spawned(&self, pid: u32) {
        *self.pid.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(pid);
    }

    fn output(&self, stream: Stream, chunk: &[u8]) {
        if stream != Stream::Stdout {
            return;
        }
        let lines: Vec<String> = {
            let mut pending = self.pending.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            pending.push_str(&String::from_utf8_lossy(chunk));
            let Some(end) = pending.rfind('\n') else { return };
            let done: String = pending.drain(..=end).collect();
            done.split('\n').map(str::to_string).collect()
        };
        for event in lines.iter().filter_map(|line| parse_object(line)) {
            self.event(&event);
        }
    }

    fn note(&self, _text: &str) {}
}

/// The failures a continuation turn may repair: the model reviewed, but its final message held no usable block.
const CONTINUABLE: [&str; 4] = ["no-findings-block", "unparseable-findings", "invalid-findings", "missing-no-findings-reason"];

/// How much of the refused reply the continuation turn quotes back.
const REPLY_TAIL_CHARS: usize = 6000;

/// The prompt of the continuation turn: the critic's own prompt, what it last said and why that was refused, and the
/// instruction to write the block now without reviewing again.
pub fn continuation_prompt(prompt: &str, answer: &str, detail: &str) -> String {
    let chars: Vec<char> = answer.chars().collect();
    let tail: String = chars[chars.len().saturating_sub(REPLY_TAIL_CHARS)..].iter().collect();
    format!(
        "{}\n\n---\n\n# Your earlier reply\n\nYou have already reviewed these files. Your reply was refused ({detail}). It ended like this:\n\n````text\n{}\n````\n\nDo not review again. End your reply now with the one ```json block the output contract asks for, holding the findings you reached. Re-read a file only to copy a quote exactly.\n",
        js_trim(prompt),
        js_trim(&tail)
    )
}

/// One OpenCode launch and what came of it.
struct Turn {
    result: ProcessResult,
    output: ClientOutput,
    stream: OpenCodeStream,
    outcome: CriticOutcome,
}

/// Runs one critic through OpenCode and keeps its answer, price and tokens beside the stream. A critic whose model is
/// rate-limited for long is stopped early. A critic whose final message held no usable block is given one more turn
/// with its own reply, to write the block; the report carries both turns' price and tokens.
pub fn opencode_review(runtime: &Runtime, launch: &CriticLaunch<'_>, config: &OpenCodeCriticClient) -> Result<CriticReport, CritiqueError> {
    let prompt = runtime.files.read_text(&launch.prompt_path).map_err(CritiqueError::from_fs)?;
    let searching = matches!(launch.toolset, CriticToolset::OpenCodeSearch { .. });
    let first = match run_turn(runtime, launch, config, &prompt, launch.critic.max_price_usd)? {
        Ok(turn) => turn,
        Err(report) => return Ok(report),
    };
    let mut turns = vec![first];
    let retry = match (&turns[0].outcome, &turns[0].output.answer) {
        (CriticOutcome::Failed { failure, detail, .. }, Some(answer)) if CONTINUABLE.contains(&failure.as_str()) => Some(continuation_prompt(&prompt, answer, detail)),
        _ => None,
    };
    if let Some(next) = retry {
        let budget = launch.critic.max_price_usd - turns[0].output.charged.unwrap_or(0.0);
        if budget > 0.0 {
            runtime.files.write_text(&join(&[&launch.critic_dir, "continuation.md"]), &next).map_err(CritiqueError::from_fs)?;
            // A second launch the gateway refused leaves the first turn's report standing.
            turns.extend(run_turn(runtime, launch, config, &next, budget)?.ok());
        }
    }
    let charged: f64 = turns.iter().filter_map(|turn| turn.output.charged).sum();
    let priced = turns.iter().any(|turn| turn.output.charged.is_some());
    let mut tokens: Option<CriticTokens> = None;
    for turn in &turns {
        let used = &turn.output.tokens;
        if used.input > 0.0 || used.output > 0.0 {
            let sum = tokens.get_or_insert(CriticTokens { cached: 0.0, input: 0.0, output: 0.0 });
            sum.cached += used.cached;
            sum.input += used.input;
            sum.output += used.output;
        }
    }
    let last = turns.last().expect("one turn ran");
    let outcome = match last.outcome.clone() {
        CriticOutcome::Ok { findings, no_findings_reason, .. } => CriticOutcome::Ok { findings, no_findings_reason, cost_usd: priced.then_some(charged) },
        CriticOutcome::Failed { failure, detail, .. } => CriticOutcome::Failed { failure, detail, cost_usd: priced.then_some(charged) },
    };
    let export_path = join(&[&launch.critic_dir, "result.json"]);
    let number = |value: f64| Value::Num(value);
    let saved = json::object(vec![
        ("answer", last.output.answer.as_ref().map_or(Value::Null, |answer| Value::str(answer))),
        ("cost_usd", if priced { number(charged) } else { Value::Null }),
        ("tokens", tokens.as_ref().map_or(Value::Null, |tokens| json::object(vec![("cached", number(tokens.cached)), ("input", number(tokens.input)), ("output", number(tokens.output))]))),
        ("turns", number(turns.len() as f64)),
    ]);
    runtime.files.write_text(&export_path, &format!("{}\n", json::pretty(&saved))).map_err(CritiqueError::from_fs)?;
    let mut calls = Vec::new();
    let mut search_failure = None;
    for turn in &turns {
        let (turn_calls, failure) = journal(&turn.stream, searching);
        calls.extend(turn_calls);
        search_failure = search_failure.or(failure);
    }
    let joined = |pick: fn(&Turn) -> &str| turns.iter().map(pick).collect::<Vec<_>>().join("\n");
    Ok(CriticReport {
        exit_code: last.result.exit_code,
        stdout: joined(|turn| &turn.result.stdout),
        stderr: joined(|turn| &turn.result.stderr),
        export_path,
        outcome,
        // OpenCode spends on its route's own account, never the flow's Vibe cap; the run's price is the cost.
        charged_usd: charged,
        vibe_cost_usd: None,
        tokens,
        search_failure,
        tool_calls: calls,
    })
}

/// One launch of the critic with `prompt`, watched for a long rate limit; a launch the gateway refused is the report.
fn run_turn(runtime: &Runtime, launch: &CriticLaunch<'_>, config: &OpenCodeCriticClient, prompt: &str, max_price_usd: f64) -> Result<Result<Turn, CriticReport>, CritiqueError> {
    let paths = launch_paths(runtime, &launch.critic_dir, &launch.prompt_path, &launch.packet_dir)?;
    let in_sandbox = !SandboxBackend::select(&runtime.gateway.env).is_ok_and(SandboxBackend::is_host);
    let access = match search_access(launch, in_sandbox) {
        Ok(access) => access,
        Err(detail) => return Ok(Err(unconfined_report(launch, format!("opencode: the packet search server could not start on the host: {detail}")))),
    };
    let (attached, http) = match access {
        Some((access, http)) => (Some((access.server, access.allow)), http),
        None => (None, None),
    };
    let request = ClientRunRequest {
        launch: LaunchRequest { model: config.model.clone(), time_limit_s: launch.critic.time_limit_s, max_price_usd: Some(max_price_usd), mode: Some(RunMode::ReadOnly), provider: None, effort: None },
        binary: config.binary.clone(),
        client: RunClient::Opencode,
        prompt: prompt.to_string(),
        paths,
        extras: RunExtras {
            tools: Some(OPENCODE_TOOLS.iter().map(|tool| (*tool).to_string()).collect()),
            mcp_servers: attached.as_ref().map(|(server, _)| vec![server.clone()]),
            network_allow: attached.as_ref().map(|(_, allow)| allow.clone()).filter(|allow| !allow.is_empty()),
            ..RunExtras::default()
        },
    };
    let gateway = ClientRun { process: runtime.gateway.process.as_ref(), files: runtime.gateway.files.as_ref(), clock: runtime.clock.as_ref(), env: &runtime.gateway.env };
    let watch = LimitWatch::new(runtime.gateway.process.as_ref());
    let launched = gateway.launch_watched(&request, &watch);
    drop(http);
    let ran = match launched {
        Ok(ran) => ran,
        Err(ClientRunError::Gateway(error)) => return Ok(Err(unconfined_report(launch, error.message))),
        Err(ClientRunError::Spawn(message)) => return Err(CritiqueError::unexpected(message)),
    };
    let (result, output) = (ran.result, ran.output);
    let stream = read_stream(&result.stdout);
    let mut outcome = classify_run(&result, &output, &stream, &launch.packet_dir, launch.critic.time_limit_s, &allowed_tools(&launch.toolset));
    if watch.stopped() {
        let message = stream.rate_limit.clone().unwrap_or_default();
        outcome = CriticOutcome::Failed { failure: "rate-limited".to_string(), detail: format!("the critic was stopped early: its model stayed rate-limited ({message})"), cost_usd: output.charged };
    }
    Ok(Ok(Turn { result, output, stream, outcome }))
}
