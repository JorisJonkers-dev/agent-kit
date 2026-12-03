//! The check that a sandbox image's client takes the effort option, and its saved result.
//!
//! A sandbox runs the image's client, not the host's, and the image tag does not say which version it holds, so an
//! effort is sent to a client in an image only after that exact digest was checked: a throwaway sandbox made from the
//! digest runs `<client> --version` and `<client> --help`, and the result is saved per client and digest.
//!
//! The check runs only for a request that asks for an effort and has passed every check that starts nothing, and
//! before any reservation, grant use, worktree or run sandbox. It follows the sandbox backend the machine names: the
//! backend is selected first (an invalid value is refused before anything else), a dry run starts nothing, reads only
//! files and writes nothing (an effort goes into its plan only when a saved result already passes for the recorded
//! digest), and only the sbx backend, and the test-only host backend whose fake process stands for sbx, make a check.
//! `models` and `catalog` only read saved results.
//!
//! The check sandbox mounts one empty directory (sbx needs a written workspace) and nothing else the gateway can turn
//! off: `--skills off` (the default mounts a shared skills store) and `--static-mcp none` (no MCP server), no
//! credential, env file or service secret (`sbx_launch::preflight` refuses while a service secret is stored), and no
//! network from its first moment: `sbx create --deny-network` adds per-sandbox denies that beat every allow
//! (docs/adr/0019, measured: a per-sandbox deny of `**` gave 403 for every host, the sandbox's own allows included).
//! Before either program runs, `sbx policy check network --sandbox <name> --json --protocol <tcp|udp> <target>` is
//! asked, read-only, for eight targets over both protocols, and each answer must be an explicit deny by that sandbox's
//! own policy (see `deny_confirmed`). That is sbx's policy engine reporting a deny: no connection is attempted, and it
//! does not prove that every address or protocol (ICMP, DNS through the host proxy) is blocked. Anything else removes
//! the sandbox, refuses the request and saves nothing. The sandbox and its directory are removed whatever happened, and
//! a failed removal is reported beside the error that came first, never instead of it. A check that cannot be made
//! (sbx failed, timed out, answered nothing the gateway can read, or printed a help that is empty, cut off or not a
//! help) refuses this request and saves nothing, so the next request tries again.

use crate::effort::{flag_of, in_image, REFUSED};
use crate::error::GatewayError;
use crate::json::{self, Value};
use crate::ports::{Files, Process, ProcessResult, Runtime};
use crate::sandbox::SandboxBackend;
use crate::sbx_images::{ensure, read_records, records_path};
use crate::sbx_launch::{preflight, sandbox_name, SBX, SBX_TIMEOUT_MS};
use crate::network::NetworkScope;
use crate::state_file::state_dir;
use crate::text::join;
use std::cell::Cell;
use std::cmp::Ordering;
use std::collections::HashMap;

/// The one record shape this gateway reads; any other (older or newer) counts as not checked.
pub const FORMAT: f64 = 1.0;

/// The version of the check that made a record: the probe, `option_entry`, `listed_words`, `parse_version` and the
/// help recognition. Raise it whenever any of them changes, so a result an older check made (a failed one above all,
/// which would otherwise block its digest until the image changes) is made again. A record of another version is not
/// a check, exactly like a damaged one.
pub const CHECKER: f64 = 2.0;

/// How long `<client> --version` or `--help` may take in the sandbox.
const EXEC_TIMEOUT_MS: u64 = 30_000;

/// How long one read-only `sbx policy check` may take.
const PROBE_TIMEOUT_MS: u64 = 15_000;

/// How much of what the client printed is read; a help that reaches it was cut off and is not trusted.
const OUTPUT_LIMIT: usize = 65_536;

/// What the sandbox is created denying, each its own `--deny-network`: every host name, every IPv4 and IPv6 address as
/// a CIDR, and the host's own names. The rules apply to TCP and UDP (`sbx policy deny network --help`).
pub const DENIES: [&str; 5] = ["**", "0.0.0.0/0", "::/0", "host.docker.internal", "localhost"];

/// What the daemon is asked before either program runs, each over TCP and over UDP: the target as it is passed to
/// `sbx policy check network`, and the `target` member sbx 0.54.1 answers with (measured on a real sandbox: a bare host
/// or IP literal gets port 443, an IPv6 literal is bracketed, and `host.docker.internal` is answered as
/// `localhost:443`). github.com is probed because the global policy allowed it, so a deny there shows the sandbox's
/// rule beating an allow.
pub const PROBES: [(&str, &str); 8] = [
    ("github.com", "github.com:443"),
    ("example.com", "example.com:443"),
    ("example.com:8080", "example.com:8080"),
    ("host.docker.internal", "localhost:443"),
    ("localhost:4000", "localhost:4000"),
    ("127.0.0.1:4000", "127.0.0.1:4000"),
    ("203.0.113.7", "203.0.113.7:443"),
    ("2001:db8::1", "[2001:db8::1]:443"),
];

/// The protocols every target is probed over; `--protocol` is always passed.
pub const PROTOCOLS: [&str; 2] = ["tcp", "udp"];

/// Whether one `sbx policy check network --json` result is an explicit deny by this sandbox's own policy of this
/// target over this protocol: exit code exactly 1, no timeout, an answer that is complete (not cut off) and is one JSON
/// object and nothing else, `allowed` exactly false, `context` exactly `sandbox:<name>`, `deny_kind` exactly
/// `explicit`, `action` exactly `net:connect:<protocol>` and `target` exactly what was asked about. The rule id and the
/// reason text are not read. Anything else (a global context, an implicit deny, an allow, a member missing or of
/// another type) is not a deny.
pub fn deny_confirmed(result: &ProcessResult, name: &str, protocol: &str, target: &str) -> bool {
    if result.exit_code != 1 || result.timed_out || result.stdout.chars().count() >= OUTPUT_LIMIT {
        return false;
    }
    let Some(Value::Obj(answer)) = json::parse(&result.stdout).ok() else {
        return false;
    };
    let text = |member: &str, wanted: &str| answer.get(member) == Some(&Value::str(wanted));
    answer.get("allowed") == Some(&Value::Bool(false))
        && text("context", &format!("sandbox:{name}"))
        && text("deny_kind", "explicit")
        && text("action", &format!("net:connect:{protocol}"))
        && text("target", target)
}

/// What one check found out about one client at one digest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Check {
    pub client: String,
    pub digest: String,
    pub version: String,
    /// The option the help was searched for, such as `--effort`.
    pub option: String,
    /// Whether the help has an entry of its own for the option.
    pub found: bool,
    /// The words that entry lists, when it lists any.
    pub words: Vec<String>,
    pub checked_at: i64,
}

/// The oldest client version the primary source says takes the declared levels of a model, where it names one.
/// Claude Code's model configuration page: Opus 5.5 needs v2.1.280, Sonnet 5.5 v2.1.284 and Haiku 5.5 v2.1.293.
pub fn min_version(client: &str, model: &str) -> Option<&'static str> {
    match (crate::run::harness_of(client), model) {
        ("claude", "claude-opus-5-5") => Some("2.1.280"),
        ("claude", "claude-sonnet-5-5") => Some("2.1.284"),
        ("claude", "claude-haiku-5-5") => Some("2.1.293"),
        _ => None,
    }
}

/// The `major.minor.patch` numbers in a version, in order; the first dotted run of digits in the text.
fn numbers(text: &str) -> Option<Vec<u64>> {
    let start = text.find(|c: char| c.is_ascii_digit())?;
    let run: String = text[start..].chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
    let parts: Vec<u64> = run.trim_end_matches('.').split('.').filter_map(|part| part.parse().ok()).collect();
    (parts.len() >= 2).then_some(parts)
}

/// The version a `--version` answer names, as written (`2.1.332`), or `None` when it names none.
pub fn parse_version(output: &str) -> Option<String> {
    let first = output.lines().map(str::trim).find(|line| !line.is_empty())?;
    numbers(first).map(|parts| parts.iter().map(u64::to_string).collect::<Vec<_>>().join("."))
}

/// How two dotted versions compare, number by number.
pub fn compare_versions(left: &str, right: &str) -> Ordering {
    let (left, right) = (numbers(left).unwrap_or_default(), numbers(right).unwrap_or_default());
    left.cmp(&right)
}

/// Whether a text reads as a client's help: it says `usage` and names the client's program.
pub fn looks_like_help(help: &str, program: &str) -> bool {
    let lower = help.to_ascii_lowercase();
    lower.contains("usage") && lower.contains(&program.to_ascii_lowercase())
}

/// The entry of `flag` in a client's help: the line whose flag column names it exactly, and the indented lines that
/// continue it. Finding the text anywhere else in the help is not an entry.
pub fn option_entry(help: &str, flag: &str) -> Option<String> {
    let lines: Vec<&str> = help.lines().collect();
    let names = |line: &str| -> bool {
        let trimmed = line.trim_start();
        if !trimmed.starts_with('-') {
            return false;
        }
        let column = trimmed.split("  ").next().unwrap_or_default();
        column.split(',').flat_map(str::split_whitespace).any(|token| token.split(['=', '<', '[']).next() == Some(flag))
    };
    let start = lines.iter().position(|line| names(line))?;
    let mut entry = vec![lines[start].trim().to_string()];
    for line in &lines[start + 1..] {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('-') {
            break;
        }
        entry.push(trimmed.to_string());
    }
    Some(entry.join(" ").split_whitespace().collect::<Vec<_>>().join(" "))
}

/// The words an entry lists for its option: a parenthesised or bracketed list (`(low, medium)`), a
/// `possible values:` or `choices:` list, or the list after the last colon of its description. Each word must look
/// like a word; an entry that lists none, or whose list holds anything else, lists no words.
pub fn listed_words(entry: &str) -> Vec<String> {
    let word = |token: &str| !token.is_empty() && token.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    let split = |list: &str| -> Option<Vec<String>> {
        let tokens: Vec<&str> = list.split([',', '|']).map(str::trim).collect();
        (tokens.len() >= 2 && tokens.iter().all(|token| word(token))).then(|| tokens.iter().map(|token| (*token).to_string()).collect())
    };
    let inside = |open: char, close: char| entry.rfind(open).and_then(|at| entry[at + 1..].find(close).map(|end| &entry[at + 1..at + 1 + end]));
    for marker in ["possible values:", "choices:"] {
        if let Some(at) = entry.find(marker) {
            let list = entry[at + marker.len()..].trim_start();
            let list = list.split([']', ')']).next().unwrap_or_default();
            if let Some(words) = split(list) {
                return words;
            }
        }
    }
    if let Some(words) = inside('(', ')').and_then(split) {
        return words;
    }
    if let Some(words) = inside('[', ']').and_then(split) {
        return words;
    }
    entry.rsplit_once(':').and_then(|(_, list)| split(list.trim().trim_end_matches('.'))).unwrap_or_default()
}

/// Whether a saved check lets `effort` through for `model`: the help has the option's own entry, the version is at
/// least the one the primary source names for the model, and, where the entry lists words, the effort is one of them.
/// With no effort named, the word is not asked about (the listing's view of the image).
pub fn evaluate(check: &Check, client: &str, model: &str, effort: Option<&str>) -> Result<(), String> {
    if !check.found {
        return Err(format!("the {client} {} in image {} has no entry for {} in its --help", check.version, check.digest, check.option));
    }
    if let Some(minimum) = min_version(client, model).filter(|minimum| compare_versions(&check.version, minimum) == Ordering::Less) {
        return Err(format!("the {client} {} in image {} is older than {minimum}, the first that takes {model} (code.claude.com/docs/en/model-config)", check.version, check.digest));
    }
    match effort {
        Some(effort) if !check.words.is_empty() && !check.words.iter().any(|word| word == effort) => {
            Err(format!("the {client} {} in image {} lists {} for {}, not {effort}", check.version, check.digest, check.words.join(", "), check.option))
        }
        _ => Ok(()),
    }
}

/// Where the saved check of one client at one digest is: one file per pair, so two checks never share a file.
pub fn record_path(env: &HashMap<String, String>, client: &str, digest: &str) -> Result<String, GatewayError> {
    // The check is of the image's own client: `claude-personal` runs the same `claude` in the same image.
    let client = crate::run::harness_of(client);
    let hex = digest.strip_prefix("sha256:").unwrap_or(digest);
    Ok(join(&[&state_dir(env)?, "effort-images", &format!("{client}-{hex}.json")]))
}

fn to_json(check: &Check) -> Value {
    json::object(vec![
        ("checked_at", Value::Num(check.checked_at as f64)),
        ("checker", Value::Num(CHECKER)),
        ("client", Value::str(&check.client)),
        ("digest", Value::str(&check.digest)),
        ("format", Value::Num(FORMAT)),
        ("found", Value::Bool(check.found)),
        ("option", Value::str(&check.option)),
        ("version", Value::str(&check.version)),
        ("words", Value::Arr(check.words.iter().map(|word| Value::str(word)).collect())),
    ])
}

/// A record as saved, or `None` for one that is damaged, of another format or check version, or about another client
/// or digest.
fn from_json(text: &str, client: &str, digest: &str) -> Option<Check> {
    let parsed = json::parse(text).ok()?;
    let object = parsed.as_object()?;
    let text = |key: &str| object.get(key).and_then(Value::as_str).map(str::to_string);
    for (key, wanted) in [("format", FORMAT), ("checker", CHECKER)] {
        if !matches!(object.get(key), Some(Value::Num(found)) if *found == wanted) {
            return None;
        }
    }
    let found = match object.get("found") {
        Some(Value::Bool(found)) => *found,
        _ => return None,
    };
    let checked_at = match object.get("checked_at") {
        Some(Value::Num(at)) => *at as i64,
        _ => return None,
    };
    let words = match object.get("words") {
        Some(Value::Arr(words)) => words.iter().map(|word| word.as_str().map(str::to_string)).collect::<Option<Vec<_>>>()?,
        _ => return None,
    };
    let check = Check { client: text("client")?, digest: text("digest")?, version: text("version")?, option: text("option")?, found, words, checked_at };
    (check.client == client && check.digest == digest).then_some(check)
}

/// The saved check of a client at a digest; missing, damaged and old-version records are not checks.
pub fn read_check(files: &dyn Files, env: &HashMap<String, String>, client: &str, digest: &str) -> Option<Check> {
    let client = crate::run::harness_of(client);
    let path = record_path(env, client, digest).ok()?;
    from_json(&files.read_text(&path).ok()?, client, digest)
}

/// The digest of an image reference (`docker.io/sbx/claude-image@sha256:...`).
pub fn digest_of(reference: &str) -> Option<&str> {
    reference.split_once('@').map(|(_, digest)| digest).filter(|digest| digest.starts_with("sha256:"))
}

/// The digest the client's current image record pins, read from the records and never asked of the registry.
fn recorded_digest(runtime: &Runtime, client: &str) -> Option<String> {
    let records = read_records(runtime.files.as_ref(), &records_path(&runtime.env).ok()?).ok()?;
    records.get(crate::run::harness_of(client)).map(|record| record.digest.clone())
}

/// What `models` and `catalog` say of the image a client runs in: read from saved results alone.
pub enum Listing {
    /// The client does not run in an image.
    NoImage,
    NotChecked(String),
    Passed(Check),
    Failed(String),
}

impl Listing {
    pub fn word(&self) -> &'static str {
        match self {
            Listing::NoImage => "not applicable",
            Listing::NotChecked(_) => "not checked",
            Listing::Passed(_) => "passed",
            Listing::Failed(_) => "failed",
        }
    }

    pub fn version(&self) -> Option<String> {
        match self {
            Listing::Passed(check) => Some(check.version.clone()),
            _ => None,
        }
    }

    /// Which of the known levels the saved check lets through: all of them when the image's help entry lists no words,
    /// those it lists otherwise, and none until the image has a passing check.
    pub fn settable_now(&self, levels: &[String]) -> Vec<String> {
        match self {
            Listing::Passed(check) => levels.iter().filter(|level| check.words.is_empty() || check.words.contains(level)).cloned().collect(),
            _ => Vec::new(),
        }
    }

    /// Why an effort cannot be set for want of the image's check, or `None` when it can.
    pub fn blocks(&self) -> Option<String> {
        match self {
            Listing::NoImage | Listing::Passed(_) => None,
            Listing::NotChecked(why) | Listing::Failed(why) => Some(why.clone()),
        }
    }
}

const NOT_CHECKED: &str = "the sandbox image of its client is not checked: the first request that asks for an effort makes the check";

/// The saved check of the image a client's next launch would run, for the listing.
pub fn listing(runtime: &Runtime, client: &str, model: &str) -> Listing {
    if !in_image(client) {
        return Listing::NoImage;
    }
    let Some(digest) = recorded_digest(runtime, client) else {
        return Listing::NotChecked("no image of its client is recorded yet (model-gateway sandbox refresh), so none is checked".to_string());
    };
    match read_check(runtime.files.as_ref(), &runtime.env, client, &digest) {
        None => Listing::NotChecked(NOT_CHECKED.to_string()),
        Some(check) => match evaluate(&check, client, model, None) {
            Ok(()) => Listing::Passed(check),
            Err(why) => Listing::Failed(why),
        },
    }
}

/// Why the saved check does not let `effort` through for the image the next launch would run, or `None` when it does.
/// Nothing is started and nothing is saved: this is what a candidate of an escalation is passed over for.
pub fn saved_refusal(runtime: &Runtime, client: &str, model: &str, effort: &str) -> Option<String> {
    if !in_image(client) {
        return None;
    }
    let why = match recorded_digest(runtime, client).and_then(|digest| read_check(runtime.files.as_ref(), &runtime.env, client, &digest)) {
        None => NOT_CHECKED.to_string(),
        Some(check) => evaluate(&check, client, model, Some(effort)).err()?,
    };
    Some(format!("effort {effort} is refused for {client}:{model}: {why}"))
}

fn refused(client: &str, model: &str, effort: &str, why: &str) -> GatewayError {
    GatewayError::new(REFUSED, format!("effort {effort} is refused for {client}:{model}: {why}"))
}

/// The output of one `sbx` call in the check sandbox, cut to the limit, with whether it reached the limit; or why it
/// gave none.
fn output_of(process: &dyn Process, args: &[&str], timeout_ms: u64, what: &str) -> Result<(String, bool), String> {
    match process.exec(SBX, args, Some(timeout_ms)) {
        Ok(result) if result.exit_code == 0 && !result.timed_out => Ok((result.stdout.chars().take(OUTPUT_LIMIT).collect(), result.stdout.chars().count() >= OUTPUT_LIMIT)),
        Ok(result) => Err(format!("`{what}` exited {}{} in the check sandbox", result.exit_code, if result.timed_out { " after the time limit" } else { "" })),
        Err(reason) => Err(format!("`{what}` did not run in the check sandbox: {reason}")),
    }
}

/// `sbx exec` of a client's own words in the check sandbox.
fn exec_output(process: &dyn Process, name: &str, work: &str, words: &[String]) -> Result<(String, bool), String> {
    let mut args = vec!["exec", "-w", work, name];
    args.extend(words.iter().map(String::as_str));
    output_of(process, &args, EXEC_TIMEOUT_MS, &words.join(" "))
}

/// Asks the daemon, read-only, whether this sandbox's own policy denies each probe target over each protocol; every
/// answer must be an explicit deny (`deny_confirmed`). An answer that cannot be had or is anything else refuses.
fn confirm_closed(process: &dyn Process, name: &str) -> Result<(), String> {
    for (target, answered) in PROBES {
        for protocol in PROTOCOLS {
            let args = ["policy", "check", "network", "--sandbox", name, "--json", "--protocol", protocol, target];
            let result = process.exec(SBX, &args, Some(PROBE_TIMEOUT_MS)).map_err(|reason| format!("`sbx {}` did not run: {reason}", args.join(" ")))?;
            if !deny_confirmed(&result, name, protocol, answered) {
                return Err(format!("sbx policy check network does not show an explicit deny by the sandbox's own policy for {target} over {protocol} (exit {}), so its network is not shown closed", result.exit_code));
            }
        }
    }
    Ok(())
}

/// Makes one check: a throwaway sandbox from `reference` (pinned by digest) with an empty directory as its only mount,
/// no credential, no env file and no network from its creation, whose closed network is confirmed before `<program>
/// --version` and `<program> --help` run, and which is removed whatever came before. An `Err` is a check that could not
/// be made (nothing is saved for it); what could not be removed is named in it beside the error that came first.
pub fn run_check(process: &dyn Process, files: &dyn Files, env: &HashMap<String, String>, now_ms: i64, client: &str, reference: &str) -> Result<Check, String> {
    let digest = digest_of(reference).ok_or_else(|| format!("{reference} is not pinned by digest"))?.to_string();
    // The probe runs the image's own program: `claude-personal` is a client id, not a program in the claude image.
    let client = crate::run::harness_of(client);
    let flag = flag_of(client).ok_or_else(|| format!("the gateway knows no effort option for {client}"))?;
    let program = client;
    preflight(process, &NetworkScope::default()).map_err(|error| error.message)?;
    let name = sandbox_name();
    let work = files.temp_dir(&crate::run_command::temp_root(env), &format!("model-gateway-effort-{name}-")).map_err(|error| format!("the check's empty directory was not made: {}", error.message))?;
    let created = Cell::new(false);
    let found = (|| -> Result<Check, String> {
        let mut create = vec!["create", "--name", &name, "--no-input", "--pull", "missing", "--skills", "off", "--static-mcp", "none"];
        create.extend(DENIES.iter().flat_map(|deny| ["--deny-network", *deny]));
        create.extend(["-t", reference, "shell", &work]);
        match process.exec(SBX, &create, Some(SBX_TIMEOUT_MS)) {
            Ok(result) if result.exit_code == 0 && !result.timed_out => created.set(true),
            Ok(result) => {
                created.set(true);
                return Err(format!("sbx create exited {}: {}", result.exit_code, result.stderr.trim()));
            }
            Err(reason) => return Err(format!("sbx create did not run: {reason}")),
        }
        confirm_closed(process, &name)?;
        let version_words = crate::sbx_clients::words_of(program, &["--version".to_string()]);
        let help_words = crate::sbx_clients::words_of(program, &["--help".to_string()]);
        let version = parse_version(&exec_output(process, &name, &work, &version_words)?.0).ok_or_else(|| format!("`{program} --version` printed no version the gateway can read"))?;
        let (help, cut) = exec_output(process, &name, &work, &help_words)?;
        if help.trim().is_empty() || cut || !looks_like_help(&help, program) {
            let why = if cut { "was cut off at the output limit" } else if help.trim().is_empty() { "was empty" } else { "does not read as the client's help" };
            return Err(format!("`{program} --help` {why}, so nothing is saved for it"));
        }
        let entry = option_entry(&help, flag);
        Ok(Check { client: client.to_string(), digest: digest.clone(), version, option: flag.to_string(), found: entry.is_some(), words: entry.map(|entry| listed_words(&entry)).unwrap_or_default(), checked_at: now_ms })
    })();
    // The sandbox and the directory go whatever happened, and what cannot be removed is reported beside the first error.
    let removed = process.exec(SBX, &["rm", "--force", &name], Some(SBX_TIMEOUT_MS));
    let dir = files.remove(&work);
    let mut left: Vec<String> = Vec::new();
    if created.get() && !matches!(&removed, Ok(result) if result.exit_code == 0) {
        left.push(format!("the check sandbox {name} was not removed; remove it with sbx rm --force {name}"));
    }
    if let Err(error) = dir {
        left.push(format!("the check's directory {work} (sandbox {name}) was not removed: {}", error.message));
    }
    match (found, left.is_empty()) {
        (Ok(check), true) => Ok(check),
        (Ok(_), false) => Err(left.join("; ")),
        (Err(why), true) => Err(why),
        (Err(why), false) => Err(format!("{why}; also {}", left.join("; "))),
    }
}

/// What a dry run does with an effort: starts nothing, reads files only, writes nothing. The effort goes into the plan
/// only when a saved check already passes for the digest the records pin; otherwise it is refused and says so.
fn dry_run(runtime: &Runtime, client: &str, model: &str, effort: &str) -> Result<(), GatewayError> {
    let digest = recorded_digest(runtime, client).ok_or_else(|| refused(client, model, effort, "a dry run makes no check and no image is recorded yet, so none is checked"))?;
    let Some(check) = read_check(runtime.files.as_ref(), &runtime.env, client, &digest) else {
        return Err(refused(client, model, effort, &format!("a dry run makes no check, and the recorded image ({digest}) has no saved passing one")));
    };
    evaluate(&check, client, model, Some(effort)).map_err(|why| refused(client, model, effort, &why))
}

/// Makes sure the image the next launch of `client` would run has been checked to take `effort` for `model`, making
/// the check when no valid saved one exists, and saving what it found. The sandbox backend is selected first, so an
/// invalid value is refused before anything starts, and a dry run starts nothing and writes nothing. The test-only host
/// backend is treated like sbx, because its fake process stands for sbx and answers the check's calls the same way,
/// which keeps the tests of the order and the absence of calls meaningful without a real sandbox.
pub fn ensure_checked(runtime: &Runtime, client: &str, model: &str, effort: &str) -> Result<(), GatewayError> {
    if !in_image(client) {
        return Ok(());
    }
    if SandboxBackend::select(&runtime.env)? == SandboxBackend::SbxDryRun {
        return dry_run(runtime, client, model, effort);
    }
    let key = crate::run::harness_of(client);
    sweep_orphans(runtime.process.as_ref(), runtime.files.as_ref(), &runtime.env);
    let (reference, _warnings) = ensure(runtime.process.as_ref(), runtime.files.as_ref(), runtime.clock.as_ref(), &runtime.env, key)?;
    let digest = digest_of(&reference).ok_or_else(|| refused(client, model, effort, &format!("the image {reference} is not pinned by digest")))?;
    let check = match read_check(runtime.files.as_ref(), &runtime.env, key, digest) {
        Some(check) => check,
        None => {
            let check = run_check(runtime.process.as_ref(), runtime.files.as_ref(), &runtime.env, runtime.clock.now_ms(), key, &reference).map_err(|why| refused(client, model, effort, &format!("its image could not be checked ({why}); nothing was saved, and the next request that asks for an effort tries again")))?;
            let path = record_path(&runtime.env, key, digest)?;
            let text = format!("{}\n", json::pretty(&to_json(&check)));
            runtime.files.mkdir_all(crate::text::dirname(&path)).and_then(|()| runtime.files.write_atomic(&path, &text)).map_err(GatewayError::from_fs)?;
            check
        }
    };
    evaluate(&check, client, model, Some(effort)).map_err(|why| refused(client, model, effort, &why))
}

/// Removes what a check left when its gateway died before it could clean up. The sandbox is named `mg-<pid>-<time>`,
/// which `sbx_launch::prune_orphans` finds (the next real launch makes that sweep) and removes with `sbx rm --force`.
/// The directory is named `model-gateway-effort-mg-<pid>-<time>-<random>` under the temporary root, and this removes
/// the ones whose gateway is gone; the next check and the next real launch both make this sweep. A directory or a
/// listing that cannot be read or removed is left, and nothing here fails a request.
pub fn sweep_orphans(process: &dyn Process, files: &dyn Files, env: &HashMap<String, String>) {
    let root = crate::run_command::temp_root(env);
    for entry in files.list_dir(&root).unwrap_or_default() {
        let pid = entry.strip_prefix("model-gateway-effort-mg-").and_then(|rest| rest.split('-').next()).and_then(|pid| pid.parse::<u32>().ok());
        if pid.is_some_and(|pid| pid != std::process::id() && !process.is_alive(pid)) {
            let _ = files.remove(&join(&[&root, &entry]));
        }
    }
}

/// At the launch: the image about to be run (`reference`, which a refresh may have moved since the check) must be the
/// one a saved check passed for this effort. A digest that was never checked is refused, never launched.
pub fn require_launch_digest(files: &dyn Files, env: &HashMap<String, String>, client: &str, model: &str, effort: &str, reference: &str) -> Result<(), GatewayError> {
    let key = crate::run::harness_of(client);
    let digest = digest_of(reference).ok_or_else(|| refused(client, model, effort, &format!("the image {reference} is not pinned by digest")))?;
    let Some(check) = read_check(files, env, key, digest) else {
        return Err(refused(client, model, effort, &format!("the image about to run ({digest}) is not the one that was checked, or its check is gone; the next request that asks for an effort checks it")));
    };
    evaluate(&check, client, model, Some(effort)).map_err(|why| refused(client, model, effort, &why))
}
