//! The gateway's launch path, for a caller inside this process: it builds the
//! client's command with the caller's extras, runs it, and reads what the
//! client exported. A caller that parses its own output, as critique does,
//! reads `result` and `exported`; a delegation reads `output` too.

use crate::client_confine::Confinement;
use crate::error::GatewayError;
use crate::extras::{RunExtras, EXTRA_NAMES};
use crate::home_mcp::home_mcp_servers;
use crate::json::{self, Value};
use crate::launchers::{launcher, LaunchExtras, LaunchPaths, LaunchRequest};
use crate::outputs::ClientOutput;
use crate::ports::{Clock, Ending, Files, LaunchWatch, Launched, Process, ProcessCommand, ProcessResult, Unwatched};
use crate::text::join;
use crate::run::RunClient;
use crate::network::NetworkScope;
use crate::sandbox::{dry_run, SandboxBackend};
use crate::sbx_images;
use crate::sbx_launch;
use crate::run_home::{sync_login, prepare_codex, prepare_hermes, prepare_opencode_attached, prepare_tmp, prepare_vibe, run_home_dir_of, RunHome};
use std::collections::HashMap;

/// The longest a keychain read may take: it may be locked, and an unattended run must not wait on a dialog.
const KEYCHAIN_TIMEOUT_MS: u64 = 15_000;

/// The Vibe tools that load on demand through `search_tool_functions`, which `--enabled-tools` filters out along with them.
const VIBE_ON_DEMAND_TOOLS: [&str; 2] = ["web_search", "web_fetch"];

/// One client launch, as a caller inside this process asks for it: its own prompt, its own directory, its own extras.
#[derive(Clone, Debug)]
pub struct ClientRunRequest {
    pub launch: LaunchRequest,
    pub binary: String,
    pub client: RunClient,
    /// The prompt text, which the client reads from `paths.prompt_path` or from its arguments.
    pub prompt: String,
    pub paths: LaunchPaths,
    /// What the caller adds to the client's command; none when it adds nothing.
    pub extras: RunExtras,
}

/// What one client launch came to: the process's own result, what it exported, and what its output says.
#[derive(Clone, Debug, PartialEq)]
pub struct ClientRunOutcome {
    pub result: ProcessResult,
    /// How the client's process ended past its exit code: the signal that ended it, a stop it was given.
    pub ending: Ending,
    /// Parsed `export.json`, or `None` when the client wrote none or it does not parse.
    pub exported: Option<Value>,
    pub output: ClientOutput,
    /// What the launch could not clean up: a run home that was not removed still holds what the run needed.
    pub warnings: Vec<String>,
}

/// Why a launch did not come to an outcome: the gateway refused it, or the
/// client's program could not be started.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClientRunError {
    Gateway(GatewayError),
    /// The platform's words for a program that would not start.
    Spawn(String),
}

impl From<GatewayError> for ClientRunError {
    fn from(error: GatewayError) -> Self {
        ClientRunError::Gateway(error)
    }
}

/// Whether the caller named the extra.
fn names(extras: &RunExtras, name: &str) -> bool {
    match name {
        "agent" => extras.agent.is_some(),
        "disable_home_mcp" => extras.disable_home_mcp.is_some(),
        "env" => extras.env.is_some(),
        "mcp_servers" => extras.mcp_servers.is_some(),
        "network_allow" => extras.network_allow.is_some(),
        "sandbox" => extras.sandbox.is_some(),
        "schema" => extras.schema.is_some(),
        _ => extras.tools.is_some(),
    }
}

/// Refuses an extra the client cannot apply, naming the extra and the client,
/// and an `extras.env` variable the launcher sets itself, naming the variable.
/// A caller that needs a server attached, a home switched off or a sandbox
/// profile gets a refusal rather than a run that quietly drops it, and one that
/// tries to lift the launcher's own isolation is refused rather than obeyed.
pub fn require_supported_extras(client: RunClient, extras: &RunExtras) -> Result<(), GatewayError> {
    let launcher = launcher(client);
    let name = client.as_str();
    if let Some(unsupported) = EXTRA_NAMES.iter().find(|extra| names(extras, extra) && !launcher.extras.contains(extra)) {
        return Err(GatewayError::new("extras-not-supported", format!("{name} cannot apply the {unsupported} extra")));
    }
    if client == RunClient::Vibe {
        if let Some(server) = extras.mcp_servers.iter().flatten().find(|server| server.url.is_some()) {
            return Err(GatewayError::new("extras-not-supported", format!("vibe cannot reach the {} MCP server by url: it starts a server as a program", server.name)));
        }
    }
    let web_tool = if client == RunClient::Vibe {
        extras.tools.as_deref().unwrap_or_default().iter().find(|tool| VIBE_ON_DEMAND_TOOLS.contains(&tool.as_str()))
    } else {
        None
    };
    crate::gateway_mcp::refuse_attached(extras.mcp_servers.as_deref().unwrap_or_default())?;
    if let Some(web_tool) = web_tool {
        return Err(GatewayError::new(
            "extras-not-supported",
            format!(
                "vibe cannot enable the {web_tool} tool: it loads on demand, and --enabled-tools hides it, so the run would have no web tool; keep the default tool set and disable the unwanted tools instead"
            ),
        ));
    }
    if let Some(sandboxed) = launcher.sandboxed_extras.iter().find(|extra| names(extras, extra) && extras.sandbox.is_none()) {
        return Err(GatewayError::new(
            "extras-not-supported",
            format!("{name} applies the {sandboxed} extra only in the read-only sandbox, so it needs the sandbox extra too"),
        ));
    }
    let protected = extras.env.iter().flat_map(|env| env.keys()).find(|variable| launcher.protected_env.contains(&variable.as_str()));
    if let Some(protected) = protected {
        return Err(GatewayError::new("extras-not-supported", format!("{name} sets {protected} itself, so extras.env may not name it")));
    }
    Ok(())
}

/// What one client launch reaches the system through.
pub struct ClientRun<'a> {
    pub process: &'a dyn Process,
    pub files: &'a dyn Files,
    /// The clock the sbx image records are dated by.
    pub clock: &'a dyn Clock,
    /// The environment the client's home is named in.
    pub env: &'a HashMap<String, String>,
}

impl ClientRun<'_> {
    pub fn launch(&self, request: &ClientRunRequest) -> Result<ClientRunOutcome, ClientRunError> {
        self.launch_watched(request, &Unwatched)
    }

    /// `launch`, with what the client does reported to `watch` as it happens (a run's event log).
    pub fn launch_watched(&self, request: &ClientRunRequest, watch: &dyn LaunchWatch) -> Result<ClientRunOutcome, ClientRunError> {
        require_supported_extras(request.client, &request.extras)?;
        // The kept state is removed and rewritten by the gateway: it is only ever the run's own `kept-home`.
        if let Some(kept) = &request.extras.keep_home {
            crate::kept_home::require_own(kept, request.paths.run_dir.as_deref())?;
        }
        let mut image_warnings = Vec::new();
        let backend = SandboxBackend::select(self.env)?;
        if !backend.is_host() {
            sbx_launch::require_client(request.client)?;
        }
        if request.extras.network_allow.is_some() && backend != SandboxBackend::Sbx {
            return Err(GatewayError::new("extras-not-supported", "network_allow needs the sbx backend: only a Docker Sandbox holds per-run host rules").into());
        }
        if backend == SandboxBackend::Sbx {
            sbx_launch::preflight(self.process, &request.extras.network.clone().unwrap_or_default())?;
            // A sandbox an ended gateway left behind goes before this run makes its own.
            image_warnings.extend(sbx_launch::prune_orphans(self.process));
            // An effort check a dead gateway left its empty directory of goes with them.
            crate::effort_image::sweep_orphans(self.process, self.files, self.env);
        }
        let launcher = launcher(request.client);
        let home = self.home_of(request)?;
        // What an earlier round of this run kept of the client's sessions goes into the fresh home before the client starts.
        if let (Some(home), Some(kept)) = (&home, &request.extras.keep_home) {
            image_warnings.extend(crate::kept_home::restore(self.files, request.client, kept, &home.dir));
        }
        // A client that can sign in from an environment variable gets its credential that way and no keychain: the
        // gateway asks the keychain, outside the confinement, for the one item the client needs.
        let credential = match self.sign_in_of(request) {
            Ok(credential) => credential,
            Err(error) => {
                home.iter().for_each(|home| drop(self.files.remove(&home.dir)));
                if let Some(run) = request.paths.run_dir.as_deref() {
                    crate::gateway_mcp::unmark_run(self.files, run);
                }
                return Err(error.into());
            }
        };
        let confinement = self.confinement_of_client(request, home.as_ref(), !credential.is_empty());
        let mut extras = LaunchExtras { home: home.clone(), confinement, ..self.extras_of(request)? };
        extras.env.extend(credential);
        if request.client.is_claude() && request.extras.lsp.as_ref().is_some_and(|plan| plan.is_on()) {
            extras.lsp_plugin = home.as_ref().map(|home| join(&[&home.dir, crate::lsp::CLAUDE_PLUGIN]));
        }
        let command = (launcher.command)(&request.binary, &request.launch, &request.paths, &request.prompt, Some(&extras));
        // The launch's own directories may hold a key or a link to a login: they go before any refusal.
        let discard = || {
            home.iter().map(|home| home.dir.clone()).for_each(|dir| {
                let _ = self.files.remove(&dir);
            });
            if let Some(run) = request.paths.run_dir.as_deref() {
                crate::gateway_mcp::unmark_run(self.files, run);
            }
        };
        if let Err(error) = crate::gateway_mcp::refuse_env(&command.env) {
            discard();
            return Err(error.into());
        }
        if backend == SandboxBackend::SbxDryRun {
            discard();
            return Err(dry_run(request.client.as_str(), &command).into());
        }
        let sandboxed = if backend == SandboxBackend::Sbx {
            let dir = home.as_ref().map(|home| home.dir.clone()).unwrap_or_default();
            match self.sandboxed(request.client, Some(&request.launch), &command, &dir, &request.extras.network.clone().unwrap_or_default(), request.extras.network_allow.as_deref().unwrap_or_default()) {
                Ok((mut sandboxed, warnings)) => {
                    image_warnings.extend(warnings);
                    if request.client.is_claude() && request.extras.keep_home.is_some() {
                        sandboxed.state = Some(join(&[&dir, crate::kept_home::CLAUDE_STATE]));
                    }
                    Some(sandboxed)
                }
                Err(error) => {
                    discard();
                    return Err(error.into());
                }
            }
        } else {
            // Only the host backend of a test build gets here, and it runs the plan command as it is: a test's fake process is the sandbox.
            None
        };
        let (ran, sandbox_warnings) = match sandboxed {
            Some(sandboxed) => {
                let run = sbx_launch::run(self.process, self.files, &sandboxed, &command, watch);
                (run.ran, run.warnings)
            }
            None => (self.process.run_watched(&command, watch), Vec::new()),
        };
        // The sessions of the round are kept for the next one, without any credential, before the home goes.
        let kept_warnings = match (&home, &request.extras.keep_home) {
            (Some(home), Some(kept)) => crate::kept_home::keep(self.files, request.client, &home.dir, kept),
            _ => Vec::new(),
        };
        // What the launch refreshed in its copy of a login goes back to the owner's, before the home goes.
        let unsynced: Vec<String> = home.iter().filter_map(|home| home.login.as_ref()).filter_map(|(owner, copy)| sync_login(self.files, owner, copy).err()).collect();
        // A run home may hold a key, so it goes the moment the launch ends; a directory that stays is reported, never
        // left unsaid. `remove` does not follow a symlink.
        if let Some(run) = request.paths.run_dir.as_deref() {
            crate::gateway_mcp::unmark_run(self.files, run);
        }
        let leftovers: Vec<String> = home
            .iter()
            .map(|home| home.dir.clone())
            .filter_map(|dir| self.files.remove(&dir).err().map(|error| format!("the launch's directory {dir} was not removed: {}", error.message)))
            .chain(unsynced)
            .chain(kept_warnings)
            .chain(sandbox_warnings)
            .chain(image_warnings)
            .collect();
        let Launched { result, ending } = ran.map_err(|message| ClientRunError::Spawn(if leftovers.is_empty() { message } else { format!("{message}; {}", leftovers.join("; ")) }))?;
        let exported = match launcher.report_path {
            Some(path) => self.read_report(&path(&request.paths))?,
            None => None,
        };
        let output = (launcher.read)(&result.stdout, exported.as_ref());
        Ok(ClientRunOutcome { result, ending, exported, output, warnings: leftovers })
    }

    /// Whether a launch on this machine can start: the sandbox backend the environment names, and for sbx a working
    /// `sbx`. The refusal is the one a launch would end with, so a caller that asks before it launches says the same.
    pub fn sandbox_ready(process: &dyn Process, env: &HashMap<String, String>) -> Result<(), GatewayError> {
        match SandboxBackend::select(env)? {
            SandboxBackend::Sbx => sbx_launch::preflight(process, &NetworkScope::default()),
            _ => Ok(()),
        }
    }

    /// One launch of a caller that makes its own plan command (`sbx-plan grants ... -- client args`, with the
    /// client's own directory `dir` holding its route's config), as a critique critic does: the same backend
    /// selection, the same sbx preflight, image, sandbox and cleanup as `launch`, and the client's result.
    pub fn launch_planned(&self, client: RunClient, command: &ProcessCommand, dir: &str, network: &NetworkScope) -> Result<Launched, ClientRunError> {
        self.launch_planned_allowing(client, command, dir, network, &[])
    }

    /// `launch_planned` with `network_allow` hosts (`host:port`) the sandbox may also reach, as a task's own hosts are.
    pub fn launch_planned_allowing(&self, client: RunClient, command: &ProcessCommand, dir: &str, network: &NetworkScope, network_allow: &[String]) -> Result<Launched, ClientRunError> {
        let backend = SandboxBackend::select(self.env)?;
        if !backend.is_host() {
            sbx_launch::require_client(client)?;
        }
        if backend == SandboxBackend::SbxDryRun {
            return Err(dry_run(client.as_str(), command).into());
        }
        if backend.is_host() {
            return self.process.run_watched(command, &Unwatched).map_err(ClientRunError::Spawn);
        }
        sbx_launch::preflight(self.process, network)?;
        // A sandbox an ended gateway left behind goes first; what cannot be listed or removed is not this launch's to report.
        let _ = sbx_launch::prune_orphans(self.process);
        let (sandboxed, _) = self.sandboxed(client, None, command, dir, network, network_allow)?;
        sbx_launch::run(self.process, self.files, &sandboxed, command, &Unwatched).ran.map_err(ClientRunError::Spawn)
    }

    /// The sbx side of a launch: its image is the client's current record (refreshed first when it is stale), its
    /// route is read from the launch's own config, which the sandbox must reach through the host name it sees, so a
    /// loopback base URL is rewritten in that file once the rule for it is taken. The image's warnings come with it.
    fn sandboxed(&self, client: RunClient, launch: Option<&LaunchRequest>, command: &ProcessCommand, dir: &str, network: &NetworkScope, network_allow: &[String]) -> Result<(sbx_launch::SbxLaunch, Vec<String>), GatewayError> {
        let (reference, warnings) = sbx_images::ensure(self.process, self.files, self.clock, self.env, client.as_str())?;
        // An effort goes only to the image whose client was checked to take it, which a refresh may have moved on from.
        if let Some((model, effort)) = launch.and_then(|launch| launch.effort.as_deref().map(|effort| (launch.model.as_str(), effort))) {
            crate::effort_image::require_launch_digest(self.files, self.env, client.as_str(), model, effort, &reference)?;
        }
        let path = sbx_launch::config_path(client, dir);
        // Claude Code and Codex reach their own provider at fixed hosts: they have no route file to read.
        let text = if crate::sbx_clients::fixed_hosts(client).is_some() { String::new() } else { self.files.read_text(&path).map_err(|error| GatewayError::new("sandbox-unsupported", format!("{}: the route's config {path} cannot be read: {}", client.as_str(), error.message)))? };
        let mut sandboxed = sbx_launch::translate(client, &sbx_launch::sandbox_name(), command, &text, &|key| sbx_launch::read_key(self.process, key))?;
        sandboxed.image = reference;
        sandboxed.env_file = join(&[dir, "sbx.env"]);
        sbx_launch::apply_network(&mut sandboxed, self.process, self.files, network, network_allow, &join(&[dir, "packages.npmrc"]))?;
        let config = crate::sbx_clients::with_model(client, &text, &sandboxed.args);
        let config = sbx_launch::rewritten_config(client, &config).unwrap_or(config);
        if config != text {
            self.files.write_private(&path, &config).map_err(GatewayError::from_fs)?;
        }
        Ok((sandboxed, warnings))
    }

    /// The variables a launch signs in with: the key of the account its chain step spends, else the client's own login.
    /// The key is a Vibe plan's, so a run that climbs to another client leaves it behind.
    fn sign_in_of(&self, request: &ClientRunRequest) -> Result<Vec<(String, String)>, GatewayError> {
        match request.extras.account_key.as_ref().filter(|_| request.client == RunClient::Vibe) {
            Some(key) => Ok(crate::launchers::vibe_account_env(sbx_launch::read_key(self.process, key)?, &request.launch.model).into()),
            None => Ok(self.credential_for(request.client)?.into_iter().collect()),
        }
    }

    /// The credential of a client that signs in from an environment variable, found outside the confinement:
    /// Claude Code's `CLAUDE_CODE_OAUTH_TOKEN` (the access token of its subscription login) and Vibe's
    /// `MISTRAL_API_KEY`. The macOS keychain is asked first, with `security`. Where it has none (Linux keeps the
    /// login in a file), Claude Code's token comes from the gateway's own `CLAUDE_CODE_OAUTH_TOKEN`, else from
    /// `claudeAiOauth.accessToken` of the credentials file (`$CLAUDE_CONFIG_DIR/.credentials.json`, else
    /// `$HOME/.claude/.credentials.json`). The token only ever goes into the sandbox's env file, never an argument or
    /// a log. A login whose `expiresAt` has passed is refused rather than handed in. `Ok(None)` where nothing is
    /// found: the launch then gets `--keychain` and the client asks for itself.
    pub(crate) fn credential_for(&self, client: RunClient) -> Result<Option<(String, String)>, GatewayError> {
        if client == RunClient::ClaudePersonal {
            return self.personal_credential().map(Some);
        }
        let (service, account, variable) = match client {
            RunClient::Claude => (crate::claude_accounts::WORK_SERVICE, self.env.get("USER").map_or("", String::as_str), "CLAUDE_CODE_OAUTH_TOKEN"),
            RunClient::Vibe => ("ai.mistral.vibe", "MISTRAL_API_KEY", "MISTRAL_API_KEY"),
            _ => return Ok(None),
        };
        let keychain = if account.is_empty() { None } else { self.keychain_item(service, account) };
        if client != RunClient::Claude {
            return Ok(keychain.map(|text| (variable.to_string(), text)));
        }
        if let Some(text) = keychain {
            return Ok(self.claude_login(&text, "the keychain item", "claude")?.map(|token| (variable.to_string(), token)));
        }
        if let Some(token) = self.env.get(variable).filter(|token| !token.trim().is_empty()) {
            return Ok(Some((variable.to_string(), token.trim().to_string())));
        }
        // A config directory that is the personal profile's is not the work account's: it is never read for `claude`,
        // however it is spelled. One that cannot be resolved is not read either.
        let config_dir = match self.env.get("CLAUDE_CONFIG_DIR").filter(|dir| !dir.is_empty()) {
            Some(dir) => match crate::claude_accounts::names_personal_dir(self.files, self.env, dir) {
                Some(false) => self.files.canonical(dir),
                Some(true) => None,
                None => {
                    return Err(GatewayError::new("credential-missing", format!("claude: CLAUDE_CONFIG_DIR ({dir}) cannot be resolved, so it is not read for a login; unset it or point it at the work profile's directory")));
                }
            },
            None => None,
        };
        let config_dir = match config_dir {
            Some(dir) => dir,
            None => match self.env.get("HOME").filter(|home| !home.is_empty()) {
                Some(home) => join(&[home, ".claude"]),
                None => return Ok(None),
            },
        };
        let Ok(text) = self.files.read_text(&join(&[&config_dir, ".credentials.json"])) else {
            return Ok(None);
        };
        Ok(self.claude_login(&text, "the credentials file", "claude")?.map(|token| (variable.to_string(), token)))
    }

    /// The personal account's login, from its own profile only: the keychain item named after `~/.claude-personal`,
    /// else `~/.claude-personal/.credentials.json`. The work account's keychain item, `CLAUDE_CODE_OAUTH_TOKEN` and
    /// `~/.claude` are never read for it, and with no login of its own the launch is refused: the client would
    /// otherwise ask the keychain itself and find the work account's.
    fn personal_credential(&self) -> Result<(String, String), GatewayError> {
        let variable = "CLAUDE_CODE_OAUTH_TOKEN";
        let Some(dir) = crate::claude_accounts::personal_dir(self.env) else {
            return Err(GatewayError::new("credential-missing", "claude-personal: HOME is not set, so the personal profile's login cannot be found"));
        };
        let user = self.env.get("USER").map_or("", String::as_str);
        if !user.is_empty() {
            if let Some(text) = self.keychain_item(&crate::claude_accounts::keychain_service(&dir), user) {
                if let Some(token) = self.claude_login(&text, "the personal profile's keychain item", "claude-personal")? {
                    return Ok((variable.to_string(), token));
                }
            }
        }
        if let Ok(text) = self.files.read_text(&join(&[&dir, ".credentials.json"])) {
            if let Some(token) = self.claude_login(&text, "the personal profile's credentials file", "claude-personal")? {
                return Ok((variable.to_string(), token));
            }
        }
        Err(GatewayError::new(
            "credential-missing",
            "claude-personal: the personal profile has no login of its own (sign in with `claude-personal`); the work account's login is never used for it",
        ))
    }

    /// The text of one keychain item, or `None` where `security` has none or cannot be run.
    fn keychain_item(&self, service: &str, account: &str) -> Option<String> {
        let read = self.process.exec("/usr/bin/security", &["find-generic-password", "-s", service, "-a", account, "-w"], Some(KEYCHAIN_TIMEOUT_MS)).ok()?;
        let text = crate::text::js_trim(&read.stdout).to_string();
        (read.exit_code == 0 && !text.is_empty()).then_some(text)
    }

    /// The access token of a Claude Code login (`{"claudeAiOauth":{"accessToken":..,"expiresAt":ms}}`): `None` when the
    /// text holds none, a refusal when its `expiresAt` has passed. The message never holds the token.
    fn claude_login(&self, text: &str, source: &str, client: &str) -> Result<Option<String>, GatewayError> {
        let Some(login) = json::parse(text).ok().and_then(|value| value.as_object()?.get("claudeAiOauth")?.as_object().cloned()) else {
            return Ok(None);
        };
        let Some(token) = login.get("accessToken").and_then(Value::as_str).filter(|token| !token.is_empty()) else {
            return Ok(None);
        };
        let expired = match login.get("expiresAt") {
            None => None,
            Some(Value::Num(expires)) if expires.is_finite() => (*expires <= self.clock.now_ms() as f64).then_some("expired"),
            Some(_) => Some("has an unreadable expiresAt"),
        };
        match expired {
            Some(why) => Err(GatewayError::new(
                "credential-expired",
                format!("{client}: the subscription login in {source} {why}; sign in again with `{client}`{} before a {client} launch", if client == "claude" { " (or set CLAUDE_CODE_OAUTH_TOKEN from `claude setup-token`)" } else { "" }),
            )),
            None => Ok(Some(token.to_string())),
        }
    }

    /// What a client is granted in its sandbox: the grants of its recipe (the sbx plan's input, ADR-0019),
    /// or why it cannot be given them.
    fn confinement_of_client(&self, request: &ClientRunRequest, home: Option<&RunHome>, has_credential: bool) -> Option<Confinement> {
        let home = home?;
        let client = request.client;
        let owner_home = self.env.get("HOME").map_or("", String::as_str);
        let gemini = |name: &str| join(&[owner_home, ".gemini", name]);
        let (keychain, preferences, own, env) = match client {
            // Its subscription login is in the keychain, which a `security` call under `USER` finds.
            RunClient::Claude | RunClient::ClaudePersonal => (true, false, Vec::new(), vec!["USER".to_string(), "LOGNAME".to_string()]),
            // Its login is in the keychain, and its state in two directories of the owner's `~/.gemini`.
            RunClient::Agy => (true, false, vec![gemini("antigravity-cli"), gemini("config")], Vec::new()),
            RunClient::Codex => (true, true, Vec::new(), Vec::new()),
            RunClient::Vibe => (true, false, Vec::new(), Vec::new()),
            _ => (false, false, Vec::new(), Vec::new()),
        };
        let keychain = keychain && !has_credential;
        let mut reads = home.reads.clone();
        // What the caller hands the launch: the server programs it attaches (run from their install, and reading the
        // files they are given by path) and the schema file it names, which the client reads.
        let mut run_from = Vec::new();
        for server in request.extras.mcp_servers.iter().flatten().filter(|server| server.url.is_none()) {
            run_from.push(server.command.clone());
            reads.extend(server.args.iter().filter(|arg| arg.starts_with('/') && self.files.exists(arg).unwrap_or(false)).cloned());
        }
        reads.extend(request.extras.schema.iter().filter(|schema| self.files.exists(schema).unwrap_or(false)).cloned());
        // Vibe walks `~/.agents/skills` at start and fails on a directory it may not even stat; the delegate agent
        // enables no skill, so the listing is all it takes.
        let agents_skills = join(&[owner_home, ".agents", "skills"]);
        if client == RunClient::Vibe && self.files.exists(&agents_skills).unwrap_or(false) {
            reads.push(agents_skills);
        }
        if client == RunClient::Vibe {
            reads.extend(vibe_project_configs(self.files, &request.paths.work_dir));
        }
        // The language servers a run turns on: each is a program of this machine the sandbox runs from its grant, and
        // the toolchain and caches it reads are read-only.
        if let Some(plan) = request.extras.lsp.as_ref().filter(|plan| plan.is_on()) {
            run_from.extend(plan.run_from());
            reads.extend(plan.reads.clone());
        }
        let mut writes = home.writes.clone();
        // A home beside the export directory (no run directory) is writable too; one under it already is.
        if !std::path::Path::new(&home.dir).starts_with(crate::launchers::report_dir(&request.paths)) {
            writes.push(home.dir.clone());
        }
        writes.extend(own);
        // Antigravity serves itself on a loopback port chosen at run time, like OpenCode: loopback at any port, the rest
        // of the network at 443 only.
        let (ports, loopback) = if client == RunClient::Agy { (vec![443], true) } else { (home.ports.clone(), home.loopback) };
        Some(Confinement { reads, run_from, writes, ports, loopback, keychain, preferences, env })
    }

    /// The home of a launch of a client (#903): what the client runs in, and what the confinement grants for
    /// it. A launch whose provider the owner's home does not declare, or whose login is not there, is refused rather
    /// than started in the owner's own home.
    fn home_of(&self, request: &ClientRunRequest) -> Result<Option<RunHome>, GatewayError> {
        let dir = run_home_dir_of(&request.paths, request.extras.launch);
        // A run's directory is its own (run ids are unique), so a home that is already there is not this launch's: it is never reused.
        if self.files.exists(&dir).unwrap_or(false) {
            return Err(GatewayError::new("unconfined", format!("the launch's home {dir} already exists; a run home is made for one launch and never reused")));
        }
        let inner_check = request.extras.inner_check.as_deref();
        let made = match request.client {
            RunClient::Opencode => prepare_opencode_attached(
                self.files,
                self.env,
                &request.launch.model,
                request.launch.mode,
                &dir,
                (request.extras.network.as_ref().is_some_and(|scope| scope.reach == crate::network::Reach::OpenWeb), request.extras.tools.as_deref()),
                request.extras.mcp_servers.as_deref().unwrap_or_default(),
            ),
            RunClient::Hermes => prepare_hermes(self.files, self.env, request.launch.provider.as_deref().unwrap_or("undefined"), &dir),
            RunClient::Codex => prepare_codex(self.files, self.env, &dir),
            RunClient::Vibe => prepare_vibe(self.files, self.env, &dir).and_then(|home| match inner_check {
                Some(command) => self
                    .files
                    .write_private(&join(&[&dir, "vibe", "agents", &format!("{}.toml", crate::inner_check::VIBE_AGENT)]), &crate::inner_check::vibe_agent(command))
                    .map(|()| home)
                    .map_err(|error| format!("vibe: cannot write the inner check's agent into the launch's home {dir}: {}", error.message)),
                None => Ok(home),
            }),
            RunClient::Claude | RunClient::ClaudePersonal => prepare_tmp(self.files, "claude", &dir, Some("CLAUDE_CODE_TMPDIR")),
            _ => prepare_tmp(self.files, request.client.as_str(), &dir, None),
        };
        let made = made.and_then(|home| match (request.client, inner_check) {
            (RunClient::Opencode, Some(command)) if request.launch.mode == Some(crate::run::RunMode::Write) => self.allow_inner_check_in_opencode(&dir, command).map(|()| home),
            _ => Ok(home),
        });
        let made = made.and_then(|home| match request.extras.lsp.as_ref().filter(|plan| plan.is_on()) {
            Some(plan) => self.declare_language_servers(request.client, &dir, plan, home),
            None => Ok(home),
        });
        let made = made.map_err(|message| GatewayError::new("unconfined", message))?;
        // The gateway's own MCP server is never in a delegate's config: stripped from the copy, and the run refused if it is still named.
        if let Err(error) = crate::gateway_mcp::prepare_home(self.files, &dir) {
            let _ = self.files.remove(&dir);
            return Err(error);
        }
        // The run's directory says it belongs to a delegation for as long as the launch goes (the gateway's own MCP server looks for it).
        if let Some(run) = request.paths.run_dir.as_deref() {
            if let Err(error) = crate::gateway_mcp::mark_run(self.files, run) {
                let _ = self.files.remove(&dir);
                return Err(error);
            }
        }
        Ok(Some(made))
    }

    /// Turns the run's language servers on in what the client reads: OpenCode's config declares them under `lsp`
    /// (and its language server tool is switched on), and a Claude Code run gets a plugin of its own in its home.
    /// Only those two clients have a plan that is on.
    fn declare_language_servers(&self, client: RunClient, dir: &str, plan: &crate::lsp::LspPlan, mut home: RunHome) -> Result<RunHome, String> {
        if client == RunClient::Opencode {
            let path = join(&[dir, "opencode.json"]);
            let text = self.files.read_text(&path).map_err(|error| format!("opencode: cannot read {path}: {}", error.message))?;
            let config = json::parse(&text).map_err(|error| format!("opencode: {path} does not parse: {error}"))?;
            let changed = crate::lsp::opencode_with_lsp(&config, plan).map_err(|error| format!("opencode: {path}: {error}"))?;
            self.files.write_private(&path, &format!("{}\n", json::pretty(&changed))).map_err(|error| format!("opencode: cannot write {path}: {}", error.message))?;
            home.env.extend(crate::lsp::OPENCODE_LSP_ENV.iter().map(|(name, value)| (name.to_string(), value.to_string())));
        } else {
            crate::lsp::write_claude_plugin(self.files, dir, plan)?;
        }
        Ok(home)
    }

    /// Lets an OpenCode run's config run the one inner check command.
    fn allow_inner_check_in_opencode(&self, dir: &str, command: &str) -> Result<(), String> {
        let path = join(&[dir, "opencode.json"]);
        let text = self.files.read_text(&path).map_err(|error| format!("opencode: cannot read {path}: {}", error.message))?;
        let config = json::parse(&text).map_err(|error| format!("opencode: {path} does not parse: {error}"))?;
        let changed = crate::run_home::opencode_with_inner_check(&config, command).map_err(|error| format!("opencode: {path}: {error}"))?;
        self.files.write_private(&path, &format!("{}\n", json::pretty(&changed))).map_err(|error| format!("opencode: cannot write {path}: {}", error.message))
    }

    /// The caller's extras as the launcher applies them, with the client's home servers resolved.
    fn extras_of(&self, request: &ClientRunRequest) -> Result<LaunchExtras, GatewayError> {
        let extras = &request.extras;
        // Every server the home declares is switched off, the gateway's own among them whatever it is called: this is a
        // list of what to turn off, so nothing in it is ever kept, and the gateway's entry is out of the run's copy too.
        let home_servers = if extras.disable_home_mcp == Some(true) {
            home_mcp_servers(self.files, self.env)?
        } else {
            Vec::new()
        };
        Ok(LaunchExtras {
            agent: extras.agent.clone(),
            env: extras.env.clone().unwrap_or_default(),
            home_servers,
            mcp_servers: extras.mcp_servers.clone().unwrap_or_default(),
            sandbox: extras.sandbox,
            schema: extras.schema.clone(),
            tools: extras.tools.clone().unwrap_or_default(),
            inner_check: extras.inner_check.clone(),
            home: None,
            confinement: None,
            resume: extras.resume.clone(),
            lsp_plugin: None,
            no_tools: extras.no_tools,
        })
    }

    /// The report the client wrote beside its output (Vibe's export, Hermes' usage), or `None` when it wrote none or it does not parse.
    fn read_report(&self, path: &str) -> Result<Option<Value>, GatewayError> {
        if !self.files.exists(path).map_err(GatewayError::from_fs)? {
            return Ok(None);
        }
        Ok(self.files.read_text(path).ok().and_then(|text| json::parse(&text).ok()))
    }
}

/// The project configs Vibe looks for above its working directory: it asks whether `<dir>/.vibe/config.toml` is a
/// file for every directory from its working directory up to `/` (it stops only at the parent of `VIBE_HOME`, which
/// the run's own home never is). Under the confinement a path that is not there answers "no such file", but one
/// that is there and not granted answers "operation not permitted", and Vibe aborts with
/// `Layer 'project-toml': _check_trust() failed` (the owner's own `~/.vibe/config.toml` above a repository, say).
/// Each one that exists is granted as that one file, read-only: Vibe then finds it untrusted (the run's home trusts
/// no folder) and leaves it unread. The working directory's own is readable already.
pub fn vibe_project_configs(files: &dyn Files, work_dir: &str) -> Vec<String> {
    std::path::Path::new(work_dir)
        .ancestors()
        .skip(1)
        .map(|dir| join(&[&dir.to_string_lossy(), ".vibe", "config.toml"]))
        .filter(|path| files.exists(path).unwrap_or(false))
        .collect()
}
