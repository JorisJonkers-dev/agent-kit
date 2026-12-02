//! Tests that the gateway's own MCP server never reaches a delegate: stripped from the config the gateway prepares
//! for a run of each client, refused when a run's config or environment still names it, and refused as an attached
//! server.

use super::machine::{Machine, DEFAULTS};
use crate::client_run::{require_supported_extras, ClientRun, ClientRunError, ClientRunRequest};
use crate::extras::{AttachedServer, RunExtras};
use crate::gateway_mcp::{names_gateway, prepare_home, refuse_attached, refuse_env, CODE};
use crate::launchers::{LaunchPaths, LaunchRequest};
use crate::ports::{Files, Process, ProcessCommand, ProcessResult};
use crate::run::RunClient;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

const GATEWAY_TOML: &str = "[[mcp_servers]]\nname = \"model-gateway\"\ntransport = \"stdio\"\ncommand = \"model-gateway\"\nargs = [\"mcp\"]\n";
const OTHER_TOML: &str = "[[mcp_servers]]\nname = \"hindsight\"\ntransport = \"stdio\"\ncommand = \"hindsight\"\n";

fn gateway_server(name: &str, command: &str) -> AttachedServer {
    AttachedServer { name: name.to_string(), command: command.to_string(), args: vec!["mcp".to_string()], url: None }
}

#[test]
fn the_gateways_server_is_known_by_its_name_or_by_what_it_starts() {
    assert!(names_gateway("model-gateway", "", &[]) && names_gateway("Model-Gateway", "x", &[]));
    assert!(names_gateway("gw", "/usr/local/bin/model-gateway", &["mcp".to_string()]));
    assert!(!names_gateway("gw", "model-gateway", &["ps".to_string()]));
    assert!(!names_gateway("hindsight", "hindsight", &[]));
}

/// The text of every file under `dir`, by path relative to it.
fn snapshot(files: &dyn Files, dir: &str) -> BTreeMap<String, String> {
    fn walk(files: &dyn Files, root: &str, dir: &str, into: &mut BTreeMap<String, String>) {
        for name in files.list_dir(dir).unwrap_or_default() {
            let path = format!("{dir}/{name}");
            if files.list_dir(&path).is_ok() {
                walk(files, root, &path, into);
            } else if let Ok(text) = files.read_text(&path) {
                into.insert(path[root.len() + 1..].to_string(), text);
            }
        }
    }
    let mut into = BTreeMap::new();
    walk(files, dir, dir, &mut into);
    into
}

fn home_dir(machine: &Machine, client: &str) -> String {
    let dir = format!("{}/run-{client}/client-home", machine.sandbox.text());
    std::fs::create_dir_all(&dir).expect("home dir");
    dir
}

fn no_gateway_left(machine: &Machine, dir: &str) {
    for (path, text) in snapshot(machine.runtime.files.as_ref(), dir) {
        assert!(!text.contains("model-gateway"), "{path} still names the gateway: {text}");
    }
}

#[test]
fn a_vibe_home_copy_of_the_owners_config_loses_the_gateway_and_keeps_the_rest() {
    let machine = Machine::new(DEFAULTS);
    let owner = format!("{}/home/.vibe/config.toml", machine.sandbox.text());
    machine.write_at(&owner, &format!("active_model = \"glm\"\n\n{OTHER_TOML}\n{GATEWAY_TOML}\n[[models]]\nalias = \"glm\"\n"));
    let dir = home_dir(&machine, "vibe");
    crate::run_home::prepare_vibe(machine.runtime.files.as_ref(), &machine.runtime.env, &dir).expect("a vibe home");
    assert!(std::fs::read_to_string(format!("{dir}/vibe/config.toml")).expect("the copy").contains("model-gateway"), "the copy starts as the owner's");
    prepare_home(machine.runtime.files.as_ref(), &dir).expect("stripped");
    let copy = std::fs::read_to_string(format!("{dir}/vibe/config.toml")).expect("the copy");
    assert!(!copy.contains("model-gateway") && copy.contains("hindsight") && copy.contains("active_model") && copy.contains("alias = \"glm\""), "{copy}");
    // The owner's own file is not touched.
    assert!(std::fs::read_to_string(&owner).expect("owner").contains("model-gateway"));
    no_gateway_left(&machine, &dir);
}

#[test]
fn every_clients_prepared_config_loses_the_gateway_in_whatever_shape_it_declares_it() {
    let machine = Machine::new(DEFAULTS);
    let tables = "[mcp_servers.model-gateway]\ncommand = \"model-gateway\"\nargs = [\"mcp\"]\n\n[mcp_servers.model-gateway.env]\nX = \"1\"\n\n[mcp_servers.keep]\ncommand = \"keep\"\n";
    let claude = r#"{"mcpServers":{"model-gateway":{"command":"model-gateway","args":["mcp"]},"renamed":{"command":"/opt/bin/model-gateway","args":["mcp"]},"keep":{"command":"keep"}}}"#;
    let opencode = r#"{"mcp":{"servers":{"gw":{"type":"local","command":["model-gateway","mcp"]},"keep":{"type":"remote","url":"https://x"}}},"provider":{}}"#;
    let flat_opencode = r#"{"mcp":{"model-gateway":{"type":"local","command":["model-gateway","mcp"]},"keep":{"type":"remote","url":"https://x"}}}"#;
    let hermes = "model:\n  default: x\nmcp_servers:\n  model-gateway:\n    command: model-gateway\n    args:\n      - mcp\n  keep:\n    command: keep\nproviders:\n  p: {}\n";
    for (client, file, text) in [
        ("codex", "config.toml", tables),
        ("claude", ".claude.json", claude),
        ("opencode", "opencode.json", opencode),
        ("opencode-flat", "opencode.json", flat_opencode),
        ("hermes", ".hermes/config.yaml", hermes),
        ("agy", ".gemini/settings.json", claude),
    ] {
        let dir = home_dir(&machine, client);
        machine.write_at(&format!("{dir}/{file}"), text);
        prepare_home(machine.runtime.files.as_ref(), &dir).unwrap_or_else(|error| panic!("{client}: {error:?}"));
        let after = std::fs::read_to_string(format!("{dir}/{file}")).expect("the config");
        assert!(!after.contains("model-gateway") && after.contains("keep"), "{client}: {after}");
        assert!(!after.contains("/opt/bin"), "{client}: {after}");
        no_gateway_left(&machine, &dir);
    }
}

#[test]
fn a_prepared_config_that_still_names_the_gateway_after_the_strip_refuses_the_run() {
    let machine = Machine::new(DEFAULTS);
    // An inline array of servers is not cut apart, so the check finds what the strip could not take out.
    let inline = "mcp_servers = [{ name = \"model-gateway\", command = \"model-gateway\", args = [\"mcp\"] }]\n";
    let dir = home_dir(&machine, "inline");
    machine.write_at(&format!("{dir}/vibe/config.toml"), inline);
    let error = prepare_home(machine.runtime.files.as_ref(), &dir).expect_err("refused");
    assert_eq!(error.code, CODE);
    assert!(error.message.contains("vibe/config.toml") && error.message.contains("never gets"), "{}", error.message);
}

#[test]
fn a_home_that_names_nothing_of_the_gateway_is_left_alone() {
    let machine = Machine::new(DEFAULTS);
    let dir = home_dir(&machine, "clean");
    let text = format!("{OTHER_TOML}\n# a comment that mentions nothing\n");
    machine.write_at(&format!("{dir}/vibe/config.toml"), &text);
    machine.write_at(&format!("{dir}/auth.json"), r#"{"tokens":{"mcpServers":{"model-gateway":{}}}}"#);
    prepare_home(machine.runtime.files.as_ref(), &dir).expect("clean");
    assert_eq!(std::fs::read_to_string(format!("{dir}/vibe/config.toml")).expect("config"), text);
    assert!(std::fs::read_to_string(format!("{dir}/auth.json")).expect("auth").contains("model-gateway"), "a login is never read as a config");
}

fn attached_extras(server: AttachedServer) -> RunExtras {
    RunExtras { mcp_servers: Some(vec![server]), ..RunExtras::default() }
}

#[test]
fn a_run_that_attaches_the_gateways_server_is_refused_for_every_client_that_can_attach_any() {
    for client in RunClient::ALL {
        for server in [gateway_server("model-gateway", "model-gateway"), gateway_server("tools", "/usr/local/bin/model-gateway")] {
            let error = require_supported_extras(client, &attached_extras(server)).expect_err("refused");
            let code = error.code;
            // A client that cannot attach servers refuses the extra itself; none ever starts.
            assert!(code == CODE || code == "extras-not-supported", "{}: {code}", client.as_str());
        }
    }
    for client in [RunClient::Vibe, RunClient::Opencode] {
        let error = require_supported_extras(client, &attached_extras(gateway_server("model-gateway", "model-gateway"))).expect_err("refused");
        assert_eq!(error.code, CODE, "{}", client.as_str());
    }
    refuse_attached(&[AttachedServer { name: "other".into(), command: "other".into(), args: vec![], url: None }]).expect("another server is fine");
}

#[test]
fn an_environment_that_names_the_gateways_server_is_refused_unless_the_entry_is_switched_off() {
    let env = |value: &str| BTreeMap::from([("VIBE_MCP_SERVERS".to_string(), value.to_string()), ("PATH".to_string(), "/bin".to_string())]);
    let named = r#"[{"name":"model-gateway","command":"model-gateway","args":["mcp"],"transport":"stdio"}]"#;
    assert_eq!(refuse_env(&env(named)).expect_err("refused").code, CODE);
    assert_eq!(refuse_env(&env(r#"[{"name":"x","command":"model-gateway","args":["mcp"]}]"#)).expect_err("refused").code, CODE);
    refuse_env(&env(r#"[{"name":"model-gateway","command":"false","disabled":true}]"#)).expect("switched off");
    refuse_env(&env(r#"[{"name":"hindsight","command":"hindsight"}]"#)).expect("another server");
    refuse_env(&env("not json")).expect("not a list");
}

/// What one launch was given, and what its run home held at that moment.
type Seen = Vec<(ProcessCommand, BTreeMap<String, String>)>;

/// A process that records what a launch was given and what its home held at that moment.
struct Probe {
    home: String,
    machine: Arc<Machine>,
    seen: Mutex<Seen>,
}

impl Process for Probe {
    fn resolve(&self, _binary: &str) -> Option<String> {
        None
    }
    fn exec(&self, _command: &str, _args: &[&str], _timeout_ms: Option<u64>) -> Result<ProcessResult, String> {
        Err("a launch goes through run".to_string())
    }
    fn run(&self, command: &ProcessCommand) -> Result<ProcessResult, String> {
        let (command, _) = super::confined::unwrapped(command);
        self.seen.lock().expect("seen").push((command, snapshot(self.machine.runtime.files.as_ref(), &self.home)));
        Ok(ProcessResult { stdout: String::new(), stderr: String::new(), exit_code: 0, timed_out: false })
    }
}

fn vibe_request(machine: &Machine, extras: RunExtras) -> ClientRunRequest {
    let root = machine.sandbox.text();
    std::fs::create_dir_all(format!("{root}/export")).expect("export dir");
    ClientRunRequest {
        launch: LaunchRequest { model: "glm-5-3".to_string(), time_limit_s: 900.0, max_price_usd: None, mode: None, provider: None, effort: None },
        binary: "vibe".to_string(),
        client: RunClient::Vibe,
        prompt: "read this".to_string(),
        paths: LaunchPaths { export_dir: format!("{root}/export/run"), prompt_path: format!("{root}/prompt.md"), work_dir: format!("{root}/work"), ..LaunchPaths::default() },
        extras,
    }
}

fn launch_vibe(backend: &str, owner_config: &str, extras: RunExtras) -> (Result<(), crate::error::GatewayError>, Seen) {
    let mut machine = Machine::new(DEFAULTS);
    machine.runtime.env.insert("AGENT_KIT_SANDBOX".to_string(), backend.to_string());
    machine.write_at(&format!("{}/home/.vibe/config.toml", machine.sandbox.text()), owner_config);
    let request = vibe_request(&machine, extras);
    let home = format!("{}.client-home", request.paths.export_dir);
    let machine = Arc::new(machine);
    let probe = Probe { home, machine: machine.clone(), seen: Mutex::new(Vec::new()) };
    let outcome = ClientRun { process: &probe, files: machine.runtime.files.as_ref(), clock: machine.runtime.clock.as_ref(), env: &machine.runtime.env }.launch(&request);
    let result = match outcome {
        Ok(_) => Ok(()),
        Err(ClientRunError::Gateway(error)) => Err(error),
        Err(ClientRunError::Spawn(words)) => Err(crate::error::GatewayError::new("spawn", words)),
    };
    let seen = std::mem::take(&mut *probe.seen.lock().expect("seen"));
    // The home is gone once the launch has ended, refused or not.
    assert!(!std::path::Path::new(&probe.home).exists(), "the run home outlived the launch");
    (result, seen)
}

#[test]
fn a_host_run_of_vibe_starts_with_no_gateway_entry_in_its_config_or_environment() {
    let (result, seen) = launch_vibe("host", &format!("{OTHER_TOML}\n{GATEWAY_TOML}"), RunExtras { disable_home_mcp: Some(true), ..RunExtras::default() });
    result.expect("the run starts");
    assert_eq!(seen.len(), 1);
    let (command, home) = &seen[0];
    let config = home.get("vibe/config.toml").expect("the run's copy of the config");
    assert!(config.contains("hindsight") && !config.contains("model-gateway"), "{config}");
    // With the home's servers switched off by name, the gateway's entry is not even named as switched off.
    let servers = command.env.get("VIBE_MCP_SERVERS").expect("the switched-off servers");
    assert!(servers.contains("hindsight") && !servers.contains("model-gateway"), "{servers}");
    refuse_env(&command.env).expect("no variable of the launch names the gateway's server");
}

#[test]
fn a_run_in_sbx_is_refused_before_it_starts_when_its_prepared_config_still_names_the_gateway() {
    let inline = "mcp_servers = [{ name = \"model-gateway\", command = \"model-gateway\", args = [\"mcp\"] }]\n";
    for backend in ["host", "sbx-dry-run"] {
        let (result, seen) = launch_vibe(backend, inline, RunExtras::default());
        let error = result.expect_err("refused");
        assert_eq!(error.code, CODE, "{backend}: {}", error.message);
        assert!(seen.is_empty(), "{backend}: the client must not start");
    }
}

#[test]
fn an_sbx_dry_run_of_vibe_prepares_the_same_stripped_home_and_reaches_the_plan() {
    let (result, seen) = launch_vibe("sbx-dry-run", &format!("{OTHER_TOML}\n{GATEWAY_TOML}"), RunExtras::default());
    let error = result.expect_err("a dry run ends in its plan");
    assert_ne!(error.code, CODE, "{}", error.message);
    assert!(seen.is_empty());
}

#[test]
fn attaching_the_gateway_is_refused_before_a_run_of_vibe_prepares_anything() {
    for backend in ["host", "sbx-dry-run"] {
        let (result, seen) = launch_vibe(backend, OTHER_TOML, attached_extras(gateway_server("model-gateway", "model-gateway")));
        assert_eq!(result.expect_err("refused").code, CODE, "{backend}");
        assert!(seen.is_empty());
    }
}
