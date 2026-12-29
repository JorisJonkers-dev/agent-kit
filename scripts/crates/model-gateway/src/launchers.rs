//! How the gateway starts each client and reads what it printed: the exact
//! command of one launch, the isolation its environment carries, and the
//! parser of its output. The builders are pure, so a test reads a command
//! without starting anything.

use crate::client_confine::Confinement;
use crate::extras::{AttachedServer, SandboxProfile};
use crate::json::{self, Value};
use crate::outputs::{agy_output, claude_output, codex_output, hermes_output, open_code_output, vibe_output, ClientOutput};
use crate::ports::{Files, Git, ProcessCommand};
use crate::run::{RunClient, RunMode};
use crate::sandbox::PLAN_PROGRAM;
use crate::run_home::{RunHome, AGY_PROTECTED_ENV, CLAUDE_PROTECTED_ENV, CODEX_PROTECTED_ENV, HERMES_PROTECTED_ENV, OPENCODE_PROTECTED_ENV};
use crate::text::join;
use std::collections::BTreeMap;

/// The mark the gateway puts in every delegate's environment, and refuses to run under.
pub const DELEGATION_MARK: &str = "AGENT_KIT_DELEGATION";

/// The Vibe agent a read-only delegation runs through: read tools only, no subagents, nothing outside its workdir.
pub const READ_ONLY_AGENT: &str = "delegate-readonly";

/// The Vibe agent a writing delegation runs through: it reads, searches, writes and edits files, and runs no shell.
pub const WRITE_AGENT: &str = "delegate-write";

/// Seconds the outer timer allows beyond a client's own time limit, so the client's own stop is the one that reports.
const OUTER_TIMEOUT_GRACE_S: f64 = 60.0;

/// What a Vibe run's environment holds: the isolation Vibe reads from `VIBE_*`
/// variables, which sits above the home's `config.toml` and below the agent file.
pub const VIBE_ENV: [(&str, &str); 4] =
    [("VIBE_ENABLE_MCP", "false"), ("VIBE_ENABLE_SUBAGENTS", "false"), ("VIBE_INCLUDE_PROJECT_CONTEXT", "false"), ("VIBE_OUTSIDE_WORKDIR", "deny")];

/// The variables a Vibe launch unsets, so a run started from a `vibe-study` or
/// `vibe-private` session neither spends on the Study account nor runs in the private home.
pub const VIBE_UNSET: [&str; 4] = ["-u", "MISTRAL_API_KEY", "-u", "VIBE_HOME"];

/// The variables a Vibe launch sets itself: the isolation above, the servers it
/// attaches, and the two it unsets. A caller's `extras.env` may not name any of
/// them, so the launcher's own isolation always wins.
pub const VIBE_PROTECTED_ENV: [&str; 9] = [
    "MISTRAL_API_KEY",
    "TMPDIR",
    "VIBE_ENABLE_MCP",
    "VIBE_ENABLE_SUBAGENTS",
    "VIBE_HOME",
    "VIBE_INCLUDE_PROJECT_CONTEXT",
    "VIBE_MCP_SERVERS",
    VIBE_MODELS,
    "VIBE_OUTSIDE_WORKDIR",
];

/// The variable that declares models to Vibe above the home's `config.toml`.
const VIBE_MODELS: &str = "VIBE_MODELS";

/// What a chain step on a Vibe plan calls its models: `mistral/<id>`, the id Mistral's own.
const VIBE_PLAN_PREFIX: &str = "mistral/";

/// The variables of a Vibe launch on an account's own key: the key, and the model it names declared on Mistral's own
/// provider. The owner's config need not know the model, and a provider of the same model there is not taken for it.
pub fn vibe_account_env(key: String, model: &str) -> [(String, String); 2] {
    let declared = json::object(vec![("alias", Value::str(model)), ("name", Value::str(model.strip_prefix(VIBE_PLAN_PREFIX).unwrap_or(model))), ("provider", Value::str("mistral"))]);
    [("MISTRAL_API_KEY".to_string(), key), (VIBE_MODELS.to_string(), json::compact(&Value::Arr(vec![declared])))]
}

/// How long a client's own MCP server may take to start, and one of its tools to answer.
const MCP_STARTUP_TIMEOUT_S: f64 = 10.0;
const MCP_TOOL_TIMEOUT_S: f64 = 30.0;

/// The Hermes toolsets of a read-only run and of a writing run (`hermes -t`).
pub const HERMES_READ_TOOLSETS: &str = "web";
pub const HERMES_WRITE_TOOLSETS: &str = "web,file";

/// What an Antigravity run without the read-only sandbox denies: MCP, in every mode (#903).
pub(crate) const AGY_MCP_DENIED: &str = r#"{"permissions":{"deny":["mcp(*)"]}}"#;

/// agy's own tool families, in the order its deny list names them. A read-only
/// run denies every family the caller did not name among the tools it may use.
const AGY_TOOL_FAMILIES: [&str; 8] = ["mcp", "read_url", "execute_url", "command", "write_file", "list_dir", "grep_search", "find_by_name"];

/// Where one launch reads its prompt and writes what the client exports, and
/// the directory the client works in.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LaunchPaths {
    pub export_dir: String,
    pub prompt_path: String,
    /// The run's own directory, where a client that writes a report of its own
    /// (Hermes' usage) puts it. A caller that names none gets the export directory.
    pub run_dir: Option<String>,
    /// The directory the client runs in: the repository, a throwaway worktree of it, or an empty directory.
    pub work_dir: String,
    /// The git directories a writing run's client may write besides the worktree.
    /// A read-only run never gets them.
    pub git_writable: Option<Vec<String>>,
    /// What every confined launch may read and run of git beside its working directory.
    pub git_view: GitView,
}

/// What a confined client sees of git, whatever the client and the mode (ADR-0016). A throwaway or writing
/// worktree's `.git` is a file that points at a git directory outside the worktree, in the repository's common
/// directory; without a read of those, `git` fails in the worktree, and a harness that asks git where its
/// project is fails with it (OpenCode answers every request with HTTP 500). `reads` are the worktree's git
/// directory and the parts of the common directory git reads (never the common directory whole: it holds other
/// runs' homes under `model-gateway/runs`). `run` is the install of the `git` on `PATH` when it is outside the
/// system runtime the launcher already grants: the Command Line Tools behind macOS's `/usr/bin/git` shim, a
/// Homebrew Cellar.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GitView {
    pub reads: Vec<String>,
    pub run: Option<String>,
}

/// The parts of a repository's common directory git reads to work in one of its worktrees.
pub const GIT_COMMON_READS: [&str; 7] = ["HEAD", "config", "packed-refs", "objects", "refs", "info", "shallow"];

/// The install a `git --exec-path` belongs to (`<prefix>/libexec/git-core`), or `None` when it is in the system
/// runtime every confinement runs already (`/usr`, `/bin`, `/sbin`, `/System`) or is laid out another way. A
/// prefix that is a developer directory's `usr` (the Command Line Tools, Xcode) is the developer directory: the
/// `/usr/bin/git` shim refuses to run git from a developer directory it cannot read ("developer directory ...
/// isn't accessible").
pub fn git_install(exec_path: &str) -> Option<String> {
    let prefix = exec_path.trim().strip_suffix("/libexec/git-core")?;
    let prefix = prefix.strip_suffix("/usr").filter(|dir| !dir.is_empty()).unwrap_or(prefix);
    let system = ["/usr", "/bin", "/sbin", "/System"].iter().any(|dir| prefix == *dir || prefix.starts_with(&format!("{dir}/")));
    (!system && prefix.starts_with('/')).then(|| prefix.to_string())
}

/// What a launch in `work_dir` sees of git (`GitView`): the worktree's git directory and the parts of the
/// common directory git reads, when the git directory is outside the working directory (a throwaway or a writing
/// worktree), less what the run may write already and what is not there; and the install of the git on `PATH`.
/// Any client, any mode: a harness that runs git, or asks it where its project is, needs both.
pub fn git_view(git: &dyn Git, files: &dyn Files, work_dir: &str, writable: &[String]) -> GitView {
    let run = git.exec_path().ok().and_then(|path| git_install(&path));
    // Only a worktree's `.git` is a file (`gitdir: ...`); a repository's own `.git` directory is inside the
    // working directory already, and an empty directory has none.
    let linked = files.read_text(&join(&[work_dir, ".git"])).is_ok_and(|text| text.starts_with("gitdir:"));
    if !linked {
        return GitView { reads: Vec::new(), run };
    }
    let reads = match (git.git_dir(work_dir), git.common_dir(work_dir)) {
        (Ok(git_dir), Ok(common)) if !std::path::Path::new(&git_dir).starts_with(work_dir) => {
            let parts = GIT_COMMON_READS.iter().map(|part| join(&[&common, part]));
            std::iter::once(git_dir).chain(parts).filter(|path| !writable.contains(path) && files.exists(path).unwrap_or(false)).collect()
        }
        _ => Vec::new(),
    };
    GitView { reads, run }
}

/// The grants every confined launch starts with, any client: its working directory (read, or
/// written by a writing run with the git directories it may write), the git it sees, and its own install.
/// What a client adds after these is its own recipe.
pub fn base_grants(input: &LaunchRequest, paths: &LaunchPaths, binary: &str) -> Vec<String> {
    let mut grants = Vec::new();
    if input.mode == Some(RunMode::Write) {
        grants.extend(strings(&["--write", &paths.work_dir]));
        for dir in paths.git_writable.as_deref().unwrap_or_default() {
            grants.extend(strings(&["--write", dir]));
        }
    } else {
        grants.extend(strings(&["--read", &paths.work_dir]));
    }
    for read in &paths.git_view.reads {
        grants.extend(strings(&["--read", read]));
    }
    if let Some(run) = &paths.git_view.run {
        grants.extend(strings(&["--run", run]));
    }
    grants.extend(strings(&["--run-from", binary]));
    grants
}

/// What one launch needs of its input: the model, what the run may do, the
/// provider a client that runs on one uses, and the limits the client enforces itself.
#[derive(Clone, Debug, PartialEq)]
pub struct LaunchRequest {
    pub model: String,
    pub time_limit_s: f64,
    pub max_price_usd: Option<f64>,
    /// What the run may do: a writing run's client gets its editing profile.
    pub mode: Option<RunMode>,
    /// The provider a client that runs on one uses; Hermes names it on its command line.
    pub provider: Option<String>,
    /// The reasoning effort the run asked for, already checked against the model's levels. Only Claude Code is given it
    /// (`--effort`), exactly as asked; no other launcher reads it, since no other client's levels are known.
    pub effort: Option<String>,
}

/// What a caller adds to one launch, with the client's home servers already resolved.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LaunchExtras {
    pub mcp_servers: Vec<AttachedServer>,
    /// The MCP servers the client's home declares, which a run with `disable_home_mcp` switches off by name.
    pub home_servers: Vec<String>,
    pub sandbox: Option<SandboxProfile>,
    pub agent: Option<String>,
    pub tools: Vec<String>,
    pub schema: Option<String>,
    /// The one command a writing delegate may run besides its edit tools.
    pub inner_check: Option<String>,
    pub env: BTreeMap<String, String>,
    /// The launch's own home, for a client that runs in one: its variables are set last.
    pub home: Option<RunHome>,
    /// What every client is granted in its sandbox: the grants its plan command carries. A launch without
    /// them has no sandbox, which only a test builds.
    pub confinement: Option<Confinement>,
    /// The session this launch continues (a repair round); a client that cannot resume ignores it.
    pub resume: Option<String>,
    /// The plugin directory in the run's home that declares its language servers: Claude Code's `--plugin-dir`.
    pub lsp_plugin: Option<String>,
    /// The launch may use no tool at all (a Claude Code call that only reads its prompt and answers: the advisor's).
    pub no_tools: bool,
}

/// How the gateway starts one client and reads what it printed.
pub struct ClientLauncher {
    /// The extras this client can apply; one it cannot apply is refused rather than dropped.
    pub extras: &'static [&'static str],
    /// The extras this client applies only under a sandbox profile; one named without `sandbox` is refused rather than dropped.
    pub sandboxed_extras: &'static [&'static str],
    /// The variables this launcher sets itself, which a caller's `extras.env` may not name.
    pub protected_env: &'static [&'static str],
    /// The client's non-interactive launch for one run; `prompt` is the wrapped prompt text.
    pub command: fn(&str, &LaunchRequest, &LaunchPaths, &str, Option<&LaunchExtras>) -> ProcessCommand,
    /// What the client's output (and the report it wrote, where it writes one) says about the run.
    pub read: fn(&str, Option<&Value>) -> ClientOutput,
    /// The file the client writes beside its output that `read` takes as its second argument: Vibe's
    /// `export.json`, Hermes' usage report. `None` for a client that writes none.
    pub report_path: Option<fn(&LaunchPaths) -> String>,
}

/// The launcher of every client a run can be handed to.
pub fn launcher(client: RunClient) -> &'static ClientLauncher {
    match client {
        RunClient::Vibe => &VIBE,
        RunClient::Agy => &AGY,
        RunClient::Claude | RunClient::ClaudePersonal => &CLAUDE,
        RunClient::Opencode => &OPENCODE,
        RunClient::Hermes => &HERMES,
        RunClient::Codex => &CODEX,
    }
}

fn strings(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|part| (*part).to_string()).collect()
}

/// The outer timer for a client with no time limit of its own: the run's limit.
fn limit_ms(input: &LaunchRequest) -> Option<u64> {
    Some((input.time_limit_s * 1000.0) as u64)
}

/// The outer timer for a client that stops itself at the limit: the limit and the grace beyond it.
fn graced_ms(input: &LaunchRequest) -> Option<u64> {
    Some(((input.time_limit_s + OUTER_TIMEOUT_GRACE_S) * 1000.0) as u64)
}

/// The caller's own variables, or none.
fn caller_env(extras: Option<&LaunchExtras>) -> BTreeMap<String, String> {
    extras.map(|extras| extras.env.clone()).unwrap_or_default()
}

/// The client's program and arguments, behind the plan command that carries the launch's grants when it has any.
/// The variables the launch sets, and `key_env`, the one a wrapper reads from the secret store, are passed into the
/// sandbox by name: every other stays out.
fn behind(extras: Option<&LaunchExtras>, input: &LaunchRequest, paths: &LaunchPaths, binary: &str, args: Vec<String>, env: &BTreeMap<String, String>, key_env: Option<&str>) -> Vec<String> {
    let mut words = Vec::new();
    if let Some(confinement) = extras.and_then(|extras| extras.confinement.as_ref()) {
        let names: Vec<String> = env.keys().cloned().chain(key_env.map(str::to_string)).collect();
        words.push(PLAN_PROGRAM.to_string());
        words.extend(confinement.args(input, paths, binary, &names));
    }
    words.push(binary.to_string());
    words.extend(args);
    words
}

/// The variables a launch's own home sets.
fn home_env(extras: Option<&LaunchExtras>) -> BTreeMap<String, String> {
    extras.and_then(|extras| extras.home.as_ref()).map(|home| home.env.clone()).unwrap_or_default()
}

/// The MCP servers a Vibe launch configures: the caller's, in its packet, and
/// each of the home's switched off by name. Vibe joins the servers of every
/// layer by name, so a home server the caller attaches itself is replaced by
/// the caller's, and every other one is replaced with a switched-off entry
/// that never starts.
fn vibe_servers(extras: &LaunchExtras, work_dir: &str) -> Vec<Value> {
    let own = extras.mcp_servers.iter().map(|server| {
        json::object(vec![
            ("args", Value::Arr(server.args.iter().map(|arg| Value::str(arg)).collect())),
            ("command", Value::str(&server.command)),
            ("cwd", Value::str(work_dir)),
            ("name", Value::str(&server.name)),
            ("startup_timeout_sec", Value::Num(MCP_STARTUP_TIMEOUT_S)),
            ("tool_timeout_sec", Value::Num(MCP_TOOL_TIMEOUT_S)),
            ("transport", Value::str("stdio")),
        ])
    });
    let off = extras
        .home_servers
        .iter()
        .filter(|name| !extras.mcp_servers.iter().any(|server| &server.name == *name))
        .map(|name| json::object(vec![("command", Value::str("false")), ("disabled", Value::Bool(true)), ("name", Value::str(name)), ("transport", Value::str("stdio"))]));
    own.chain(off).collect()
}

/// A Vibe run's environment: the caller's own variables, then its isolation and the servers it may reach, which win.
fn vibe_env(extras: Option<&LaunchExtras>, work_dir: &str) -> BTreeMap<String, String> {
    let servers = extras.map(|extras| vibe_servers(extras, work_dir)).unwrap_or_default();
    let mut env = caller_env(extras);
    for (name, value) in VIBE_ENV {
        env.insert(name.to_string(), value.to_string());
    }
    // MCP stays off unless the caller attaches a server of its own; the home's servers are only ever switched off.
    if extras.is_some_and(|extras| !extras.mcp_servers.is_empty()) {
        env.insert("VIBE_ENABLE_MCP".to_string(), "true".to_string());
    }
    if !servers.is_empty() {
        env.insert("VIBE_MCP_SERVERS".to_string(), json::compact(&Value::Arr(servers)));
    }
    env
}

/// Vibe: the wrapped prompt from a file, the agent the caller names (the
/// read-only one, or the writing one for a writing run), the tools the caller
/// allows, and Vibe's own time and price limits. A run that names no agent also
/// names the client model by the alias `models` lists. A run that names an
/// agent leaves the model to that agent's file: Vibe refuses `--model` beside an
/// agent that pins one, so the policy check and the ledger line carry the model
/// the routing named, and the agent file is what runs it. Every
/// launch is the read-only profile: `MISTRAL_API_KEY` and `VIBE_HOME` unset,
/// MCP, subagents and the project's `AGENTS.md` pointer off, and nothing
/// outside the workdir.
fn vibe_command(binary: &str, input: &LaunchRequest, paths: &LaunchPaths, _prompt: &str, extras: Option<&LaunchExtras>) -> ProcessCommand {
    let agent = extras.and_then(|extras| extras.agent.as_deref());
    let mut args = Vec::new();
    if agent.is_none() {
        args.extend(strings(&["--model", &input.model]));
    }
    let default_agent = match (input.mode == Some(RunMode::Write), extras.is_some_and(|extras| extras.inner_check.is_some())) {
        (true, true) => crate::inner_check::VIBE_AGENT,
        (true, false) => WRITE_AGENT,
        (false, _) => READ_ONLY_AGENT,
    };
    // Vibe 3.1 ignores the tool permissions an agent file sets: the approval policy alone decides what runs
    // without asking, and a headless ask is a refusal. The agent's enabled tools still bound what the delegate
    // can call, and the run is confined, so every call it may make is approved.
    args.extend(strings(&["--agent", agent.unwrap_or(default_agent), "--approval-policy", "auto-approve", "--trust", "--workdir", &paths.work_dir, "--output", "streaming"]));
    for tool in extras.map(|extras| extras.tools.as_slice()).unwrap_or_default() {
        args.extend(strings(&["--enabled-tools", tool]));
    }
    args.extend(strings(&["--time-limit", &json::number_text(input.time_limit_s)]));
    if let Some(price) = input.max_price_usd {
        args.extend(strings(&["--max-price", &json::number_text(price)]));
    }
    args.extend(strings(&["--output-dir", &paths.export_dir]));
    let mut env = vibe_env(extras, &paths.work_dir);
    env.extend(home_env(extras));
    let mut vibe_args = strings(&["--prompt-file", &paths.prompt_path]);
    vibe_args.extend(args);
    let confined = extras.is_some_and(|extras| extras.confinement.is_some());
    let words = behind(extras, input, paths, binary, vibe_args, &env, None);
    // A confined launch passes only the variables it names, so `MISTRAL_API_KEY` and the caller's `VIBE_HOME` are
    // already gone; one that is not unsets them, so a Study or private session's never reaches the run.
    let (command, args) = if confined {
        (words[0].clone(), words[1..].to_vec())
    } else {
        // A launch on an account's own key keeps the one it was handed, and unsets the caller's home alone.
        let mut unset = strings(if env.contains_key(VIBE_MODELS) { &VIBE_UNSET[2..] } else { &VIBE_UNSET });
        unset.extend(words);
        ("env".to_string(), unset)
    };
    ProcessCommand { command, args, cwd: Some(paths.work_dir.clone()), env, timeout_ms: graced_ms(input), stdin: None }
}

fn vibe_read(stdout: &str, exported: Option<&Value>) -> ClientOutput {
    vibe_output(stdout, exported)
}

fn vibe_report(paths: &LaunchPaths) -> String {
    join(&[&paths.export_dir, "export.json"])
}

static VIBE: ClientLauncher = ClientLauncher {
    extras: &["agent", "disable_home_mcp", "env", "mcp_servers", "tools"],
    sandboxed_extras: &[],
    protected_env: &VIBE_PROTECTED_ENV,
    command: vibe_command,
    read: vibe_read,
    report_path: Some(vibe_report),
};

/// The reasoning effort a model id names by its last word (`gemini-3.8-flash-high`); medium for an id that names none.
fn effort_of(model: &str) -> &'static str {
    ["low", "medium", "high"].into_iter().find(|effort| model.ends_with(&format!("-{effort}"))).unwrap_or("medium")
}

/// The arguments that give Claude Code the effort the run asked for; none when it asked for none. Codex's launch sets
/// its own `model_reasoning_effort` (`codex_command`); no other client's levels are known, so no other launcher passes one.
fn effort_args(input: &LaunchRequest) -> Vec<String> {
    input.effort.as_deref().map(|effort| crate::effort::option_args("claude", effort)).unwrap_or_default()
}

/// The session settings a read-only agy run gets: every tool family the caller did not name is denied.
fn read_only_settings(tools: &[String]) -> String {
    let deny = AGY_TOOL_FAMILIES.iter().filter(|family| !tools.iter().any(|tool| tool == *family)).map(|family| Value::Str(format!("{family}(*)"))).collect();
    json::compact(&json::object(vec![("permissions", json::object(vec![("deny", Value::Arr(deny))]))]))
}

/// Antigravity. A run with the read-only sandbox profile prints a stream in a
/// fresh sandboxed session, with slash commands off, the schema the caller
/// gives and every tool family it did not name denied. A run without it prints
/// one JSON object in plan mode (accept-edits for a writing run), with the
/// effort its model id names; a plan-mode prompt starts with [`AGY_PLAN_NOTE`]. Its stdin is closed either way.
/// What a read-only Antigravity run is told first: it cannot be asked for permission, so a tool that needs it ends the
/// run with no answer.
pub(crate) const AGY_PLAN_NOTE: &str = "This run cannot ask for permission: a tool call that needs it (a shell command, an MCP server, a file change) is denied and ends the run with no answer. Do not call such a tool; answer from what this message and the files you may read give you.";

/// What a read-only Antigravity run may do without asking: read and search files. A directory the owner never
/// trusted (a delegation worktree) otherwise needs permission even to read, which headless mode denies.
pub(crate) const AGY_PLAN_SETTINGS: &str = r#"{"permissions":{"allow":["read_file(*)","list_dir(*)","grep_search(*)","find_by_name(*)"],"deny":["mcp(*)"]}}"#;

fn agy_command(binary: &str, input: &LaunchRequest, paths: &LaunchPaths, prompt: &str, extras: Option<&LaunchExtras>) -> ProcessCommand {
    let print_timeout = format!("{}s", json::number_text(input.time_limit_s));
    let args = match extras {
        Some(extras) if extras.sandbox == Some(SandboxProfile::ReadOnly) => {
            let mut args = strings(&["-p", prompt, "--output-format", "stream-json", "--model", &input.model, "--print-timeout", &print_timeout, "--disable-slash-commands"]);
            // Its own sandbox is a Seatbelt profile on macOS, which cannot nest inside the launcher's: a confined
            // launch has the launcher's confinement in its place, and the same deny list of tool families.
            if extras.confinement.is_none() {
                args.push("--sandbox".to_string());
            }
            if let Some(schema) = &extras.schema {
                args.extend(strings(&["--json-schema", schema]));
            }
            args.extend(strings(&["--settings", &read_only_settings(&extras.tools)]));
            args
        }
        _ if input.mode == Some(RunMode::Write) => {
            strings(&["--print", prompt, "--model", &input.model, "--output-format", "stream-json", "--effort", effort_of(&input.model), "--mode", "accept-edits", "--print-timeout", &print_timeout, "--settings", AGY_MCP_DENIED])
        }
        _ => {
            // Headless plan mode denies a tool that needs permission and then ends the turn with an empty answer,
            // which a high-effort model reaches by reaching for memory or a shell first; the note keeps it answering.
            let prompt = format!("{AGY_PLAN_NOTE}\n\n{prompt}");
            strings(&["--print", &prompt, "--model", &input.model, "--output-format", "stream-json", "--effort", effort_of(&input.model), "--mode", "plan", "--print-timeout", &print_timeout, "--settings", AGY_PLAN_SETTINGS])
        }
    };
    let mut env = caller_env(extras);
    env.extend(home_env(extras));
    let mut words = behind(extras, input, paths, binary, args, &env, None);
    let command = words.remove(0);
    ProcessCommand { command, args: words, cwd: Some(paths.work_dir.clone()), env, timeout_ms: graced_ms(input), stdin: None }
}

fn agy_read(stdout: &str, _exported: Option<&Value>) -> ClientOutput {
    agy_output(stdout)
}

static AGY: ClientLauncher = ClientLauncher {
    extras: &["env", "sandbox", "schema", "tools"],
    sandboxed_extras: &["schema", "tools"],
    protected_env: &AGY_PROTECTED_ENV,
    command: agy_command,
    read: agy_read,
    report_path: None,
};

/// Claude Code: headless print mode with the prompt on stdin, in plan mode and
/// with the read tools alone, or for a writing run in accept-edits mode with
/// the edit tools besides. No MCP server is loaded (`--strict-mcp-config` with
/// no `--mcp-config`), no skill or slash command, and no auto-memory. It keeps
/// the owner's home: its subscription login is in the keychain, which the confinement lets it ask (a home of
/// its own would sign it out, since the keychain is found through `HOME`). It has no time limit of its
/// own, so the outer timer is the limit.
fn claude_command(binary: &str, input: &LaunchRequest, paths: &LaunchPaths, prompt: &str, extras: Option<&LaunchExtras>) -> ProcessCommand {
    let write = input.mode == Some(RunMode::Write);
    // A writing run with an inner check may run that one command and no other: its pattern has no wildcard.
    let allowed = match extras.and_then(|extras| extras.inner_check.as_deref()) {
        Some(command) if write => format!("Read,Grep,Glob,Edit,Write,Bash({command})"),
        _ if write => "Read,Grep,Glob,Edit,Write".to_string(),
        _ => "Read,Grep,Glob".to_string(),
    };
    let mut args = strings(&["-p", "--model", &input.model, "--output-format", "stream-json", "--verbose", "--permission-mode", if write { "acceptEdits" } else { "plan" }]);
    // A call that may use no tool at all (the advisor's) names an empty tool set, which is how Claude Code turns every built-in tool off.
    if extras.is_some_and(|extras| extras.no_tools) {
        args.extend(strings(&["--tools", ""]));
    } else {
        args.extend(strings(&["--allowedTools", &allowed]));
    }
    args.extend(strings(&["--strict-mcp-config", "--disable-slash-commands"]));
    args.extend(effort_args(input));
    // The language servers of the run, declared by a plugin of its own that holds nothing else.
    if let Some(plugin) = extras.and_then(|extras| extras.lsp_plugin.as_deref()) {
        args.extend(strings(&["--plugin-dir", plugin]));
    }
    // A repair round continues the session of the launch before it.
    if let Some(session) = extras.and_then(|extras| extras.resume.as_deref()) {
        args.extend(strings(&["--resume", session]));
    }
    let mut env = caller_env(extras);
    // A Claude launch signs in with the subscription login alone: an API key, which bills per token, never reaches it.
    for variable in CLAUDE_API_KEY_ENV {
        env.remove(variable);
    }
    env.insert("CLAUDE_CODE_DISABLE_AUTO_MEMORY".to_string(), "1".to_string());
    env.extend(home_env(extras));
    // A run that sets an effort sets it through `--effort` alone: these variables outrank or override it (Claude Code
    // model configuration, 'Set the effort level' and 'Send no effort level'), so none reaches the launch, from the
    // caller or from the run home. A run that sets none keeps what it was given.
    if input.effort.is_some() {
        for variable in CLAUDE_EFFORT_ENV {
            env.remove(variable);
        }
    }
    let mut words = behind(extras, input, paths, binary, args, &env, None);
    let command = words.remove(0);
    ProcessCommand { command, args: words, cwd: Some(paths.work_dir.clone()), env, stdin: Some(prompt.to_string()), timeout_ms: limit_ms(input) }
}

/// The variables that set or replace Claude Code's effort: `CLAUDE_CODE_EFFORT_LEVEL` applies before `--effort`, and an
/// `output_config.effort` in `CLAUDE_CODE_EXTRA_BODY` is sent in the request body.
pub const CLAUDE_EFFORT_ENV: [&str; 2] = ["CLAUDE_CODE_EFFORT_LEVEL", "CLAUDE_CODE_EXTRA_BODY"];

/// The variables that would sign Claude Code in with an API key instead of the subscription login.
pub const CLAUDE_API_KEY_ENV: [&str; 2] = ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN"];

fn claude_read(stdout: &str, _exported: Option<&Value>) -> ClientOutput {
    claude_output(stdout)
}

static CLAUDE: ClientLauncher = ClientLauncher {
    extras: &["env"],
    sandboxed_extras: &[],
    protected_env: &CLAUDE_PROTECTED_ENV,
    command: claude_command,
    read: claude_read,
    report_path: None,
};

/// OpenCode: `opencode run` with the provider/model, JSON events and the
/// prompt as its message. `--standalone` keeps it on a private server rooted
/// in the directory it is started in: left to the background service, a run
/// lands in whatever checkout that service was started in. It has no time
/// limit of its own, so the outer timer is the limit.
///
/// Its options end at `--` before the message: a brief whose own text starts
/// with `-` (a repair round's `---- Your chunk: 1 ----`, say) is then a message
/// and not an option OpenCode refuses.
///
/// A model on one of setup's `litellm-<route>` providers reads its key from `{env:LITELLM_<ROUTE>_KEY}`, which the
/// gateway does not export: the wrapper reads it from the secret store into OpenCode's own environment, as for
/// Hermes, so it is in no argument and no file.
fn opencode_command(binary: &str, input: &LaunchRequest, paths: &LaunchPaths, prompt: &str, extras: Option<&LaunchExtras>) -> ProcessCommand {
    let mut args = strings(&["run", "--standalone", "--model", &input.model, "--format", "json"]);
    // A repair round continues the session of the launch before it.
    if let Some(session) = extras.and_then(|extras| extras.resume.as_deref()) {
        args.extend(strings(&["--session", session]));
    }
    args.extend(strings(&["--", prompt]));
    let (command, args, env) = keyed(crate::models::open_code_provider(&input.model).as_deref().and_then(hermes_key), OPENCODE_KEYED, "opencode-keyed", (input, paths, binary), args, extras);
    ProcessCommand { command, args, cwd: Some(paths.work_dir.clone()), env, timeout_ms: limit_ms(input), stdin: None }
}

/// The command and environment of a client that may read its key from the secret store, in a run home or not. A
/// keyed client runs through a wrapper that reads the key first, with the owner's own environment, so the run
/// home's variables reach the client as `env NAME=value` after the read and never before it.
fn keyed(key_env: Option<String>, script: &str, name: &str, launch: (&LaunchRequest, &LaunchPaths, &str), args: Vec<String>, extras: Option<&LaunchExtras>) -> (String, Vec<String>, BTreeMap<String, String>) {
    let (input, paths, binary) = launch;
    let mut env = caller_env(extras);
    let home = extras.and_then(|extras| extras.home.as_ref());
    let mut all = env.clone();
    all.extend(home_env(extras));
    let mut words = behind(extras, input, paths, binary, args, &all, key_env.as_deref());
    match key_env {
        Some(key_env) => {
            let mut wrapped = strings(&["-c", script, name, SECRET_TOOL, &key_env]);
            if let Some(home) = home {
                wrapped.push("env".to_string());
                wrapped.extend(home.env.iter().map(|(name, value)| format!("{name}={value}")));
            }
            wrapped.extend(words);
            ("/bin/sh".to_string(), wrapped, env)
        }
        None => {
            env = all;
            let command = words.remove(0);
            (command, words, env)
        }
    }
}

/// `HERMES_KEYED` for OpenCode: reads the key named by `$2` with `$1 get`, exports it and runs the rest.
pub(crate) const OPENCODE_KEYED: &str = r#"key=$("$1" get "$2") && [ -n "$key" ] || { echo "opencode: $1 get $2 gave no key" >&2; exit 70; }; export "$2=$key"; shift 2; exec "$@""#;

fn opencode_read(stdout: &str, _exported: Option<&Value>) -> ClientOutput {
    open_code_output(stdout)
}

static OPENCODE: ClientLauncher = ClientLauncher {
    extras: &["env", "mcp_servers", "network_allow", "tools"],
    sandboxed_extras: &[],
    protected_env: &OPENCODE_PROTECTED_ENV,
    command: opencode_command,
    read: opencode_read,
    report_path: None,
};

/// Where a client that writes a report of its own puts it: the run's directory, or the export directory when the caller names none.
pub(crate) fn report_dir(paths: &LaunchPaths) -> &str {
    paths.run_dir.as_deref().unwrap_or(&paths.export_dir)
}

/// Hermes, one-shot: the wrapped prompt as its argument, the client model and
/// the provider this machine allows, and the usage file it writes its own
/// tokens and dollars to. A run on a LiteLLM route is in its own Hermes home
/// (`run_home`), which holds the provider and no MCP server, skill, memory or
/// persona; a run on another provider is in safe mode. It
/// carries the mark that stops it delegating on. It has no time limit of its own, so the outer timer is the
/// limit.
fn hermes_command(binary: &str, input: &LaunchRequest, paths: &LaunchPaths, _prompt: &str, extras: Option<&LaunchExtras>) -> ProcessCommand {
    // The node launcher writes `String(input.provider)`, so a run that names none passes the word `undefined`.
    let provider = input.provider.as_deref().unwrap_or("undefined");
    // The prompt is not an argument: the gateway drives `hermes acp` over its stdin and sends it as `session/prompt`.
    // `--usage-file` stays: a Hermes that writes its estimate there has its dollars read from it.
    let mut args = strings(&["--usage-file", &hermes_report(paths), "-m", &input.model, "--provider", provider]);
    // Hermes has no read-only file toolset, so a read-only run has the web tools alone (no file, terminal, code
    // execution, memory or delegation), and a writing run the file tools besides, with no terminal.
    args.extend(strings(&["-t", if input.mode == Some(RunMode::Write) { HERMES_WRITE_TOOLSETS } else { HERMES_READ_TOOLSETS }]));
    // In its own home Hermes skips the rules and memory it would inject; a provider the owner's home must give (its
    // sign-in is there) runs in safe mode, which loads no config, plugin, memory or MCP server.
    args.push(if hermes_key(provider).is_some() { "--ignore-rules" } else { "--safe-mode" }.to_string());
    args.push("acp".to_string());
    // A LiteLLM route's key is never exported: the wrapper reads it from the secret store into Hermes' own
    // environment, under the name its provider's `key_env` reads, so it is in no argument and no file.
    let (command, args, env) = keyed(hermes_key(provider), HERMES_KEYED, "hermes-keyed", (input, paths, binary), args, extras);
    ProcessCommand { command, args, cwd: Some(paths.work_dir.clone()), env, timeout_ms: graced_ms(input), stdin: None }
}

/// The program that reads a key from the secret store: `agent-kit-secret get <NAME>`, as a LiteLLM provider names it.
pub(crate) const SECRET_TOOL: &str = "agent-kit-secret";

/// Reads the key named by `$2` with `$1 get`, exports it under that name and runs the rest; no key, no run.
pub(crate) const HERMES_KEYED: &str = r#"key=$("$1" get "$2") && [ -n "$key" ] || { echo "hermes: $1 get $2 gave no key" >&2; exit 70; }; export "$2=$key"; shift 2; exec "$@""#;

/// The environment variable of the key a Hermes provider of a LiteLLM route reads (`litellm-<route>`), from the
/// routes the registry mints keys for (a provider a per-harness key names reads that key); `None` for any other provider.
pub(crate) fn hermes_key(provider: &str) -> Option<String> {
    crate::catalog::provider_key(provider.strip_prefix("litellm-")?)
}

fn hermes_read(stdout: &str, usage: Option<&Value>) -> ClientOutput {
    hermes_output(stdout, usage)
}

fn hermes_report(paths: &LaunchPaths) -> String {
    join(&[report_dir(paths), "usage.json"])
}

static HERMES: ClientLauncher = ClientLauncher {
    extras: &["env"],
    sandboxed_extras: &[],
    protected_env: &HERMES_PROTECTED_ENV,
    command: hermes_command,
    read: hermes_read,
    report_path: Some(hermes_report),
};

/// Codex, `exec --json`: non-interactive, the wrapped prompt on stdin, the
/// client model by `-m`, the reasoning effort the run asks for (else the one its id names), and Codex's own
/// sandbox: read-only for a read-only run, workspace-write for a writing one.
/// A writing run also gets `--add-dir` for each git directory the caller names,
/// so its sandbox can write the worktree's git directory and the repository's
/// shared objects and refs, which sit outside the worktree it works in.
/// `--skip-git-repo-check` lets an inline run work in its empty directory.
/// `--ignore-user-config` leaves out the owner's `config.toml`, which holds the MCP servers, plugins and hooks;
/// the sign-in stays in `CODEX_HOME`, because a ChatGPT login rotates its tokens in place and a copy would
/// sign the owner out. It has no time limit of its own, so the outer timer is the limit.
fn codex_command(binary: &str, input: &LaunchRequest, paths: &LaunchPaths, prompt: &str, extras: Option<&LaunchExtras>) -> ProcessCommand {
    let write = input.mode == Some(RunMode::Write);
    // Codex's own sandbox is a Seatbelt profile on macOS, which cannot nest inside the launcher's (`sandbox_apply:
    // Operation not permitted`, ADR-0016): a confined launch turns it off, and the launcher's confinement is the
    // sandbox, holding the writes to the worktree (a writing run) or the run directory and the reads to the
    // working directory, which Codex's own read-only mode never limited.
    let confined = extras.is_some_and(|extras| extras.confinement.is_some());
    let sandbox = match (confined, write) {
        (true, _) => "danger-full-access",
        (false, true) => "workspace-write",
        (false, false) => "read-only",
    };
    // The effort the run asked for (refused earlier when it contradicts the id), else the one the model id names.
    let effort = format!("model_reasoning_effort=\"{}\"", input.effort.as_deref().unwrap_or(effort_of(&input.model)));
    let resume = extras.and_then(|extras| extras.resume.as_deref());
    let mut args = match resume {
        // `codex exec resume` takes neither `-s`, `-C` nor `--add-dir`: the sandbox goes in as configuration, the
        // directory is the process's own, and the prompt is read from stdin (`-`).
        Some(session) => {
            let mut args = strings(&["exec", "resume", session, "--json", "--skip-git-repo-check", "--ignore-user-config", "-m", &input.model, "-c", &effort, "-c", &format!("sandbox_mode=\"{sandbox}\"")]);
            if write && !confined {
                let roots: Vec<String> = paths.git_writable.as_deref().unwrap_or_default().iter().map(|dir| format!("\"{dir}\"")).collect();
                if !roots.is_empty() {
                    args.extend(strings(&["-c", &format!("sandbox_workspace_write.writable_roots=[{}]", roots.join(","))]));
                }
            }
            args.push("-".to_string());
            args
        }
        None => strings(&["exec", "--json", "--skip-git-repo-check", "--ignore-user-config", "-m", &input.model, "-c", &effort, "-s", sandbox, "-C", &paths.work_dir]),
    };
    if write && !confined && resume.is_none() {
        for dir in paths.git_writable.as_deref().unwrap_or_default() {
            args.extend(strings(&["--add-dir", dir]));
        }
    }
    let mut env = caller_env(extras);
    env.extend(home_env(extras));
    let mut words = behind(extras, input, paths, binary, args, &env, None);
    let command = words.remove(0);
    ProcessCommand { command, args: words, cwd: Some(paths.work_dir.clone()), env, stdin: Some(prompt.to_string()), timeout_ms: limit_ms(input) }
}

fn codex_read(stdout: &str, _exported: Option<&Value>) -> ClientOutput {
    codex_output(stdout)
}

static CODEX: ClientLauncher = ClientLauncher {
    extras: &["env"],
    sandboxed_extras: &[],
    protected_env: &CODEX_PROTECTED_ENV,
    command: codex_command,
    read: codex_read,
    report_path: None,
};
