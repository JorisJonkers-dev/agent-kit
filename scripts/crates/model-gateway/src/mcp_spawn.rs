//! How the MCP server starts a run or a batch without waiting for it. The server starts `model-gateway run` or
//! `model-gateway batch` as a detached program of its own (a process group of its own, so it outlives the client that
//! asked and the server), names the run or batch id the program is to use, and answers with that id at once. The run
//! is the command line's run: the same checks, the same run index and event log, the same result file. What the
//! program prints is kept beside the run, so a refusal (a policy, a cap, a bad plan) is told by `result`. The id the
//! client holds is stable: when the delegation escalates (retry, climb, swap), the attempts after the first are linked
//! to it, and `result`, `answer`, `status` and `logs` follow the link to the last attempt.

use crate::error::GatewayError;
use crate::json::{self, Object, Value};
use crate::ports::{ProcessCommand, Runtime};
use crate::text::{dirname, join};

/// The variable that names the id of the first run a started `run` makes.
pub const RUN_ID_VARIABLE: &str = "MODEL_GATEWAY_RUN_ID";

/// The variable that names the id of the batch a started `batch` makes.
pub const BATCH_ID_VARIABLE: &str = "MODEL_GATEWAY_BATCH_ID";

/// The variable that tells a started gateway to delete the `--input` file it was given once it has read it: the file
/// holds the whole run input, which is private to the owner and has no use after the start.
pub const REMOVE_INPUT_VARIABLE: &str = "MODEL_GATEWAY_REMOVE_INPUT";

/// The variable that names the gateway program the server starts, for a machine whose server does not run from the
/// executable that should serve the run.
pub const PROGRAM_VARIABLE: &str = "MODEL_GATEWAY_PROGRAM";

/// How long the server waits for the started program to refuse before it answers, and how often it looks.
pub const SETTLE_MS: u64 = 400;
const LOOK_MS: u64 = 100;

/// Whether `id` is safe to name a directory and a file: letters, digits, dot, dash and underscore, and not a name
/// that starts with a dot (`.` and `..` are no file names).
pub fn plain_id(id: &str) -> bool {
    !id.is_empty() && !id.starts_with('.') && id.len() <= 96 && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

/// Where what a started program printed is kept: beside the runs, one set of files per id.
fn spawns_dir(runtime: &Runtime) -> Result<String, GatewayError> {
    Ok(join(&[dirname(&crate::locations::runs_dir(&runtime.env)?), "mcp-spawns"]))
}

fn file_of(runtime: &Runtime, id: &str, ending: &str) -> Result<String, GatewayError> {
    Ok(join(&[&spawns_dir(runtime)?, &format!("{id}.{ending}")]))
}

/// The file a started program's stdout goes to.
pub fn out_path(runtime: &Runtime, id: &str) -> Result<String, GatewayError> {
    file_of(runtime, id, "json")
}

fn err_path(runtime: &Runtime, id: &str) -> Result<String, GatewayError> {
    file_of(runtime, id, "err")
}

/// The private file the run input is handed over in, so it is neither on a command line nor in `ps`.
fn input_path(runtime: &Runtime, id: &str) -> Result<String, GatewayError> {
    file_of(runtime, id, "in")
}

/// Where the process id of the started program is kept, so a later `result` can tell a run that died from one that goes.
fn pid_path(runtime: &Runtime, id: &str) -> Result<String, GatewayError> {
    file_of(runtime, id, "pid")
}

/// Where the id of the newest attempt of the delegation is kept.
fn last_path(runtime: &Runtime, id: &str) -> Result<String, GatewayError> {
    file_of(runtime, id, "last")
}

const ENDINGS: [&str; 5] = ["json", "err", "in", "pid", "last"];

/// Removes every file kept for an id; `keep` names the endings that stay.
fn remove_files(runtime: &Runtime, id: &str, keep: &[&str]) {
    for ending in ENDINGS.iter().filter(|ending| !keep.contains(ending)) {
        // Only a plain id reaches here, so the path is always made; a path that is not is simply not removed.
        file_of(runtime, id, ending).iter().for_each(|path| drop(runtime.files.remove_file(path)));
    }
}

/// The gateway the server starts: its own executable, unless the environment names another.
fn program(runtime: &Runtime) -> String {
    runtime
        .env
        .get(PROGRAM_VARIABLE)
        .filter(|path| !path.is_empty())
        .cloned()
        .or_else(|| std::env::current_exe().ok().map(|path| path.to_string_lossy().into_owned())).unwrap_or_else(|| "model-gateway".to_string())
}

/// What a started program came to, as far as the server knows.
pub struct Started {
    pub id: String,
    pub pid: u32,
}

/// Starts `model-gateway <subcommand> --input <file>` detached with `id` named in `variable`, and waits a moment for
/// it to refuse: a program that ends within that moment having printed an error is that error, so a refused run is
/// refused here rather than found missing later. Anything else is a run that has started. The run input goes in a
/// private file (mode 0600 in a directory of 0700) that the started program deletes after it has read it.
pub fn start(runtime: &Runtime, subcommand: &str, input: &Object, variable: &str, id: &str) -> Result<Started, GatewayError> {
    if !plain_id(id) {
        return Err(GatewayError::invalid_input(format!("{id} is not an id the server can keep a file under")));
    }
    let (out, err, input_file) = (out_path(runtime, id)?, err_path(runtime, id)?, input_path(runtime, id)?);
    runtime.files.mkdir_private(&spawns_dir(runtime)?).map_err(GatewayError::from_fs)?;
    runtime.files.write_private(&input_file, &json::compact(&Value::Obj(input.clone()))).map_err(GatewayError::from_fs)?;
    let mut command = ProcessCommand::new(&program(runtime), &[subcommand, "--input", &input_file]);
    command.env.insert(variable.to_string(), id.to_string());
    command.env.insert(REMOVE_INPUT_VARIABLE.to_string(), "1".to_string());
    let pid = match runtime.process.spawn_detached(&command, &out, &err) {
        Ok(pid) => pid,
        Err(message) => {
            remove_files(runtime, id, &[]);
            return Err(GatewayError::new("unexpected", format!("the {subcommand} could not be started: {message}")));
        }
    };
    let _ = runtime.files.write_private(&pid_path(runtime, id)?, &pid.to_string());
    let mut waited = 0;
    while waited < SETTLE_MS && runtime.process.is_alive(pid) {
        runtime.clock.sleep_ms(LOOK_MS);
        waited += LOOK_MS;
    }
    // One last look, alive or not: an error the program has printed is final, so a refusal that lands after the last
    // wait is still the refusal it printed.
    if let Some(error) = printed_error(runtime, id) {
        remove_files(runtime, id, &[]);
        return Err(error);
    }
    Ok(Started { id: id.to_string(), pid })
}

/// Records that `id`, the id a client holds for a delegation, now has a newer attempt `latest`.
pub fn note_attempt(runtime: &Runtime, id: &str, latest: &str) {
    // The path is made whenever the state directory is; a path that is not made is simply not written.
    last_path(runtime, id).iter().for_each(|path| drop(runtime.files.write_private(path, latest)));
}

/// The id of the newest attempt of the delegation `key` names, when `key` is an id the server handed out and the
/// delegation escalated past its first attempt; `key` itself otherwise (including when it is the start of an id).
pub fn latest_attempt(runtime: &Runtime, key: &str) -> String {
    if !plain_id(key) {
        return key.to_string();
    }
    let linked = last_path(runtime, key).ok().and_then(|path| runtime.files.read_text(&path).ok()).map(|text| text.trim().to_string());
    if let Some(latest) = linked.filter(|latest| plain_id(latest)) {
        return latest;
    }
    // The finished run's own document names the attempt it ended on.
    match printed(runtime, key).as_ref().and_then(Value::as_object).and_then(|object| object.get("run_id")).and_then(Value::as_str) {
        Some(latest) if plain_id(latest) => latest.to_string(),
        _ => key.to_string(),
    }
}

/// What became of a started program, as far as its files tell.
pub enum Fate {
    /// It printed an error: a refusal.
    Refused(GatewayError),
    /// It printed a document and is not an error: the run ended without a run of its own in the index (`unavailable`)
    /// or the batch printed its result.
    Printed(Value),
    /// It ended without a document; the text is what it wrote on stderr, when it wrote any.
    Lost(Option<String>),
    /// It goes on.
    Alive,
    /// Nothing says whether it goes (no process id was kept); the text is what it wrote on stderr, when it wrote any.
    Unknown(Option<String>),
}

/// The process id kept for a started program.
fn pid_of(runtime: &Runtime, id: &str) -> Option<u32> {
    runtime.files.read_text(&pid_path(runtime, id).ok()?).ok()?.trim().parse().ok()
}

/// What became of the program that was started for `id`.
pub fn fate(runtime: &Runtime, id: &str) -> Fate {
    if let Some(error) = printed_error(runtime, id) {
        return Fate::Refused(error);
    }
    if let Some(document) = printed(runtime, id) {
        return Fate::Printed(document);
    }
    let crash = printed_stderr(runtime, id);
    match pid_of(runtime, id) {
        Some(pid) if runtime.process.is_alive(pid) => Fate::Alive,
        Some(_) => Fate::Lost(crash),
        None => Fate::Unknown(crash),
    }
}

/// Once a run or batch is finished and read, what only its start needed goes; the printed document and the attempt
/// link stay until the retention removes them, because `result` and `answer` still read them.
pub fn finished(runtime: &Runtime, id: &str) {
    if plain_id(id) {
        remove_files(runtime, id, &["json", "last"]);
    }
}

/// Removes the files of the starts that are older than `cutoff_ms` (by when each file was last written), and returns
/// what it removed or, with `dry`, would remove.
pub fn sweep(runtime: &Runtime, cutoff_ms: i64, dry: bool) -> Vec<String> {
    let Ok(dir) = spawns_dir(runtime) else { return Vec::new() };
    let mut removed = Vec::new();
    for name in runtime.files.list_dir(&dir).unwrap_or_default() {
        let path = join(&[&dir, &name]);
        if runtime.files.modified_ms(&path).is_some_and(|at| at < cutoff_ms) {
            if !dry {
                let _ = runtime.files.remove_file(&path);
            }
            removed.push(path);
        }
    }
    removed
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
