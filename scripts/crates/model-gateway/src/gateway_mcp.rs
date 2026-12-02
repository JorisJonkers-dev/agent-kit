//! The gateway's own MCP server never reaches a delegate. A delegate that could call the gateway could start runs of
//! its own, escape the data policy and the caps, and recurse. Setup registers the server (`model-gateway mcp`) for
//! the owner's interactive clients on the host; every client config the gateway prepares for a run, in an `sbx`
//! sandbox or on the host, has the entry stripped, and a run whose prepared config or environment still names it
//! is refused with `gateway-mcp-in-sandbox` before the client starts.

use crate::error::GatewayError;
use crate::extras::AttachedServer;
use crate::json::{self, Value};
use crate::ports::Files;
use crate::text::{basename, join};
use crate::toml::read_toml;
use std::collections::BTreeMap;

/// The name setup registers the server under.
pub const SERVER: &str = "model-gateway";

/// The error code of a run that would hand a delegate the gateway's own MCP server.
pub const CODE: &str = "gateway-mcp-in-sandbox";

/// How deep under a run home its config files are looked for, and the largest one read.
const DEPTH: usize = 4;
const MAX_BYTES: u64 = 2_000_000;

/// Whether a server of this name, program and arguments is the gateway's own: registered under its name, or a start
/// of `model-gateway mcp` under any name.
pub fn names_gateway(name: &str, command: &str, args: &[String]) -> bool {
    name.eq_ignore_ascii_case(SERVER) || (basename(command) == SERVER && args.first().is_some_and(|first| first == "mcp"))
}

fn refusal(what: &str) -> GatewayError {
    GatewayError::new(CODE, format!("{what} names the {SERVER} MCP server: a delegate never gets the gateway's own tools, because it could start runs of its own, escape the data policy and caps, and recurse"))
}

/// Refuses the servers a caller attaches to a run when one is the gateway's own.
pub fn refuse_attached(servers: &[AttachedServer]) -> Result<(), GatewayError> {
    match servers.iter().find(|server| names_gateway(&server.name, &server.command, &server.args)) {
        Some(server) => Err(refusal(&format!("the run's mcp_servers entry {}", server.name))),
        None => Ok(()),
    }
}

/// One server a config declares: its name, program and arguments.
type Declared = (String, String, Vec<String>);

fn strings_of(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::Arr(items)) => items.iter().filter_map(|item| item.as_str().map(str::to_string)).collect(),
        _ => Vec::new(),
    }
}

/// A server's program and arguments: `command` as text with `args`, or `command` as the list OpenCode writes.
fn program_of(server: &Value) -> (String, Vec<String>) {
    let Some(object) = server.as_object() else { return (String::new(), Vec::new()) };
    match object.get("command") {
        Some(Value::Str(command)) => (command.clone(), strings_of(object.get("args"))),
        Some(list @ Value::Arr(_)) => {
            let mut words = strings_of(Some(list));
            let command = if words.is_empty() { String::new() } else { words.remove(0) };
            (command, words)
        }
        _ => (String::new(), Vec::new()),
    }
}

fn disabled(server: &Value) -> bool {
    server.as_object().is_some_and(|object| object.get("disabled") == Some(&Value::Bool(true)) || object.get("enabled") == Some(&Value::Bool(false)))
}

/// The servers of a table of name to server, or of a list of servers that each carry a `name`.
fn servers_of(value: &Value) -> Vec<Declared> {
    match value {
        Value::Arr(items) => items
            .iter()
            .filter(|item| !disabled(item))
            .filter_map(|item| {
                let name = item.as_object()?.get("name")?.as_str()?.to_string();
                let (command, args) = program_of(item);
                Some((name, command, args))
            })
            .collect(),
        Value::Obj(table) => table
            .entries()
            .into_iter()
            .filter(|(_, server)| matches!(server, Value::Obj(_)) && !disabled(server))
            .map(|(name, server)| {
                let (command, args) = program_of(server);
                (name.to_string(), command, args)
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// The servers a JSON client config declares: Claude's and Antigravity's `mcpServers`, OpenCode's `mcp` (with or
/// without a `servers` level) and the `mcp_servers` of a few others.
fn json_servers(document: &Value) -> Vec<Declared> {
    let Some(root) = document.as_object() else { return Vec::new() };
    let mut found = Vec::new();
    for key in ["mcpServers", "mcp_servers"] {
        found.extend(root.get(key).map(servers_of).unwrap_or_default());
    }
    if let Some(Value::Obj(mcp)) = root.get("mcp") {
        match mcp.get("servers") {
            Some(servers) => found.extend(servers_of(servers)),
            None => found.extend(servers_of(&Value::Obj(mcp.clone()))),
        }
    }
    found
}

fn toml_servers(document: &Value) -> Vec<Declared> {
    document.as_object().and_then(|root| root.get("mcp_servers")).map(servers_of).unwrap_or_default()
}

/// The names under a YAML file's top-level `mcp_servers`, which is all Hermes' home writes of them.
fn yaml_servers(text: &str) -> Vec<Declared> {
    crate::run_home::yaml_children(text, "mcp_servers").into_iter().map(|name| (name, String::new(), Vec::new())).collect()
}

/// The servers a config file declares, by its extension; a file that does not parse declares none.
fn declared_in(path: &str, text: &str) -> Vec<Declared> {
    if path.ends_with(".json") {
        json::parse(text).map(|document| json_servers(&document)).unwrap_or_default()
    } else if path.ends_with(".toml") {
        read_toml(text).map(|document| toml_servers(&document)).unwrap_or_default()
    } else if path.ends_with(".yaml") || path.ends_with(".yml") {
        yaml_servers(text)
    } else {
        Vec::new()
    }
}

fn gateway_among(declared: Vec<Declared>) -> Option<String> {
    declared.into_iter().find(|(name, command, args)| names_gateway(name, command, args)).map(|(name, _, _)| name)
}

/// The text of a TOML config with every section that declares the gateway's server taken out. Sections are cut at
/// their header line, so what a stripped section held goes with it and the rest stays byte for byte; an entry of the
/// `[[mcp_servers]]` list is judged by what it declares.
fn strip_toml(text: &str) -> String {
    let mut kept = String::new();
    let mut section = String::new();
    let mut keep_section = true;
    let flush = |section: &mut String, keep: bool, kept: &mut String| {
        if keep {
            kept.push_str(section);
        }
        section.clear();
    };
    for line in text.split_inclusive('\n') {
        let header = line.trim();
        if header.starts_with('[') {
            flush(&mut section, keep_section, &mut kept);
            keep_section = !toml_header_names_gateway(header);
        }
        section.push_str(line);
    }
    flush(&mut section, keep_section, &mut kept);
    drop_array_entries(&kept)
}

/// Whether a `[mcp_servers.NAME]` header, or a table below it, is the gateway's.
fn toml_header_names_gateway(header: &str) -> bool {
    let inner = header.trim_start_matches('[').trim_end_matches(']');
    let Some(rest) = inner.strip_prefix("mcp_servers.") else { return false };
    let name = rest.split('.').next().unwrap_or_default().trim().trim_matches('"').trim_matches('\'');
    name.eq_ignore_ascii_case(SERVER)
}

/// The `[[mcp_servers]]` entries that declare the gateway's server, cut out of the text.
fn drop_array_entries(text: &str) -> String {
    let mut out = String::new();
    let mut entry = String::new();
    let mut in_entry = false;
    let finish = |entry: &mut String, out: &mut String| {
        let declared = read_toml(entry).map(|document| toml_servers(&document)).unwrap_or_default();
        if gateway_among(declared).is_none() {
            out.push_str(entry);
        }
        entry.clear();
    };
    for line in text.split_inclusive('\n') {
        let header = line.trim();
        if header.starts_with('[') {
            if in_entry {
                finish(&mut entry, &mut out);
            }
            in_entry = header == "[[mcp_servers]]";
        }
        if in_entry {
            entry.push_str(line);
        } else {
            out.push_str(line);
        }
    }
    if in_entry {
        finish(&mut entry, &mut out);
    }
    out
}

/// The text of a JSON config with the gateway's server removed from every place it is declared.
fn strip_json(document: &Value) -> Value {
    let Value::Obj(root) = document else { return document.clone() };
    let mut changed = json::Object::new();
    for (key, member) in root.entries() {
        let member = match (key, member) {
            ("mcpServers" | "mcp_servers", servers) => without_gateway(servers),
            ("mcp", Value::Obj(mcp)) => match mcp.get("servers") {
                Some(servers) => {
                    let mut mcp = mcp.clone();
                    mcp.set("servers", without_gateway(servers));
                    Value::Obj(mcp)
                }
                None => without_gateway(&Value::Obj(mcp.clone())),
            },
            _ => member.clone(),
        };
        changed.set(key, member);
    }
    Value::Obj(changed)
}

fn without_gateway(servers: &Value) -> Value {
    let names = |name: &str, server: &Value| {
        let (command, args) = program_of(server);
        names_gateway(name, &command, &args)
    };
    match servers {
        Value::Obj(table) => {
            let mut kept = json::Object::new();
            for (name, server) in table.entries() {
                if !(matches!(server, Value::Obj(_)) && names(name, server)) {
                    kept.set(name, server.clone());
                }
            }
            Value::Obj(kept)
        }
        Value::Arr(items) => Value::Arr(items.iter().filter(|item| !names(item.as_object().and_then(|object| object.get("name")).and_then(Value::as_str).unwrap_or_default(), item)).cloned().collect()),
        other => other.clone(),
    }
}

/// The text of Hermes' `config.yaml` without the gateway's entry under `mcp_servers`.
fn strip_yaml(text: &str) -> String {
    let mut out = String::new();
    let mut inside = false;
    let mut skipping = false;
    for line in text.split_inclusive('\n') {
        let bare = line.trim_end_matches('\n');
        if !bare.starts_with(' ') && !bare.trim().is_empty() {
            inside = bare == "mcp_servers:";
            skipping = false;
        } else if inside && bare.starts_with("  ") && !bare.starts_with("   ") {
            skipping = bare.trim().trim_end_matches(':').trim_matches('"').eq_ignore_ascii_case(SERVER);
        }
        if !skipping {
            out.push_str(line);
        }
    }
    out
}

/// The config files under a run home, by path.
fn config_files(files: &dyn Files, dir: &str, depth: usize, found: &mut Vec<String>) {
    let Ok(names) = files.list_dir(dir) else { return };
    for name in names {
        let path = join(&[dir, &name]);
        if files.list_dir(&path).is_ok() {
            if depth > 0 && name != "tmp" {
                config_files(files, &path, depth - 1, found);
            }
        } else if name != "auth.json" && [".json", ".toml", ".yaml", ".yml"].iter().any(|ending| name.ends_with(ending)) && files.size(&path).is_none_or(|size| size <= MAX_BYTES) {
            found.push(path);
        }
    }
}

/// Where each client's home keeps its config, besides what a walk of the home finds.
const KNOWN: [&str; 7] = ["opencode.json", "config.toml", "vibe/config.toml", ".hermes/config.yaml", ".claude.json", ".claude/settings.json", ".config/opencode/opencode.json"];

/// Strips the gateway's server out of every client config in a run home, then refuses the run when one still names it.
/// `dir` is the run's own home, the directory the client's config is read from; it holds no more than the files the
/// gateway wrote or copied for this one launch.
pub fn prepare_home(files: &dyn Files, dir: &str) -> Result<(), GatewayError> {
    let mut paths = Vec::new();
    config_files(files, dir, DEPTH, &mut paths);
    for known in KNOWN {
        let path = join(&[dir, known]);
        if !paths.contains(&path) && files.exists(&path).unwrap_or(false) {
            paths.push(path);
        }
    }
    for path in &paths {
        let Ok(text) = files.read_text(path) else { continue };
        let stripped = if path.ends_with(".toml") {
            strip_toml(&text)
        } else if path.ends_with(".json") {
            match json::parse(&text) {
                Ok(document) => format!("{}\n", json::pretty(&strip_json(&document))),
                Err(_) => continue,
            }
        } else {
            strip_yaml(&text)
        };
        let changed = if path.ends_with(".json") { gateway_among(declared_in(path, &text)).is_some() } else { stripped != text };
        if changed {
            files.write_private(path, &stripped).map_err(GatewayError::from_fs)?;
        }
    }
    for path in &paths {
        let Ok(text) = files.read_text(path) else { continue };
        if let Some(name) = gateway_among(declared_in(path, &text)) {
            return Err(refusal(&format!("the config {path} prepared for the run (server {name})")));
        }
    }
    Ok(())
}

/// Refuses a launch whose environment names the gateway's server: a variable that carries a list or table of MCP
/// servers (`VIBE_MCP_SERVERS`) with an enabled entry for it.
pub fn refuse_env(env: &BTreeMap<String, String>) -> Result<(), GatewayError> {
    for (name, value) in env {
        if !name.to_ascii_uppercase().contains("MCP") {
            continue;
        }
        let Ok(parsed) = json::parse(value) else { continue };
        if gateway_among(servers_of(&parsed)).is_some() {
            return Err(refusal(&format!("the environment variable {name} prepared for the run")));
        }
    }
    Ok(())
}
