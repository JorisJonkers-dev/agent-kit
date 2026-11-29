//! Free space on the volumes the gateway writes to. Below one threshold the gateway and setup warn and name the
//! command that frees space (`worktrees build-output`); below a lower one the gateway refuses to start new runs.
//! `status`, `cancel`, `gc` and the cleanup commands never ask, so they still work on a full disk. A check that
//! cannot be made warns and never blocks.

use crate::error::GatewayError;
use crate::json::{self, Object, Value};
use crate::ports::{Process, Runtime};
use crate::state_file::state_dir;
use std::path::Path;

/// Free space below which the gateway and setup warn, in GiB. `AGENT_KIT_DISK_WARN_GIB` sets it; 0 turns it off.
pub const DEFAULT_WARN_GIB: u64 = 20;
/// Free space below which the gateway refuses to start a run, in GiB. `AGENT_KIT_DISK_REFUSE_GIB` sets it; 0 turns it off.
pub const DEFAULT_REFUSE_GIB: u64 = 10;
const GIB: u64 = 1 << 30;
const DF_TIMEOUT_MS: u64 = 10_000;
/// The command that lists, and with `--delete` removes, build output of merged worktrees.
pub const CLEANUP_COMMAND: &str = "model-gateway worktrees build-output";

/// Where the thresholds are, in bytes.
#[derive(Debug, PartialEq, Eq)]
pub struct Thresholds {
    pub warn: u64,
    pub refuse: u64,
}

/// What one volume has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Ok,
    Warn,
    Low,
    Unknown,
}

/// One volume, by the first path that named it.
#[derive(Debug, PartialEq, Eq)]
pub struct Reading {
    pub path: String,
    pub mount: String,
    pub free: Option<u64>,
    pub level: Level,
    pub note: String,
}

/// The thresholds the environment sets; a value that is not a whole number of GiB is a note and the default holds.
pub fn thresholds(env: &std::collections::HashMap<String, String>) -> (Thresholds, Vec<String>) {
    let mut notes = Vec::new();
    let mut read = |name: &str, default: u64| match env.get(name).map(|text| (text, text.trim().parse::<u64>())) {
        None => default,
        Some((_, Ok(gib))) => gib,
        Some((text, Err(_))) => {
            notes.push(format!("{name}={text} is not a whole number of GiB; {default} holds"));
            default
        }
    };
    let warn = read("AGENT_KIT_DISK_WARN_GIB", DEFAULT_WARN_GIB).saturating_mul(GIB);
    let mut refuse = read("AGENT_KIT_DISK_REFUSE_GIB", DEFAULT_REFUSE_GIB).saturating_mul(GIB);
    // Refusing above the warning level would refuse runs with no warning first: refuse at the warning level instead.
    if warn > 0 && refuse > warn {
        notes.push(format!("the refusal level of {} GiB is above the warning level of {} GiB; runs are refused from the warning level", refuse / GIB, warn / GIB));
        refuse = warn;
    }
    (Thresholds { warn, refuse }, notes)
}

/// The nearest ancestor of `path` that exists, since a state directory may not be made yet.
fn existing(path: &str) -> String {
    let mut current = Path::new(path);
    while let (false, Some(parent)) = (current.exists(), current.parent()) {
        current = parent;
    }
    current.to_string_lossy().into_owned()
}

/// `df -Pk`'s answer for a path: the volume's mount point and its free bytes.
fn free_space(process: &dyn Process, path: &str) -> Result<(String, u64), String> {
    let result = process.exec("df", &["-Pk", path], Some(DF_TIMEOUT_MS)).map_err(|reason| format!("df did not run ({reason})"))?;
    if result.exit_code != 0 || result.timed_out {
        return Err(format!("df failed for {path} (exit {})", result.exit_code));
    }
    let fields: Vec<&str> = result.stdout.lines().last().unwrap_or_default().split_whitespace().collect();
    let kib = fields.get(3).and_then(|text| text.parse::<u64>().ok()).filter(|_| fields.len() >= 6);
    kib.map(|kib| (fields[5..].join(" "), kib.saturating_mul(1024))).ok_or_else(|| format!("df printed no free space for {path}"))
}

/// One reading per volume among `paths`; a path that shares a volume with an earlier one is not read twice.
pub fn check(process: &dyn Process, limits: &Thresholds, paths: &[String]) -> Vec<Reading> {
    let mut readings: Vec<Reading> = Vec::new();
    for path in paths {
        match free_space(process, &existing(path)) {
            Err(note) => readings.push(Reading { path: path.clone(), mount: String::new(), free: None, level: Level::Unknown, note }),
            Ok((mount, free)) if !readings.iter().any(|reading| reading.mount == mount) => {
                let level = if free < limits.refuse { Level::Low } else if free < limits.warn { Level::Warn } else { Level::Ok };
                readings.push(Reading { path: path.clone(), mount, free: Some(free), level, note: String::new() });
            }
            Ok(_) => {}
        }
    }
    readings
}

fn gib(bytes: u64) -> String {
    format!("{:.1} GiB", bytes as f64 / GIB as f64)
}

/// The sentence for a reading that is not fine; none for one that is.
pub fn warning(reading: &Reading, limits: &Thresholds) -> Option<String> {
    let free = reading.free.map(gib).unwrap_or_default();
    let limit = |bytes: u64| gib(bytes);
    match reading.level {
        Level::Ok => None,
        Level::Unknown => Some(format!("free space of {} could not be checked ({}); nothing is blocked", reading.path, reading.note)),
        Level::Warn => Some(format!("{} has {free} free on {}, below the {} warning level; `{CLEANUP_COMMAND}` lists build output of merged worktrees that can be deleted", reading.path, reading.mount, limit(limits.warn))),
        Level::Low => Some(format!("{} has {free} free on {}, below the {} level at which new runs are refused; `{CLEANUP_COMMAND}` lists build output of merged worktrees that can be deleted", reading.path, reading.mount, limit(limits.refuse))),
    }
}

/// The places a run writes: the gateway's state, the temporary directory, and each repository the input names.
fn written_paths(input: &Object, runtime: &Runtime) -> Vec<String> {
    let mut paths: Vec<String> = state_dir(&runtime.env).into_iter().collect();
    paths.push(runtime.env.get("TMPDIR").filter(|dir| dir.starts_with('/')).cloned().unwrap_or_else(|| "/tmp".to_string()));
    let repo = |object: &Object| object.get("repo").and_then(Value::as_str).map(str::to_string);
    paths.extend(repo(input));
    if let Some(Value::Arr(delegations)) = input.get("delegations") {
        paths.extend(delegations.iter().filter_map(Value::as_object).filter_map(repo));
    }
    paths
}

/// Called before a run or a batch starts anything: warns on stderr, and refuses when a volume it writes to is below
/// the lower threshold.
pub fn admit(input: &Object, runtime: &Runtime) -> Result<(), GatewayError> {
    let (limits, notes) = thresholds(&runtime.env);
    let readings = check(runtime.process.as_ref(), &limits, &written_paths(input, runtime));
    for line in notes.iter().cloned().chain(readings.iter().filter_map(|reading| warning(reading, &limits))) {
        eprintln!("warning: {line}");
    }
    match readings.iter().find(|reading| reading.level == Level::Low) {
        Some(low) => Err(GatewayError::new("low-disk-space", warning(low, &limits).unwrap_or_default())),
        None => Ok(()),
    }
}

/// `disk status`: the free space of the volumes the gateway and setup write to, and what each threshold says.
/// It never fails on space: a failed check is a warning in the answer.
pub fn status(runtime: &Runtime) -> Result<Value, GatewayError> {
    let (limits, notes) = thresholds(&runtime.env);
    let mut paths = written_paths(&Object::new(), runtime);
    paths.extend(runtime.env.get("HOME").map(|home| format!("{home}/Projects")));
    let readings = check(runtime.process.as_ref(), &limits, &paths);
    let warnings: Vec<Value> = notes.iter().cloned().chain(readings.iter().filter_map(|reading| warning(reading, &limits))).map(|text| Value::str(&text)).collect();
    let volumes = readings
        .iter()
        .map(|reading| {
            let level = format!("{:?}", reading.level).to_lowercase();
            json::object(vec![("path", Value::str(&reading.path)), ("mount", Value::str(&reading.mount)), ("free_bytes", reading.free.map_or(Value::Null, |free| Value::Num(free as f64))), ("level", Value::str(&level))])
        })
        .collect();
    Ok(json::object(vec![
        ("warn_bytes", Value::Num(limits.warn as f64)),
        ("refuse_bytes", Value::Num(limits.refuse as f64)),
        ("volumes", Value::Arr(volumes)),
        ("warnings", Value::Arr(warnings)),
    ]))
}

/// The plain-text answer of `disk status`: one line per volume, then one `warning:` line per problem.
pub fn table(result: &Value) -> String {
    let object = result.as_object();
    let list = |key: &str| object.and_then(|object| object.get(key)).and_then(|value| if let Value::Arr(items) = value { Some(items.as_slice()) } else { None }).unwrap_or_default();
    let mut lines: Vec<String> = Vec::new();
    for volume in list("volumes").iter().filter_map(Value::as_object) {
        let text = |key: &str| volume.get(key).and_then(Value::as_str).unwrap_or_default();
        let free = if let Some(Value::Num(bytes)) = volume.get("free_bytes") { gib(*bytes as u64) } else { "unknown".to_string() };
        lines.push(format!("{} ({}): {free} free, {}", text("path"), text("mount"), text("level")));
    }
    lines.extend(list("warnings").iter().filter_map(Value::as_str).map(|text| format!("warning: {text}")));
    format!("{}\n", lines.join("\n"))
}
