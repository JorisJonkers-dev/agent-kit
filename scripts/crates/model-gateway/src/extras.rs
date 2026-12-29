//! What a caller inside this process adds to one run's client command. The
//! gateway holds no caller's rules: it applies these to the command, and
//! refuses the ones a client cannot apply. A caller that starts its own MCP
//! server, switches a client's home servers off, or needs a sandboxed client
//! says so here. Only an in-process caller sends them: the command line's
//! `run` refuses the field.

use std::collections::BTreeMap;

/// One MCP server a run attaches to its client: a program the client starts (`command` and `args`), or, when `url`
/// is set, a server already listening there, which a client in a sandbox reaches because no sandbox image holds the
/// program.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttachedServer {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    pub url: Option<String>,
}

/// The sandbox profiles a launcher maps to its client's own flags.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SandboxProfile {
    ReadOnly,
}

/// Every extra a run may name, in the order a refusal lists them.
pub const EXTRA_NAMES: [&str; 8] = ["agent", "disable_home_mcp", "env", "mcp_servers", "network_allow", "sandbox", "schema", "tools"];

/// What a caller adds to one run, every part of it optional.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RunExtras {
    /// The agent the client runs, where it names one (Vibe's `--agent`); the model is named beside it.
    pub agent: Option<String>,
    /// Switch off every MCP server the client's home declares, so only the attached ones can start.
    pub disable_home_mcp: Option<bool>,
    /// Extra environment for the client's process, under the launcher's own isolation, which wins.
    pub env: Option<BTreeMap<String, String>>,
    /// The MCP servers to attach to the client.
    pub mcp_servers: Option<Vec<AttachedServer>>,
    /// Hosts the task names, as `host` or `host:port` (port 443 when none), added to the run's network reach in a
    /// Docker Sandbox. Only the sbx backend can apply them, and it refuses a pattern that opens every host.
    pub network_allow: Option<Vec<String>>,
    /// The reach and the sbx secrets the run's delegation profile gives it; set by the run itself, not a caller's
    /// extra. A run with no profile gets the narrowest reach.
    pub network: Option<crate::network::NetworkScope>,
    /// The sandbox profile the launcher maps to the client's own flags.
    pub sandbox: Option<SandboxProfile>,
    /// A JSON schema the client enforces on its structured output, where it can.
    pub schema: Option<String>,
    /// The tools the run may use; a client enables these and denies the rest.
    pub tools: Option<Vec<String>>,
    /// The session a launch continues, set by a repair round, not a caller's extra: only Claude Code, Codex and OpenCode apply it.
    pub resume: Option<String>,
    /// The directory the run keeps its client's sessions in between launches: set by the run itself, never by a caller.
    /// A launch copies what is kept into its fresh home and keeps what its home holds when it ends.
    pub keep_home: Option<String>,
    /// Which launch of the run this is, counting from 0: each launch (a repair round, or the new session a refused
    /// resume falls back to) has a home of its own, so a home an earlier launch could not remove is never reused. Set
    /// by the run itself, never by a caller.
    pub launch: u32,
    /// The one command a writing delegate may run besides its edit tools (a writing run's inner check, as the
    /// shell command that reaches the gateway's bridge); set by the run itself, never a caller's extra.
    pub inner_check: Option<String>,
    /// The language servers the run turns on, as the run itself settles them (#1094); never a caller's extra.
    pub lsp: Option<crate::lsp::LspPlan>,
    /// The secret that holds the key of the account a Vibe launch spends, in place of Vibe's own login: a chain step's,
    /// set by the run itself, never a caller's extra.
    pub account_key: Option<String>,
    /// The launch may use no tool at all; set by the run itself (the advisor's call), never a caller's extra. Only Claude Code applies it.
    pub no_tools: bool,
}
