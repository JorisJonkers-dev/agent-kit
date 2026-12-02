//! `mcp`: the model gateway as an MCP server over stdio, newline-delimited JSON-RPC 2.0. Its tools answer from the
//! same code the command line runs: `models`, `catalog` and `usage`; `run` and `batch`, which start a detached
//! gateway and answer with the run or batch id at once; `result`, `answer`, `cancel`, `workflow` and
//! `worktrees_clean`; and the run state (`ps`, `status`, `logs`, `tail`) from the run index and event logs. Every
//! tool has an input and an output schema, and answers with `structuredContent` beside its text. No socket is opened.
//!
//! Setup registers the server for the owner's own clients on the host (registry/estate-tooling.yaml, entry
//! `model-gateway`). It is never inside a delegate: the gateway strips the entry from every client config it
//! prepares for a run and refuses a run whose prepared config names it (`crate::gateway_mcp`), and this server
//! refuses to start in an environment a delegate runs in.

use crate::commands::{self, Command};
use crate::json::{self, Object, Value};
use crate::ports::Runtime;
use std::io::{BufRead, Write};

const PROTOCOL_VERSION: &str = "2024-11-05";

/// The most lines `logs` and `tail` return unless the caller asks for fewer.
pub const MAX_LINES: usize = 200;

/// What `logs` returns when no `limit` is given: the newest lines.
pub const DEFAULT_LINES: usize = 50;

/// One tool: its name, what it does, and the JSON Schemas of its input and its structured output.
struct ToolDef {
    name: &'static str,
    description: &'static str,
    input: &'static str,
    output: &'static str,
}

const TOOLS: [ToolDef; 14] = [
    ToolDef {
        name: "models",
        description: "List every client model this machine can use now for a repository, with its client, family, cost class, difficulty tier, effort levels and what the data policy lets a delegation to it carry; and the clients it cannot use, with the reason. Read-only; the same document as `model-gateway models`.",
        input: r#"{"type":"object","properties":{"repo":{"type":"string","description":"The repository the caller works in; without it only inline content may be sent"},"free":{"type":"boolean","description":"List only the free models"}}}"#,
        output: r#"{"type":"object","properties":{"models":{"type":"array","items":{"type":"object"}},"skipped":{"type":"array","items":{"type":"object"}},"policy":{"type":"string"}},"additionalProperties":true}"#,
    },
    ToolDef {
        name: "catalog",
        description: "One row per canonical model the LiteLLM proxy serves: modality, family, tier, context, cost, every deployment in fallback order with its probe status, and the clients and profiles that can run it now. Read-only; the same document as `model-gateway catalog --json`.",
        input: r#"{"type":"object","properties":{"repo":{"type":"string"},"route":{"type":"string","description":"Keep the models a deployment or a client of this route serves"},"status":{"type":"string","description":"Keep the models with this probe status"},"modality":{"type":"string"},"free":{"type":"boolean"}}}"#,
        output: r#"{"type":"object","properties":{"models":{"type":"array","items":{"type":"object"}}},"additionalProperties":true}"#,
    },
    ToolDef {
        name: "usage",
        description: "What every client the gateway knows has spent over the last days by day and by workflow, whether it is installed and signed in, what its plan has left and what its live reservations hold. Read-only; the same document as `model-gateway usage`.",
        input: r#"{"type":"object","properties":{"days":{"type":"integer","minimum":1,"description":"How many days back; 7 when omitted"},"workflow":{"type":"string","description":"Narrow the usage to one workflow"}}}"#,
        output: r#"{"type":"object","properties":{"clients":{"type":"array","items":{"type":"object"}}},"additionalProperties":true}"#,
    },
    ToolDef {
        name: "run",
        description: "Start one delegation and return at once. The run continues detached, exactly as `model-gateway run` would run it, and is followed with `status`, `logs` and `tail` and read with `result` and `answer`. Takes the command line's run input: workflow, prompt and either client and model, or profile and harness, or tier; mode (read-only or write); repo; and the rest. A refusal the gateway makes in its first moment (policy, cap, unknown model) comes back as the error.",
        input: r#"{"type":"object","properties":{"workflow":{"type":"string","description":"The workflow the run belongs to"},"prompt":{"type":"string"},"client":{"type":"string","description":"vibe, agy, claude, opencode, hermes or codex"},"model":{"type":"string"},"profile":{"type":"string"},"harness":{"type":"string"},"tier":{"type":"string"},"mode":{"type":"string","enum":["read-only","write"]},"repo":{"type":"string"},"base":{"type":"string","description":"A writing run's base branch"},"check":{"type":"string","description":"A writing run's check command"},"time_limit_s":{"type":"number"},"effort":{"type":"string"}},"required":["workflow","prompt"],"additionalProperties":true}"#,
        output: r#"{"type":"object","properties":{"status":{"const":"started"},"run_id":{"type":"string"},"workflow":{"type":"string"},"pid":{"type":"integer"},"next":{"type":"string"}},"required":["status","run_id","workflow","pid"]}"#,
    },
    ToolDef {
        name: "batch",
        description: "Start a plan of delegations and return at once with the batch id. The batch continues detached, exactly as `model-gateway batch` would run it. Follow it with `ps` or `status` filtered by `batch`, and read it with `result` given the batch id.",
        input: r#"{"type":"object","properties":{"workflow":{"type":"string"},"delegations":{"type":"array","minItems":1,"items":{"type":"object","properties":{"id":{"type":"string"},"depends_on":{"type":"array","items":{"type":"string"}},"client":{"type":"string"},"model":{"type":"string"},"mode":{"type":"string"},"prompt":{"type":"string"},"repo":{"type":"string"}},"required":["id","prompt"],"additionalProperties":true}}},"required":["workflow","delegations"],"additionalProperties":true}"#,
        output: r#"{"type":"object","properties":{"status":{"const":"started"},"batch_id":{"type":"string"},"workflow":{"type":"string"},"delegations":{"type":"array","items":{"type":"string"}},"pid":{"type":"integer"},"next":{"type":"string"}},"required":["status","batch_id","workflow","delegations","pid"]}"#,
    },
    ToolDef {
        name: "result",
        description: "A run's final result document (status, summary, tokens, cost, and for a writing run the worktree, branch, staged files, check, brief, inner check and repair rounds where present), with the run's state. A run still going has state running and no result yet; a run the gateway refused has the refusal. Given `batch` instead, the batch's result once it ends, and its runs while it goes.",
        input: r#"{"type":"object","properties":{"run":{"type":"string","description":"A run id, or the start of one"},"batch":{"type":"string","description":"A batch id, in place of run"}}}"#,
        output: r#"{"type":"object","properties":{"status":{"type":"string"},"state":{"type":"string","description":"starting, running, stalled, ok, failed, cancelled, lost or refused"},"finished":{"type":"boolean"},"run_id":{"type":"string"},"batch_id":{"type":"string"},"result":{"type":["object","null"]},"run":{"type":"object"},"runs":{"type":"array","items":{"type":"object"}}},"required":["status","state"],"additionalProperties":true}"#,
    },
    ToolDef {
        name: "answer",
        description: "Just the final answer text of a finished run, taken from the client's own output stream (Vibe, Claude Code, Codex, Antigravity, OpenCode and Hermes). Null while the run goes or when the output holds no answer.",
        input: r#"{"type":"object","properties":{"run":{"type":"string","description":"A run id, or the start of one"}},"required":["run"]}"#,
        output: r#"{"type":"object","properties":{"status":{"const":"ok"},"run_id":{"type":"string"},"state":{"type":"string"},"finished":{"type":"boolean"},"client":{"type":"string"},"model":{"type":"string"},"answer":{"type":["string","null"]}},"required":["status","run_id","state","finished","answer"]}"#,
    },
    ToolDef {
        name: "cancel",
        description: "End a run and everything it started: the client's process group gets SIGTERM and then SIGKILL, and its sandbox is removed. May take several seconds while the run writes its finish.",
        input: r#"{"type":"object","properties":{"run":{"type":"string","description":"A run id, or the start of one"}},"required":["run"]}"#,
        output: r#"{"type":"object","properties":{"status":{"type":"string"},"run_id":{"type":"string"},"state":{"type":"string"}},"additionalProperties":true}"#,
    },
    ToolDef {
        name: "workflow",
        description: "Start, end or list workflows. A workflow groups runs; ending it lets its kept worktrees be cleaned and stops new runs joining it.",
        input: r#"{"type":"object","properties":{"action":{"type":"string","enum":["start","end","list"]},"name":{"type":"string","description":"The workflow, for start and end"}},"required":["action"]}"#,
        output: r#"{"type":"object","properties":{"status":{"const":"ok"},"workflow":{"type":"object"},"workflows":{"type":"array","items":{"type":"object"}}},"required":["status"],"additionalProperties":true}"#,
    },
    ToolDef {
        name: "worktrees_clean",
        description: "Remove the writing worktrees and branches that a workflow's runs kept: the workflow that ended, or all of them. Destructive: take what you want from the branches first.",
        input: r#"{"type":"object","properties":{"workflow":{"type":"string"},"all":{"type":"boolean"}}}"#,
        output: r#"{"type":"object","properties":{"status":{"const":"ok"},"removed":{"type":"array","items":{"type":"object"}}},"required":["status"],"additionalProperties":true}"#,
    },
    ToolDef {
        name: "ps",
        description: "List the running and recent gateway runs, newest first: state, workflow, client, model, age and batch. Read-only; the same table as `model-gateway ps`.",
        input: r#"{"type":"object","properties":{"workflow":{"type":"string","description":"Only the runs of this workflow"},"state":{"type":"string","description":"Only the runs in this state: running, stalled, ok, failed, cancelled or lost"},"batch":{"type":"string","description":"Only the runs of this batch id"},"all":{"type":"boolean","description":"Every run the index holds, not only the recent ones"},"limit":{"type":"integer","minimum":1,"description":"Cut the list to this many runs"}}}"#,
        output: r#"{"type":"object","properties":{"status":{"const":"ok"},"runs":{"type":"array","items":{"type":"object","properties":{"run_id":{"type":"string"},"state":{"type":"string"},"workflow":{"type":"string"},"client":{"type":"string"},"model":{"type":"string"},"age_s":{"type":"number"}},"additionalProperties":true}}},"required":["status","runs"]}"#,
    },
    ToolDef {
        name: "status",
        description: "Summarise one run (state, current step, last event, tokens, cost, heartbeat age and the route that served it), or, with no run, the runs a filter by workflow, state or batch selects with their count by state. Read-only.",
        input: r#"{"type":"object","properties":{"run":{"type":"string","description":"A run id, or the start of one"},"workflow":{"type":"string"},"state":{"type":"string"},"batch":{"type":"string"},"limit":{"type":"integer","minimum":1}}}"#,
        output: r#"{"type":"object","properties":{"status":{"const":"ok"},"run":{"type":"object"},"runs":{"type":"array","items":{"type":"object"}},"counts":{"type":"object","additionalProperties":{"type":"integer"}}},"required":["status"],"additionalProperties":true}"#,
    },
    ToolDef {
        name: "logs",
        description: "A run's events, one line each, newest last. Read-only; the same lines as `model-gateway logs`, capped to the newest `limit`.",
        input: r#"{"type":"object","properties":{"run":{"type":"string","description":"A run id, or the start of one"},"types":{"type":"string","description":"Comma-separated event types to keep, such as stall,run.finished"},"limit":{"type":"integer","minimum":1,"maximum":200,"description":"The newest this many lines; 50 when omitted"}},"required":["run"]}"#,
        output: r#"{"type":"object","properties":{"status":{"const":"ok"},"lines":{"type":"array","items":{"type":"string"}}},"required":["status","lines"]}"#,
    },
    ToolDef {
        name: "tail",
        description: "The latest events of the runs of the last 24 hours, one line each. Read-only and never follows; the same lines as `model-gateway tail`.",
        input: r#"{"type":"object","properties":{"run":{"type":"string","description":"Only this run (an id, or the start of one)"},"workflow":{"type":"string","description":"Only the runs of this workflow"},"types":{"type":"string","description":"Comma-separated event types to keep"},"limit":{"type":"integer","minimum":1,"maximum":200,"description":"The newest this many events; 20 when omitted"}}}"#,
        output: r#"{"type":"object","properties":{"status":{"const":"ok"},"lines":{"type":"array","items":{"type":"string"}}},"required":["status","lines"]}"#,
    },
];

/// The `tools/list` result: every tool with its description and both schemas.
fn tool_list() -> String {
    let tools: Vec<String> = TOOLS
        .iter()
        .map(|tool| format!(r#"{{"name":"{}","description":{},"inputSchema":{},"outputSchema":{}}}"#, tool.name, json::compact(&Value::str(tool.description)), tool.input, tool.output))
        .collect();
    format!(r#"{{"tools":[{}]}}"#, tools.join(","))
}

/// Serves requests from `input` until it ends.
pub fn serve(runtime: &Runtime, input: &mut dyn BufRead, out: &mut dyn Write) -> Result<(), String> {
    let mut line = String::new();
    loop {
        line.clear();
        if input.read_line(&mut line).map_err(|error| format!("read: {error}"))? == 0 {
            return Ok(());
        }
        if line.trim().is_empty() {
            continue;
        }
        if let Some(reply) = handle(runtime, line.trim()) {
            writeln!(out, "{reply}").and_then(|()| out.flush()).map_err(|error| format!("write: {error}"))?;
        }
    }
}

fn error(id: &str, code: i32, message: &str) -> String {
    format!(r#"{{"jsonrpc":"2.0","id":{id},"error":{{"code":{code},"message":{}}}}}"#, json::compact(&Value::str(message)))
}

/// The reply to one request line, or `None` for a notification.
pub fn handle(runtime: &Runtime, line: &str) -> Option<String> {
    let request = match json::parse(line) {
        Ok(Value::Obj(request)) => request,
        Ok(_) => return Some(error("null", -32600, "request must be an object")),
        Err(message) => return Some(error("null", -32700, &format!("parse error: {message}"))),
    };
    let id = json::compact(request.get("id")?);
    let Some(method) = request.get("method").and_then(Value::as_str) else {
        return Some(error(&id, -32600, "missing method"));
    };
    let params = request.get("params").and_then(Value::as_object);
    let result = match method {
        "initialize" => {
            let version = params.and_then(|params| params.get("protocolVersion")).and_then(Value::as_str).unwrap_or(PROTOCOL_VERSION);
            format!(r#"{{"protocolVersion":{},"capabilities":{{"tools":{{}}}},"serverInfo":{{"name":"model-gateway","version":"{}"}}}}"#, json::compact(&Value::str(version)), env!("CARGO_PKG_VERSION"))
        }
        "ping" => "{}".to_string(),
        "tools/list" => tool_list(),
        "tools/call" => call(runtime, params),
        other => return Some(error(&id, -32601, &format!("method not found: {other}"))),
    };
    Some(format!(r#"{{"jsonrpc":"2.0","id":{id},"result":{result}}}"#))
}

/// A tool result: one text block, the structured document beside it when the tool made one, and whether it failed.
fn tool_result(text: &str, data: Option<&Value>, is_error: bool) -> String {
    let structured = data.map(|data| format!(r#","structuredContent":{}"#, json::compact(data))).unwrap_or_default();
    format!(r#"{{"content":[{{"type":"text","text":{}}}]{structured},"isError":{is_error}}}"#, json::compact(&Value::str(text)))
}

/// What a tool answered: the text a person reads, and the document a program reads.
struct Reply {
    text: String,
    data: Value,
}

impl Reply {
    /// A reply whose text is the document itself.
    fn document(data: Value) -> Reply {
        Reply { text: json::compact(&data), data }
    }
}

fn call(runtime: &Runtime, params: Option<&Object>) -> String {
    let name = params.and_then(|params| params.get("name")).and_then(Value::as_str).unwrap_or_default();
    let empty = Object::new();
    let args = params.and_then(|params| params.get("arguments")).and_then(Value::as_object).unwrap_or(&empty);
    match tool(runtime, name, args) {
        Ok(reply) => tool_result(&reply.text, Some(&reply.data), false),
        Err(message) => tool_result(&message, None, true),
    }
}

/// The newest `limit` lines of `text`.
fn newest(text: &str, limit: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(limit)..].iter().map(|line| format!("{line}\n")).collect()
}

/// The `limit` argument as a count of lines, capped; `default` when absent.
fn limit_of(args: &Object, default: usize) -> usize {
    match args.get("limit") {
        Some(Value::Num(number)) if *number >= 1.0 => (*number as usize).min(MAX_LINES),
        _ => default,
    }
}

/// The arguments the tool takes, as the input of the command that answers it. Anything else is ignored.
fn input_of(args: &Object, keys: &[&str]) -> Object {
    let mut input = Object::new();
    for key in keys {
        if let Some(value) = args.get(key) {
            input.set(key, value.clone());
        }
    }
    input
}

fn failed(error: &crate::error::GatewayError) -> String {
    format!("{}: {}", error.code, error.message)
}

/// The lines of a text as the structured document carries them.
fn lines_reply(text: String) -> Reply {
    let lines = Value::Arr(text.lines().map(Value::str).collect());
    Reply { text, data: json::object(vec![("status", Value::str("ok")), ("lines", lines)]) }
}

fn text_arg<'a>(args: &'a Object, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str).filter(|text| !text.trim().is_empty())
}

/// The members of `object` as a list of pairs, so a document can be extended.
fn with(base: &Value, extra: Vec<(&str, Value)>) -> Value {
    let mut object = base.as_object().cloned().unwrap_or_default();
    for (key, value) in extra {
        object.set(key, value);
    }
    Value::Obj(object)
}

fn tool(runtime: &Runtime, name: &str, args: &Object) -> Result<Reply, String> {
    let ask = |command: Command, keys: &[&str]| commands::run(command, name, &input_of(args, keys), runtime).map_err(|error| failed(&error));
    match name {
        "models" => ask(Command::Models, &["repo", "free"]).map(Reply::document),
        "catalog" => ask(Command::Catalog, &["repo", "route", "status", "modality", "free"]).map(Reply::document),
        "usage" => ask(Command::Usage, &["days", "workflow"]).map(Reply::document),
        "run" => start_run(runtime, args),
        "batch" => start_batch(runtime, args),
        "result" => result_of(runtime, args),
        "answer" => answer_of(runtime, args),
        "cancel" => ask(Command::Cancel, &["run"]).map(Reply::document),
        "workflow" => {
            let command = match text_arg(args, "action") {
                Some("start") => Command::WorkflowStart,
                Some("end") => Command::WorkflowEnd,
                Some("list") => Command::WorkflowList,
                _ => return Err("invalid-input: action must be start, end or list".to_string()),
            };
            ask(command, &["name"]).map(Reply::document)
        }
        "worktrees_clean" => ask(Command::WorktreesClean, &["workflow", "all"]).map(Reply::document),
        "ps" => {
            let result = ask(Command::Ps, &["workflow", "state", "batch", "all", "limit"])?;
            Ok(Reply { text: crate::run_status::ps_table(&result), data: result })
        }
        "status" => {
            if args.get("run").is_some() {
                let result = ask(Command::Status, &["run"])?;
                return Ok(Reply { text: crate::run_status::status_text(&result), data: result });
            }
            if ["workflow", "state", "batch"].iter().all(|key| args.get(key).is_none()) {
                return Err("invalid-input: name the run, or filter by workflow, state or batch".to_string());
            }
            let result = ask(Command::Ps, &["workflow", "state", "batch", "limit"])?;
            let mut counts = Object::new();
            if let Some(Value::Arr(runs)) = result.as_object().and_then(|object| object.get("runs")) {
                for run in runs {
                    let state = run.as_object().and_then(|object| object.get("state")).and_then(Value::as_str).unwrap_or("unknown");
                    let seen = match counts.get(state) {
                        Some(Value::Num(number)) => *number,
                        _ => 0.0,
                    };
                    counts.set(state, Value::Num(seen + 1.0));
                }
            }
            let text = crate::run_status::ps_table(&result);
            Ok(Reply { text, data: with(&result, vec![("counts", Value::Obj(counts))]) })
        }
        "logs" => {
            let result = ask(Command::Logs, &["run", "types"])?;
            Ok(lines_reply(newest(&crate::run_status::logs_text(&result), limit_of(args, DEFAULT_LINES))))
        }
        "tail" => {
            let mut argv = vec!["-n".to_string(), limit_of(args, crate::tail::LINES).to_string()];
            for (key, flag) in [("run", "--run"), ("workflow", "--workflow"), ("types", "--types")] {
                if let Some(Value::Str(value)) = args.get(key) {
                    argv.extend([flag.to_string(), value.clone()]);
                }
            }
            let (mut out, mut err) = (Vec::new(), Vec::new());
            match crate::tail::run(&argv, runtime, &mut out, &mut err) {
                0 => Ok(lines_reply(String::from_utf8_lossy(&out).into_owned())),
                _ => Err(String::from_utf8_lossy(&err).trim().to_string()),
            }
        }
        other => Err(format!("unknown tool: {other}")),
    }
}

/// `run`: starts the run detached and answers with its id.
fn start_run(runtime: &Runtime, args: &Object) -> Result<Reply, String> {
    let (Some(workflow), Some(_)) = (text_arg(args, "workflow"), text_arg(args, "prompt")) else {
        return Err("invalid-input: a run needs a workflow and a prompt".to_string());
    };
    let id = crate::run::run_id(runtime.clock.now_ms(), &commands::random_suffix());
    let started = crate::mcp_spawn::start(runtime, "run", args, crate::mcp_spawn::RUN_ID_VARIABLE, &id).map_err(|error| failed(&error))?;
    let next = "status {run} and logs {run} show it going; result {run} and answer {run} read it when it ends".to_string();
    Ok(Reply::document(json::object(vec![
        ("status", Value::str("started")),
        ("run_id", Value::str(&started.id)),
        ("workflow", Value::str(workflow)),
        ("pid", Value::Num(f64::from(started.pid))),
        ("next", Value::Str(next)),
    ])))
}

/// `batch`: starts the batch detached and answers with its id and the ids of its delegations.
fn start_batch(runtime: &Runtime, args: &Object) -> Result<Reply, String> {
    let Some(workflow) = text_arg(args, "workflow") else {
        return Err("invalid-input: a batch needs a workflow".to_string());
    };
    let Some(Value::Arr(delegations)) = args.get("delegations").filter(|plan| matches!(plan, Value::Arr(items) if !items.is_empty())) else {
        return Err("invalid-input: a batch needs delegations, a list of at least one".to_string());
    };
    let ids: Vec<Value> = delegations.iter().filter_map(|delegation| delegation.as_object().and_then(|object| object.get("id")).cloned()).collect();
    let id = format!("batch-{}", crate::run::run_id(runtime.clock.now_ms(), &commands::random_suffix()));
    let started = crate::mcp_spawn::start(runtime, "batch", args, crate::mcp_spawn::BATCH_ID_VARIABLE, &id).map_err(|error| failed(&error))?;
    let next = "ps {batch} and status {batch} show its runs going; result {batch} reads the batch when it ends".to_string();
    Ok(Reply::document(json::object(vec![
        ("status", Value::str("started")),
        ("batch_id", Value::str(&started.id)),
        ("workflow", Value::str(workflow)),
        ("delegations", Value::Arr(ids)),
        ("pid", Value::Num(f64::from(started.pid))),
        ("next", Value::Str(next)),
    ])))
}

/// `result`: a run's final document with its state, or a batch's.
fn result_of(runtime: &Runtime, args: &Object) -> Result<Reply, String> {
    if let Some(batch) = text_arg(args, "batch") {
        return batch_result(runtime, batch);
    }
    let Some(key) = text_arg(args, "run") else {
        return Err("invalid-input: name the run (or the batch): its id, or the start of it".to_string());
    };
    let run = match crate::run_status::locate(runtime, key) {
        Ok(run) => run,
        Err(error) => return unlisted(runtime, key, error),
    };
    let now = runtime.clock.now_ms();
    let view = crate::run_status::view_of(runtime, &run, now);
    let path = crate::text::join(&[&run.run_dir, "result.json"]);
    let document = runtime.files.read_text(&path).ok().and_then(|text| json::parse(&text).ok());
    Ok(Reply::document(json::object(vec![
        ("status", Value::str("ok")),
        ("run_id", Value::str(&view.run_id)),
        ("state", Value::str(&view.state)),
        ("finished", Value::Bool(view.finished())),
        ("result", document.unwrap_or(Value::Null)),
        ("run", view.to_json(now)),
    ])))
}

/// A run the index does not list: one `run` has started but not yet written, or one it refused, or none at all.
fn unlisted(runtime: &Runtime, key: &str, error: crate::error::GatewayError) -> Result<Reply, String> {
    if error.code != "unknown-run" || !crate::mcp_spawn::plain_id(key) || runtime.files.exists(&crate::mcp_spawn::out_path(runtime, key).unwrap_or_default()) != Ok(true) {
        return Err(failed(&error));
    }
    if let Some(refusal) = crate::mcp_spawn::printed_error(runtime, key) {
        return Ok(Reply::document(json::object(vec![
            ("status", Value::str("ok")),
            ("run_id", Value::str(key)),
            ("state", Value::str("refused")),
            ("finished", Value::Bool(true)),
            ("result", json::object(vec![("status", Value::str("error")), ("code", Value::str(&refusal.code)), ("message", Value::str(&refusal.message))])),
        ])));
    }
    if let Some(crash) = crate::mcp_spawn::printed_stderr(runtime, key) {
        return Err(format!("start-failed: the run's gateway wrote {crash}"));
    }
    Ok(Reply::document(json::object(vec![("status", Value::str("ok")), ("run_id", Value::str(key)), ("state", Value::str("starting")), ("finished", Value::Bool(false)), ("result", Value::Null)])))
}

/// A batch's document once its gateway printed it, and its runs so far while it goes.
fn batch_result(runtime: &Runtime, batch: &str) -> Result<Reply, String> {
    if !crate::mcp_spawn::plain_id(batch) || runtime.files.exists(&crate::mcp_spawn::out_path(runtime, batch).unwrap_or_default()) != Ok(true) {
        return Err(format!("unknown-batch: no batch {batch} was started by this machine's server"));
    }
    if let Some(refusal) = crate::mcp_spawn::printed_error(runtime, batch) {
        return Err(failed(&refusal));
    }
    if let Some(document) = crate::mcp_spawn::printed(runtime, batch) {
        return Ok(Reply::document(json::object(vec![("status", Value::str("ok")), ("batch_id", Value::str(batch)), ("state", Value::str("finished")), ("finished", Value::Bool(true)), ("result", document)])));
    }
    let mut input = Object::new();
    input.set("batch", Value::str(batch));
    input.set("all", Value::Bool(true));
    let runs = commands::run(Command::Ps, "ps", &input, runtime).map_err(|error| failed(&error))?;
    let list = runs.as_object().and_then(|object| object.get("runs")).cloned().unwrap_or(Value::Arr(Vec::new()));
    Ok(Reply::document(json::object(vec![("status", Value::str("ok")), ("batch_id", Value::str(batch)), ("state", Value::str("running")), ("finished", Value::Bool(false)), ("result", Value::Null), ("runs", list)])))
}

/// `answer`: the final text of a finished run, from the client's own output stream.
fn answer_of(runtime: &Runtime, args: &Object) -> Result<Reply, String> {
    let Some(key) = text_arg(args, "run") else {
        return Err("invalid-input: name the run: its id, or the start of it".to_string());
    };
    let run = crate::run_status::locate(runtime, key).map_err(|error| failed(&error))?;
    let view = crate::run_status::view_of(runtime, &run, runtime.clock.now_ms());
    let answer = if view.finished() {
        let output = runtime.files.read_text(&crate::text::join(&[&run.run_dir, "output.json"])).unwrap_or_default();
        crate::run::RunClient::parse(&view.client).and_then(|client| (crate::launchers::launcher(client).read)(&output, None).answer)
    } else {
        None
    };
    let data = json::object(vec![
        ("status", Value::str("ok")),
        ("run_id", Value::str(&view.run_id)),
        ("state", Value::str(&view.state)),
        ("finished", Value::Bool(view.finished())),
        ("client", Value::str(&view.client)),
        ("model", Value::str(&view.model)),
        ("answer", answer.as_deref().map_or(Value::Null, Value::str)),
    ]);
    let text = answer.unwrap_or_else(|| if view.finished() { format!("the run {} ended {} and its output holds no answer", view.run_id, view.state) } else { format!("the run {} is still {}", view.run_id, view.state) });
    Ok(Reply { text, data })
}

/// Runs `mcp` over `args`, serving on `input` and `out`; the exit code.
pub fn run(args: &[String], runtime: &Runtime, input: &mut dyn BufRead, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    if !args.is_empty() {
        let _ = writeln!(err, "model-gateway mcp: takes no arguments; it serves the MCP protocol on stdin and stdout");
        return 1;
    }
    if runtime.env.contains_key(crate::launchers::DELEGATION_MARK) {
        let _ = writeln!(err, "model-gateway mcp: {}: a delegate never gets the gateway's own tools; {} is set in this environment", crate::gateway_mcp::CODE, crate::launchers::DELEGATION_MARK);
        return 1;
    }
    match serve(runtime, input, out) {
        Ok(()) => 0,
        Err(message) => {
            let _ = writeln!(err, "model-gateway mcp: {message}");
            1
        }
    }
}
