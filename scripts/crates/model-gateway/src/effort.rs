//! The reasoning effort of a run: which levels each client model is known to accept, which of them the gateway can set
//! now, where that was read from, and the refusal of a request the client would not honour as asked.
//!
//! Levels are per client and per model, in the client's own words. A client's `--help` names the words it parses, not
//! the words each of its models accepts, and several clients quietly change a level they cannot give (one rounds to the
//! model's nearest level, Claude Code falls back to a lower level or runs at an organization's cap), so the gateway
//! checks the level itself and refuses one it cannot stand behind. It never rounds, maps, drops or changes an effort.
//!
//! What is known is one of three things, and they are never mixed up: the levels (with where they came from and, when
//! known, the default), "unknown" (no source that can be read without a model call or a sign-in says), and
//! "unsupported" (the gateway sets no effort on that client). Unknown is not an empty list. The levels a model is
//! known to accept (`levels`) are kept apart from the levels that can be set now (`settable_now`): those the saved
//! check of the client's sandbox image lists in its own `--help`.
//!
//! An organization's limit on Claude Code (an Enterprise per-role limit or the `maxEffortLevel` managed setting) runs a
//! level above the cap at the cap without failing, and the gateway cannot see that limit: what a run records is what
//! was requested and what the client was given, never what the provider used (`ORG_LIMIT_NOTICE`).
//!
//! `off` is never listed unless it is proven to switch reasoning off for that client and route: a client's `off` may
//! only mean the request carries no reasoning option, which is not the same thing.
//!
//! The levels must hold for the program that runs. In a sandbox that is the image's, so a client that runs in an image
//! takes an effort only after its image's digest was checked (`effort_image`).

use crate::config::ModelSource;
use crate::error::GatewayError;
use crate::json::{self, Value};
use crate::ports::Runtime;
use crate::run::RunInput;
use crate::sbx_images::image_of;
use std::collections::BTreeMap;

/// The code of a refusal for an effort the gateway cannot honour as asked.
pub const REFUSED: &str = "effort-refused";

/// The last words of a model id that name an effort, which a launch passes (Antigravity's `--effort`, Codex's
/// `model_reasoning_effort`) when no other is given.
const ID_SUFFIXES: [&str; 3] = ["low", "medium", "high"];

/// What the levels of one client model are, and where they were read from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Levels {
    /// The levels the model is known to accept, in the client's own words and order.
    pub accepted: Vec<String>,
    /// The level the client uses when none is passed, when that is known.
    pub default: Option<String>,
    /// `live` when the client answers for itself, `config` when its own configuration file says, `declared` when
    /// the gateway states them from a primary source.
    pub source: ModelSource,
    /// The key of the primary source and client version, which `basis_text` spells out once per result.
    pub basis: &'static str,
}

/// What the gateway knows of the effort of one client model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Knowledge {
    Known(Levels),
    /// No source that can be read without a model call or a sign-in names the levels. A run that asks for an
    /// effort is refused, because nothing can say the client would honour it.
    Unknown { reason: String },
    /// The gateway sets no effort on this client, whatever the model.
    Unsupported { reason: String },
}

/// The option a client takes its effort through, as its `--help` names it. `None` for a client the gateway sets no
/// effort on: Claude Code (`--effort`) and Codex (`-c`, its configuration override) are the ones whose levels are known.
pub(crate) fn flag_of(client: &str) -> Option<&'static str> {
    match crate::run::harness_of(client) {
        "claude" => Some("--effort"),
        "codex" => Some("-c"),
        _ => None,
    }
}

/// The arguments that pass an effort to a client: the client's own option and the level, as asked. Codex takes it as
/// the configuration value `model_reasoning_effort`.
pub fn option_args(client: &str, effort: &str) -> Vec<String> {
    let value = match crate::run::harness_of(client) {
        "codex" => format!("model_reasoning_effort=\"{effort}\""),
        _ => effort.to_string(),
    };
    flag_of(client).map(|flag| vec![flag.to_string(), value]).unwrap_or_default()
}

/// The option passed, as the run record writes it (`--effort high`).
pub fn option_text(client: &str, effort: &str) -> String {
    option_args(client, effort).join(" ")
}

/// The effort a model id names by its last word (`gemini-3.8-flash-high`), for the clients whose launch passes it.
pub fn named_by_id(client: &str, model: &str) -> Option<&'static str> {
    if !matches!(client, "agy" | "codex") {
        return None;
    }
    ID_SUFFIXES.into_iter().find(|effort| model.ends_with(&format!("-{effort}")))
}

/// Whether the client runs in a sandbox image (every client the sbx backend runs).
pub fn in_image(client: &str) -> bool {
    image_of(client).is_some_and(|image| image.enabled)
}

/// What every `models` result says once about Claude Code's levels: an organization's limit can lower one silently.
pub const ORG_LIMIT_NOTICE: &str = "An organization's limit on Claude Code (an Enterprise per-role limit or the maxEffortLevel managed setting) runs a level above the cap at the cap without failing. The gateway cannot see that limit, so a run's record shows only what was requested and the option passed, never what the provider used.";

/// The primary source and client version behind a basis key, written once per `models` result.
pub fn basis_text(basis: &str) -> &'static str {
    match basis {
        "claude-model-config" => "Claude Code model configuration, 'Adjust effort level' (code.claude.com/docs/en/model-config, read 2026-11-30): Opus 5.5, Sonnet 5.5 and Haiku 5.5 take low, medium, high, xhigh and max and default to medium; Opus 5.5 needs claude 2.1.280, Sonnet 5.5 2.1.284 and Haiku 5.5 2.1.293 or later; host claude 2.1.332 --effort names the same five words, and the image's own --help must list the level asked for",
        "codex-config" => "Codex configuration (`model_reasoning_effort` in config.toml, set per run with `-c model_reasoning_effort=<level>`): the gateway declares low, medium and high, the levels every Codex launch has passed (the level a model id ends in, else medium), with medium the default; the image's own --help must name -c",
        _ => "",
    }
}

/// The levels the gateway declares for every Codex model: the ones its launch has always passed.
fn codex_levels() -> Levels {
    Levels { accepted: ID_SUFFIXES.map(str::to_string).to_vec(), default: Some("medium".to_string()), source: ModelSource::Declared, basis: "codex-config" }
}

/// Claude Code's own levels for the three models the gateway declares. Every level is known; which can be set now is the
/// saved check's call, from the image's own `--help`.
fn declared(client: &str, model: &str) -> Option<Levels> {
    let known = crate::run::harness_of(client) == "claude" && ["claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-5-5"].contains(&model);
    known.then(|| Levels {
        accepted: ["low", "medium", "high", "xhigh", "max"].map(str::to_string).to_vec(),
        default: Some("medium".to_string()),
        source: ModelSource::Declared,
        basis: "claude-model-config",
    })
}

// Per-model, per-route levels for Vibe and OpenCode are listed only after one was shown, for that client, model and route,
// to be taken by the program and not dropped on the way (LiteLLM's `drop_params` can drop a reasoning option silently, and
// a client's own `off` is not a switch). None has been shown yet, so those clients are unknown below.

const VIBE_REASON: &str = "a model's thinking_levels in Vibe's config.toml name what Vibe offers, not what the LiteLLM route behind it passes (drop_params can drop the option silently), and `off` is not shown to switch reasoning off; no verified per-model, per-route data exists yet";
const OPENCODE_REASON: &str = "OpenCode takes a per-model variant (provider/model#variant) named by the model's own metadata; `opencode models` (2.4.1) prints no variants and takes no flag for them, and the config setup writes defines none";
const HERMES_REASON: &str = "Hermes names no effort option in its top-level or acp help (checked on 0.19.0), so the gateway sets none until a supported way is shown";
const AGY_REASON: &str = "Antigravity cannot run through the gateway: no sandbox can run it, since its sign-in is the macOS login keychain and its state is in the owner's ~/.gemini; an effort cannot be set on a client that cannot run";

/// What the gateway knows of the effort of `model` on `client`. Nothing here reads a file or starts a program.
pub fn levels_of(client: &str, model: &str) -> Knowledge {
    let unknown = |reason: &str| Knowledge::Unknown { reason: reason.to_string() };
    match crate::run::harness_of(client) {
        "codex" => Knowledge::Known(codex_levels()),
        "hermes" => Knowledge::Unsupported { reason: HERMES_REASON.to_string() },
        "agy" => Knowledge::Unsupported { reason: AGY_REASON.to_string() },
        "claude" => declared(client, model).map_or_else(|| Knowledge::Unknown { reason: format!("no source names the levels of {model}: the gateway declares those of claude-opus-5-5, claude-sonnet-5-5 and claude-haiku-5-5") }, Knowledge::Known),
        "opencode" => unknown(OPENCODE_REASON),
        "vibe" => unknown(VIBE_REASON),
        _ => Knowledge::Unknown { reason: format!("the gateway knows no effort option for {client}") },
    }
}

/// The levels as a sentence part: `low, medium`.
fn words(levels: &[String]) -> String {
    levels.join(", ")
}

/// Why `effort` cannot be set on `model` of `client`, whatever the machine holds, or `None` when only the image's
/// check remains: the model id names another effort, the levels are unknown, the client takes none, the level is not
/// one the model accepts.
pub fn static_refusal(client: &str, model: &str, effort: &str) -> Option<String> {
    let who = format!("{client}:{model}");
    if let Some(named) = named_by_id(client, model).filter(|named| *named != effort) {
        return Some(format!("effort {effort} contradicts the effort the model id names ({named}): drop effort or name another model"));
    }
    let known = match levels_of(client, model) {
        Knowledge::Unsupported { reason } => return Some(format!("effort {effort} is refused for {who}: {reason}")),
        Knowledge::Unknown { reason } => return Some(format!("effort {effort} is refused for {who}: its effort levels are unknown ({reason}), so nothing says the client would honour it; nothing is rounded, mapped or dropped")),
        Knowledge::Known(known) => known,
    };
    if !known.accepted.iter().any(|level| level == effort) {
        return Some(format!("effort {effort} is not a level {who} accepts; it accepts: {} (source: {}); nothing is rounded or mapped to another level", words(&known.accepted), known.source.as_str()));
    }
    None
}

/// `static_refusal`, and then the saved check of the image the next launch would run, which is read and never made:
/// the refusal a candidate of an escalation, a fall-through or the free fallback is passed over for.
pub fn refusal(runtime: &Runtime, client: &str, model: &str, effort: &str) -> Option<String> {
    static_refusal(client, model, effort).or_else(|| crate::effort_image::saved_refusal(runtime, client, model, effort))
}

/// The effort a run asked for, as the record keeps it: the word asked for, and the option the client was given.
/// Neither is what the provider used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Requested {
    pub requested: String,
    pub option: String,
}

impl Requested {
    pub fn of(client: &str, effort: &str) -> Requested {
        Requested { requested: effort.to_string(), option: option_text(client, effort) }
    }

    /// The `effort` member of a result, the ledger and the run's first event.
    pub fn to_json(&self) -> Value {
        json::object(vec![("option_passed", Value::str(&self.option)), ("requested", Value::str(&self.requested))])
    }
}

/// Refuses a run's effort before anything is reserved, started or spent, on what no machine state can change; a run
/// that asks for none passes. The image's check follows once the cheaper checks have passed (`effort_image`).
pub fn require(input: &RunInput) -> Result<(), GatewayError> {
    let Some(effort) = input.effort.as_deref() else {
        return Ok(());
    };
    match static_refusal(&input.client, &input.model, effort) {
        Some(why) => Err(GatewayError::new(REFUSED, why)),
        None => Ok(()),
    }
}

/// One model's levels as `models` prints them. `status` is `known`, `unknown` or `unsupported`; `levels` are those
/// known, `settable_now` those the saved check of the image lists, `can_set_now` says whether a run could pass an
/// effort on this machine now, and `why_not` says why it could not. A default nobody states is `"unknown"`. `option`
/// appears only where an effort can be used at all.
pub fn knowledge_json(runtime: &Runtime, client: &str, model: &str, known: &Knowledge) -> Value {
    match known {
        Knowledge::Known(levels) => {
            let image = crate::effort_image::listing(runtime, client, model);
            let now = image.settable_now(&levels.accepted);
            let why = now.is_empty().then(|| image.blocks().unwrap_or_else(|| "the image's own --help lists none of the levels".to_string()));
            let mut members = vec![
                ("status", Value::str("known")),
                ("levels", Value::Arr(levels.accepted.iter().map(|level| Value::str(level)).collect())),
                ("default", Value::str(levels.default.as_deref().unwrap_or("unknown"))),
                ("source", Value::str(levels.source.as_str())),
                ("basis", Value::str(levels.basis)),
                ("settable_now", Value::Arr(now.iter().map(|level| Value::str(level)).collect())),
                ("can_set_now", Value::Bool(why.is_none())),
                ("image_check", Value::str(image.word())),
                ("option", Value::str(&option_text(client, "<level>"))),
            ];
            members.extend(image.version().map(|version| ("image_version", Value::str(&version))));
            members.extend(why.map(|why| ("why_not", Value::str(&why))));
            json::object(members)
        }
        Knowledge::Unknown { reason } | Knowledge::Unsupported { reason } => {
            let status = if matches!(known, Knowledge::Unknown { .. }) { "unknown" } else { "unsupported" };
            json::object(vec![("status", Value::str(status)), ("can_set_now", Value::Bool(false)), ("why_not", Value::str(reason))])
        }
    }
}

/// The `models` result with `effort` added to every model it lists, and `effort_sources` naming each primary source
/// once.
pub fn annotate(runtime: &Runtime, mut result: Value) -> Value {
    let mut sources: BTreeMap<&'static str, &'static str> = BTreeMap::new();
    if let Value::Obj(members) = &mut result {
        if let Some(Value::Arr(models)) = members.get_mut("models") {
            for model in models.iter_mut() {
                let Value::Obj(entry) = model else {
                    continue;
                };
                let text = |key: &str| entry.get(key).and_then(Value::as_str).unwrap_or_default().to_string();
                let (client, name) = (text("client"), text("model"));
                let known = levels_of(&client, &name);
                if let Knowledge::Known(levels) = &known {
                    sources.insert(levels.basis, basis_text(levels.basis));
                }
                entry.set("effort", knowledge_json(runtime, &client, &name, &known));
            }
        }
        // The organization's limit is Claude Code's, so it is said only where a Claude model is listed.
        let claude_listed = sources.contains_key("claude-model-config");
        if !sources.is_empty() {
            members.set("effort_sources", json::object(sources.into_iter().map(|(key, text)| (key, Value::str(text))).collect()));
        }
        if claude_listed {
            members.set("effort_notice", Value::str(ORG_LIMIT_NOTICE));
        }
    }
    result
}

/// What `models` says of the effort of each client model named, by client and model.
pub fn of_models<'a>(runtime: &Runtime, models: impl Iterator<Item = (&'a str, &'a str)>) -> BTreeMap<(String, String), Value> {
    models.map(|(client, model)| ((client.to_string(), model.to_string()), knowledge_json(runtime, client, model, &levels_of(client, model)))).collect()
}

/// A catalog row's effort as one line: each client with the levels known and those settable now, `unknown` or
/// `unsupported`; `None` for a row no client runs.
pub fn summary(effort: &Value) -> Option<String> {
    let clients = effort.as_object()?.entries();
    if clients.is_empty() {
        return None;
    }
    let part = |client: &str, one: &Value| {
        let object = one.as_object();
        let text = |key: &str| object.and_then(|object| object.get(key)).and_then(Value::as_str).unwrap_or_default().to_string();
        let list = |key: &str| -> String {
            match object.and_then(|object| object.get(key)) {
                Some(Value::Arr(levels)) => levels.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("/"),
                _ => String::new(),
            }
        };
        let status = text("status");
        if status != "known" {
            return format!("{client} {status}");
        }
        let now = if matches!(object.and_then(|object| object.get("can_set_now")), Some(Value::Bool(true))) { "can set now" } else { "cannot set now" };
        let settable = list("settable_now");
        format!("{client} knows {} (default {}, {}), settable now {}, {now}", list("levels"), text("default"), text("source"), if settable.is_empty() { "none".to_string() } else { settable })
    };
    Some(clients.iter().map(|(client, one)| part(client, one)).collect::<Vec<_>>().join("; "))
}
