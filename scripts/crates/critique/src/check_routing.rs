//! `check-routing`: fails when a critique roster names a model the LiteLLM catalogue snapshot
//! calls blocked or failed. The snapshot (`registry/litellm-catalogue.json`) is what the last probe found, so a model
//! it marks `blocked`, `error` or `not-chat` is one a critic would be refused or fail on, and the
//! routing that names it has to change before the next run finds out. A model the snapshot does not know
//! passes: the catalogue has no word on it.
//!
//! What is read: the shipped `routing.json` OpenCode clients that a stage slot or a fallback names. An OpenCode client
//! names a model as OpenCode launches it, from which the canonical group follows
//! (`litellm-free/free/x` is the group `free/x`, an account route's `litellm-opencode-go/x` is `paid/x`); the catalogue
//! judges a group by its deployments (a group with one usable deployment is usable). OpenCode's own free models are not
//! LiteLLM groups, so the catalogue has no word on them. A client routing marks
//! `free` must also be a group the catalogue calls free: a free-only roster costs nothing, so a model the snapshot does
//! not know or calls billed fails the check, unlike a paid client's unknown model.

use crate::error::CritiqueError;
use crate::fields::Fields;
use crate::routing::{parse_routing, CriticClient, Routing};
use model_gateway::json::{self, Object, Value};
use model_gateway::litellm_catalogue::{group_probe, not_usable_reason, parse_catalogue, LiteLlmCatalogue};
use crate::runtime::Runtime;

/// Why the catalogue refuses a canonical group, or `None` when the group is usable or unknown.
fn group_problem(catalogue: &LiteLlmCatalogue, model: &str) -> Option<String> {
    let (route, probe) = group_probe(catalogue, catalogue.groups.get(model)?)?;
    (probe.status != "usable" && probe.status != "unknown").then(|| not_usable_reason(&route, &probe))
}

/// The canonical group an OpenCode critic's model is served from by the proxy, or none for a model of OpenCode's own.
fn opencode_group(model: &str) -> Option<String> {
    let (provider, id) = model.split_once('/')?;
    match provider {
        "litellm-free" => Some(id.to_string()),
        "litellm-opencode-go" | "litellm-vibe-api" => Some(format!("paid/{id}")),
        _ => None,
    }
}

/// Every OpenCode client a stage slot or a fallback of the routing names whose model the catalogue refuses, as
/// `routing client NAME: ...`. A client no roster names is not checked: it is never launched.
pub fn routing_problems(catalogue: &LiteLlmCatalogue, routing: &Routing) -> Vec<String> {
    let mut named: Vec<&str> = Vec::new();
    for (_, stage) in &routing.stages {
        for slot in stage.base.iter().chain(&stage.deep).chain(&stage.adr).chain(&stage.work).chain(&stage.free).chain(&stage.refuters) {
            named.push(&slot.client);
        }
    }
    for (client, fallbacks) in &routing.fallbacks {
        named.push(client);
        named.extend(fallbacks.iter().map(String::as_str));
    }
    let mut problems = Vec::new();
    for (name, client) in &routing.clients {
        let CriticClient::OpenCode(opencode) = client else { continue };
        let (model, provider, free, group) = (&opencode.model, "opencode", opencode.free, opencode_group(&opencode.model));
        if !named.contains(&name.as_str()) {
            continue;
        }
        let Some(group) = group else { continue };
        if let Some(reason) = group_problem(catalogue, &group) {
            problems.push(format!("routing client {name}: {model} on {provider} cannot run: {reason}"));
        }
        if let Some(reason) = free.then(|| not_free(catalogue, &group)).flatten() {
            problems.push(format!("routing client {name}: {model} on {provider} is marked free but {reason}"));
        }
    }
    problems
}

/// Why the catalogue does not confirm a canonical group free, or `None` when it does: a group is free only when every
/// deployment is a model its provider marks free.
fn not_free(catalogue: &LiteLlmCatalogue, model: &str) -> Option<String> {
    match catalogue.groups.get(model).and_then(|group| group_probe(catalogue, group)) {
        None => Some("the LiteLLM catalogue has no probe of it, so nothing says it is free".to_string()),
        Some((_, probe)) if !probe.free => Some("the LiteLLM catalogue does not mark every deployment of it free".to_string()),
        Some(_) => None,
    }
}

/// The check over the shipped profiles and routing, with the catalogue the input names.
pub fn run(raw: &Value, runtime: &Runtime) -> Result<Value, CritiqueError> {
    let path = Fields::of(raw, "").and_then(|fields| fields.string("catalogue")).map_err(|error| error.into_error("invalid-input", "check-routing input"))?;
    let text = runtime.files.read_text(&path).map_err(CritiqueError::from_fs)?;
    let invalid = |message: String| CritiqueError::new("invalid-input", format!("check-routing input: {path}: {message}"));
    let catalogue = parse_catalogue(&json::parse(&text).map_err(&invalid)?).map_err(&invalid)?;
    check(&catalogue, model_gateway::SHIPPED_ROUTING)
}

/// One shipped file read as JSON; text that is not JSON names the file.
fn shipped(name: &str, text: &str) -> Result<Value, CritiqueError> {
    match json::parse(text) {
        Ok(value) => Ok(value),
        Err(message) => Err(CritiqueError::unexpected(format!("{name}: {message}"))),
    }
}

/// The check of `routing` (the text of the shipped file) against a catalogue.
pub fn check(catalogue: &LiteLlmCatalogue, routing: &str) -> Result<Value, CritiqueError> {
    let routing = parse_routing(&shipped("routing.json", routing)?).map_err(|error| error.into_error("invalid-routing", "routing.json"))?;
    let problems = routing_problems(catalogue, &routing);
    let mut result = Object::new();
    result.set("problems", Value::Arr(problems.iter().map(|problem| Value::str(problem)).collect()));
    result.set("status", Value::str(if problems.is_empty() { "passed" } else { "failed" }));
    Ok(Value::Obj(result))
}
