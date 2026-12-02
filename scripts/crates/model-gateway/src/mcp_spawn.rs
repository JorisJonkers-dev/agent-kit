//! How the MCP server starts a run or a batch without waiting for it. The server starts `model-gateway run` or
//! `model-gateway batch` as a detached program of its own (a process group of its own, so it outlives the client that
//! asked and the server), names the run or batch id the program is to use, and answers with that id at once. The run
//! is the command line's run: the same checks, the same run index and event log, the same result file. What the
//! program prints is kept beside the run, so a refusal (a policy, a cap, a bad plan) is told by `result`.

use crate::error::GatewayError;
use crate::json::{self, Object, Value};
use crate::ports::{ProcessCommand, Runtime};
use crate::text::{dirname, join};

/// The variable that names the id of the first run a started `run` makes.
pub const RUN_ID_VARIABLE: &str = "MODEL_GATEWAY_RUN_ID";

/// The variable that names the id of the batch a started `batch` makes.
pub const BATCH_ID_VARIABLE: &str = "MODEL_GATEWAY_BATCH_ID";

/// The variable that names the gateway program the server starts, for a machine whose server does not run from the
/// executable that should serve the run.
pub const PROGRAM_VARIABLE: &str = "MODEL_GATEWAY_PROGRAM";

/// How long the server waits for the started program to refuse before it answers, and how often it looks.
pub const SETTLE_MS: u64 = 400;
const LOOK_MS: u64 = 100;

/// Whether `id` is safe to name a directory and a file: letters, digits, dot, dash and underscore.
pub fn plain_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 96 && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

/// Where what a started program printed is kept: beside the runs, one pair of files per id.
fn spawns_dir(runtime: &Runtime) -> Result<String, GatewayError> {
    Ok(join(&[dirname(&crate::locations::runs_dir(&runtime.env)?), "mcp-spawns"]))
}

/// The file a started program's stdout goes to.
pub fn out_path(runtime: &Runtime, id: &str) -> Result<String, GatewayError> {
    Ok(join(&[&spawns_dir(runtime)?, &format!("{id}.json")]))
}

fn err_path(runtime: &Runtime, id: &str) -> Result<String, GatewayError> {
    Ok(join(&[&spawns_dir(runtime)?, &format!("{id}.err")]))
}

/// The gateway the server starts: its own executable, unless the environment names another.
fn program(runtime: &Runtime) -> String {
    runtime
        .env
        .get(PROGRAM_VARIABLE)
        .filter(|path| !path.is_empty())
        .cloned()
        .or_else(|| std::env::current_exe().ok().map(|path| path.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "model-gateway".to_string())
}

/// What a started program came to, as far as the server knows.
pub struct Started {
    pub id: String,
    pub pid: u32,
}

/// Starts `model-gateway <subcommand> --json <input>` detached with `id` named in `variable`, and waits a moment for
/// it to refuse: a program that ends within that moment having printed an error is that error, so a refused run is
/// refused here rather than found missing later. Anything else is a run that has started.
pub fn start(runtime: &Runtime, subcommand: &str, input: &Object, variable: &str, id: &str) -> Result<Started, GatewayError> {
    if !plain_id(id) {
        return Err(GatewayError::invalid_input(format!("{id} is not an id the server can keep a file under")));
    }
    let (out, err) = (out_path(runtime, id)?, err_path(runtime, id)?);
    runtime.files.mkdir_private(&spawns_dir(runtime)?).map_err(GatewayError::from_fs)?;
    let mut command = ProcessCommand::new(&program(runtime), &[subcommand, "--json", &json::compact(&Value::Obj(input.clone()))]);
    command.env.insert(variable.to_string(), id.to_string());
    let pid = runtime.process.spawn_detached(&command, &out, &err).map_err(|message| GatewayError::new("unexpected", format!("the {subcommand} could not be started: {message}")))?;
    let mut waited = 0;
    while waited < SETTLE_MS && runtime.process.is_alive(pid) {
        runtime.clock.sleep_ms(LOOK_MS);
        waited += LOOK_MS;
    }
    if !runtime.process.is_alive(pid) {
        if let Some(error) = printed_error(runtime, id) {
            return Err(error);
        }
    }
    Ok(Started { id: id.to_string(), pid })
}

/// The error a started program printed, when what it printed is one.
pub fn printed_error(runtime: &Runtime, id: &str) -> Option<GatewayError> {
    let document = printed(runtime, id)?;
    let object = document.as_object()?;
    if object.get("status").and_then(Value::as_str) != Some("error") {
        return None;
    }
    let text = |key: &str| object.get(key).and_then(Value::as_str).unwrap_or_default().to_string();
    Some(GatewayError::new(&text("code"), text("message")))
}

/// The document a started program printed on stdout, once it has printed one.
pub fn printed(runtime: &Runtime, id: &str) -> Option<Value> {
    let text = runtime.files.read_text(&out_path(runtime, id).ok()?).ok()?;
    json::parse(text.trim()).ok()
}

/// What a started program wrote on stderr, which names a crash the program could not put in a document.
pub fn printed_stderr(runtime: &Runtime, id: &str) -> Option<String> {
    runtime.files.read_text(&err_path(runtime, id).ok()?).ok().map(|text| text.trim().to_string()).filter(|text| !text.is_empty())
}
