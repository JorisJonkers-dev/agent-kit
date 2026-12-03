//! The gateway's own MCP server never reaches a delegate. A delegate that could call the gateway could start runs of
//! its own, escape the data policy and the caps, and recurse. Setup registers the server (`model-gateway mcp`) for
//! the owner's interactive clients on the host; every client config the gateway prepares for a run, in an `sbx`
//! sandbox or on the host, has the entry stripped, and a run whose prepared config or environment still names it
//! is refused with `gateway-mcp-in-sandbox` before the client starts.

use crate::error::GatewayError;
use crate::extras::AttachedServer;
use crate::json::{self, Value};
use crate::ports::{Files, Runtime};
use crate::text::{basename, join};
use crate::toml::read_toml;
use std::collections::BTreeMap;

/// The name setup registers the server under.
pub const SERVER: &str = "model-gateway";

/// The error code of a run that would hand a delegate the gateway's own MCP server.
pub const CODE: &str = "gateway-mcp-in-sandbox";

/// How deep under a run home its config files are looked for.
const DEPTH: usize = 4;

/// A word of a command line that names the gateway program: `model-gateway` or `model_gateway` under any directory,
/// optionally with a suffix (`model-gateway-0.9`, `model-gateway.exe`).
fn gateway_word(word: &str) -> bool {
    let name = basename(word).to_ascii_lowercase();
    name.starts_with("model-gateway") || name.starts_with("model_gateway")
}

/// The words of a program and its arguments, split where a shell would look for another word, so a wrapper such as
/// `sh -c "exec /opt/bin/model-gateway mcp"` or `env X=1 npx model-gateway mcp` shows what it starts.
fn words_of(command: &str, args: &[String]) -> Vec<String> {
    std::iter::once(command)
        .chain(args.iter().map(String::as_str))
        .flat_map(|word| word.split(|c: char| c.is_whitespace() || ";&|()\"'`=,[]{}$<>".contains(c)))
        .filter(|word| !word.is_empty())
        .map(str::to_string)
        .collect()
}

/// The file a word names as a program: a path as it is, a bare name looked up in `PATH`.
fn program_file(word: &str) -> Option<std::path::PathBuf> {
    if word.contains('/') {
        return Some(std::path::PathBuf::from(word));
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|folder| folder.join(word)).find(|candidate| candidate.is_file())
}

/// Whether `candidate` is the gateway's own executable: the same file (a link, a hard link) or a copy of it under any name.
fn is_the_gateway_binary(candidate: &str, own: &std::path::Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let Some(file) = program_file(candidate) else { return false };
    let (Ok(theirs), Ok(ours)) = (std::fs::metadata(&file), std::fs::metadata(own)) else { return false };
    if !theirs.is_file() {
        return false;
    }
    if (theirs.dev(), theirs.ino()) == (ours.dev(), ours.ino()) {
        return true;
    }
    theirs.len() == ours.len() && matches!((std::fs::read(&file), std::fs::read(own)), (Ok(a), Ok(b)) if a == b)
}

/// Whether a server of this name, program and arguments is the gateway's own, judged by what it starts and not by what
/// it is called: registered under its name; a word that names the gateway program followed by `mcp`, through any
/// wrapper (`sh -c`, `env`, `npx`) or path; or a start of `mcp` by a file that is this very executable, a link to it or
/// a renamed copy of it.
pub fn names_gateway(name: &str, command: &str, args: &[String]) -> bool {
    names_gateway_as(name, command, args, std::env::current_exe().ok().as_deref())
}

/// `names_gateway`, with the gateway's own executable named.
pub fn names_gateway_as(name: &str, command: &str, args: &[String], own: Option<&std::path::Path>) -> bool {
    if name.eq_ignore_ascii_case(SERVER) {
        return true;
    }
    let words = words_of(command, args);
    let Some(first_mcp) = words.iter().position(|word| word == "mcp") else { return false };
    if words[..first_mcp].iter().any(|word| gateway_word(word)) {
        return true;
    }
    // Only a start of `mcp` is worth reading files for.
    own.is_some_and(|own| words[..first_mcp].iter().take(8).any(|word| is_the_gateway_binary(word, own)))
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
                let object = item.as_object()?;
                let name = object.get("name").and_then(Value::as_str).unwrap_or_default().to_string();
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

/// The unquoted text of a YAML scalar.
fn unquoted(text: &str) -> String {
    text.trim().trim_matches('"').trim_matches('\'').to_string()
}

/// The servers under a YAML file's top-level `mcp_servers`, which is what Hermes' home writes of them: each entry's
/// name, its `command` and its `args` (a flow list or block items), however deep the file indents.
fn yaml_servers(text: &str) -> Vec<Declared> {
    let mut found: Vec<Declared> = Vec::new();
    let (mut inside, mut entry_indent, mut in_args) = (false, None::<usize>, false);
    for line in text.lines() {
        let body = line.trim();
        if body.is_empty() || body.starts_with('#') {
            continue;
        }
        let indent = line.len() - line.trim_start().len();
        if indent == 0 {
            inside = body == "mcp_servers:";
            entry_indent = None;
            in_args = false;
            continue;
        }
        if !inside {
            continue;
        }
        let at = *entry_indent.get_or_insert(indent);
        if indent == at {
            found.push((unquoted(body.split(':').next().unwrap_or_default()), String::new(), Vec::new()));
            in_args = false;
        } else {
            // The first indented line sets the entry indent, so an entry is always found by the time a deeper line comes.
            let entry = found.last_mut().expect("an entry comes before its keys");
            if let Some(command) = body.strip_prefix("command:") {
                entry.1 = unquoted(command);
                in_args = false;
            } else if let Some(args) = body.strip_prefix("args:") {
                let args = args.trim();
                in_args = args.is_empty();
                if let Some(list) = args.strip_prefix('[') {
                    entry.2 = list.trim_end_matches(']').split(',').map(unquoted).filter(|arg| !arg.is_empty()).collect();
                }
            } else if let (true, Some(item)) = (in_args, body.strip_prefix('-')) {
                entry.2.push(unquoted(item));
            } else {
                in_args = false;
            }
        }
    }
    found
}

/// The servers a config file declares, by its extension; a file that does not parse declares none.
fn declared_in(path: &str, text: &str) -> Vec<Declared> {
    if path.ends_with(".json") {
        json::parse(text).map(|document| json_servers(&document)).unwrap_or_default()
    } else if path.ends_with(".toml") {
        read_toml(text).map(|document| toml_servers(&document)).unwrap_or_default()
    } else {
        // Only `.json`, `.toml`, `.yaml` and `.yml` files are ever looked at.
        yaml_servers(text)
    }
}

fn gateway_among(declared: Vec<Declared>) -> Option<String> {
    declared.into_iter().find(|(name, command, args)| names_gateway(name, command, args)).map(|(name, _, _)| name)
}

/// The text of a TOML config with every section that declares the gateway's server taken out. Sections are cut at
/// their header line, so what a stripped section held goes with it and the rest stays byte for byte; an entry of the
/// `[[mcp_servers]]` list is judged by what it declares.
fn strip_toml(text: &str) -> String {
    // The tables that declare the gateway by what they start, under whatever name.
    let others: Vec<String> = gateway_names(&declared_in("x.toml", text));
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
            keep_section = !toml_header_names_gateway(header, &others);
        }
        section.push_str(line);
    }
    flush(&mut section, keep_section, &mut kept);
    drop_array_entries(&kept)
}

/// The lowercase names of the declared servers that are the gateway's.
fn gateway_names(declared: &[Declared]) -> Vec<String> {
    declared.iter().filter(|(name, command, args)| names_gateway(name, command, args)).map(|(name, _, _)| name.to_ascii_lowercase()).collect()
}

/// Whether a `[mcp_servers.NAME]` header, or a table below it, is the gateway's: by its name, or one of `others`.
fn toml_header_names_gateway(header: &str, others: &[String]) -> bool {
    let inner = header.trim_start_matches('[').trim_end_matches(']');
    let Some(rest) = inner.strip_prefix("mcp_servers.") else { return false };
    let name = rest.split('.').next().unwrap_or_default().trim().trim_matches('"').trim_matches('\'');
    name.eq_ignore_ascii_case(SERVER) || (!name.is_empty() && others.contains(&name.to_ascii_lowercase()))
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
        // A `[mcp_servers.env]` table after an entry of the list belongs to that entry, so it goes with it.
        let belongs = in_entry && header.starts_with("[mcp_servers.");
        if header.starts_with('[') && !belongs {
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

/// The text of Hermes' `config.yaml` without the gateway's entries under `mcp_servers`: by name or by what they start,
/// however deep the file indents its entries.
fn strip_yaml(text: &str) -> String {
    let gateway = gateway_names(&yaml_servers(text));
    let mut out = String::new();
    let (mut inside, mut skipping, mut entry_indent) = (false, false, None::<usize>);
    for line in text.split_inclusive('\n') {
        let body = line.trim();
        let indent = line.len() - line.trim_start().len();
        if !body.is_empty() && !body.starts_with('#') {
            if indent == 0 {
                inside = body == "mcp_servers:";
                skipping = false;
                entry_indent = None;
            } else if inside {
                let at = *entry_indent.get_or_insert(indent);
                if indent == at {
                    let name = unquoted(body.split(':').next().unwrap_or_default());
                    skipping = name.eq_ignore_ascii_case(SERVER) || gateway.contains(&name.to_ascii_lowercase());
                }
            }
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
        } else if name != "auth.json" && [".json", ".toml", ".yaml", ".yml"].iter().any(|ending| name.ends_with(ending)) {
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
        // The run home holds only files the gateway wrote or copied for this launch, so a config it cannot parse is
        // abnormal: it is refused when it speaks of the gateway, never read as declaring nothing.
        // A file that cannot be read cannot be handed to a client either: the launch's own checks refuse it.
        let Ok(text) = files.read_text(path) else { continue };
        let stripped = if path.ends_with(".toml") {
            strip_toml(&text)
        } else if path.ends_with(".json") {
            match json::parse(&text) {
                Ok(document) => format!("{}\n", json::pretty(&strip_json(&document))),
                Err(_) if mentions_gateway(&text) => return Err(refusal(&format!("the config {path} prepared for the run, which does not parse"))),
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
        // A file that cannot be read cannot be handed to a client either: the launch's own checks refuse it.
        let Ok(text) = files.read_text(path) else { continue };
        if let Some(name) = gateway_among(declared_in(path, &text)) {
            return Err(refusal(&format!("the config {path} prepared for the run (server {name})")));
        }
        // A file the readers could not parse and the strip could not cut, that still speaks of the gateway.
        if !path.ends_with(".json") && read_unparsed(path, &text) && mentions_gateway(&text) {
            return Err(refusal(&format!("the config {path} prepared for the run, which does not parse")));
        }
    }
    Ok(())
}

/// Whether the gateway's own readers cannot parse a TOML or YAML config: only a TOML file can fail to.
fn read_unparsed(path: &str, text: &str) -> bool {
    path.ends_with(".toml") && read_toml(text).is_err()
}

/// Whether a text speaks of the gateway program at all.
fn mentions_gateway(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains(SERVER) || lower.contains("model_gateway")
}

/// The file in a run's directory that says the run's home and everything it starts belong to a delegation. It sits
/// beside the home, not in it, so the home holds only what the client is given.
pub const RUN_MARKER: &str = ".model-gateway-run";

/// Marks a run's directory for as long as its launch goes, so a gateway server started from inside the delegation can tell.
pub fn mark_run(files: &dyn Files, run_dir: &str) -> Result<(), GatewayError> {
    files.write_private(&join(&[run_dir, RUN_MARKER]), "a delegation's directory: the owner's gateway tools are not for it\n").map_err(GatewayError::from_fs)
}

/// Takes the mark off a run's directory once its launch has ended.
pub fn unmark_run(files: &dyn Files, run_dir: &str) {
    let _ = files.remove_file(&join(&[run_dir, RUN_MARKER]));
}

/// The directories whose ancestors are looked at for a run home's marker: every absolute path in the environment
/// (`HOME`, `VIBE_HOME`, `CODEX_HOME`, `XDG_*`, `TMPDIR`, ...) and the working directory.
fn places(runtime: &Runtime) -> Vec<String> {
    let mut places: Vec<String> = runtime.env.values().filter(|value| value.starts_with('/')).cloned().collect();
    places.extend(std::env::current_dir().ok().map(|cwd| cwd.to_string_lossy().into_owned()));
    places.sort();
    places.dedup();
    places
}

/// Whether the command line of a process is a gateway running delegations: the gateway program (this executable, or
/// any word that names it) with `run`, `batch` or `chain` after it.
fn runs_delegations(line: &str, own: Option<&std::path::Path>) -> bool {
    let words: Vec<&str> = line.split_whitespace().collect();
    let Some(program) = words.first() else { return false };
    let ours = own.is_some_and(|own| line.trim_start().starts_with(&own.to_string_lossy().into_owned()));
    (ours || gateway_word(program)) && words.iter().skip(1).any(|word| ["run", "batch", "chain"].contains(word))
}

/// `(parent process id, command line)` of a process, from `ps`.
fn process_line(runtime: &Runtime, pid: u32) -> Option<(u32, String)> {
    let output = runtime.process.exec("/bin/ps", &["-o", "ppid=,command=", "-p", &pid.to_string()], Some(3000)).ok()?;
    let line = output.stdout.lines().find(|line| !line.trim().is_empty())?.trim_start().to_string();
    let (parent, command) = line.split_once(char::is_whitespace)?;
    Some((parent.parse().ok()?, command.trim().to_string()))
}

/// Why this process is inside a delegation, or `None` when it is not. Something a child cannot simply unset must say
/// so, because the environment mark alone is one `env -u` away from gone: the mark; a run home's marker file at or
/// above any directory the environment or the working directory names; or a gateway running delegations among the
/// process's ancestors.
pub fn inside_a_delegation(runtime: &Runtime) -> Option<String> {
    if runtime.env.contains_key(crate::launchers::DELEGATION_MARK) {
        return Some(format!("{} is set in this environment", crate::launchers::DELEGATION_MARK));
    }
    for place in places(runtime) {
        let mut at = Some(place.as_str());
        for _ in 0..12 {
            let Some(dir) = at.filter(|dir| !dir.is_empty() && *dir != "/") else { break };
            if runtime.files.exists(&join(&[dir, RUN_MARKER])).unwrap_or(false) {
                return Some(format!("{dir} is a delegation's run home"));
            }
            at = Some(crate::text::dirname(dir));
        }
    }
    let own = std::env::current_exe().ok();
    let mut pid = std::process::id();
    for _ in 0..40 {
        let Some((parent, _)) = process_line(runtime, pid) else { break };
        if parent <= 1 || parent == pid {
            break;
        }
        if let Some((_, line)) = process_line(runtime, parent) {
            if runs_delegations(&line, own.as_deref()) {
                return Some(format!("process {parent} is a gateway running delegations"));
            }
        }
        pid = parent;
    }
    None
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
