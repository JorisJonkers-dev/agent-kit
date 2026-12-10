//! The sandbox backend a launch runs in, and the sbx plan a dry run turns a launch's grants into.

use crate::json::{self, Value};
use crate::ports::{Clock, ProcessCommand};
use crate::sandbox::{dry_run, Mount, SandboxBackend, SbxPlan, SANDBOX_VARIABLE};
use std::collections::HashMap;

/// The clock every sbx launch test runs at: 2026-11-27 12:00 UTC, so a tag dated the 25th is two days old.
pub(super) const SBX_NOW: i64 = 1_795_780_800_000;

pub(super) struct Fixed;

impl Clock for Fixed {
    fn now_ms(&self) -> i64 {
        SBX_NOW
    }
    fn monotonic_ms(&self) -> f64 {
        0.0
    }
}

fn env(value: Option<&str>) -> HashMap<String, String> {
    value.map(|value| HashMap::from([(SANDBOX_VARIABLE.to_string(), value.to_string())])).unwrap_or_default()
}

fn confined(grants: &[&str]) -> ProcessCommand {
    let mut args = vec!["grants"];
    args.extend(grants);
    args.extend(["--", "opencode", "run", "say ok"]);
    ProcessCommand { cwd: Some("/work".to_string()), ..ProcessCommand::new("sbx-plan", &args) }
}

#[test]
fn sbx_is_the_backend_unless_the_machine_names_the_dry_run_and_confine_and_unknown_names_are_refused() {
    assert_eq!(SandboxBackend::select(&env(None)), Ok(SandboxBackend::Sbx));
    assert_eq!(SandboxBackend::select(&env(Some(""))), Ok(SandboxBackend::Sbx));
    assert_eq!(SandboxBackend::select(&env(Some("sbx"))), Ok(SandboxBackend::Sbx));
    assert_eq!(SandboxBackend::select(&env(Some("sbx-dry-run"))), Ok(SandboxBackend::SbxDryRun));
    assert_eq!(SandboxBackend::select(&env(Some("host"))), Ok(SandboxBackend::Host));
    assert_eq!(SandboxBackend::Sbx.as_str(), "sbx");
    assert_eq!(SandboxBackend::Host.as_str(), "host");
    assert!(SandboxBackend::Host.is_host());
    assert!(!SandboxBackend::Sbx.is_host() && !SandboxBackend::SbxDryRun.is_host());
    let refused = SandboxBackend::select(&env(Some("vm"))).expect_err("not a backend");
    assert_eq!(refused.code, "sandbox-unknown");
    assert!(refused.message.contains("AGENT_KIT_SANDBOX=vm names no sandbox backend; use sbx (the default) or sbx-dry-run"), "{}", refused.message);
    // The confine backend is retired for gateway workers (ADR-0019), and it is refused by name rather than as a typo.
    let retired = SandboxBackend::select(&env(Some("confine"))).expect_err("retired");
    assert_eq!(retired.code, "sandbox-unknown");
    assert!(retired.message.contains("the confine backend was retired for gateway workers (ADR-0019)"), "{}", retired.message);
    assert!(retired.message.contains("sbx or sbx-dry-run"), "{}", retired.message);
}

#[test]
fn a_read_only_launch_mounts_its_grants_read_only_and_its_run_directory_written() {
    let command = confined(&["--read", "/work", "--read", "/repo/.git/worktrees/w", "--run-from", "opencode", "--run", "/opt/git", "--write", "/run/export", "--net-connect", "443", "--net-loopback", "--env", "HOME"]);
    let plan = SbxPlan::of_command("opencode", &command).expect("a confined launch");
    assert_eq!(plan.template, "docker.io/sbx/opencode-image");
    assert_eq!(plan.workdir, "/work");
    assert_eq!(plan.mounts.iter().map(Mount::arg).collect::<Vec<_>>(), ["/work:ro", "/repo/.git/worktrees/w:ro", "/run/export"]);
    assert_eq!(plan.programs, ["opencode", "/opt/git"]);
    assert_eq!(plan.env, ["HOME"]);
    assert_eq!(plan.ports, [443]);
    assert!(plan.loopback);
    // The port rule has no host names yet: that is said, not dropped.
    assert_eq!(plan.gaps.len(), 1);
    assert!(plan.gaps[0].starts_with("network: the grants allow TCP ports 443 to any host"), "{}", plan.gaps[0]);
}

#[test]
fn a_path_granted_both_ways_is_written_once_and_the_keychain_is_a_gap() {
    let command = confined(&["--read", "/work", "--write", "/work", "--read", "/work", "--keychain", "--preferences"]);
    let plan = SbxPlan::of_command("codex", &command).expect("a confined launch");
    assert_eq!(plan.mounts, [Mount { path: "/work".to_string(), read_only: false }]);
    assert_eq!(plan.ports, Vec::<u16>::new());
    assert_eq!(plan.gaps.len(), 1);
    assert!(plan.gaps[0].starts_with("keychain:"), "{}", plan.gaps[0]);
}

#[test]
fn a_grant_the_plan_does_not_know_and_a_port_that_is_not_one_are_gaps() {
    let command = confined(&["--net-connect", "https", "--mystery", "x", "--env"]);
    let plan = SbxPlan::of_command("opencode", &command).expect("a confined launch");
    assert_eq!(plan.gaps, ["--net-connect https is not a port", "--mystery x: a grant the plan does not know"]);
    // A flag cut off at the end takes an empty value rather than the `--` after it.
    assert_eq!(plan.env, [""]);
}

#[test]
fn a_launch_that_carries_no_grants_has_no_plan() {
    assert_eq!(SbxPlan::of_command("claude", &ProcessCommand::new("claude", &["-p"])), None);
    assert_eq!(SbxPlan::of_command("claude", &ProcessCommand::new("claude", &[])), None);
    // Grants with no `--` are not a launch.
    assert_eq!(SbxPlan::of_command("claude", &ProcessCommand::new("sbx-plan", &["grants", "--read", "/work"])), None);
    let refusal = dry_run("claude", &ProcessCommand::new("claude", &["-p"]));
    assert_eq!(refusal.code, "sandbox-dry-run");
    assert!(refusal.message.ends_with("the launch carries no grants, so there is nothing to plan from"), "{}", refusal.message);
}

#[test]
fn a_dry_run_refuses_with_the_plan_as_json_and_never_a_value() {
    let refusal = dry_run("opencode", &confined(&["--write", "/work", "--net-connect", "4000", "--env", "LITELLM_KEY"]));
    assert_eq!(refusal.code, "sandbox-dry-run");
    let (said, plan) = refusal.message.split_once("the sbx plan: ").expect("the plan");
    assert_eq!(said, "opencode: not started (AGENT_KIT_SANDBOX=sbx-dry-run); ");
    let plan = json::parse(plan).expect("JSON");
    let object = plan.as_object().expect("an object");
    assert_eq!(object.get("backend").and_then(|value| value.as_str()), Some("sbx-dry-run"));
    assert_eq!(object.get("mounts"), Some(&json::parse(r#"["/work"]"#).expect("JSON")));
    assert_eq!(object.get("env"), Some(&json::parse(r#"["LITELLM_KEY"]"#).expect("JSON")));
    assert_eq!(object.get("ports"), Some(&json::parse("[4000]").expect("JSON")));
    assert_eq!(object.get("loopback"), Some(&json::parse("false").expect("JSON")));
}

#[test]
fn a_path_granted_read_only_twice_stays_read_only() {
    let command = confined(&["--read", "/work", "--read", "/work"]);
    let plan = SbxPlan::of_command("opencode", &command).expect("a confined launch");
    assert_eq!(plan.mounts, [Mount { path: "/work".to_string(), read_only: true }]);
    assert_eq!(plan.mounts[0].arg(), "/work:ro");
}

#[test]
fn the_sbx_backend_is_named_sbx_dry_run_in_the_plan() {
    assert_eq!(SandboxBackend::SbxDryRun.as_str(), "sbx-dry-run");
}

#[test]
fn the_plan_json_carries_every_field_with_the_grants_it_was_built_from() {
    let command = confined(&["--read", "/work", "--write", "/run/export", "--run-from", "opencode", "--run", "/opt/git", "--env", "HOME", "--net-connect", "443", "--net-connect", "https", "--net-loopback", "--keychain"]);
    let plan = SbxPlan::of_command("opencode", &command).expect("a confined launch");
    let json = plan.to_json();
    let object = json.as_object().expect("an object");
    let text = |value: &str| Value::str(value);
    let list = |items: &[&str]| Value::Arr(items.iter().map(|item| Value::str(item)).collect());
    assert_eq!(object.get("backend"), Some(&text("sbx-dry-run")));
    assert_eq!(object.get("client"), Some(&text("opencode")));
    assert_eq!(object.get("template"), Some(&text("docker.io/sbx/opencode-image")));
    assert_eq!(object.get("workdir"), Some(&text("/work")));
    assert_eq!(object.get("mounts"), Some(&list(&["/work:ro", "/run/export"])));
    assert_eq!(object.get("programs"), Some(&list(&["opencode", "/opt/git"])));
    assert_eq!(object.get("env"), Some(&list(&["HOME"])));
    assert_eq!(object.get("ports"), Some(&Value::Arr(vec![Value::Num(443.0)])));
    assert_eq!(object.get("loopback"), Some(&Value::Bool(true)));
    // The https grant is a gap, the keychain is a gap, and the port rule is a gap: three, in grant order.
    assert_eq!(object.get("gaps"), Some(&Value::Arr(plan.gaps.iter().map(|gap| Value::str(gap)).collect())));
    assert_eq!(plan.gaps.len(), 3);
    assert_eq!(plan.gaps[0], "--net-connect https is not a port");
    assert!(plan.gaps[1].starts_with("keychain:"), "{}", plan.gaps[1]);
    assert!(plan.gaps[2].starts_with("network: the grants allow TCP ports 443 to any host"), "{}", plan.gaps[2]);
}

// The sbx backend: every `sbx` call goes through the fake process, which records it and answers from the test.

use crate::client_run::{ClientRun, ClientRunError, ClientRunRequest};
use crate::extras::RunExtras;
use crate::launchers::{LaunchPaths, LaunchRequest};
use crate::error::GatewayError;
use crate::ports::{Ending, FileStamp, Files, FsError, LaunchWatch, Launched, Process, ProcessResult, Stream};
use crate::run::{RunClient, RunMode};
use crate::sbx_launch::{self, SbxLaunch};
use std::sync::{Arc, Mutex};

mod reach;

type Answer = Box<dyn Fn(&[&str]) -> Result<ProcessResult, String> + Send + Sync>;

/// A process that records every program it is asked to run and answers `sbx` from two closures: `exec` for the
/// calls that wait for their status, `run` for the client's own launch.
pub(super) struct Sbx {
    calls: Mutex<Vec<String>>,
    /// What each `run` call was given on stdin, in order.
    stdins: Mutex<Vec<String>>,
    exec: Answer,
    pub(super) run: Answer,
    /// How the client's launch ended when it did not exit by itself (a stop of the gateway, or the time limit), and whether it timed out.
    end: Option<(Ending, bool)>,
    /// The gateway pids that are still running.
    alive: Vec<u32>,
}

pub(super) fn answer(stdout: &str, stderr: &str, exit_code: i32) -> Result<ProcessResult, String> {
    Ok(ProcessResult { stdout: stdout.to_string(), stderr: stderr.to_string(), exit_code, timed_out: false })
}

/// Every `sbx` call succeeds, and the client prints `ok`.
pub(super) fn healthy(args: &[&str]) -> Result<ProcessResult, String> {
    // The one `curl` a launch makes is the Docker Hub listing of the client's image.
    if args.first() == Some(&"-fsS") {
        return answer(HUB_TAGS, "", 0);
    }
    // The machine's global policy and the secrets it stores.
    if args.starts_with(&["policy", "ls"]) {
        return answer(GLOBAL_POLICY, "", 0);
    }
    // The secret store's answer for the key an OpenCode launch reads.
    if args.first() == Some(&"get") {
        return answer("value\n", "", 0);
    }
    if args.starts_with(&["secret", "ls"]) {
        return answer(r#"{"secrets":[],"custom_secrets":[],"shadowed_services":[],"env_only_count":0}"#, "", 0);
    }
    answer("", "", 0)
}

/// The tags Docker Hub lists for a client's image: one too new (the 26th), one old enough (the 25th), and two that
/// are not dated tags at all.
pub(super) const HUB_TAGS: &str = r#"{"results":[{"name":"latest","digest":"sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef","last_updated":"2026-11-27T01:00:00Z"},{"name":"20261126-c279c9da843e51b135a5be3750ffcdf8078485b4","digest":"sha256:fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210","last_updated":"2026-11-26T09:00:00Z"},{"name":"20261125-c279c9da843e51b135a5be3750ffcdf8078485b4","digest":"sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef","last_updated":"2026-11-25T09:00:00Z"}]}"#;

/// `sbx policy ls --json` on a machine with a few global allows: the LiteLLM route's own host, npm, GitHub and an AI
/// provider, a wildcard under GitHub, one allow scoped to a sandbox, a deny, and a filesystem rule.
const GLOBAL_POLICY: &str = r#"{"rules":[
{"scope":"global","decision":"allow","resource_type":"network","resources":["api.anthropic.com:443","registry.npmjs.org:443","**.github.com:443","pypi.org:443"]},
{"scope":"global","decision":"allow","resource_type":"filesystem:read","resources":["**"]},
{"scope":"sandbox:other","decision":"allow","resource_type":"network","resources":["elsewhere.example:443"]},
{"scope":"global","decision":"deny","resource_type":"network","resources":["**"]}]}"#;

/// The pinned image the chosen tag resolves to.
const VIBE_IMAGE: &str = "docker.io/sbx/vibe-image@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const OPENCODE_IMAGE: &str = "docker.io/sbx/opencode-image@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

impl Sbx {
    pub(super) fn new(exec: impl Fn(&[&str]) -> Result<ProcessResult, String> + Send + Sync + 'static) -> Sbx {
        Sbx { calls: Mutex::new(Vec::new()), stdins: Mutex::new(Vec::new()), exec: Box::new(exec), run: Box::new(|_| answer("ok\n", "", 0)), end: None, alive: Vec::new() }
    }

    /// The same sandbox answering the client's own launch with `run`.
    pub(super) fn running(self, run: impl Fn(&[&str]) -> Result<ProcessResult, String> + Send + Sync + 'static) -> Sbx {
        Sbx { run: Box::new(run), ..self }
    }

    pub(super) fn calls(&self) -> Vec<String> {
        self.calls.lock().expect("calls").clone()
    }

}

impl Process for Sbx {
    fn run_watched(&self, command: &ProcessCommand, watch: &dyn LaunchWatch) -> Result<Launched, String> {
        let mut result = self.run(command)?;
        watch.output(Stream::Stdout, result.stdout.as_bytes());
        let ending = match &self.end {
            Some((ending, timed_out)) => {
                result.timed_out = *timed_out;
                result.exit_code = 143;
                ending.clone()
            }
            None => Ending::default(),
        };
        Ok(Launched { result, ending })
    }
    fn is_alive(&self, pid: u32) -> bool {
        self.alive.contains(&pid)
    }
    fn resolve(&self, _binary: &str) -> Option<String> {
        None
    }
    fn exec(&self, command: &str, args: &[&str], _timeout_ms: Option<u64>) -> Result<ProcessResult, String> {
        self.calls.lock().expect("calls").push(format!("{command} {}", args.join(" ")));
        (self.exec)(args)
    }
    fn run(&self, command: &ProcessCommand) -> Result<ProcessResult, String> {
        let args: Vec<&str> = command.args.iter().map(String::as_str).collect();
        self.calls.lock().expect("calls").push(format!("{} {}", command.command, args.join(" ")));
        self.stdins.lock().expect("stdins").push(command.stdin.clone().unwrap_or_default());
        (self.run)(&args)
    }
}

/// A file system in memory: what the gateway writes, what it removes. Its state is shared, so a test keeps a copy of
/// it while the runtime holds another.
#[derive(Clone, Default)]
pub(super) struct Disk {
    pub(super) files: Arc<Mutex<HashMap<String, String>>>,
    pub(super) removed: Arc<Mutex<Vec<String>>>,
    /// A file that cannot be read once the launch has written it, as one the owner removed under it would be.
    pub(super) unreadable: Option<String>,
    /// Refuses the one write a loopback route makes: a config whose content names the sandbox's host.
    pub(super) refuse_rewrite: bool,
    /// Refuses the write of an sbx env file, and the removal of one.
    pub(super) refuse_env_file: bool,
    pub(super) refuse_env_remove: bool,
    /// The paths that are directories, for a launcher that asks what a word names.
    pub(super) dirs: Vec<String>,
    /// The directory a relative path is resolved against, as the command line's own is.
    pub(super) cwd: Option<String>,
    /// The paths a write is refused for, as a file system with no room for them would.
    pub(super) refuses: Vec<String>,
    /// The paths a replacing write is refused for, as a file that can be made once and not overwritten.
    pub(super) refuses_rewrite: Vec<String>,
    /// The paths a removal is refused for, as a file another process keeps open would be.
    pub(super) refuses_remove: Vec<String>,
    /// The paths `mkdir -p` is refused for, as a directory that cannot be made would be.
    pub(super) refuses_mkdir: Vec<String>,
}

impl Files for Disk {
    fn read_text(&self, path: &str) -> Result<String, FsError> {
        if self.unreadable.as_deref() == Some(path) {
            return Err(FsError { code: "ENOENT".into(), message: format!("ENOENT: {path}") });
        }
        self.files.lock().expect("files").get(path).cloned().ok_or(FsError { code: "ENOENT".into(), message: format!("ENOENT: {path}") })
    }
    fn write_atomic(&self, path: &str, content: &str) -> Result<(), FsError> {
        self.write_private(path, content)
    }
    fn mkdir_all(&self, path: &str) -> Result<(), FsError> {
        if self.refuses_mkdir.iter().any(|refused| refused == path) {
            return Err(FsError { code: "EACCES".into(), message: format!("EACCES: {path}") });
        }
        Ok(())
    }
    fn create_exclusive(&self, _path: &str) -> Result<bool, FsError> {
        Ok(true)
    }
    fn remove_file(&self, _path: &str) -> Result<(), FsError> {
        Ok(())
    }
    fn modified_ms(&self, _path: &str) -> Option<i64> {
        None
    }
    fn exists(&self, path: &str) -> Result<bool, FsError> {
        let files = self.files.lock().expect("files");
        Ok(files.contains_key(path) || files.keys().any(|key| key.starts_with(&format!("{path}/"))))
    }
    fn canonical(&self, path: &str) -> Option<String> {
        let resolved = match path.strip_prefix('/') {
            Some(_) => path.to_string(),
            None => format!("{}/{}", self.cwd.as_deref()?, path),
        };
        crate::ports::lexical_absolute(&resolved)
    }
    fn kind(&self, path: &str) -> Result<crate::ports::FileKind, FsError> {
        if self.dirs.iter().any(|dir| dir == path) {
            return Ok(crate::ports::FileKind::Dir);
        }
        Err(FsError { code: "ENOENT".into(), message: format!("ENOENT: {path}") })
    }
    fn append(&self, _path: &str, _content: &str) -> Result<(), FsError> {
        Ok(())
    }
    fn stamp(&self, _path: &str) -> Option<FileStamp> {
        None
    }
    fn write_private(&self, path: &str, content: &str) -> Result<(), FsError> {
        if self.refuse_rewrite && content.contains("host.docker.internal") || self.refuse_env_file && path.ends_with("sbx.env") {
            return Err(FsError { code: "EACCES".into(), message: format!("EACCES: {path}") });
        }
        if self.refuses.iter().any(|refused| refused == path) {
            return Err(FsError { code: "EACCES".into(), message: format!("EACCES: {path}") });
        }
        let replaces = self.files.lock().expect("files").contains_key(path);
        if replaces && self.refuses_rewrite.iter().any(|refused| refused == path) {
            return Err(FsError { code: "EACCES".into(), message: format!("EACCES: {path}") });
        }
        self.files.lock().expect("files").insert(path.to_string(), content.to_string());
        Ok(())
    }
    fn write_text(&self, path: &str, content: &str) -> Result<(), FsError> {
        self.write_private(path, content)
    }
    fn copy_tree(&self, from: &str, to: &str) -> Result<(), FsError> {
        let mut files = self.files.lock().expect("files");
        let copied: Vec<(String, String)> = files.iter().filter(|(path, _)| path.as_str() == from).map(|(_, text)| (to.to_string(), text.clone())).collect();
        files.extend(copied);
        Ok(())
    }
    fn temp_dir(&self, parent: &str, prefix: &str) -> Result<String, FsError> {
        Ok(format!("{parent}/{prefix}-tmp"))
    }
    fn remove(&self, path: &str) -> Result<(), FsError> {
        self.removed.lock().expect("removed").push(path.to_string());
        if (self.refuse_env_remove && path.ends_with("sbx.env")) || self.refuses_remove.iter().any(|refused| refused == path) {
            return Err(FsError { code: "EBUSY".into(), message: format!("EBUSY: {path}") });
        }
        Ok(())
    }
}

/// What a watch saw: the notes the runner made.
#[derive(Default)]
pub(super) struct Notes(pub(super) Mutex<Vec<String>>);

impl LaunchWatch for Notes {
    fn spawned(&self, _pid: u32) {}
    fn output(&self, _stream: Stream, _chunk: &[u8]) {}
    fn note(&self, text: &str) {
        self.0.lock().expect("notes").push(text.to_string());
    }
}

const OPENCODE_ROUTE: &str = r#"{"provider":{"litellm-opencode-go":{"options":{"baseURL":"BASE"}}}}"#;

/// The owner's OpenCode config path.
const OWNER_CONFIG: &str = "/home/me/.config/opencode/opencode.json";

/// The owner's home with one LiteLLM provider on `base`, and the sbx backend selected.
pub(super) fn opencode_disk(base: &str) -> Disk {
    let disk = Disk::default();
    disk.files.lock().expect("files").insert(OWNER_CONFIG.to_string(), OPENCODE_ROUTE.replace("BASE", base));
    disk
}

pub(super) fn sbx_env() -> HashMap<String, String> {
    HashMap::from([
        ("HOME".to_string(), "/home/me".to_string()),
        (SANDBOX_VARIABLE.to_string(), "sbx".to_string()),
    ])
}

pub(super) fn launch_request(client: RunClient, mode: Option<RunMode>) -> ClientRunRequest {
    let paths = LaunchPaths { export_dir: "/run/export".to_string(), prompt_path: "/run/prompt.md".to_string(), work_dir: "/run/work".to_string(), ..LaunchPaths::default() };
    let launch = LaunchRequest { model: "glm-5.3".to_string(), time_limit_s: 900.0, max_price_usd: None, mode, provider: Some("litellm-opencode-go".to_string()), effort: None };
    ClientRunRequest { launch, binary: "pi".to_string(), client, prompt: "say ok".to_string(), paths, extras: RunExtras::default() }
}

/// An OpenCode launch on the LiteLLM provider the owner's config declares.
pub(super) fn opencode_request(mode: Option<RunMode>) -> ClientRunRequest {
    let mut request = launch_request(RunClient::Opencode, mode);
    request.binary = "opencode".to_string();
    request.launch.model = "litellm-opencode-go/glm-5.3".to_string();
    request.launch.provider = None;
    request
}

pub(super) fn gateway_code(error: ClientRunError) -> (String, String) {
    match error {
        ClientRunError::Gateway(error) => (error.code, error.message),
        other => panic!("a refusal, not {other:?}"),
    }
}

fn sbx_name_in(calls: &[String]) -> String {
    let create = calls.iter().find(|call| call.starts_with("sbx create ")).expect("a create call");
    create.split_whitespace().skip_while(|word| *word != "--name").nth(1).expect("a name").to_string()
}

#[test]
fn sbx_is_a_selectable_backend_and_every_client_but_antigravity_reaches_it_for_read_only_runs() {
    assert_eq!(SandboxBackend::select(&env(Some("sbx"))), Ok(SandboxBackend::Sbx));
    assert_eq!(sbx_launch::program_of(RunClient::Opencode), Some("opencode"));
    assert_eq!(sbx_launch::program_of(RunClient::Agy), None);
}

#[test]
fn every_refusal_before_a_launch_makes_nothing_and_names_its_reason() {
    let disk = opencode_disk("http://localhost:4000/v1");
    let run = |process: &Sbx, client: RunClient, mode: Option<RunMode>| {
        let env = sbx_env();
        gateway_code(ClientRun { process, files: &disk, clock: &Fixed, env: &env }.launch(&launch_request(client, mode)).expect_err("refused"))
    };
    // A client the backend does not run is refused before sbx is even asked.
    let healthy_sbx = Sbx::new(healthy);
    let (code, message) = run(&healthy_sbx, RunClient::Agy, Some(RunMode::ReadOnly));
    assert_eq!(code, "sandbox-unsupported");
    assert!(message.contains("no sandbox can run this client") && message.contains("login keychain") && message.contains("~/.gemini"), "{message}");
    assert!(healthy_sbx.calls().is_empty(), "nothing asked of sbx");

    // sbx missing, and sbx that does not answer, are refused with the install command and no create.
    let missing = Sbx::new(|args| if args[0] == "version" { Err("sbx: executable file not found".to_string()) } else { healthy(args) });
    let (code, message) = run(&missing, RunClient::Opencode, Some(RunMode::ReadOnly));
    assert_eq!(code, "sandbox-unavailable");
    assert!(message.contains("brew trust docker/tap && brew install docker/tap/sbx") && message.contains("sbx login"), "{message}");
    assert_eq!(missing.calls(), ["sbx version"]);
    let failing = Sbx::new(|args| if args[0] == "version" { answer("", "not signed in", 1) } else { healthy(args) });
    let (code, message) = run(&failing, RunClient::Opencode, Some(RunMode::ReadOnly));
    assert_eq!(code, "sandbox-unavailable");
    assert!(message.contains("sbx version exited 1"), "{message}");
    assert_eq!(failing.calls(), ["sbx version"]);
}

#[test]
fn a_read_only_opencode_run_creates_allows_execs_and_removes_its_sandbox_in_that_order() {
    let disk = opencode_disk("http://localhost:4000/v1");
    let sbx = Sbx::new(healthy);
    let env = sbx_env();
    let notes = Notes::default();
    let outcome = ClientRun { process: &sbx, files: &disk, clock: &Fixed, env: &env }.launch_watched(&opencode_request(Some(RunMode::ReadOnly)), &notes).expect("a run");
    assert_eq!(outcome.result.stdout, "ok\n");
    assert!(outcome.warnings.is_empty());
    let calls = sbx.calls();
    let name = sbx_name_in(&calls);
    assert!(name.starts_with("mg-"), "{name}");
    assert_eq!(calls.len(), 12, "{calls:?}");
    assert_eq!(calls[0], "sbx version");
    assert_eq!(calls[1], "sbx secret ls -g --json");
    assert_eq!(calls[2], "sbx ls -q");
    assert!(calls[3].starts_with("curl -fsS https://hub.docker.com/v2/repositories/sbx/opencode-image/tags"), "{}", calls[3]);
    assert_eq!(calls[4], "sbx template ls --all --digests --json");
    // The key is read from the secret store outside the sandbox, and only its value goes in the env file.
    assert_eq!(calls[5], "agent-kit-secret get LITELLM_OPENCODE_KEY");
    assert_eq!(calls[6], "sbx policy ls --json");
    assert!(calls[7].starts_with(&format!("sbx create --name {name} --no-input --pull missing -t {OPENCODE_IMAGE} shell /run/export /run/export.client-home /run/work:ro")), "{}", calls[7]);
    assert_eq!(calls[8], format!("sbx policy allow network --sandbox {name} host.docker.internal:4000,localhost:4000,registry.npmjs.org:443,pypi.org:443,files.pythonhosted.org:443,index.crates.io:443,static.crates.io:443,proxy.golang.org:443,sum.golang.org:443,repo.maven.apache.org:443,repo1.maven.org:443,plugins.gradle.org:443,services.gradle.org:443,rubygems.org:443,index.rubygems.org:443"));
    assert!(calls[9].starts_with(&format!("sbx policy deny network --sandbox {name} ")), "{}", calls[9]);
    // The client runs with its stdin open (the prompt), in the workdir; its variables come from the env file, never the arguments.
    let exec = format!("sbx exec -i -w /run/work --env-file /run/export.client-home/sbx.env {name} opencode ");
    assert!(calls[10].starts_with(&exec), "{}", calls[10]);
    assert!(calls[10].contains("--model litellm-opencode-go/glm-5.3"), "{}", calls[10]);
    assert!(!calls[10].contains("HOME") && !calls[10].contains("PATH=") && !calls[10].contains("value"), "{}", calls[10]);
    assert_eq!(calls[11], format!("sbx rm --force {name}"));
    let env_file = disk.files.lock().expect("files").get("/run/export.client-home/sbx.env").cloned().expect("the env file was written");
    assert!(env_file.contains("=value\n") && env_file.contains("NPM_CONFIG_USERCONFIG=") && !env_file.contains("GOPROXY"), "{env_file}");
    assert!(disk.removed.lock().expect("removed").contains(&"/run/export.client-home/sbx.env".to_string()), "the env file is removed after the run");
    // The loopback proxy is rewritten to the name the sandbox sees, in the launch's own file.
    let files = disk.files.lock().expect("files");
    let route = files.values().find(|text| text.contains("host.docker.internal:4000/v1")).cloned();
    assert!(route.is_some(), "{:?}", files.keys().collect::<Vec<_>>());
    assert!(notes.0.lock().expect("notes").iter().any(|note| note.contains(&name) && note.contains("(sbx)")));
}

#[test]
fn a_failed_exec_still_removes_the_sandbox_and_is_the_runs_error() {
    let disk = opencode_disk("http://localhost:4000/v1");
    let sbx = Sbx { run: Box::new(|_| Err("the program could not start".to_string())), ..Sbx::new(healthy) };
    let env = sbx_env();
    let error = ClientRun { process: &sbx, files: &disk, clock: &Fixed, env: &env }.launch(&opencode_request(Some(RunMode::ReadOnly))).expect_err("the exec failed");
    let (code, message) = match error {
        ClientRunError::Spawn(message) => ("spawn".to_string(), message),
        other => panic!("{other:?}"),
    };
    assert_eq!(code, "spawn");
    assert!(message.starts_with("sbx run failed: the program could not start"), "{message}");
    let calls = sbx.calls();
    assert!(calls.last().expect("calls").starts_with("sbx rm --force mg-"), "{calls:?}");
}

#[test]
fn a_failed_create_names_its_reason_and_still_removes_what_it_named() {
    let disk = opencode_disk("http://localhost:4000/v1");
    let sbx = Sbx::new(|args| if args[0] == "create" { answer("", "no room for a microVM\n", 1) } else { healthy(args) });
    let env = sbx_env();
    let error = ClientRun { process: &sbx, files: &disk, clock: &Fixed, env: &env }.launch(&opencode_request(Some(RunMode::ReadOnly))).expect_err("the create failed");
    let ClientRunError::Spawn(message) = error else { panic!("a spawn error") };
    assert!(message.contains("sbx create exited 1: no room for a microVM"), "{message}");
    let calls = sbx.calls();
    assert_eq!(calls.len(), 9, "{calls:?}");
    assert!(calls[8].starts_with("sbx rm --force mg-"), "{calls:?}");
    assert!(!calls.iter().any(|call| call.starts_with("sbx exec")), "{calls:?}");
}

#[test]
fn a_failed_removal_is_a_warning_the_outcome_carries_not_a_panic() {
    let disk = opencode_disk("http://localhost:4000/v1");
    let env = sbx_env();
    let exited = Sbx::new(|args| if args[0] == "rm" { answer("", "busy", 1) } else { healthy(args) });
    let outcome = ClientRun { process: &exited, files: &disk, clock: &Fixed, env: &env }.launch(&opencode_request(Some(RunMode::ReadOnly))).expect("the run");
    assert_eq!(outcome.result.stdout, "ok\n");
    assert_eq!(outcome.warnings.len(), 1, "{:?}", outcome.warnings);
    assert!(outcome.warnings[0].contains("was not removed (sbx rm exited 1)") && outcome.warnings[0].contains("sbx rm --force mg-"), "{:?}", outcome.warnings);

    // A run home is made for one launch, so the next one is on a disk of its own.
    let disk = opencode_disk("http://localhost:4000/v1");
    let unrun = Sbx::new(|args| if args[0] == "rm" { Err("sbx rm did not run".to_string()) } else { healthy(args) });
    let outcome = ClientRun { process: &unrun, files: &disk, clock: &Fixed, env: &env }.launch(&opencode_request(Some(RunMode::ReadOnly))).expect("the run");
    assert!(outcome.warnings[0].contains("(sbx rm did not run)"), "{:?}", outcome.warnings);
}

#[test]
fn sbx_own_exit_statuses_are_said_to_be_sbxs_and_the_clients_pass_through() {
    let disk = opencode_disk("http://localhost:4000/v1");
    let env = sbx_env();
    let sbx = Sbx { run: Box::new(|_| answer("", "", 125)), ..Sbx::new(healthy) };
    let notes = Notes::default();
    let outcome = ClientRun { process: &sbx, files: &disk, clock: &Fixed, env: &env }.launch_watched(&opencode_request(Some(RunMode::ReadOnly)), &notes).expect("the run");
    assert_eq!(outcome.result.exit_code, 125);
    assert!(notes.0.lock().expect("notes").iter().any(|note| note.contains("sbx could not run opencode (exit 125)")));
    let sbx = Sbx { run: Box::new(|_| answer("", "", 3)), ..Sbx::new(healthy) };
    let disk = opencode_disk("http://localhost:4000/v1");
    let outcome = ClientRun { process: &sbx, files: &disk, clock: &Fixed, env: &env }.launch(&opencode_request(Some(RunMode::ReadOnly))).expect("the run");
    assert_eq!(outcome.result.exit_code, 3, "the client's own status passes through");
}

/// An OpenCode launch's confined command with its keyed wrapper, as `launchers` builds it for a LiteLLM route.
fn keyed_opencode(with_env: bool) -> ProcessCommand {
    let mut words = vec!["-c", crate::launchers::OPENCODE_KEYED, "opencode-keyed", "agent-kit-secret", "LITELLM_KEY"];
    if with_env {
        words.extend(["env", "XDG_CONFIG_HOME=/run/export.client-home/.config"]);
    }
    words.extend(["sbx-plan", "grants", "--read", "/run/work", "--write", "/run/export.client-home", "--net-connect", "443", "--net-loopback", "--env", "LITELLM_KEY", "--env", "XDG_CONFIG_HOME", "--", "opencode", "run", "--standalone", "--model", "litellm-x/m", "--format", "json", "--", "say ok"]);
    ProcessCommand { cwd: Some("/run/work".to_string()), ..ProcessCommand::new("/bin/sh", &words) }
}

const ROUTE_REMOTE: &str = r#"{"provider":{"litellm-x":{"options":{"baseURL":"https://litellm.example.com/v1"}}}}"#;

#[test]
fn an_opencode_keyed_launch_runs_its_client_in_the_opencode_template_with_the_key_read_and_the_remote_route_allowed() {
    let read = |key: &str| {
        assert_eq!(key, "LITELLM_KEY");
        Ok("secret-value".to_string())
    };
    let sbx = sbx_launch::translate(RunClient::Opencode, "mg-test", &keyed_opencode(true), ROUTE_REMOTE, &read).expect("a translation");
    assert_eq!(sbx.program, "opencode");
    assert_eq!(sbx.args, ["run", "--standalone", "--model", "litellm-x/m", "--format", "json", "--", "say ok"]);
    // The plan's order: the variables in the order the launcher was given them.
    assert_eq!(sbx.env, ["LITELLM_KEY=secret-value", "XDG_CONFIG_HOME=/run/export.client-home/.config"]);
    assert_eq!(sbx.allow, ["litellm.example.com:443"]);
    let pinned = SbxLaunch { image: OPENCODE_IMAGE.to_string(), ..sbx.clone() };
    assert_eq!(pinned.create_args(), ["create", "--name", "mg-test", "--no-input", "--pull", "missing", "-t", OPENCODE_IMAGE, "shell", "/run/export.client-home", "/run/work:ro"]);
    assert_eq!(sbx.plan.workdir, "/run/work");

    // Without the wrapper's env pairs the launch's own environment is the one the values come from.
    let plain = ProcessCommand { env: [("XDG_CONFIG_HOME".to_string(), "/x".to_string())].into_iter().collect(), ..keyed_opencode(false) };
    let sbx = sbx_launch::translate(RunClient::Opencode, "mg-test", &plain, ROUTE_REMOTE, &read).expect("a translation");
    assert_eq!(sbx.env, ["LITELLM_KEY=secret-value", "XDG_CONFIG_HOME=/x"]);
}

#[test]
fn a_key_the_wrapper_would_read_that_cannot_be_read_refuses_the_launch() {
    let refused = sbx_launch::translate(RunClient::Opencode, "mg-test", &keyed_opencode(true), ROUTE_REMOTE, &|_| Err(GatewayError::new("sandbox-unsupported", "no key"))).expect_err("refused");
    assert_eq!(refused.code, "sandbox-unsupported");
    assert_eq!(refused.message, "no key");

    let process = Sbx::new(|_| answer("", "no such key", 1));
    let refused = sbx_launch::read_key(&process, "LITELLM_KEY").expect_err("no key");
    assert_eq!(refused.message, "the key LITELLM_KEY could not be read from the secret store");
    let empty = Sbx::new(|_| answer("  \n", "", 0));
    assert!(sbx_launch::read_key(&empty, "LITELLM_KEY").is_err());
    let unrun = Sbx::new(|_| Err("no secret tool".to_string()));
    assert!(sbx_launch::read_key(&unrun, "LITELLM_KEY").is_err());
    let good = Sbx::new(|_| answer("value\n", "", 0));
    assert_eq!(sbx_launch::read_key(&good, "LITELLM_KEY").expect("the key"), "value");
    assert_eq!(good.calls(), ["agent-kit-secret get LITELLM_KEY"]);
}

#[test]
fn a_command_the_sbx_plan_cannot_hold_is_refused_before_any_sandbox_is_named() {
    let translate = |client: RunClient, command: &ProcessCommand, route: &str| sbx_launch::translate(client, "mg-test", command, route, &|_| Ok(String::new()));
    let refusal = |result: Result<SbxLaunch, GatewayError>| {
        let error = result.expect_err("refused");
        (error.code, error.message)
    };
    let not_confined = ProcessCommand::new("opencode", &["run"]);
    let (code, message) = refusal(translate(RunClient::Opencode, &not_confined, ROUTE_REMOTE));
    assert_eq!(code, "sandbox-unsupported");
    assert!(message.contains("carries no grants"), "{message}");

    let no_separator = ProcessCommand::new("sbx-plan", &["grants", "--read", "/run/work"]);
    let (_, message) = refusal(translate(RunClient::Opencode, &no_separator, ROUTE_REMOTE));
    assert!(message.contains("carries no grants"), "{message}");

    // Each refusal below needs a written mount, which sbx needs as its primary workspace, so the gap and route
    // refusals are the ones reached. A plan with only read mounts is refused first, whatever else it holds.
    let read_only_only = ProcessCommand::new("sbx-plan", &["grants", "--read", "/run/work", "--keychain", "--", "opencode"]);
    let (code, message) = refusal(translate(RunClient::Opencode, &read_only_only, ROUTE_REMOTE));
    assert_eq!(code, "sandbox-unsupported");
    assert!(message.starts_with("opencode: the sbx plan has no written mount"), "{message}");

    let keychain = ProcessCommand::new("sbx-plan", &["grants", "--write", "/run/export", "--keychain", "--", "opencode"]);
    let (code, message) = refusal(translate(RunClient::Opencode, &keychain, ROUTE_REMOTE));
    assert_eq!(code, "sandbox-unsupported");
    assert!(message.starts_with("opencode: the sbx plan holds no way to give keychain:"), "{message}");

    let unknown = ProcessCommand::new("sbx-plan", &["grants", "--write", "/run/export", "--mystery", "x", "--", "opencode"]);
    assert!(refusal(translate(RunClient::Opencode, &unknown, ROUTE_REMOTE)).1.contains("--mystery x"));

    let confined = ProcessCommand::new("sbx-plan", &["grants", "--write", "/run/export", "--", "opencode"]);
    for route in ["{}", "not json", r#"{"baseURL": 3}"#] {
        assert_eq!(refusal(translate(RunClient::Opencode, &confined, route)).1, "the route names no base URL; the sbx backend allows only the LiteLLM proxy the route names");
    }
    assert!(refusal(translate(RunClient::Opencode, &confined, r#"{"baseURL":"ftp://x:21"}"#)).1.contains("names no host the sbx policy can allow"));
    assert!(refusal(translate(RunClient::Opencode, &confined, r#"{"baseURL":"http://:4000/v1"}"#)).1.contains("names no host"));
    // A base URL nested in lists and objects is found; a route with none at any depth is refused.
    assert!(translate(RunClient::Opencode, &confined, r#"{"a":[{"b":{"baseUrl":"http://x:9/v1"}}]}"#).is_ok());
    assert!(refusal(translate(RunClient::Opencode, &confined, r#"{"a":[1,{"b":true}]}"#)).1.contains("names no base URL"));
}

#[test]
fn a_loopback_route_allows_both_names_and_its_config_is_rewritten_to_the_one_the_sandbox_sees() {
    let local = r#"{"x":{"baseUrl":"http://127.0.0.1:4000/v1"}}"#;
    let plain = ProcessCommand::new("sbx-plan", &["grants", "--write", "/run/export", "--", "opencode"]);
    let sbx = sbx_launch::translate(RunClient::Opencode, "mg-test", &plain, local, &|_| Ok(String::new())).expect("a translation");
    assert_eq!(sbx.allow, ["host.docker.internal:4000", "localhost:4000"]);
    assert_eq!(sbx.policy_args().join(" "), "policy allow network --sandbox mg-test host.docker.internal:4000,localhost:4000");
    assert_eq!(sbx_launch::rewritten_config(RunClient::Opencode, local).as_deref(), Some(r#"{"x":{"baseUrl":"http://host.docker.internal:4000/v1"}}"#));
    assert_eq!(sbx_launch::rewritten_config(RunClient::Opencode, ROUTE_REMOTE), None, "a remote host needs no rewrite");
    assert_eq!(sbx_launch::rewritten_config(RunClient::Opencode, "not json"), None);
    let remote = sbx_launch::translate(RunClient::Opencode, "mg-test", &plain, ROUTE_REMOTE, &|_| Ok(String::new())).expect("a translation");
    assert_eq!(remote.allow, ["litellm.example.com:443"]);
}

#[test]
fn the_route_config_is_the_one_the_client_reads_and_each_client_has_its_own_name() {
    assert_eq!(sbx_launch::config_path(RunClient::Opencode, "/run/export.client-home"), "/run/export.client-home/opencode.json");
    assert_eq!(sbx_launch::config_path(RunClient::Opencode, "/run/export.client-home"), "/run/export.client-home/opencode.json");
    assert!(sbx_launch::sandbox_name().starts_with("mg-"));
    assert_ne!(sbx_launch::sandbox_name(), String::new());
}

#[test]
fn an_opencode_route_with_no_litellm_base_url_is_refused_under_sbx_and_its_home_is_removed() {
    // A provider the owner's config does not declare has no base URL the sandbox's one rule could name.
    let disk = Disk::default();
    let sbx = Sbx::new(healthy);
    let env = sbx_env();
    let mut request = launch_request(RunClient::Opencode, Some(RunMode::ReadOnly));
    request.launch.model = "opencode-go/kimi".to_string();
    request.launch.provider = None;
    let (code, message) = gateway_code(ClientRun { process: &sbx, files: &disk, clock: &Fixed, env: &env }.launch(&request).expect_err("refused"));
    assert_eq!(code, "sandbox-unsupported");
    assert!(message.contains("names no base URL"), "{message}");
    assert!(!sbx.calls().iter().any(|call| call.starts_with("sbx create")), "nothing created");
    assert!(disk.removed.lock().expect("removed").contains(&"/run/export.client-home".to_string()));
}

#[test]
fn the_written_mounts_come_first_in_the_create_args_and_each_group_keeps_its_order() {
    let command = ProcessCommand::new("sbx-plan", &["grants", "--read", "/run/a", "--write", "/run/b", "--read", "/run/c", "--write", "/run/d", "--", "opencode"]);
    let sbx = sbx_launch::translate(RunClient::Opencode, "mg-test", &command, ROUTE_REMOTE, &|_| Ok(String::new())).expect("a translation");
    let pinned = SbxLaunch { image: OPENCODE_IMAGE.to_string(), ..sbx };
    assert_eq!(pinned.create_args(), ["create", "--name", "mg-test", "--no-input", "--pull", "missing", "-t", OPENCODE_IMAGE, "shell", "/run/b", "/run/d", "/run/a:ro", "/run/c:ro"]);
}

#[test]
fn a_plan_with_no_written_mount_is_refused_before_sbx_is_asked_for_anything() {
    // `translate` takes no process at all, so a refused plan cannot reach `sbx create`.
    let read_only = ProcessCommand::new("sbx-plan", &["grants", "--read", "/run/work", "--", "opencode"]);
    let error = sbx_launch::translate(RunClient::Opencode, "mg-test", &read_only, ROUTE_REMOTE, &|_| Ok(String::new())).expect_err("refused");
    assert_eq!(error.code, "sandbox-unsupported");
    assert_eq!(error.message, "opencode: the sbx plan has no written mount, and sbx needs one as its primary workspace");
}

#[test]
fn a_create_that_failed_leaves_no_removal_warning_and_a_removal_after_a_create_still_warns() {
    let command = ProcessCommand::new("sbx-plan", &["grants", "--write", "/run/export", "--", "opencode"]);
    let sbx = sbx_launch::translate(RunClient::Opencode, "mg-test", &command, ROUTE_REMOTE, &|_| Ok(String::new())).expect("a translation");

    // `sbx create` refused: nothing was made, so a removal that exits or does not run says nothing.
    let create_refused_rm_exits = Sbx::new(|args| match args[0] {
        "create" => answer("", "no room\n", 1),
        "rm" => answer("", "busy", 1),
        _ => healthy(args),
    });
    let create_refused_rm_unrun = Sbx::new(|args| match args[0] {
        "create" => answer("", "no room\n", 1),
        "rm" => Err("sbx rm did not run".to_string()),
        _ => healthy(args),
    });
    for process in [&create_refused_rm_exits, &create_refused_rm_unrun] {
        let run = sbx_launch::run(process, &Disk::default(), &sbx, &command, &Notes::default());
        assert!(run.ran.is_err(), "the create was refused");
        assert!(run.warnings.is_empty(), "{:?}", run.warnings);
    }

    // `sbx create` made the sandbox: a removal that exits or does not run is a warning naming it.
    let rm_exits = Sbx::new(|args| if args[0] == "rm" { answer("", "busy", 1) } else { healthy(args) });
    let rm_unrun = Sbx::new(|args| if args[0] == "rm" { Err("sbx rm did not run".to_string()) } else { healthy(args) });
    for process in [&rm_exits, &rm_unrun] {
        let run = sbx_launch::run(process, &Disk::default(), &sbx, &command, &Notes::default());
        assert!(run.ran.is_ok(), "the create and the exec went through");
        assert_eq!(run.warnings.len(), 1, "{:?}", run.warnings);
        assert!(run.warnings[0].contains("sbx rm --force mg-test"), "{:?}", run.warnings);
    }
}

#[test]
fn a_loopback_route_whose_config_cannot_be_read_back_refuses_the_sbx_launch_after_its_directory_is_removed() {
    let disk = Disk { unreadable: Some("/run/export.client-home/opencode.json".to_string()), ..opencode_disk("http://localhost:4000/v1") };
    let sbx = Sbx::new(healthy);
    let env = sbx_env();
    let (code, message) = gateway_code(ClientRun { process: &sbx, files: &disk, clock: &Fixed, env: &env }.launch(&opencode_request(Some(RunMode::ReadOnly))).expect_err("refused"));
    assert_eq!(code, "sandbox-unsupported");
    assert!(message.contains("the route's config /run/export.client-home/opencode.json cannot be read"), "{message}");
    assert!(!sbx.calls().iter().any(|call| call.starts_with("sbx create")), "no sandbox is named");
    assert!(disk.removed.lock().expect("removed").iter().any(|dir| dir == "/run/export.client-home"), "the agent directory goes before the refusal");
}

#[test]
fn a_loopback_rewrite_that_cannot_be_written_refuses_the_sbx_launch_before_sbx_creates_anything() {
    let disk = Disk { refuse_rewrite: true, ..opencode_disk("http://localhost:4000/v1") };
    let sbx = Sbx::new(healthy);
    let env = sbx_env();
    let (code, message) = gateway_code(ClientRun { process: &sbx, files: &disk, clock: &Fixed, env: &env }.launch(&opencode_request(Some(RunMode::ReadOnly))).expect_err("refused"));
    assert_eq!(code, "unexpected", "the write's own error, as from_fs names it");
    assert!(message.contains("EACCES: /run/export.client-home/opencode.json"), "{message}");
    assert!(!sbx.calls().iter().any(|call| call.starts_with("sbx create")), "no sandbox is named");
}

#[test]
fn a_remote_route_is_allowed_by_its_own_host_and_its_config_is_left_as_it_is() {
    let disk = opencode_disk("https://litellm.example.com/v1");
    let sbx = Sbx::new(healthy);
    let env = sbx_env();
    let outcome = ClientRun { process: &sbx, files: &disk, clock: &Fixed, env: &env }.launch(&opencode_request(Some(RunMode::ReadOnly))).expect("a run");
    assert_eq!(outcome.result.stdout, "ok\n");
    let calls = sbx.calls();
    assert!(calls[8].ends_with(" litellm.example.com:443,registry.npmjs.org:443,pypi.org:443,files.pythonhosted.org:443,index.crates.io:443,static.crates.io:443,proxy.golang.org:443,sum.golang.org:443,repo.maven.apache.org:443,repo1.maven.org:443,plugins.gradle.org:443,services.gradle.org:443,rubygems.org:443,index.rubygems.org:443"), "{calls:?}");
    assert!(disk.files.lock().expect("files").values().any(|text| text.contains("https://litellm.example.com/v1")));
}

#[test]
fn a_client_the_backend_does_not_run_and_an_sbx_call_that_did_not_run_are_named() {
    let plain = ProcessCommand::new("sbx-plan", &["grants", "--write", "/run/export", "--", "opencode"]);
    let refused = sbx_launch::translate(RunClient::Agy, "mg-test", &plain, ROUTE_REMOTE, &|_| Ok(String::new())).expect_err("antigravity has no sandbox program");
    assert_eq!(refused.code, "sandbox-unsupported");
    assert_eq!(refused.message, "agy: no sbx program");

    let sbx = sbx_launch::translate(RunClient::Opencode, "mg-test", &plain, ROUTE_REMOTE, &|_| Ok(String::new())).expect("a translation");
    let process = Sbx::new(|args| if args.first() == Some(&"create") { Err("the binary is missing".to_string()) } else { healthy(args) });
    let run = sbx_launch::run(&process, &Disk::default(), &sbx, &plain, &Notes::default());
    assert_eq!(run.ran.err().as_deref(), Some("sbx run failed: sbx create did not run: the binary is missing"));
    assert!(run.warnings.is_empty(), "a sandbox sbx never made leaves nothing to warn about");
}

#[test]
fn an_opencode_keyed_run_reads_its_key_from_the_secret_store_and_allows_the_remote_route() {
    let disk = Disk::default();
    disk.files.lock().expect("files").insert("/home/me/.config/opencode/opencode.json".to_string(), ROUTE_REMOTE.replace("litellm-x", "litellm-opencode-go"));
    let sbx = Sbx::new(|args| if args.first() == Some(&"get") { answer("value\n", "", 0) } else { healthy(args) });
    let env = sbx_env();
    let mut request = launch_request(RunClient::Opencode, Some(RunMode::ReadOnly));
    request.launch.model = "litellm-opencode-go/glm-5.3".to_string();
    request.launch.provider = None;
    let outcome = ClientRun { process: &sbx, files: &disk, clock: &Fixed, env: &env }.launch(&request).expect("a run");
    assert_eq!(outcome.result.stdout, "ok\n");
    let calls = sbx.calls();
    assert!(calls.contains(&"agent-kit-secret get LITELLM_OPENCODE_KEY".to_string()), "{calls:?}");
    assert!(calls.iter().any(|call| call.starts_with("sbx policy allow network ") && call.ends_with(" litellm.example.com:443,registry.npmjs.org:443,pypi.org:443,files.pythonhosted.org:443,index.crates.io:443,static.crates.io:443,proxy.golang.org:443,sum.golang.org:443,repo.maven.apache.org:443,repo1.maven.org:443,plugins.gradle.org:443,services.gradle.org:443,rubygems.org:443,index.rubygems.org:443")), "{calls:?}");
}

/// The opencode launch whose key is read from the store, translated with its sbx env file in the launch's own directory.
fn keyed_launch() -> SbxLaunch {
    let sbx = sbx_launch::translate(RunClient::Opencode, "mg-test", &keyed_opencode(true), ROUTE_REMOTE, &|_| Ok("secret-value".to_string())).expect("a translation");
    SbxLaunch { image: OPENCODE_IMAGE.to_string(), env_file: "/run/export.client-home/sbx.env".to_string(), ..sbx }
}

#[test]
fn the_env_file_holds_the_values_for_one_exec_and_is_removed_after_it_and_no_value_reaches_argv() {
    let process = Sbx::new(healthy);
    let disk = Disk::default();
    let run = sbx_launch::run(&process, &disk, &keyed_launch(), &keyed_opencode(true), &Notes::default());
    assert!(run.ran.is_ok(), "{:?}", run.ran);
    assert!(run.warnings.is_empty(), "{:?}", run.warnings);
    assert_eq!(disk.files.lock().expect("files").get("/run/export.client-home/sbx.env").expect("written"), "LITELLM_KEY=secret-value\nXDG_CONFIG_HOME=/run/export.client-home/.config\n");
    assert!(disk.removed.lock().expect("removed").contains(&"/run/export.client-home/sbx.env".to_string()));
    let calls = process.calls();
    assert!(calls.iter().any(|call| call.starts_with("sbx exec -i -w /run/work --env-file /run/export.client-home/sbx.env mg-test opencode")), "{calls:?}");
    assert!(calls.iter().all(|call| !call.contains("secret-value")), "a value is in argv: {calls:?}");
}

#[test]
fn an_env_file_is_removed_even_when_the_exec_fails_and_one_that_cannot_be_written_or_removed_is_named() {
    let failing = Sbx { run: Box::new(|_| Err("the program could not start".to_string())), ..Sbx::new(healthy) };
    let disk = Disk::default();
    let run = sbx_launch::run(&failing, &disk, &keyed_launch(), &keyed_opencode(true), &Notes::default());
    assert_eq!(run.ran.err().as_deref(), Some("sbx run failed: the program could not start"));
    assert!(disk.removed.lock().expect("removed").contains(&"/run/export.client-home/sbx.env".to_string()));

    // Refused to write: nothing is exec'd, and the sandbox is still removed.
    let process = Sbx::new(healthy);
    let refusing = Disk { refuse_env_file: true, ..Disk::default() };
    let run = sbx_launch::run(&process, &refusing, &keyed_launch(), &keyed_opencode(true), &Notes::default());
    assert_eq!(run.ran.err().as_deref(), Some("sbx run failed: the sandbox's env file was not written: EACCES: /run/export.client-home/sbx.env"));
    let calls = process.calls();
    assert!(!calls.iter().any(|call| call.starts_with("sbx exec")), "{calls:?}");
    assert!(calls.last().expect("calls").starts_with("sbx rm --force mg-test"), "{calls:?}");

    // Refused to remove: a warning the outcome carries, naming the file.
    let stuck = Disk { refuse_env_remove: true, ..Disk::default() };
    let run = sbx_launch::run(&Sbx::new(healthy), &stuck, &keyed_launch(), &keyed_opencode(true), &Notes::default());
    assert!(run.ran.is_ok());
    assert_eq!(run.warnings, ["the sandbox's env file /run/export.client-home/sbx.env was not removed: EBUSY: /run/export.client-home/sbx.env"]);
}

/// A Pi write run's request: its worktree written, the git directories its writes need written, and the rest of
/// its git read.
fn write_request() -> ClientRunRequest {
    let mut request = opencode_request(Some(RunMode::Write));
    request.paths.work_dir = "/state/worktrees/r1".to_string();
    request.paths.git_writable = Some(vec!["/repo/.git/worktrees/r1".to_string(), "/repo/.git/objects".to_string(), "/repo/.git/refs".to_string()]);
    request.paths.git_view.reads = vec!["/repo/.git/HEAD".to_string(), "/repo/.git/packed-refs".to_string()];
    request
}

#[test]
fn a_write_run_mounts_its_worktree_and_git_directories_written_and_never_the_main_checkout() {
    let disk = opencode_disk("http://localhost:4000/v1");
    let sbx = Sbx::new(healthy);
    let env = sbx_env();
    ClientRun { process: &sbx, files: &disk, clock: &Fixed, env: &env }.launch(&write_request()).expect("a write run");
    let calls = sbx.calls();
    let create = calls.iter().find(|call| call.starts_with("sbx create ")).expect("a create call");
    let mounts: Vec<&str> = create.split(" shell ").nth(1).expect("mounts").split_whitespace().collect();
    let written: Vec<&str> = mounts.iter().copied().filter(|mount| !mount.ends_with(":ro")).collect();
    assert_eq!(written[0], "/state/worktrees/r1", "the worktree is the primary workspace: {mounts:?}");
    for dir in ["/repo/.git/worktrees/r1", "/repo/.git/objects", "/repo/.git/refs"] {
        assert!(written.contains(&dir), "{dir} is written: {mounts:?}");
    }
    for read in ["/repo/.git/HEAD:ro", "/repo/.git/packed-refs:ro"] {
        assert!(mounts.contains(&read), "{read} is read-only: {mounts:?}");
    }
    // Neither the repository's checkout nor its whole git directory is mounted, and every written path besides the worktree is a git directory.
    assert!(!mounts.iter().any(|mount| mount.trim_end_matches(":ro") == "/repo" || mount.trim_end_matches(":ro") == "/repo/.git"), "{mounts:?}");
    assert!(written[1..].iter().all(|mount| mount.starts_with("/repo/.git/") || mount.starts_with("/run/export")), "{written:?}");
    assert!(calls.last().expect("calls").starts_with("sbx rm --force mg-"), "{calls:?}");
}

#[test]
fn a_cancelled_run_and_a_stall_kill_remove_the_sandbox_and_the_env_file() {
    for (ending, timed_out) in [(Ending { signal: None, cancelled_by: Some(15), pid: Some(7) }, false), (Ending { signal: Some(15), cancelled_by: None, pid: Some(7) }, true)] {
        let process = Sbx { end: Some((ending, timed_out)), ..Sbx::new(healthy) };
        let disk = Disk::default();
        let run = sbx_launch::run(&process, &disk, &keyed_launch(), &keyed_opencode(true), &Notes::default());
        assert!(run.ran.is_ok(), "{:?}", run.ran);
        assert!(run.warnings.is_empty(), "{:?}", run.warnings);
        assert_eq!(process.calls().last().map(String::as_str), Some("sbx rm --force mg-test"));
        assert!(disk.removed.lock().expect("removed").contains(&"/run/export.client-home/sbx.env".to_string()), "the env file outlived the run");
    }
}

#[test]
fn recovery_removes_the_sandboxes_of_ended_gateways_and_keeps_live_and_foreign_ones() {
    let own = std::process::id();
    let listing = format!("mg-100-aa\nmg-200-bb\nmg-{own}-cc\nmg-stuck-dd\nother-box\nmg-300-ee\n");
    let process = Sbx { alive: vec![200], ..Sbx::new(move |args| if args[0] == "ls" { answer(&listing, "", 0) } else if args.get(2) == Some(&"mg-300-ee") { answer("", "busy", 1) } else { healthy(args) }) };
    let warnings = sbx_launch::prune_orphans(&process);
    assert_eq!(process.calls(), ["sbx ls -q", "sbx rm --force mg-100-aa", "sbx rm --force mg-300-ee"]);
    assert_eq!(warnings, ["the sandbox mg-300-ee of an ended run was not removed; remove it with sbx rm --force mg-300-ee"]);

    // A listing that cannot be had prunes nothing and says nothing.
    for listing in [answer("", "no daemon", 1), Err("sbx missing".to_string())] {
        let process = Sbx::new(move |_| listing.clone());
        assert!(sbx_launch::prune_orphans(&process).is_empty());
        assert_eq!(process.calls(), ["sbx ls -q"]);
    }
}

const VIBE_CONFIG: &str = r#"active_model = "mistral-medium"
[[providers]]
name = "mistral"
api_base = "https://api.mistral.ai/v1"
api_key_env_var = "MISTRAL_API_KEY"
backend = "mistral"

[[providers]]
name = "litellm-opencode-go"
api_base = "http://localhost:4000/v1"
api_key_env_var = "LITELLM_OPENCODE_KEY"
backend = "generic"

[[models]]
name = "devstral-small"
provider = "mistral"
alias = "devstral-small"

[[models]]
name = "glm-5.3"
provider = "litellm-opencode-go"
alias = "litellm-opencode-go/glm-5.3"
"#;

/// A Vibe launch as `launchers` builds it for a confined run: no wrapper, the key named by `--env`.
fn confined_vibe(model: &str) -> ProcessCommand {
    let words = ["grants", "--read", "/run/work", "--write", "/run/export", "--write", "/run/export.client-home", "--net-connect", "443", "--env", "MISTRAL_API_KEY", "--env", "VIBE_HOME", "--", "vibe", "--prompt-file", "/run/prompt.md", "--model", model, "--agent", "delegate"];
    ProcessCommand {
        cwd: Some("/run/work".to_string()),
        env: [("MISTRAL_API_KEY".to_string(), "mistral-secret".to_string()), ("VIBE_HOME".to_string(), "/run/export.client-home/vibe".to_string())].into_iter().collect(),
        ..ProcessCommand::new("sbx-plan", &words)
    }
}

#[test]
fn a_direct_mistral_vibe_launch_allows_api_mistral_ai_and_passes_its_key_by_name_only() {
    let sbx = sbx_launch::translate(RunClient::Vibe, "mg-test", &confined_vibe("devstral-small"), VIBE_CONFIG, &|_| Ok(String::new())).expect("a translation");
    assert_eq!(sbx.program, "vibe");
    assert_eq!(sbx.allow, ["api.mistral.ai:443"]);
    assert_eq!(sbx.env, ["MISTRAL_API_KEY=mistral-secret", "VIBE_HOME=/run/export.client-home/vibe"]);
    let pinned = SbxLaunch { image: VIBE_IMAGE.to_string(), env_file: "/run/export.client-home/sbx.env".to_string(), ..sbx };
    assert_eq!(pinned.create_args(), ["create", "--name", "mg-test", "--no-input", "--pull", "missing", "-t", VIBE_IMAGE, "shell", "/run/export", "/run/export.client-home", "/run/work:ro"]);
    let exec = pinned.exec_args();
    assert!(exec.windows(2).any(|pair| pair == ["--env-file", "/run/export.client-home/sbx.env"]), "{exec:?}");
    assert!(exec.iter().all(|word| !word.contains("mistral-secret")), "no value in argv: {exec:?}");
    assert_eq!(exec.iter().skip_while(|word| *word != "mg-test").nth(1).map(String::as_str), Some("vibe"));
}

#[test]
fn a_litellm_routed_vibe_launch_allows_the_proxy_by_both_loopback_names_and_a_config_without_models_goes_direct() {
    let sbx = sbx_launch::translate(RunClient::Vibe, "mg-test", &confined_vibe("litellm-opencode-go/glm-5.3"), VIBE_CONFIG, &|_| Ok(String::new())).expect("a translation");
    assert_eq!(sbx.allow, ["host.docker.internal:4000", "localhost:4000"]);
    let rewritten = sbx_launch::rewritten_config(RunClient::Vibe, VIBE_CONFIG).expect("a rewrite");
    assert!(rewritten.contains("api_base = \"http://host.docker.internal:4000/v1\"") && rewritten.contains("https://api.mistral.ai/v1"), "{rewritten}");
    assert_eq!(sbx_launch::rewritten_config(RunClient::Vibe, "[[providers]]\nname = \"m\"\nbase = 1\n[[providers]]\nname = \"r\"\napi_base = \"https://x.example/v1\"\n"), None);
    assert_eq!(sbx_launch::rewritten_config(RunClient::Vibe, "= not toml"), None);
    assert_eq!(sbx_launch::config_path(RunClient::Vibe, "/run/home"), "/run/home/vibe/config.toml");
    // No config, an unknown model, a provider without a base and a model-less launch are all Mistral's own.
    for config in ["", "models = 1\nproviders = 1", "[[models]]\nname = \"devstral-small\"\nprovider = \"gone\"\n"] {
        let sbx = sbx_launch::translate(RunClient::Vibe, "mg-test", &confined_vibe("devstral-small"), config, &|_| Ok(String::new())).expect("a translation");
        assert_eq!(sbx.allow, ["api.mistral.ai:443"], "{config}");
    }
    let agent_picks = ProcessCommand::new("sbx-plan", &["grants", "--write", "/run/export", "--", "vibe", "--agent", "a"]);
    assert_eq!(sbx_launch::translate(RunClient::Vibe, "mg-test", &agent_picks, VIBE_CONFIG, &|_| Ok(String::new())).expect("a translation").allow, ["api.mistral.ai:443"]);
    let broken = sbx_launch::translate(RunClient::Vibe, "mg-test", &confined_vibe("x"), "[[models", &|_| Ok(String::new())).expect_err("refused");
    assert_eq!(broken.code, "sandbox-unsupported");
    assert!(broken.message.starts_with("vibe: the run home's config.toml does not parse"), "{}", broken.message);
}

#[test]
fn a_vibe_login_only_in_the_keychain_is_refused_naming_the_keychain_and_a_key_read_outside_runs_in_the_vibe_image() {
    let request = |provider: &str| {
        let mut request = launch_request(RunClient::Vibe, Some(RunMode::ReadOnly));
        request.launch.model = "devstral-small".to_string();
        request.launch.provider = Some(provider.to_string());
        request.paths.run_dir = Some("/run".to_string());
        request
    };
    let owner_disk = || {
        let disk = Disk::default();
        disk.files.lock().expect("files").insert("/home/me/.vibe/config.toml".to_string(), VIBE_CONFIG.to_string());
        disk
    };
    let (disk, kept) = (owner_disk(), owner_disk());
    let env = sbx_env();
    // The keychain holds nothing the gateway can read: the launch would need `--keychain`, which no sandbox reaches.
    let none = Sbx::new(|args| if args.first() == Some(&"find-generic-password") { answer("", "", 44) } else { healthy(args) });
    let (code, message) = gateway_code(ClientRun { process: &none, files: &disk, clock: &Fixed, env: &env }.launch(&request("mistral")).expect_err("refused"));
    assert_eq!(code, "sandbox-unsupported");
    assert!(message.starts_with("vibe: the sbx plan holds no way to give keychain:"), "{message}");
    assert!(!none.calls().iter().any(|call| call.starts_with("sbx create")), "nothing was made");

    // The key read outside goes in by name, and the sandbox starts from the Vibe image with Mistral allowed.
    let keyed = Sbx::new(|args| if args.first() == Some(&"find-generic-password") { answer("mistral-secret\n", "", 0) } else { healthy(args) });
    let outcome = ClientRun { process: &keyed, files: &kept, clock: &Fixed, env: &env }.launch(&request("mistral")).expect("a run");
    assert_eq!(outcome.result.stdout, "ok\n");
    let calls = keyed.calls();
    assert!(calls.iter().any(|call| call.starts_with("sbx create ") && call.contains(&format!("-t {VIBE_IMAGE} "))), "{calls:?}");
    assert!(calls.iter().any(|call| call.starts_with("sbx policy allow network ") && call.ends_with(" api.mistral.ai:443,registry.npmjs.org:443,pypi.org:443,files.pythonhosted.org:443,index.crates.io:443,static.crates.io:443,proxy.golang.org:443,sum.golang.org:443,repo.maven.apache.org:443,repo1.maven.org:443,plugins.gradle.org:443,services.gradle.org:443,rubygems.org:443,index.rubygems.org:443")), "{calls:?}");
    assert!(calls.iter().any(|call| call.starts_with("sbx exec ") && call.contains(" vibe ") && !call.contains("mistral-secret")), "{calls:?}");
    assert!(calls.last().is_some_and(|call| call.starts_with("sbx rm --force mg-")), "{calls:?}");
}

#[test]
fn with_no_variable_set_every_client_runs_in_sbx_and_a_machine_without_sbx_refuses_each_launch_and_makes_nothing() {
    // The owner's environment names no backend at all: sbx is the default (ADR-0019).
    let unset = HashMap::from([("HOME".to_string(), "/home/me".to_string())]);
    for client in [RunClient::Opencode, RunClient::Opencode, RunClient::Vibe, RunClient::Claude, RunClient::Codex, RunClient::Hermes] {
        let disk = opencode_disk("http://localhost:4000/v1");
        let missing = Sbx::new(|args| if args[0] == "version" { Err("sbx: executable file not found".to_string()) } else { healthy(args) });
        let (code, message) = gateway_code(ClientRun { process: &missing, files: &disk, clock: &Fixed, env: &unset }.launch(&launch_request(client, Some(RunMode::ReadOnly))).expect_err("refused"));
        assert_eq!(code, "sandbox-unavailable", "{client:?}");
        assert!(message.contains("brew trust docker/tap && brew install docker/tap/sbx") && message.contains("sbx login"), "{message}");
        // Only the version check ran: no program but sbx, no sandbox, and no file or directory of the launch's.
        assert_eq!(missing.calls(), ["sbx version"], "{client:?}");
        assert!(disk.removed.lock().expect("removed").is_empty(), "{client:?}: nothing was made to remove");
        assert!(disk.files.lock().expect("files").keys().all(|path| path == OWNER_CONFIG), "{client:?}: nothing was written");
    }
    // Antigravity has no sandbox and is refused without sbx being asked, whatever the variable says.
    for value in [None, Some(""), Some("sbx"), Some("sbx-dry-run")] {
        let disk = opencode_disk("http://localhost:4000/v1");
        let process = Sbx::new(healthy);
        let env = env_with(value);
        let (code, _) = gateway_code(ClientRun { process: &process, files: &disk, clock: &Fixed, env: &env }.launch(&launch_request(RunClient::Agy, Some(RunMode::ReadOnly))).expect_err("refused"));
        assert_eq!(code, "sandbox-unsupported");
        assert!(process.calls().is_empty());
    }
}

fn env_with(value: Option<&str>) -> HashMap<String, String> {
    let mut machine = HashMap::from([("HOME".to_string(), "/home/me".to_string())]);
    machine.extend(env(value));
    machine
}

#[test]
fn the_confine_backend_is_refused_by_name_before_anything_is_asked_or_made() {
    let disk = opencode_disk("http://localhost:4000/v1");
    for client in [RunClient::Opencode, RunClient::Opencode, RunClient::Vibe, RunClient::Claude, RunClient::Codex, RunClient::Hermes, RunClient::Agy] {
        let process = Sbx::new(healthy);
        let env = env_with(Some("confine"));
        let (code, message) = gateway_code(ClientRun { process: &process, files: &disk, clock: &Fixed, env: &env }.launch(&launch_request(client, Some(RunMode::ReadOnly))).expect_err("refused"));
        assert_eq!(code, "sandbox-unknown", "{client:?}");
        assert!(message.contains("the confine backend was retired for gateway workers (ADR-0019)"), "{message}");
        assert!(process.calls().is_empty(), "{client:?}: nothing was asked of any program");
    }
    assert!(disk.removed.lock().expect("removed").is_empty());
}

/// A plan command of Pi as a caller outside the gateway's own launch (a critique critic) makes it.
pub(super) fn plan_of_opencode() -> ProcessCommand {
    let args = ["grants", "--read", "/run/work", "--write", "/run/export.client-home", "--net-connect", "4000", "--env", "XDG_CONFIG_HOME", "--", "opencode", "run"];
    ProcessCommand {
        cwd: Some("/run/work".to_string()),
        env: [("XDG_CONFIG_HOME".to_string(), "/run/export.client-home/.config".to_string())].into_iter().collect(),
        stdin: Some("say ok".to_string()),
        ..ProcessCommand::new("sbx-plan", &args)
    }
}

fn planned(process: &Sbx, disk: &Disk, env: &HashMap<String, String>, client: RunClient) -> Result<Launched, ClientRunError> {
    ClientRun { process, files: disk, clock: &Fixed, env }.launch_planned(client, &plan_of_opencode(), "/run/export.client-home", &crate::network::NetworkScope::default())
}

pub(super) fn planned_disk() -> Disk {
    let disk = Disk::default();
    disk.files.lock().expect("files").insert("/run/export.client-home/opencode.json".to_string(), OPENCODE_ROUTE.replace("BASE", "http://localhost:4000/v1"));
    disk
}

#[test]
fn a_planned_launch_of_a_caller_outside_the_gateway_runs_in_a_sandbox_like_any_launch() {
    let disk = planned_disk();
    let sbx = Sbx::new(healthy);
    let launched = planned(&sbx, &disk, &env_with(None), RunClient::Opencode).expect("a run");
    assert_eq!(launched.result.stdout, "ok\n");
    let calls = sbx.calls();
    let name = sbx_name_in(&calls);
    assert_eq!(calls[0], "sbx version");
    assert!(calls.iter().any(|call| call == &format!("sbx create --name {name} --no-input --pull missing -t {OPENCODE_IMAGE} shell /run/export.client-home /run/work:ro")), "{calls:?}");
    assert!(calls.iter().any(|call| call.starts_with(&format!("sbx exec -i -w /run/work --env-file /run/export.client-home/sbx.env {name} opencode run"))), "{calls:?}");
    assert_eq!(calls.last().map(String::as_str), Some(format!("sbx rm --force {name}").as_str()));
    assert!(disk.removed.lock().expect("removed").contains(&"/run/export.client-home/sbx.env".to_string()));
}

#[test]
fn a_planned_launch_is_refused_like_any_launch_before_anything_is_made() {
    let disk = planned_disk();
    // sbx missing: the install command, and only the version check ran.
    let missing = Sbx::new(|args| if args[0] == "version" { Err("sbx: executable file not found".to_string()) } else { healthy(args) });
    let (code, message) = gateway_code(planned(&missing, &disk, &env_with(None), RunClient::Opencode).expect_err("refused"));
    assert_eq!(code, "sandbox-unavailable");
    assert!(message.contains("brew trust docker/tap && brew install docker/tap/sbx"), "{message}");
    assert_eq!(missing.calls(), ["sbx version"]);
    // Antigravity has no sandbox; confine is retired; the dry run only plans.
    for (value, client, want) in [("sbx", RunClient::Agy, "sandbox-unsupported"), ("confine", RunClient::Opencode, "sandbox-unknown"), ("sbx-dry-run", RunClient::Opencode, "sandbox-dry-run")] {
        let process = Sbx::new(healthy);
        let (code, _) = gateway_code(planned(&process, &disk, &env_with(Some(value)), client).expect_err("refused"));
        assert_eq!(code, want);
        assert!(process.calls().is_empty(), "{value}: nothing was asked of any program");
    }
    // No image recorded and the registry does not answer: refused with the way out, and no sandbox was made.
    let offline = Sbx::new(|args| if args.first() == Some(&"-fsS") { Err("curl: not found".to_string()) } else { healthy(args) });
    let (code, _) = gateway_code(planned(&offline, &disk, &env_with(None), RunClient::Opencode).expect_err("refused"));
    assert_eq!(code, "sandbox-unavailable");
    assert!(!offline.calls().iter().any(|call| call.starts_with("sbx create")));
}

#[test]
fn a_planned_launch_whose_client_could_not_start_is_a_spawn_error_and_the_host_backend_runs_the_plan_as_it_is() {
    let disk = planned_disk();
    let broken = Sbx::new(healthy).running(|_| Err("spawn failed".to_string()));
    let error = planned(&broken, &disk, &env_with(None), RunClient::Opencode).expect_err("not started");
    assert!(matches!(&error, ClientRunError::Spawn(message) if message.contains("spawn failed")), "{error:?}");
    // The host backend of a test build hands the plan command itself to the process, and starts no sandbox.
    let host = Sbx::new(healthy);
    let launched = planned(&host, &disk, &env_with(Some("host")), RunClient::Opencode).expect("a run");
    assert_eq!(launched.result.stdout, "ok\n");
    assert_eq!(host.calls(), ["sbx-plan grants --read /run/work --write /run/export.client-home --net-connect 4000 --env XDG_CONFIG_HOME -- opencode run"]);
    let failing = Sbx::new(healthy).running(|_| Err("no such program".to_string()));
    assert!(matches!(planned(&failing, &disk, &env_with(Some("host")), RunClient::Opencode), Err(ClientRunError::Spawn(message)) if message == "no such program"));
}

#[test]
fn readiness_asks_sbx_only_when_sbx_is_the_backend() {
    let working = Sbx::new(healthy);
    assert_eq!(ClientRun::sandbox_ready(&working, &HashMap::new()), Ok(()));
    assert_eq!(working.calls(), ["sbx version", "sbx secret ls -g --json"]);
    let missing = Sbx::new(|_| Err("sbx: executable file not found".to_string()));
    assert_eq!(ClientRun::sandbox_ready(&missing, &env_with(Some("sbx"))).expect_err("not ready").code, "sandbox-unavailable");
    let quiet = Sbx::new(healthy);
    assert_eq!(ClientRun::sandbox_ready(&quiet, &env_with(Some("host"))), Ok(()));
    assert_eq!(ClientRun::sandbox_ready(&quiet, &env_with(Some("sbx-dry-run"))), Ok(()));
    assert_eq!(ClientRun::sandbox_ready(&quiet, &env_with(Some("confine"))).expect_err("retired").code, "sandbox-unknown");
    assert!(quiet.calls().is_empty());
}

#[test]
fn a_litellm_routed_vibe_launch_gets_the_proxy_and_the_registries_in_one_rule() {
    let mut request = launch_request(RunClient::Vibe, Some(RunMode::ReadOnly));
    request.launch.model = "litellm-opencode-go/glm-5.3".to_string();
    request.launch.provider = Some("litellm-opencode-go".to_string());
    request.paths.run_dir = Some("/run".to_string());
    let disk = Disk::default();
    disk.files.lock().expect("files").insert("/home/me/.vibe/config.toml".to_string(), VIBE_CONFIG.to_string());
    let sbx = Sbx::new(|args| if args.first() == Some(&"find-generic-password") { answer("litellm-secret\n", "", 0) } else { healthy(args) });
    let env = sbx_env();
    ClientRun { process: &sbx, files: &disk, clock: &Fixed, env: &env }.launch(&request).expect("a run");
    let calls = sbx.calls();
    assert!(calls.iter().any(|call| call.starts_with("sbx policy allow network ") && call.ends_with(" host.docker.internal:4000,localhost:4000,registry.npmjs.org:443,pypi.org:443,files.pythonhosted.org:443,index.crates.io:443,static.crates.io:443,proxy.golang.org:443,sum.golang.org:443,repo.maven.apache.org:443,repo1.maven.org:443,plugins.gradle.org:443,services.gradle.org:443,rubygems.org:443,index.rubygems.org:443")), "{calls:?}");
    assert!(calls.iter().any(|call| call.starts_with("sbx policy deny network ")), "{calls:?}");
    let ls = calls.iter().position(|call| call == "sbx ls -q").expect("orphans pruned");
    let create = calls.iter().position(|call| call.starts_with("sbx create ")).expect("created");
    assert!(ls < create, "{calls:?}");
}

#[test]
fn an_opencode_free_model_reaches_only_opencodes_own_service_and_any_other_route_still_needs_a_base_url() {
    let translate = |command: &ProcessCommand| sbx_launch::translate(RunClient::Opencode, "mg-test", command, "{}", &|_| Ok(String::new()));
    let free = ProcessCommand::new("sbx-plan", &["grants", "--write", "/run/export", "--", "opencode", "run", "--standalone", "--model", "opencode/hy4-flash-free", "--format", "json", "hi"]);
    assert_eq!(translate(&free).expect("a launch").allow, ["opencode.ai:443"]);
    // A paid OpenCode model, a model flag with no value, and no flag at all name no such host.
    for command in [
        ProcessCommand::new("sbx-plan", &["grants", "--write", "/run/export", "--", "opencode", "run", "--model", "opencode/deepseek-v4-pro", "hi"]),
        ProcessCommand::new("sbx-plan", &["grants", "--write", "/run/export", "--", "opencode", "run", "--model"]),
        ProcessCommand::new("sbx-plan", &["grants", "--write", "/run/export", "--", "opencode", "run", "hi"]),
    ] {
        assert!(translate(&command).expect_err("refused").message.contains("names no base URL"));
    }
    assert_eq!(crate::sbx_clients::zen_hosts(RunClient::Claude, &["--model".to_string(), "opencode/hy4-flash-free".to_string()]), None);
}

#[test]
fn a_claude_launch_copies_its_kept_sessions_into_the_new_sandbox_and_out_again_before_the_sandbox_goes() {
    let state = "/run/client-home/claude-state";
    let launch = SbxLaunch { state: Some(state.to_string()), ..keyed_launch() };
    // Kept by an earlier round: copied in before the client starts, copied out after it, and only then removed.
    let process = Sbx::new(healthy);
    let disk = Disk::default();
    disk.files.lock().expect("files").insert(format!("{state}/proj/s1.jsonl"), "{}".to_string());
    let run = sbx_launch::run(&process, &disk, &launch, &keyed_opencode(true), &Notes::default());
    assert!(run.ran.is_ok() && run.warnings.is_empty(), "{:?} {:?}", run.ran.err(), run.warnings);
    let calls = process.calls();
    let at = |prefix: &str| calls.iter().position(|call| call.starts_with(prefix)).unwrap_or_else(|| panic!("no {prefix}: {calls:?}"));
    let (into, exec, out, rm) = (at("sbx exec mg-test sh -c mkdir -p \"$HOME/.claude/projects\""), at("sbx exec -i"), at("sbx exec mg-test sh -c mkdir -p \"$1\""), at("sbx rm"));
    assert!(into < exec && exec < out && out < rm, "{calls:?}");
    assert!(calls[into].ends_with(&format!(" sh {state}")) && calls[out].ends_with(&format!(" sh {state}")), "{calls:?}");
    // The first round has nothing to copy in, and a round that never ran copies nothing out.
    let fresh = Sbx::new(healthy);
    let _ = sbx_launch::run(&fresh, &Disk::default(), &launch, &keyed_opencode(true), &Notes::default());
    let copies: Vec<String> = fresh.calls().into_iter().filter(|call| call.starts_with("sbx exec mg-test sh -c")).collect();
    assert!(copies.len() == 1 && copies[0].contains("mkdir -p \"$1\""), "{copies:?}");
    let failing = Sbx { run: Box::new(|_| Err("no start".to_string())), ..Sbx::new(healthy) };
    let _ = sbx_launch::run(&failing, &disk, &launch, &keyed_opencode(true), &Notes::default());
    assert!(!failing.calls().iter().any(|call| call.starts_with("sbx exec mg-test sh -c mkdir -p \"$1\"")), "{:?}", failing.calls());
    // A launch with no kept state never copies anything.
    let plain = Sbx::new(healthy);
    let _ = sbx_launch::run(&plain, &disk, &keyed_launch(), &keyed_opencode(true), &Notes::default());
    assert!(!plain.calls().iter().any(|call| call.contains("sh -c")), "{:?}", plain.calls());
}

#[test]
fn a_kept_session_state_the_sandbox_cannot_take_in_is_said_and_the_client_still_starts() {
    let state = "/run/client-home/claude-state";
    let launch = SbxLaunch { state: Some(state.to_string()), ..keyed_launch() };
    let disk = Disk::default();
    disk.files.lock().expect("files").insert(format!("{state}/proj/s1.jsonl"), "{}".to_string());
    let process = Sbx { exec: Box::new(|args| if args.iter().any(|arg| arg.contains("mkdir -p \"$HOME/.claude/projects\"")) { Err("no copy".to_string()) } else { healthy(args) }), ..Sbx::new(healthy) };
    let notes = Notes::default();
    let run = sbx_launch::run(&process, &disk, &launch, &keyed_opencode(true), &notes);
    assert!(run.ran.is_ok(), "{:?}", run.ran.err());
    assert!(notes.0.lock().expect("notes").iter().any(|note| note.starts_with("the kept session state could not be copied into the sandbox: ")));
}

#[test]
fn a_kept_session_state_that_cannot_be_copied_out_is_a_warning_of_the_run_and_the_sandbox_still_goes() {
    let state = "/run/client-home/claude-state";
    let launch = SbxLaunch { state: Some(state.to_string()), ..keyed_launch() };
    let process = Sbx { exec: Box::new(|args| if args.iter().any(|arg| arg.contains("mkdir -p \"$1\"")) { Err("no copy".to_string()) } else { healthy(args) }), ..Sbx::new(healthy) };
    let run = sbx_launch::run(&process, &Disk::default(), &launch, &keyed_opencode(true), &Notes::default());
    assert!(run.ran.is_ok(), "{:?}", run.ran.err());
    assert_eq!(run.warnings.len(), 1, "{:?}", run.warnings);
    assert!(run.warnings[0].starts_with("the session state of sandbox mg-test could not be copied out for the next round: "), "{:?}", run.warnings);
    assert!(process.calls().iter().any(|call| call.starts_with("sbx rm")), "{:?}", process.calls());
}
