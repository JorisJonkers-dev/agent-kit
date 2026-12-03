//! `shell`: one client, interactively, in a Docker Sandbox of its own.
//!
//! A wrapper (`claude-sbx`, `codex-sbx`, …) runs `model-gateway shell <client>`, and the gateway makes a sandbox for
//! the workspace the owner stands in: the workspace written (so the agent can commit), the repository's hooks and
//! config read-only (so a file it plants there is never what the host runs), the client's state on the sandbox's own
//! disk, and the network reach the client's own hosts need. The sandbox outlives the session, so a second launch in
//! the same workspace reuses it: its mounts, hosts and reach are compared with the record it was made with, and a
//! session that would run under other rules is refused rather than quietly started under the old ones.
//!
//! What the client reads of the owner's configuration is handed over through a seed directory the host fills and
//! mounts read-only, which the sandbox copies to its own disk: the host never writes through a path the sandbox could
//! have moved, and no directory of the owner's is mounted written. The credential goes into a private env file
//! outside every mount, which `sbx exec --env-file` reads and which is removed whatever happens; no value is ever part
//! of an argument list.
//!
//! Nothing here starts a client on the host. Without a terminal, without a working `sbx`, or in a workspace where
//! the account must not reach (the employer's, for every launcher but the work account's), the session is refused
//! with the reason and nothing is made.
//!
//! The read-only hooks and config sit inside the written workspace, which relies on sbx honouring a narrower
//! read-only path within a written one: a version that refuses the nested mount refuses the launch, naming it, rather
//! than letting a session write what the host would run next.

use crate::client_run::ClientRun;
use crate::error::GatewayError;
use crate::git_remote::{identify_repository, parse_remote, RepositoryIdentity};
use crate::json::{self, Value};
use crate::network::{NetworkScope, Reach};
use crate::ports::{FileKind, Files, Git, GitRemote, Process, ProcessCommand, Runtime};
use crate::run::RunClient;
use crate::sandbox::{Mount, SandboxBackend, PLAN_PROGRAM, SANDBOX_VARIABLE};
use crate::sbx_clients;
use crate::sbx_images;
use crate::sbx_launch::{self, SbxLaunch, SBX, SBX_TIMEOUT_MS};
use crate::sha256::sha256_hex;
use crate::state_file::state_dir;
use crate::text::join;
use std::collections::{BTreeMap, HashMap};
use std::io::Write;

/// The directory a session's own state lives in inside the sandbox: the seed is copied there, and the client reads
/// its home from the copy rather than from the read-only mount.
pub const SANDBOX_HOME: &str = "/home/agent/.ak";

/// The file a sandbox's record is kept in, beside its seed.
pub const RECORD_FILE: &str = "launch.json";

/// What the command takes, as a refusal spells it out.
pub const USAGE: &str = "model-gateway shell <client> [--new] [--net REACH] [--allow HOST]... [PATH] [-- ARGS]";

/// What a launch without a terminal on it says: these launchers are the owner's, not a way for an agent to work
/// outside the gateway's own runs.
pub const NO_TERMINAL: &str = "the launchers are for interactive use only: they need a terminal on stdin and stdout, and an agent uses `model-gateway run`, which starts a sandbox of its own and removes it when the run ends";

/// What `claude` says when it has no login of its own to hand in.
const CLAUDE_LOGIN: &str = "claude: no subscription login was found for the work account; sign in with `claude`, or set CLAUDE_CODE_OAUTH_TOKEN from `claude setup-token`";

/// What `vibe` says when the keychain holds no key for it: the session hands its client the one credential the
/// gateway's Vibe runs read, and nothing signs in for it inside the sandbox.
const VIBE_LOGIN: &str = "vibe: no login was found: a session takes Vibe's key from the keychain, which holds none; sign in with `vibe` first";

/// The name the Study account's key is kept under in the secret store, the one checkout's `vibe-study` reads.
const STUDY_KEY: &str = "MISTRAL_STUDY_API_KEY";

/// The organisation whose checkouts the personal launchers never reach, whatever its spelling (`NedapISEP`).
const EMPLOYER_ISEP: &str = "nedapisep";

/// One launcher's client, as its wrapper names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellClient {
    Claude,
    ClaudePersonal,
    Codex,
    Opencode,
    Vibe,
    VibeStudy,
    Hermes,
}

impl ShellClient {
    /// Every client the shell has a launcher for, as the wrappers name them.
    pub const NAMES: [&'static str; 7] = ["claude", "claude-personal", "codex", "opencode", "vibe", "vibe-study", "hermes"];

    /// The launcher's name, as its wrapper and `model-gateway shell` write it.
    pub fn as_str(self) -> &'static str {
        Self::NAMES[self as usize]
    }

    /// The launcher a name is, or `None` for a name that is no launcher at all.
    pub fn parse(name: &str) -> Option<ShellClient> {
        match name {
            "claude" => Some(ShellClient::Claude),
            "claude-personal" => Some(ShellClient::ClaudePersonal),
            "codex" => Some(ShellClient::Codex),
            "opencode" => Some(ShellClient::Opencode),
            "vibe" => Some(ShellClient::Vibe),
            "vibe-study" => Some(ShellClient::VibeStudy),
            "hermes" => Some(ShellClient::Hermes),
            _ => None,
        }
    }

    /// The client a session of it runs: every launcher's name is a run client's, but `vibe-study`, which runs Vibe
    /// against the Study key.
    fn run_client(self) -> RunClient {
        RunClient::parse(self.as_str()).unwrap_or(RunClient::Vibe)
    }

    /// The family a sandbox is named after: the two Vibe launchers share one, so one Vibe home.
    fn family(self) -> &'static str {
        if self == ShellClient::VibeStudy { "vibe" } else { self.as_str() }
    }

    /// Whether a session starts it now; the one client a later slice adds is refused by name until then.
    fn ready(self) -> bool {
        !matches!(self, ShellClient::Hermes)
    }

    /// Whether a session of it may carry the employer's data (owner decision 5): the work account's two launchers
    /// may, and every personal one never does.
    fn employer_allowed(self) -> bool {
        matches!(self, ShellClient::Claude | ShellClient::Codex)
    }
}

/// What the command was asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShellArgs {
    pub client: ShellClient,
    /// Remove the workspace's sandbox first, rather than reuse it.
    pub new: bool,
    pub reach: Reach,
    /// The hosts the owner adds to the reach, as `host` or `host:port`.
    pub allow: Vec<String>,
    /// The workspace the owner named, when the first other word is a directory.
    pub path: Option<String>,
    /// The client's own arguments, from the first word that is neither a flag of ours nor the workspace.
    pub passthrough: Vec<String>,
}

/// Why a name is no launcher of this command, or the refusal that says it never is one.
fn not_a_launcher(name: &str) -> String {
    match name {
        "agy" => "agy: no sandbox can run Antigravity (its sign-in is the macOS login keychain and its state is in the owner's ~/.gemini), so there is no launcher for it".to_string(),
        "vibe-private" => "vibe-private: the Private Memory token must never sit in a sandbox with network reach, so there is no launcher for it".to_string(),
        other => format!("{other} names no client of the shell; it runs {}", ShellClient::NAMES.join(", ")),
    }
}

/// Why a client a later slice adds is refused, or `None` when a session starts it. The refusal names the command
/// that works today, so the wrapper that ran it says so plainly rather than starting nothing.
fn not_ready(client: ShellClient) -> Option<String> {
    (!client.ready()).then(|| format!("{}: its interactive launcher is not there yet; use `model-gateway run` until it is", client.as_str()))
}

/// The arguments of one session: the client, our flags, the workspace when the first other word is a directory, and
/// the client's own words from there. `is_dir` says whether a word names a directory of this machine.
pub fn parse(args: &[String], is_dir: &dyn Fn(&str) -> bool) -> Result<ShellArgs, String> {
    let Some(first) = args.first() else {
        return Err(format!("{USAGE}: it takes a client ({})", ShellClient::NAMES.join(", ")));
    };
    let Some(client) = ShellClient::parse(first) else {
        return Err(not_a_launcher(first));
    };
    let mut parsed = ShellArgs { client, new: false, reach: Reach::Packages, allow: Vec::new(), path: None, passthrough: Vec::new() };
    let mut at = 1;
    while let Some(word) = args.get(at) {
        match word.as_str() {
            "--new" => {
                parsed.new = true;
                at += 1;
            }
            "--net" => {
                let value = args.get(at + 1).ok_or("--net takes a reach: packages or proxy-only")?;
                let reach = Reach::parse(value).ok_or_else(|| format!("{value} is not a network reach; use packages or proxy-only"))?;
                // A session is never handed the open web: these are the owner's launchers, not a research run.
                if reach == Reach::OpenWeb {
                    return Err("a session's reach is at most packages: the launchers do not open the web, and a client that needs another host is given one with --allow".to_string());
                }
                parsed.reach = reach;
                at += 2;
            }
            "--allow" => {
                let value = args.get(at + 1).ok_or("--allow takes a host, as host or host:port")?;
                parsed.allow.push(value.clone());
                at += 2;
            }
            "--" => {
                at += 1;
                break;
            }
            other if is_dir(other) => {
                parsed.path = Some(other.to_string());
                at += 1;
            }
            _ => break,
        }
    }
    parsed.passthrough = args.get(at..).unwrap_or_default().to_vec();
    Ok(parsed)
}

/// Where a session runs: the workspace, with what its repository needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Workspace {
    /// Its real path: the repository's root when it is in one, since that is the smallest directory that holds both
    /// the checkout and the git directory its commits are made in.
    pub path: String,
    /// The owner's home, resolved, which the refusals and the data policy are read against.
    pub home: String,
    /// What the repository's remotes say it is.
    pub identity: RepositoryIdentity,
    pub remotes: Vec<GitRemote>,
    /// The git paths the sandbox reads and never writes: the hooks and config the host would otherwise run.
    pub git_reads: Vec<String>,
    /// The git paths a linked worktree needs written for its commits: the common directory, which holds its objects
    /// and refs. Empty where the workspace's own git directory is inside the workspace.
    pub git_writes: Vec<String>,
}

/// No sandbox is given the owner's home, a directory above it, or a place a client keeps its logins in.
pub fn workspace(files: &dyn Files, git: &dyn Git, env: &HashMap<String, String>, given: Option<&str>) -> Result<Workspace, String> {
    let asked = given.unwrap_or(".");
    let named = files.canonical(asked).ok_or_else(|| format!("the workspace {asked} is not a directory that exists"))?;
    let home = env.get("HOME").filter(|home| !home.is_empty()).map(|home| files.canonical(home).unwrap_or_else(|| home.clone())).unwrap_or_default();
    let root = git.root(&named).map_err(|reason| format!("git did not say where the repository of {named} is ({reason})"))?;
    let path = match &root {
        Some(root) => files.canonical(root).unwrap_or_else(|| root.clone()),
        None => named,
    };
    if let Some(reason) = unsafe_workspace(&path, &home) {
        return Err(reason);
    }
    let remotes = match &root {
        Some(root) => git.remotes(root).map_err(|reason| format!("the remotes of {root} cannot be read ({reason})"))?,
        None => Vec::new(),
    };
    let (git_reads, git_writes) = match &root {
        Some(root) => git_paths(git, &path, root)?,
        None => (Vec::new(), Vec::new()),
    };
    Ok(Workspace { path, home, identity: identify_repository(&remotes), remotes, git_reads, git_writes })
}

/// Whether `path` is `base` or inside it, by whole names and not by a shared prefix. The root holds everything.
fn inside(path: &str, base: &str) -> bool {
    !base.is_empty() && (path == base || path.strip_prefix(base).is_some_and(|rest| rest.starts_with('/') || base.ends_with('/')))
}

/// The client directory `path` is in, when it is one the shell never lets a sandbox write.
fn credential_place(path: &str, home: &str) -> Option<String> {
    let named = |name: &str| format!("{home}/{name}");
    if let Some(name) = [".claude", ".vibe"].into_iter().find(|name| path.starts_with(&named(name))) {
        return Some(named(name));
    }
    [".codex", ".config"].into_iter().map(named).find(|dir| inside(path, dir))
}

/// Why a workspace is never one a session may start in, or `None` when it is fine.
fn unsafe_workspace(path: &str, home: &str) -> Option<String> {
    if home.is_empty() {
        return None;
    }
    if path == home {
        return Some(format!("the workspace is the owner's home ({home}), and a session writes its workspace; run the shell in a project directory"));
    }
    if inside(home, path) {
        return Some(format!("the workspace {path} holds the owner's home, and a session writes its workspace; run the shell in a project directory"));
    }
    credential_place(path, home).map(|place| format!("the workspace {path} is inside {place}, where a client keeps its logins and configuration; run the shell in a project directory"))
}

/// The git paths a session needs: the hook and config files a host would run are read-only, and a linked worktree's
/// common directory is written, which is where its commits put their objects and refs (owner decision 3).
fn git_paths(git: &dyn Git, path: &str, root: &str) -> Result<(Vec<String>, Vec<String>), String> {
    let git_dir = git.git_dir(path).map_err(|reason| format!("the git directory of {path} cannot be read ({reason})"))?;
    let common = git.common_dir(root).map_err(|reason| format!("the common git directory of {root} cannot be read ({reason})"))?;
    if common == git_dir {
        return Ok((vec![join(&[&git_dir, "hooks"]), join(&[&git_dir, "config"])], Vec::new()));
    }
    Ok((vec![join(&[&common, "hooks"]), join(&[&common, "config"])], vec![common]))
}

/// The refusal a personal launcher gives in the employer's repository (owner decision 5), or `Ok(())`.
fn data_policy(client: ShellClient, workspace: &Workspace) -> Result<(), String> {
    if client.employer_allowed() {
        return Ok(());
    }
    match employer(workspace) {
        None => Ok(()),
        Some(where_) => Err(format!("{}: this workspace is the employer's ({where_}), and only the work account's launchers reach it; use `model-gateway shell claude` or `model-gateway shell codex`", client.as_str())),
    }
}

/// What makes a workspace the employer's, or `None`: a nedap remote (`identify_repository`'s own rule), a
/// NedapISEP one (the org no allowlist knows), or a checkout in the employer's project directories.
fn employer(workspace: &Workspace) -> Option<String> {
    if let RepositoryIdentity::DeniedOwner { remote, owner, .. } = &workspace.identity {
        return Some(format!("its remote {remote} is {owner}"));
    }
    for remote in &workspace.remotes {
        let Some(located) = parse_remote(&remote.url) else { continue };
        if located.owner.split('/').any(|segment| segment.eq_ignore_ascii_case(EMPLOYER_ISEP)) {
            return Some(format!("its remote {} is {}/{}", remote.name, located.owner, located.repo));
        }
    }
    let lower = workspace.path.to_lowercase();
    let project = |name: &str| format!("{}/projects/{name}", workspace.home.to_lowercase());
    ["nedap", EMPLOYER_ISEP].into_iter().map(project).find(|dir| inside(&lower, dir)).map(|dir| format!("its path {} is in {dir}", workspace.path))
}

/// The sandbox a workspace's session of `client` runs in: `ak-<family>-<12 hex of the workspace's real path>`. It is
/// not `mg-*`, so orphan pruning leaves it alone, and one workspace always gets the same sandbox.
pub fn sandbox_name(client: ShellClient, workspace: &str) -> String {
    format!("ak-{}-{}", client.family(), &sha256_hex(workspace.as_bytes())[..12])
}

/// The seed directory of a sandbox: what the host fills, which the sandbox copies to its own disk.
pub fn seed_dir(state: &str, name: &str) -> String {
    join(&[state, "shell", name, "seed"])
}

/// The word after a flag in a client's arguments.
fn after<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    args.iter().position(|word| word == flag).and_then(|at| args.get(at + 1)).map(String::as_str)
}

/// The owner's OpenCode config: `$XDG_CONFIG_HOME/opencode/opencode.json`, as `run_home` reads it.
fn owner_config(env: &HashMap<String, String>) -> String {
    let dir = env
        .get("XDG_CONFIG_HOME")
        .filter(|dir| !dir.is_empty())
        .cloned()
        .unwrap_or_else(|| join(&[env.get("HOME").map_or("", String::as_str), ".config"]));
    join(&[&dir, "opencode", "opencode.json"])
}

/// The model the owner's OpenCode config names as its default, or why there is none to run.
fn owner_model(files: &dyn Files, env: &HashMap<String, String>) -> Result<String, String> {
    let path = owner_config(env);
    let parsed = files.read_text(&path).ok().and_then(|text| json::parse(&text).ok());
    let Some(parsed) = parsed else {
        return Err(format!("opencode: {path} cannot be read; name a model with --model <provider>/<model>, or re-run agent-kit setup so it writes the LiteLLM providers there"));
    };
    match parsed.as_object().and_then(|config| config.get("model")).and_then(Value::as_str) {
        Some(model) if !model.is_empty() => Ok(model.to_string()),
        _ => Err(format!("opencode: {path} names no default model; name one with --model <provider>/<model>")),
    }
}

/// The model an OpenCode session runs, resolved and checked: what the owner named, else the config's own default.
fn opencode_model(files: &dyn Files, env: &HashMap<String, String>, args: &[String]) -> Result<String, String> {
    let named = match after(args, "--model").or_else(|| after(args, "-m")) {
        Some(model) => model.to_string(),
        None => owner_model(files, env)?,
    };
    resolve_opencode_model(&named)
}

/// Why a model cannot run a session, or the model it runs as. OpenCode's own `opencode-go/<id>` names no LiteLLM
/// proxy address, which the sandbox requires, so it runs on the LiteLLM route of the same model, exactly as a
/// gateway run rewrites it (owner decision 1). A `litellm-<route>` model and one of OpenCode's free models run as
/// named; anything else would reach a provider whose sign-in is in the owner's `opencode.db`, which a session never
/// reads, so it is refused.
fn resolve_opencode_model(model: &str) -> Result<String, String> {
    if let Some(target) = crate::go_route::litellm_name(model) {
        return Ok(target);
    }
    let litellm = crate::models::open_code_provider(model).is_some_and(|provider| provider.starts_with("litellm-"));
    if litellm || crate::run::is_zen_free(model) {
        return Ok(model.to_string());
    }
    Err(format!(
        "opencode: {model} is not a model a session runs; it runs a LiteLLM route (litellm-<route>/<model>) or one of OpenCode's free models (opencode/<model>-free), and OpenCode's own sign-in is in the owner's opencode.db, which a session never reads"
    ))
}

/// What the seed gives the session: the variables the client reads its home from, the login the host's copy holds,
/// the words its command line needs first, and the model an OpenCode session was resolved to.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Seed {
    pub env: Vec<(String, String)>,
    /// The login the seed holds a copy of: the owner's file, and the copy in the seed.
    pub login: Option<(String, String)>,
    pub args: Vec<String>,
    /// The model an OpenCode session runs, which replaces any `--model` the owner named (a Go model is rewritten).
    pub model: Option<String>,
}

/// Fills the seed with what the client copies into its own home in the sandbox.
fn fill_seed(files: &dyn Files, env: &HashMap<String, String>, client: ShellClient, model: Option<&str>, seed: &str) -> Result<Seed, String> {
    match client {
        ShellClient::ClaudePersonal => personal_seed(files, env, seed),
        ShellClient::Codex => codex_seed(files, env, seed),
        ShellClient::Opencode => opencode_seed(files, env, model.unwrap_or_default(), seed),
        ShellClient::Vibe | ShellClient::VibeStudy => vibe_seed(files, env, seed),
        // The work account's Claude Code needs nothing of the owner's: its state is the sandbox's, and its login comes
        // in the env file.
        _ => Ok(Seed::default()),
    }
}

/// The personal account's seed: a copy of its overlay, which its launch passes as `--settings`, and nothing else of
/// it. A profile that has no overlay is refused rather than started without the guard it holds.
fn personal_seed(files: &dyn Files, env: &HashMap<String, String>, seed: &str) -> Result<Seed, String> {
    // The login was found under this home a moment ago, so a session without one never gets this far.
    let overlay = join(&[&crate::claude_accounts::personal_dir(env).unwrap_or_default(), "agent-kit-profile.settings.json"]);
    let text = files.read_text(&overlay).map_err(|_| format!("claude-personal: {overlay} is not there; re-run agent-kit setup, which writes the profile's overlay"))?;
    let copy = join(&[seed, "agent-kit-profile.settings.json"]);
    files.write_private(&copy, &text).map_err(|error| format!("claude-personal: the profile's overlay could not be copied into {seed} ({})", error.message))?;
    Ok(Seed { args: vec!["--settings".to_string(), join(&[SANDBOX_HOME, "agent-kit-profile.settings.json"])], ..Seed::default() })
}

/// Codex's seed: the copy of its `auth.json` it signs in from, in the home the sandbox copies to its own disk.
fn codex_seed(files: &dyn Files, env: &HashMap<String, String>, seed: &str) -> Result<Seed, String> {
    let home = crate::run_home::prepare_codex(files, env, seed)?;
    Ok(Seed { env: vec![("CODEX_HOME".to_string(), SANDBOX_HOME.to_string())], login: home.login, ..Seed::default() })
}

/// OpenCode's seed: the session's own config, with the one provider its model names and no rule that narrows its
/// tools (the sandbox is the boundary), and the variables that put OpenCode's config, cache and data under the
/// sandbox's own copy. Its data directory is the sandbox's, never the owner's, where `opencode.db` holds the sign-in
/// of every provider a session does not run.
fn opencode_seed(files: &dyn Files, env: &HashMap<String, String>, model: &str, seed: &str) -> Result<Seed, String> {
    let provider = crate::models::open_code_provider(model);
    let entry = match provider.as_deref() {
        Some(name) if name.starts_with("litellm-") => Some((name, crate::run_home::opencode_provider(files, env, name, model)?)),
        _ => None,
    };
    let config = join(&[seed, "opencode.json"]);
    let text = format!("{}\n", json::pretty(&crate::run_home::opencode_config_open(entry)));
    files.write_private(&config, &text).map_err(|error| format!("opencode: cannot write the session's config {config}: {}", error.message))?;
    let inside = |name: &str| join(&[SANDBOX_HOME, name]);
    let env = [
        ("OPENCODE_CONFIG", inside("opencode.json")),
        ("OPENCODE_CONFIG_CONTENT", "{}".to_string()),
        ("OPENCODE_DISABLE_AUTOUPDATE", "1".to_string()),
        ("OPENCODE_DISABLE_CLAUDE_CODE", "1".to_string()),
        ("OPENCODE_DISABLE_PROJECT_CONFIG", "1".to_string()),
        ("OPENCODE_CONFIG_DIR", inside(".config/opencode")),
        ("XDG_CONFIG_HOME", inside(".config")),
        ("XDG_DATA_HOME", inside(".local/share")),
        ("XDG_STATE_HOME", inside(".local/state")),
        ("XDG_CACHE_HOME", inside(".cache")),
    ]
    .into_iter()
    .map(|(name, value)| (name.to_string(), value))
    .collect();
    Ok(Seed { env, model: Some(model.to_string()), ..Seed::default() })
}

/// Vibe's seed: the gateway's own Vibe home (a copy of the owner's `config.toml` and agent files), pointed at the
/// sandbox's copy of it, with MCP off as every Vibe run has it.
fn vibe_seed(files: &dyn Files, env: &HashMap<String, String>, seed: &str) -> Result<Seed, String> {
    crate::run_home::prepare_vibe(files, env, seed)?;
    let env = vec![
        ("VIBE_HOME".to_string(), join(&[SANDBOX_HOME, "vibe"])),
        ("VIBE_ENABLE_MCP".to_string(), "false".to_string()),
    ];
    Ok(Seed { env, ..Seed::default() })
}

/// What a sandbox mounts: the workspace written (it is what the agent commits in), the seed read-only, and the git
/// paths a commit needs.
fn mounts_of(workspace: &Workspace, seed: &str) -> Vec<Mount> {
    let mount = |path: &str, read_only: bool| Mount { path: path.to_string(), read_only };
    let mut mounts = vec![mount(&workspace.path, false), mount(seed, true)];
    mounts.extend(workspace.git_reads.iter().map(|path| mount(path, true)));
    mounts.extend(workspace.git_writes.iter().map(|path| mount(path, false)));
    mounts
}

/// The words a client starts with: the sandbox is the boundary, so its own approvals and its own sandbox are off.
/// OpenCode's allow-all config is that boundary instead, so it takes no flag; Vibe 3.1 ignores the tool permissions
/// an agent file sets and asks by default, so its approval policy is what makes a session usable.
fn bypass(client: ShellClient) -> &'static [&'static str] {
    match client {
        ShellClient::Claude | ShellClient::ClaudePersonal => &["--dangerously-skip-permissions"],
        ShellClient::Codex => &["--dangerously-bypass-approvals-and-sandbox"],
        ShellClient::Vibe | ShellClient::VibeStudy => &["--approval-policy", "auto-approve"],
        _ => &[],
    }
}

/// The owner's own arguments without the model, which a session names itself: an OpenCode Go model is the LiteLLM
/// route runs use, and a second `--model` would override it.
fn without_model(args: &[String]) -> Vec<String> {
    let mut kept = Vec::new();
    let mut at = 0;
    while let Some(word) = args.get(at) {
        if word == "--model" || word == "-m" {
            at += 2;
            continue;
        }
        kept.push(word.clone());
        at += 1;
    }
    kept
}

/// The words after the plan command's `--`: the client's own program (the first word is where the plan finds the client
/// it runs), the bypass its sandbox makes safe, what the seed adds, then the owner's own.
fn client_words(parsed: &ShellArgs, seeded: &Seed) -> Vec<String> {
    let program = sbx_launch::program_of(parsed.client.run_client()).unwrap_or_default();
    let mut words = vec![program.to_string()];
    words.extend(bypass(parsed.client).iter().map(|word| (*word).to_string()));
    words.extend(seeded.args.iter().cloned());
    match &seeded.model {
        Some(model) => {
            words.extend(["--model".to_string(), model.clone()]);
            words.extend(without_model(&parsed.passthrough));
        }
        None => words.extend(parsed.passthrough.iter().cloned()),
    }
    words
}

/// The variables a session passes in, by name: the login, what the seed sets, and the terminal's own, so the client
/// draws the screen the owner has.
fn session_values(credential: &Option<(String, String)>, seeded: &Seed, env: &HashMap<String, String>) -> BTreeMap<String, String> {
    let mut values: BTreeMap<String, String> = BTreeMap::new();
    values.extend(credential.clone());
    values.extend(seeded.env.iter().cloned());
    for name in ["TERM", "COLORTERM"] {
        if let Some(value) = env.get(name).filter(|value| !value.is_empty()) {
            values.insert(name.to_string(), value.clone());
        }
    }
    values
}

/// The plan command of a session: its grants, the variables it passes by name, and the client's own words after `--`.
/// It is read for the sandbox's mounts and rules, never run.
fn plan_command(cwd: &str, mounts: &[Mount], values: BTreeMap<String, String>, words: &[String]) -> ProcessCommand {
    let mut args = vec!["grants".to_string()];
    for mount in mounts {
        args.push(if mount.read_only { "--read".to_string() } else { "--write".to_string() });
        args.push(mount.path.clone());
    }
    for name in values.keys() {
        args.push("--env".to_string());
        args.push(name.clone());
    }
    args.push("--".to_string());
    args.extend(words.iter().cloned());
    ProcessCommand { command: PLAN_PROGRAM.to_string(), args, cwd: Some(cwd.to_string()), env: values, timeout_ms: None, stdin: None }
}

/// The login a session hands its client, read the way a launch reads it: Claude Code's subscription token from the
/// account that launcher is, Vibe's key from the keychain, and nothing for Codex, which signs in from the copy of its
/// `auth.json`. OpenCode's LiteLLM key is the route's, read from the secret store as a run's wrapper reads it; its
/// free models need none. The Study account's key is its own, never the personal one.
fn session_credential(client: ShellClient, runtime: &Runtime, model: Option<&str>) -> Result<Option<(String, String)>, String> {
    if client == ShellClient::Opencode {
        return opencode_credential(runtime, model);
    }
    if client == ShellClient::VibeStudy {
        return study_credential(runtime);
    }
    let run = ClientRun { process: runtime.process.as_ref(), files: runtime.files.as_ref(), clock: runtime.clock.as_ref(), env: &runtime.env };
    let credential = run.credential_for(client.run_client()).map_err(|error| error.message)?;
    match (client, credential) {
        (_, Some(pair)) => Ok(Some(pair)),
        (ShellClient::Claude, None) => Err(CLAUDE_LOGIN.to_string()),
        (ShellClient::Vibe, None) => Err(VIBE_LOGIN.to_string()),
        _ => Ok(None),
    }
}

/// The key a session on a LiteLLM route reads, under the name the route's own key has; none for one of OpenCode's
/// free models, which sign in as nobody.
fn opencode_credential(runtime: &Runtime, model: Option<&str>) -> Result<Option<(String, String)>, String> {
    let Some(key) = model.and_then(crate::models::open_code_provider).as_deref().and_then(crate::launchers::hermes_key) else {
        return Ok(None);
    };
    let value = sbx_launch::read_key(runtime.process.as_ref(), &key).map_err(|error| format!("opencode: {}", error.message))?;
    Ok(Some((key, value)))
}

/// The Study account's key, handed to Vibe as `MISTRAL_API_KEY`; the personal key is never read for it.
fn study_credential(runtime: &Runtime) -> Result<Option<(String, String)>, String> {
    let value = sbx_launch::read_key(runtime.process.as_ref(), STUDY_KEY).map_err(|error| format!("vibe-study: {}; sign in with `vibe-study --login`", error.message))?;
    Ok(Some(("MISTRAL_API_KEY".to_string(), value)))
}

/// The config a session's client reaches its provider through: the copy in its seed, which `translate` reads for the
/// hosts the sandbox allows. A client whose hosts are fixed has none to read.
fn route_config(files: &dyn Files, client: ShellClient, seed: &str) -> Result<String, String> {
    if sbx_clients::fixed_hosts(client.run_client()).is_some() {
        return Ok(String::new());
    }
    let path = sbx_launch::config_path(client.run_client(), seed);
    files.read_text(&path).map_err(|error| format!("{}: the session's config {path} cannot be read ({})", client.as_str(), error.message))
}

/// Rewrites the seed's config where its route is a loopback address, which the sandbox reaches as the host's: the
/// sandbox copies the seed, so the copy it reads names the host it can reach.
fn rewrite_route(files: &dyn Files, client: ShellClient, seed: &str, route_text: &str) -> Result<(), String> {
    let Some(rewritten) = sbx_launch::rewritten_config(client.run_client(), route_text) else {
        return Ok(());
    };
    let path = sbx_launch::config_path(client.run_client(), seed);
    files.write_private(&path, &rewritten).map_err(|error| format!("{}: the session's config {path} could not be rewritten for the sandbox ({})", client.as_str(), error.message))
}

/// What a dry run says instead of starting: the sandbox the session would make, its mounts and its hosts, read
/// without a single `sbx` call and without a credential.
fn plan_text(client: ShellClient, name: &str, mounts: &[Mount], allow: &[String], reach: Reach) -> String {
    let mounted: Vec<String> = mounts.iter().map(Mount::arg).collect();
    format!(
        "{}: not started ({}={}); the sandbox {name} would mount {} and reach {} at {}",
        client.as_str(),
        SANDBOX_VARIABLE,
        SandboxBackend::SbxDryRun.as_str(),
        mounted.join(", "),
        reach.as_str(),
        allow.join(",")
    )
}

/// What a sandbox was made with, so a later session in the same workspace can compare its own rules with them.
#[derive(Clone, Debug, PartialEq, Eq)]
struct LaunchRecord {
    mounts: Vec<String>,
    allow: Vec<String>,
    reach: String,
}

impl LaunchRecord {
    /// The record of the sandbox `sbx` describes.
    fn of(sbx: &SbxLaunch) -> LaunchRecord {
        LaunchRecord { mounts: sbx.plan.mounts.iter().map(Mount::arg).collect(), allow: sbx.allow.clone(), reach: sbx.reach.clone() }
    }

    /// What it holds, for a refusal that says how the rules differ.
    fn describe(&self) -> String {
        format!("mounts {}, hosts {} and reach {}", self.mounts.join(","), self.allow.join(","), self.reach)
    }

    fn to_json(&self) -> Value {
        json::object(vec![
            ("mounts", texts(&self.mounts)),
            ("allow", texts(&self.allow)),
            ("reach", Value::str(&self.reach)),
        ])
    }

    /// The record a file holds, or `None` when it holds none.
    fn of_json(value: &Value) -> Option<LaunchRecord> {
        let object = value.as_object()?;
        Some(LaunchRecord { mounts: texts_of(object.get("mounts")?)?, allow: texts_of(object.get("allow")?)?, reach: object.get("reach")?.as_str()?.to_string() })
    }
}

fn texts(items: &[String]) -> Value {
    Value::Arr(items.iter().map(|item| Value::str(item)).collect())
}

fn texts_of(value: &Value) -> Option<Vec<String>> {
    let Value::Arr(items) = value else {
        return None;
    };
    items.iter().map(|item| item.as_str().map(str::to_string)).collect()
}

/// The record a sandbox's own file holds, or why it holds none.
fn read_record(files: &dyn Files, path: &str) -> Result<LaunchRecord, String> {
    let text = files.read_text(path).map_err(|error| format!("its record {path} cannot be read ({})", error.message))?;
    let parsed = json::parse(&text).map_err(|reason| format!("its record {path} does not parse ({reason})"))?;
    LaunchRecord::of_json(&parsed).ok_or_else(|| format!("its record {path} holds no mounts, hosts and reach"))
}

fn write_record(files: &dyn Files, path: &str, record: &LaunchRecord) -> Result<(), String> {
    files.write_private(path, &format!("{}\n", json::pretty(&record.to_json()))).map_err(|error| format!("the record {path} was not written ({})", error.message))
}

/// The sandboxes this machine has, from `sbx ls -q`; a listing that cannot be had refuses the launch and names the
/// install, since without it nothing can be told apart from a sandbox an earlier session kept.
fn sbx_listing(process: &dyn Process) -> Result<String, String> {
    match process.exec(SBX, &["ls", "-q"], Some(SBX_TIMEOUT_MS)) {
        Ok(result) if result.exit_code == 0 && !result.timed_out => Ok(result.stdout),
        Ok(result) => Err(format!("sbx ls -q exited {} ({}), so the sandboxes of this machine cannot be listed; install and sign in with {}", result.exit_code, result.stderr.trim(), sbx_launch::SBX_INSTALL)),
        Err(reason) => Err(format!("sbx ls -q did not run ({reason}); install and sign in with {}", sbx_launch::SBX_INSTALL)),
    }
}

/// The `sbx exec` that copies the seed onto the sandbox's own disk: the mount is read-only, so the sandbox does the
/// copying and nothing the client writes can reach the host through it.
fn copy_in(name: &str, seed: &str) -> Vec<String> {
    let script = format!("mkdir -p {SANDBOX_HOME} && cp -R \"$1\"/. {SANDBOX_HOME}/");
    ["exec", name, "sh", "-c", &script, "sh", seed].iter().map(|word| (*word).to_string()).collect()
}

/// `sbx exec` on the caller's own terminal: `-t` gives the client the screen it draws, and `-i` its stdin.
fn terminal_exec(sbx: &SbxLaunch) -> Vec<String> {
    let mut args = sbx.exec_args();
    args.insert(2, "-t".to_string());
    args
}

/// Reads the login Codex refreshed in the sandbox back out, and puts its tokens in the owner's file when they
/// changed, using the seed's copy as the file `sync_login` reads. The host never reads through a path the sandbox
/// could have moved, so it is a `cat` of one path inside it.
fn refresh_login(process: &dyn Process, files: &dyn Files, name: &str, copy: &str, owner: &str, seed: Option<&str>) -> Result<(), String> {
    let inside = join(&[SANDBOX_HOME, "auth.json"]);
    let fresh = match process.exec(SBX, &["exec", name, "cat", &inside], Some(SBX_TIMEOUT_MS)) {
        Ok(result) if result.exit_code == 0 && !result.timed_out => result.stdout,
        Ok(result) => return Err(format!("the login codex refreshed in the sandbox could not be read back (sbx exec exited {})", result.exit_code)),
        Err(reason) => return Err(format!("the login codex refreshed in the sandbox could not be read back ({reason})")),
    };
    if seed == Some(fresh.as_str()) {
        return Ok(());
    }
    files.write_private(copy, &fresh).map_err(|error| format!("the login codex refreshed in the sandbox could not be taken out ({})", error.message))?;
    crate::run_home::sync_login(files, owner, copy)
}

/// Removes the seed's copy of a login once the session has read it, and says so when it stays.
fn drop_login(files: &dyn Files, seeded: &Seed) -> Option<String> {
    let (_, copy) = seeded.login.as_ref()?;
    files.remove(copy).err().map(|error| format!("the seed's copy of the login {copy} was not removed ({})", error.message))
}

/// The secret-store lookup a shell session gives the sandbox: none. A session signs in inside the sandbox, so no
/// launch plan of the shell's names a key; one that did is refused rather than read.
pub(crate) fn no_key(key: &str) -> Result<String, GatewayError> {
    Err(GatewayError::new("sandbox-unsupported", format!("the shell reads no key from the secret store ({key})")))
}

/// A `GatewayError`'s message, for a caller that reports text alone.
fn message_of(error: GatewayError) -> String {
    error.message
}

/// One session: the client's own exit code, and what could not be done around it.
pub struct Outcome {
    pub code: i32,
    pub warnings: Vec<String>,
}

/// One session, from the workspace to the client's exit code.
fn launch(parsed: &ShellArgs, runtime: &Runtime) -> Result<Outcome, String> {
    let (files, process, env) = (runtime.files.as_ref(), runtime.process.as_ref(), &runtime.env);
    let client = parsed.client;
    // What the session runs in, and what it must never be: a personal launcher in the employer's repository is
    // refused here, before anything is read or made.
    let workspace = workspace(files, runtime.git.as_ref(), env, parsed.path.as_deref())?;
    data_policy(client, &workspace)?;
    // An OpenCode session's model is read before anything is asked of sbx: a model no route carries is refused with
    // nothing made.
    let model = match client {
        ShellClient::Opencode => Some(opencode_model(files, env, &parsed.passthrough)?),
        _ => None,
    };
    let state = state_dir(env).map_err(|error| error.message)?;
    let name = sandbox_name(client, &workspace.path);
    let dir = join(&[&state, "shell", &name]);
    let seed = seed_dir(&state, &name);
    let mounts = mounts_of(&workspace, &seed);
    let scope = NetworkScope { reach: parsed.reach, ..NetworkScope::default() };
    let backend = SandboxBackend::select(env).map_err(|error| error.message)?;
    if backend == SandboxBackend::SbxDryRun {
        // A dry run is the plan alone: no sbx call, no credential, nothing made.
        let allow = sbx_clients::fixed_hosts(client.run_client()).unwrap_or_default();
        return Err(plan_text(client, &name, &mounts, &allow, parsed.reach));
    }
    if backend.is_host() {
        return Err(format!("{}: a session runs in Docker Sandboxes only, and {}={} names no sandbox; unset it", client.as_str(), SANDBOX_VARIABLE, backend.as_str()));
    }
    // An `sbx` that is missing or signed out is refused before a login is looked for, naming the install.
    sbx_launch::preflight(process, &scope).map_err(message_of)?;
    let listed = sbx_listing(process)?;
    // A sandbox an earlier session kept is read before a login is: what it was made with decides whether this session
    // may run in it at all, so a record that cannot be read refuses the session instead of a login being sought.
    let record_path = join(&[&dir, RECORD_FILE]);
    let held = if !parsed.new && listed.lines().any(|line| line.trim() == name) {
        Some(read_record(files, &record_path).map_err(|reason| format!("the sandbox {name} is there but {reason}; use --new to remake it"))?)
    } else {
        None
    };
    let credential = session_credential(client, runtime, model.as_deref())?;
    // The seed is made new for every session: what an earlier one refreshed went back to the owner's file, and a
    // session never reads what another one left there.
    files.remove(&seed).map_err(|error| format!("the seed {seed} could not be remade ({})", error.message))?;
    files.mkdir_all(&seed).map_err(|error| format!("the seed {seed} could not be made ({})", error.message))?;
    let seeded = fill_seed(files, env, client, model.as_deref(), &seed)?;
    let seed_login = seeded.login.as_ref().and_then(|(_, copy)| files.read_text(copy).ok());
    let route_text = route_config(files, client, &seed)?;
    let command = plan_command(&workspace.path, &mounts, session_values(&credential, &seeded, env), &client_words(parsed, &seeded));
    let mut sbx = sbx_launch::translate(client.run_client(), &name, &command, &route_text, &no_key)
        .map_err(message_of)?;
    let (reference, mut warnings) = sbx_images::ensure(process, files, runtime.clock.as_ref(), env, client.run_client().as_str()).map_err(|error| error.message)?;
    sbx.image = reference;
    sbx.env_file = join(&[&dir, &format!("env-{}", std::process::id())]);
    sbx_launch::apply_network(&mut sbx, process, files, env, &scope, &parsed.allow, &join(&[&seed, "packages.npmrc"])).map_err(|error| error.message)?;
    rewrite_route(files, client, &seed, &route_text)?;
    // `--new` remakes the sandbox: whatever holds its name goes first, and the record with it.
    if parsed.new {
        let _ = process.exec(SBX, &["rm", "--force", &name], Some(SBX_TIMEOUT_MS));
    }
    let record = LaunchRecord::of(&sbx);
    if let Some(held) = held {
        if held != record {
            return Err(format!("the sandbox {name} was made with other rules ({}); use --new to remake it", held.describe()));
        }
        // A sandbox keeps its rules across sessions, so they are put back: a reach changed by hand is undone here.
        sbx_launch::sbx_call(process, &sbx.policy_args())?;
        if let Some(args) = sbx.deny_args() {
            sbx_launch::sbx_call(process, &args)?;
        }
        if let Some(args) = sbx.secret_args() {
            sbx_launch::store_key(process, &sbx, &args)?;
        }
    } else {
        let made = sbx_launch::sbx_call(process, &sbx.create_args())
            .and_then(|()| sbx_launch::sbx_call(process, &sbx.policy_args()))
            .and_then(|()| sbx.deny_args().map_or(Ok(()), |args| sbx_launch::sbx_call(process, &args)))
            .and_then(|()| sbx.secret_args().map_or(Ok(()), |args| sbx_launch::store_key(process, &sbx, &args)));
        if let Err(reason) = made {
            // A sandbox that did not come up whole is removed rather than left holding part of its rules.
            let _ = process.exec(SBX, &["rm", "--force", &name], Some(SBX_TIMEOUT_MS));
            return Err(format!("{reason}; the sandbox {name} was removed"));
        }
        // A sandbox nothing remembers is no sandbox: one whose record was not written is removed with it.
        if let Err(reason) = write_record(files, &record_path, &record) {
            let _ = process.exec(SBX, &["rm", "--force", &name], Some(SBX_TIMEOUT_MS));
            return Err(format!("{reason}; the sandbox {name} was removed"));
        }
    }
    sbx_launch::sbx_call(process, &copy_in(&name, &seed))?;
    // The variables go to a file only the owner reads, which no mount holds, and the client reads them from there.
    let ran = sbx_launch::write_env_file(files, &sbx).and_then(|()| {
        let command = ProcessCommand { command: SBX.to_string(), args: terminal_exec(&sbx), cwd: None, env: BTreeMap::new(), timeout_ms: None, stdin: None };
        process.attach(&command)
    });
    warnings.extend(files.remove(&sbx.env_file).err().map(|error| format!("the session's env file {} was not removed ({})", sbx.env_file, error.message)));
    let code = match ran {
        Ok(code) => code,
        Err(reason) => {
            warnings.extend(drop_login(files, &seeded));
            return Err(with_warnings(&reason, &warnings));
        }
    };
    if let Some((owner, copy)) = &seeded.login {
        // Codex rotates its tokens in its own copy, and only there: what changed goes back to the owner's file, which
        // the host writes itself.
        if let Err(warning) = refresh_login(process, files, &name, copy, owner, seed_login.as_deref()) {
            warnings.push(warning);
        }
    }
    warnings.extend(drop_login(files, &seeded));
    Ok(Outcome { code, warnings })
}

/// A refusal with what could not be done around it after it.
fn with_warnings(reason: &str, warnings: &[String]) -> String {
    if warnings.is_empty() { reason.to_string() } else { format!("{reason}; {}", warnings.join("; ")) }
}

/// Whether `path` is a directory a session can start in.
fn is_dir(files: &dyn Files, path: &str) -> bool {
    matches!(files.kind(path), Ok(FileKind::Dir))
}

/// `model-gateway shell`: one session, on the caller's terminal.
pub fn run(args: &[String], runtime: &Runtime, terminal: bool, err: &mut dyn Write) -> i32 {
    let parsed = match parse(args, &|path| is_dir(runtime.files.as_ref(), path)) {
        Ok(parsed) => parsed,
        Err(message) => return refuse(err, &message),
    };
    if !terminal {
        return refuse(err, NO_TERMINAL);
    }
    if let Some(message) = not_ready(parsed.client) {
        return refuse(err, &message);
    }
    match launch(&parsed, runtime) {
        Ok(outcome) => {
            for warning in &outcome.warnings {
                let _ = writeln!(err, "model-gateway shell: {warning}");
            }
            outcome.code
        }
        Err(message) => refuse(err, &message),
    }
}

/// One line for the owner, and the status a refusal exits with.
fn refuse(err: &mut dyn Write, message: &str) -> i32 {
    let _ = writeln!(err, "model-gateway shell: {message}");
    1
}
