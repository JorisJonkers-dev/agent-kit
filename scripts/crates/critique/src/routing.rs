//! Routing: the clients a critic may run through, the roster each stage fills,
//! and the limits, packet caps, triage rules and gate patterns a run reads. The
//! node runner's `domain/routing.ts`, its data types and its reader.

use crate::depth::{no_depth_signals, read_depth_signals_config, DepthSignalsConfig};
use crate::error::{CritiqueError, ShapeError};
use crate::family::MODEL_FAMILIES;
use crate::fields::Fields;
use crate::gate::{read_gate_routing, GateRouting};
use crate::limits::{read_limits, CritiqueLimits};
use crate::pricing::{read_token_prices, TokenPrices};
use crate::repository_packet::{default_packet_limits, read_packet_limits, PacketLimits};
use crate::tickets::{default_ticket_size, read_ticket_size, TicketSize};
use crate::triage::read_triage_rules;
use model_gateway::json::Value;

/// The client kinds routing may name, in the order its reader accepts them.
pub const CLIENT_KINDS: [&str; 6] = ["vibe", "agy", "codex", "claude", "pi", "opencode"];

/// The gateway client model a critic client is pinned to: the client the gateway
/// runs the critic on, and the alias the gateway lists that model by.
#[derive(Clone, Debug, PartialEq)]
pub struct GatewayModel {
    pub client: String,
    pub model: String,
}

/// One CLI pinned to one model. Model names live here and in the critic agent files only.
#[derive(Clone, Debug, PartialEq)]
pub struct VibeCriticClient {
    pub binary: String,
    /// The read-only `critic-<model>` Vibe agent that pins the model and its prices.
    pub agent: String,
    pub model: String,
    pub family: String,
    /// The model's prices, the same as its agent file's; without them the runner takes Vibe's own figure.
    pub prices: Option<TokenPrices>,
    /// The gateway client model this critic client is pinned to; without it the client runs its own kind and model.
    pub gateway: Option<GatewayModel>,
}

/// Antigravity in print mode: a Gemini model, in the Google family.
#[derive(Clone, Debug, PartialEq)]
pub struct AgyCriticClient {
    pub binary: String,
    pub model: String,
    pub family: String,
    pub gateway: Option<GatewayModel>,
}

/// Codex on the nedap account. Only the work roster of a `nedap` repository names it.
#[derive(Clone, Debug, PartialEq)]
pub struct CodexCriticClient {
    pub binary: String,
    pub model: String,
    pub family: String,
    pub gateway: Option<GatewayModel>,
}

/// Pi over one LiteLLM route: the route's Pi provider, `litellm-<route>`, which setup writes into
/// `~/.pi/agent/models.json`, and a model that route reaches. Pi reads the route's key itself at request time, and is
/// launched directly, not through the gateway, so it names no gateway model.
#[derive(Clone, Debug, PartialEq)]
pub struct PiCriticClient {
    /// The Pi command; `pi` when routing names none.
    pub binary: String,
    /// The LiteLLM route's Pi provider, `litellm-<route>`.
    pub provider: String,
    pub model: String,
    pub family: String,
    /// The route's data scope, as `routes.json` has it: `public` for a route whose key is for public work only,
    /// `any` for the rest. A `public` client never reviews a private repository.
    pub data_scope: String,
    /// Whether the client's model is free on its route: no charge for a launch, so a free-only roster may name it.
    /// Only a client on a `public` route is free, since a free route's models are for public material alone.
    pub free: bool,
    /// The LiteLLM tier whose key the client calls a step of: its launches go through the recording proxy, so the
    /// model that served each one is known. `None` for a client on a plain route.
    pub tier: Option<String>,
}

/// OpenCode on one model, named as OpenCode launches it: `<provider>/<id>` on an account route (`litellm-opencode-go/glm-5.3-flash`),
/// on the free proxy (`litellm-free/free/gemma-4-31b-it`) or on OpenCode's own free models (`opencode/beam-free`). It is
/// launched through the gateway's client run, read-only, with the packet's read and search tools alone.
#[derive(Clone, Debug, PartialEq)]
pub struct OpenCodeCriticClient {
    /// The OpenCode command; `opencode` when routing names none.
    pub binary: String,
    /// The model string OpenCode is launched with.
    pub model: String,
    pub family: String,
    /// `public` for a free model, whose route is for public material alone, `any` for the rest.
    pub data_scope: String,
    /// Whether the model is free: no charge for a launch, so a free-only roster may name it.
    pub free: bool,
}

/// The data scopes a Pi client's route can have.
pub const DATA_SCOPES: [&str; 2] = ["any", "public"];

/// Why a public-scope client is not routed to a repository GitHub does not say is public.
pub const DATA_SCOPE_REASON: &str = "its LiteLLM route is public-only and GitHub does not say this repository is public";

/// Whether a client may not see a repository because of its route's data scope: a client on a `public` route is
/// routed to a repository only when its allowlist entry says the repository is public. Only a Pi or an OpenCode client
/// names a route.
pub fn data_scope_bar(client: &CriticClient, public_repository: bool) -> bool {
    let public = match client {
        CriticClient::Pi(pi) => pi.data_scope == "public",
        CriticClient::OpenCode(opencode) => opencode.data_scope == "public",
        _ => false,
    };
    public && !public_repository
}

/// The work Claude agent. Only the work roster of a `nedap` repository names it.
#[derive(Clone, Debug, PartialEq)]
pub struct ClaudeCriticClient {
    pub binary: String,
    pub model: String,
    pub family: String,
    pub gateway: Option<GatewayModel>,
}

/// A client a critic runs through; the variant is the client's kind.
#[derive(Clone, Debug, PartialEq)]
pub enum CriticClient {
    Vibe(VibeCriticClient),
    Agy(AgyCriticClient),
    Codex(CodexCriticClient),
    Claude(ClaudeCriticClient),
    Pi(PiCriticClient),
    OpenCode(OpenCodeCriticClient),
}

impl CriticClient {
    /// The client's kind, as routing names it.
    pub fn kind(&self) -> &'static str {
        match self {
            CriticClient::Vibe(_) => "vibe",
            CriticClient::Agy(_) => "agy",
            CriticClient::Codex(_) => "codex",
            CriticClient::Claude(_) => "claude",
            CriticClient::Pi(_) => "pi",
            CriticClient::OpenCode(_) => "opencode",
        }
    }

    /// The family of the model the client runs.
    pub fn family(&self) -> &str {
        match self {
            CriticClient::Vibe(client) => &client.family,
            CriticClient::Agy(client) => &client.family,
            CriticClient::Codex(client) => &client.family,
            CriticClient::Claude(client) => &client.family,
            CriticClient::Pi(client) => &client.family,
            CriticClient::OpenCode(client) => &client.family,
        }
    }

    /// The gateway client model the client is pinned to, if it is pinned.
    pub fn gateway(&self) -> Option<&GatewayModel> {
        match self {
            CriticClient::Vibe(client) => client.gateway.as_ref(),
            CriticClient::Agy(client) => client.gateway.as_ref(),
            CriticClient::Codex(client) => client.gateway.as_ref(),
            CriticClient::Claude(client) => client.gateway.as_ref(),
            CriticClient::Pi(_) | CriticClient::OpenCode(_) => None,
        }
    }

    /// The model the client runs.
    pub fn model(&self) -> &str {
        match self {
            CriticClient::Vibe(client) => &client.model,
            CriticClient::Agy(client) => &client.model,
            CriticClient::Codex(client) => &client.model,
            CriticClient::Claude(client) => &client.model,
            CriticClient::Pi(client) => &client.model,
            CriticClient::OpenCode(client) => &client.model,
        }
    }
}

/// Whether a client belongs to the work roster, and so to no other.
fn is_work_client(client: &CriticClient) -> bool {
    matches!(client, CriticClient::Codex(_) | CriticClient::Claude(_))
}

/// Routing's `triage`, with the route its model is asked through.
#[derive(Clone, Debug, PartialEq)]
pub struct TriageRouting {
    pub changed_lines_threshold: f64,
    pub labels: Vec<String>,
    pub model: TriageModelWithClient,
    pub risk_paths: Vec<String>,
}

/// The triage model, with the route it asks its yes/no question through.
#[derive(Clone, Debug, PartialEq)]
pub struct TriageModelWithClient {
    pub route: AskRoute,
    pub max_price_usd: f64,
    pub time_limit_s: f64,
}

/// Routing's `cold_read`: the route a rewritten decision record is cold-read
/// through, and the caps its one launch per record runs under.
#[derive(Clone, Debug, PartialEq)]
pub struct ColdReadRouting {
    pub route: AskRoute,
    pub max_price_usd: f64,
    pub time_limit_s: f64,
}

/// How a plain question (triage's yes/no, the cold read's three answers) reaches a model.
#[derive(Clone, Debug, PartialEq)]
pub enum AskRoute {
    /// A Vibe client of routing's `clients`, named by the owner's override: the only way a question reaches Vibe.
    Vibe { client: String, config: VibeCriticClient },
    /// Gateway addresses: the chain of one is planned for the repository and its first planned step asked.
    Gateway(GatewayAddresses),
}

/// The gateway addresses a question may go to: one for a private repository and one for a public repository.
#[derive(Clone, Debug, PartialEq)]
pub struct GatewayAddresses {
    pub private: String,
    pub public: String,
}

impl AskRoute {
    /// What a report calls the route when no step was chosen: the Vibe client, or the address (both, when a public
    /// repository has its own).
    pub fn label(&self) -> String {
        match self {
            AskRoute::Vibe { client, .. } => client.clone(),
            AskRoute::Gateway(addresses) if addresses.private == addresses.public => addresses.private.clone(),
            AskRoute::Gateway(addresses) => format!("{} or {}", addresses.private, addresses.public),
        }
    }
}

impl GatewayAddresses {
    /// The address for a repository.
    pub fn for_repository(&self, public: bool) -> &str {
        if public {
            &self.public
        } else {
            &self.private
        }
    }
}

/// One critic of a stage's roster: the client it runs through, its role and its lenses.
#[derive(Clone, Debug, PartialEq)]
pub struct RosterSlot {
    pub client: String,
    pub role: String,
    pub lenses: Vec<String>,
    /// Vibe's price cap. Antigravity is quota, not money, so agy ignores it.
    pub max_price_usd: f64,
    pub time_limit_s: f64,
}

/// One stage's rosters and what makes it go deep.
#[derive(Clone, Debug, PartialEq)]
pub struct StageRouting {
    pub distinct_families: bool,
    pub base: Vec<RosterSlot>,
    /// The critics deep depth adds after the base roster, each subject to the same family rules.
    pub deep: Vec<RosterSlot>,
    /// The stage's work-only roster, which a `nedap` repository uses instead of base and deep.
    pub work: Vec<RosterSlot>,
    /// The stage's free-only roster, which a run that names `"roster": "free"` uses instead of base and deep: only free
    /// Pi clients, and only for a repository recorded as public.
    pub free: Vec<RosterSlot>,
    /// The critics added at either depth when the artifact holds a decision record; only the decisions stage reads it.
    pub adr: Vec<RosterSlot>,
    /// What makes the stage go deep when the caller names no depth.
    pub depth_signals: DepthSignalsConfig,
    /// When a ticket is likely too big for one `/implement` context; only the tickets stage reads it.
    pub ticket_size: TicketSize,
}

/// When critique stats may draw a conclusion. They live in routing, beside what they tune.
#[derive(Clone, Debug, PartialEq)]
pub struct StatsThresholds {
    /// A cell with fewer accepted plus rejected findings than this gets no routing suggestion.
    pub min_adjudicated_findings: f64,
    /// How many of a stage's latest features must pass without a unique accepted catch before it is a removal candidate.
    pub removal_features: f64,
}

/// The routing a run uses.
#[derive(Clone, Debug, PartialEq)]
pub struct Routing {
    pub version: f64,
    pub clients: Vec<(String, CriticClient)>,
    /// Per client, the clients tried in order when it may not run.
    pub fallbacks: Vec<(String, Vec<String>)>,
    pub stages: Vec<(String, StageRouting)>,
    /// Read by the stats command only, so a routing without them still prepares runs.
    pub stats: Option<StatsThresholds>,
    /// The per-flow Vibe cap and the Antigravity quota.
    pub limits: CritiqueLimits,
    /// How big a repository packet may be, and the paths it never sends.
    pub packet: PacketLimits,
    /// Ticket-review risk triage; routing without it cannot triage.
    pub triage: Option<TriageRouting>,
    /// The client a rewritten decision record is cold-read through; routing without it cannot cold-read.
    pub cold_read: Option<ColdReadRouting>,
    /// What the PR gate reads; without it, every branch a push updates is gated.
    pub gate: Option<GateRouting>,
}

/// Reads routing, in the order the node runner evaluates its fields, so the first wrong field is the one reported.
pub fn parse_routing(value: &Value) -> Result<Routing, ShapeError> {
    let file = Fields::of(value, "")?;
    let clients = file.entries("clients", |client, _| read_critic_client(client))?;
    let triage = if file.has("triage") { Some(read_triage_routing(&file.object("triage")?, &clients)?) } else { None };
    let fallbacks = if file.has("fallbacks") { open_fallbacks(&file.string_lists("fallbacks")?, &clients)? } else { Vec::new() };
    let limits = read_limits(&file)?;
    let packet = if file.has("packet") { read_packet_limits(&file.object("packet")?)? } else { default_packet_limits() };
    let stages = file.entries("stages", |stage, name| read_stage_routing(stage, name, &clients))?;
    free_fallbacks(&stages, &fallbacks, &clients)?;
    let cold_read = if file.has("cold_read") { Some(read_cold_read_routing(&file.object("cold_read")?, &clients)?) } else { None };
    file.literal("version", 1.0)?;
    let stats = if file.has("stats") { Some(read_stats_thresholds(&file.object("stats")?)?) } else { None };
    let gate = if file.has("gate") { Some(read_gate_routing(&file.object("gate")?)?) } else { None };
    Ok(Routing { version: 1.0, clients, fallbacks, stages, stats, limits, packet, triage, cold_read, gate })
}

/// A stage's routing; a stage routing does not define is an error.
pub fn stage_routing<'a>(routing: &'a Routing, stage: &str) -> Result<&'a StageRouting, CritiqueError> {
    match routing.stages.iter().find(|(name, _)| name == stage) {
        Some((_, found)) => Ok(found),
        None => Err(CritiqueError::new("invalid-routing", format!("routing has no stage {stage}"))),
    }
}

/// One stage's rosters, read in the order the node runner builds them.
fn read_stage_routing(stage: &Fields<'_>, name: &str, clients: &[(String, CriticClient)]) -> Result<StageRouting, ShapeError> {
    let base = only_open_clients(&stage.list("base", |slot| read_roster_slot(slot))?, clients, &format!("stages.{name}.base"))?;
    let adr = only_open_clients(&optional_slots(stage, "adr")?, clients, &format!("stages.{name}.adr"))?;
    let deep = only_open_clients(&optional_slots(stage, "deep")?, clients, &format!("stages.{name}.deep"))?;
    let work = only_work_clients(&optional_slots(stage, "work")?, clients, &format!("stages.{name}.work"))?;
    let free = only_free_clients(&optional_slots(stage, "free")?, clients, &format!("stages.{name}.free"))?;
    let depth_signals = if stage.has("depth_signals") { read_depth_signals_config(&stage.object("depth_signals")?, name)? } else { no_depth_signals() };
    let distinct_families = stage.boolean("distinct_families")?;
    let ticket_size = if stage.has("ticket_size") { read_ticket_size(&stage.object("ticket_size")?)? } else { default_ticket_size() };
    Ok(StageRouting { distinct_families, base, deep, work, free, adr, depth_signals, ticket_size })
}

/// A stage's optional roster: the slots it names, or none when it names none.
fn optional_slots(stage: &Fields<'_>, key: &str) -> Result<Vec<RosterSlot>, ShapeError> {
    if stage.has(key) { stage.list(key, |slot| read_roster_slot(slot)) } else { Ok(Vec::new()) }
}

/// A client is open when a base or deep roster may use it: anything but the work clients.
fn is_open(clients: &[(String, CriticClient)], name: &str) -> bool {
    match client_named(clients, name) {
        Some(client) => !is_work_client(client),
        None => true,
    }
}

/// The client routing defines under `name`.
fn client_named<'a>(clients: &'a [(String, CriticClient)], name: &str) -> Option<&'a CriticClient> {
    clients.iter().find(|(key, _)| key == name).map(|(_, client)| client)
}

fn only_open_clients(slots: &[RosterSlot], clients: &[(String, CriticClient)], place: &str) -> Result<Vec<RosterSlot>, ShapeError> {
    match slots.iter().find(|slot| !is_open(clients, &slot.client)) {
        Some(work) => Err(ShapeError(format!(
            "{place} names {}, a work client: only a stage's work roster may name Codex or the work Claude agent",
            work.client
        ))),
        None => Ok(slots.to_vec()),
    }
}

fn only_work_clients(slots: &[RosterSlot], clients: &[(String, CriticClient)], place: &str) -> Result<Vec<RosterSlot>, ShapeError> {
    match slots.iter().find(|slot| is_open(clients, &slot.client)) {
        Some(open) => Err(ShapeError(format!("{place} names {}, which is not a codex or claude client: a work roster holds nothing else", open.client))),
        None => Ok(slots.to_vec()),
    }
}

/// Whether the client routing defines under `name` is a free Pi or OpenCode client.
fn is_free(clients: &[(String, CriticClient)], name: &str) -> bool {
    matches!(client_named(clients, name), Some(CriticClient::Pi(pi)) if pi.free) || matches!(client_named(clients, name), Some(CriticClient::OpenCode(opencode)) if opencode.free)
}

fn only_free_clients(slots: &[RosterSlot], clients: &[(String, CriticClient)], place: &str) -> Result<Vec<RosterSlot>, ShapeError> {
    match slots.iter().find(|slot| !is_free(clients, &slot.client)) {
        Some(paid) => Err(ShapeError(format!("{place} names {}, which is not a free client: a free-only roster holds nothing else", paid.client))),
        None => Ok(slots.to_vec()),
    }
}

/// The fallbacks of the clients a free roster names, refused when any of them is not free: a free roster costs nothing.
fn free_fallbacks(stages: &[(String, StageRouting)], fallbacks: &[(String, Vec<String>)], clients: &[(String, CriticClient)]) -> Result<(), ShapeError> {
    let named: Vec<&str> = stages.iter().flat_map(|(_, stage)| stage.free.iter().map(|slot| slot.client.as_str())).collect();
    for (client, names) in fallbacks.iter().filter(|(client, _)| named.contains(&client.as_str())) {
        if let Some(paid) = names.iter().find(|name| !is_free(clients, name)) {
            return Err(ShapeError(format!("fallbacks.{client} names {paid}, which is not a free client: the client is in a free-only roster")));
        }
    }
    Ok(())
}

/// The fallbacks, refused when any of them names a work client: a work client has no fallbacks.
fn open_fallbacks(fallbacks: &[(String, Vec<String>)], clients: &[(String, CriticClient)]) -> Result<Vec<(String, Vec<String>)>, ShapeError> {
    for (client, names) in fallbacks {
        let work = std::iter::once(client).chain(names.iter()).find(|name| !is_open(clients, name.as_str()));
        if let Some(work) = work {
            return Err(ShapeError(format!("fallbacks.{client} names {work}, a work client: it has no fallbacks")));
        }
    }
    Ok(fallbacks.to_vec())
}

fn read_stats_thresholds(fields: &Fields<'_>) -> Result<StatsThresholds, ShapeError> {
    Ok(StatsThresholds {
        min_adjudicated_findings: fields.positive_integer("min_adjudicated_findings")?,
        removal_features: fields.positive_integer("removal_features")?,
    })
}

/// The Pi provider of the one LiteLLM route that reaches free models, and the prefix every free model name carries.
pub const FREE_PROVIDER: &str = "litellm-free";
pub const FREE_MODEL_PREFIX: &str = "free/";

/// A Pi client's `free` mark: false when it names none, and never true on a route that is not public-only. A free
/// client names a `free/<model>` (on the free route, or a free step of a tier's route), and every client on the free
/// route is free, so a free model is never reached by any other name.
fn read_free(fields: &Fields<'_>, data_scope: &str, provider: &str, model: &str) -> Result<bool, ShapeError> {
    let free = fields.has("free") && fields.boolean("free")?;
    if free && data_scope != "public" {
        return Err(ShapeError("free must be false unless data_scope is public: a free-only roster is for public material alone".to_string()));
    }
    let named_free = model.starts_with(FREE_MODEL_PREFIX);
    if (free || provider == FREE_PROVIDER) && !(free && named_free) {
        return Err(ShapeError(format!(
            "a free model is reached only as {FREE_MODEL_PREFIX}<model> (on {FREE_PROVIDER}, or as a tier's step), marked free: true, and {FREE_PROVIDER} serves nothing else"
        )));
    }
    Ok(free)
}

/// The providers an OpenCode critic's model may name: the Go account's route, the general Mistral API keys' route, the
/// free proxy and OpenCode's own free models. A Vibe plan account (`litellm-vibe`, `litellm-vibe-study`) is used only by
/// the Vibe CLI, so no route to it is a critic's.
pub const OPENCODE_PROVIDERS: [&str; 4] = ["litellm-opencode-go", "litellm-vibe-api", "litellm-free", "opencode"];

/// An OpenCode critic's `free` mark and data scope, read with its model: a free model is `litellm-free/free/<id>` or
/// OpenCode's own `opencode/<id>-free`, is marked `free: true` and is public-only, and no other model is any of these.
fn read_opencode_model(fields: &Fields<'_>, model: &str, family: &str) -> Result<(String, bool), ShapeError> {
    let (provider, id) = model.split_once('/').unwrap_or(("", model));
    if !OPENCODE_PROVIDERS.contains(&provider) {
        return Err(ShapeError(format!(
            "model must be <provider>/<id> on one of {}: a Vibe plan account is never reached through OpenCode",
            OPENCODE_PROVIDERS.join(", ")
        )));
    }
    if provider == "litellm-opencode-go" && family == "mistral" {
        return Err(ShapeError("a Mistral model is not served by OpenCode Go: name it on litellm-vibe-api".to_string()));
    }
    let free_model = match provider {
        "litellm-free" => id.starts_with(FREE_MODEL_PREFIX),
        "opencode" => id.ends_with("-free"),
        _ => false,
    };
    if matches!(provider, "litellm-free" | "opencode") && !free_model {
        return Err(ShapeError(format!("a model on {provider} is free: name it {}", if provider == "opencode" { "opencode/<id>-free" } else { "litellm-free/free/<id>" })));
    }
    let free = fields.has("free") && fields.boolean("free")?;
    let data_scope = fields.one_of("data_scope", &DATA_SCOPES)?;
    if free != free_model || (data_scope == "public") != free_model {
        return Err(ShapeError("a free model is marked free: true with data_scope public, and no other model is: a free-only roster is for public material alone".to_string()));
    }
    Ok((data_scope, free))
}

/// One critic client: its kind, the binary it launches, the model it pins and the gateway model it may be pinned to.
pub fn read_critic_client(fields: &Fields<'_>) -> Result<CriticClient, ShapeError> {
    let kind = fields.one_of("kind", &CLIENT_KINDS)?;
    if kind == "opencode" {
        let binary = if fields.has("binary") { fields.string("binary")? } else { "opencode".to_string() };
        let family = fields.one_of("family", &MODEL_FAMILIES)?;
        let model = fields.string("model")?;
        let (data_scope, free) = read_opencode_model(fields, &model, &family)?;
        return Ok(CriticClient::OpenCode(OpenCodeCriticClient { binary, model, family, data_scope, free }));
    }
    if kind == "pi" {
        let binary = if fields.has("binary") { fields.string("binary")? } else { "pi".to_string() };
        let data_scope = fields.one_of("data_scope", &DATA_SCOPES)?;
        let family = fields.one_of("family", &MODEL_FAMILIES)?;
        let model = fields.string("model")?;
        let provider = fields.matching("provider", is_litellm_provider, "a LiteLLM route's Pi provider, litellm-<route>")?;
        let free = read_free(fields, &data_scope, &provider, &model)?;
        return Ok(CriticClient::Pi(PiCriticClient { binary, data_scope, family, free, model, provider, tier: fields.optional_string("tier")? }));
    }
    let gateway = if fields.has("gateway") { Some(read_gateway_model(&fields.object("gateway")?, &kind)?) } else { None };
    match kind.as_str() {
        "codex" => Ok(CriticClient::Codex(CodexCriticClient {
            binary: fields.string("binary")?,
            family: fields.literal_str("family", "openai")?,
            model: fields.string("model")?,
            gateway,
        })),
        "claude" => Ok(CriticClient::Claude(ClaudeCriticClient {
            binary: fields.string("binary")?,
            family: fields.literal_str("family", "anthropic")?,
            model: fields.string("model")?,
            gateway,
        })),
        "agy" => Ok(CriticClient::Agy(AgyCriticClient {
            binary: fields.string("binary")?,
            family: fields.literal_str("family", "google")?,
            model: fields.matching("model", is_gemini_model, "a Gemini model: agy's Claude and GPT-OSS models are never critics")?,
            gateway,
        })),
        _ => Ok(CriticClient::Vibe(VibeCriticClient {
            agent: fields.string("agent")?,
            binary: fields.string("binary")?,
            family: fields.one_of("family", &MODEL_FAMILIES)?,
            model: fields.string("model")?,
            prices: if fields.has("prices") { Some(read_token_prices(&fields.object("prices")?)?) } else { None },
            gateway,
        })),
    }
}

/// The gateway client model a critic client names: the alias the gateway lists, and a client of the critic's own kind.
fn read_gateway_model(fields: &Fields<'_>, kind: &str) -> Result<GatewayModel, ShapeError> {
    Ok(GatewayModel {
        client: fields.matching("client", |value| value == kind, &format!("{kind}, the kind of the critic client"))?,
        model: fields.string("model")?,
    })
}

/// Whether a Pi provider is a LiteLLM route's: `litellm-` and the route, in lower-case letters, digits and dashes.
pub fn is_litellm_provider(provider: &str) -> bool {
    let route = provider.strip_prefix("litellm-").unwrap_or("");
    !route.is_empty() && !route.starts_with('-') && route.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// Whether a model is a Gemini one: agy's Claude and GPT-OSS models are never critics.
fn is_gemini_model(model: &str) -> bool {
    model.starts_with("gemini-")
}

/// One critic of a stage's roster.
pub fn read_roster_slot(fields: &Fields<'_>) -> Result<RosterSlot, ShapeError> {
    Ok(RosterSlot {
        client: fields.string("client")?,
        lenses: fields.strings("lenses")?,
        max_price_usd: fields.number("max_price_usd")?,
        role: fields.string("role")?,
        time_limit_s: fields.number("time_limit_s")?,
    })
}

/// The triage rules, with the route its model is asked through.
fn read_triage_routing(fields: &Fields<'_>, clients: &[(String, CriticClient)]) -> Result<TriageRouting, ShapeError> {
    let rules = read_triage_rules(fields)?;
    let route = read_ask_route(&fields.object("model")?, clients, "triage.model")?;
    Ok(TriageRouting {
        changed_lines_threshold: rules.changed_lines_threshold,
        labels: rules.labels,
        model: TriageModelWithClient { route, max_price_usd: rules.model.max_price_usd, time_limit_s: rules.model.time_limit_s },
        risk_paths: rules.risk_paths,
    })
}

/// The route a question goes through: a `client` names a Vibe client of `clients` (the owner's explicit choice, and
/// the only way to Vibe), else `address` is a gateway address, and `public_address` the one a public repository uses
/// (`address` again when it names none).
fn read_ask_route(fields: &Fields<'_>, clients: &[(String, CriticClient)], place: &str) -> Result<AskRoute, ShapeError> {
    if fields.has("client") {
        let client = fields.string("client")?;
        return match client_named(clients, &client) {
            Some(CriticClient::Vibe(config)) => Ok(AskRoute::Vibe { client, config: config.clone() }),
            Some(other) => Err(ShapeError(format!("{place}.client must name a vibe client of clients; {client} is an {} client", other.kind()))),
            None => Err(ShapeError(format!("{place}.client must name a vibe client of clients; {client} is not defined"))),
        };
    }
    let private = fields.string("address")?;
    let public = fields.optional_string("public_address")?.unwrap_or_else(|| private.clone());
    for (key, address) in [("address", &private), ("public_address", &public)] {
        if !model_gateway::address::is_proxy_address(address) {
            return Err(ShapeError(format!("{place}.{key} must be a gateway address, <pricing>/<model> with the pricing one of {}; {address} is not", model_gateway::address::PRICINGS.join(", "))));
        }
    }
    Ok(AskRoute::Gateway(GatewayAddresses { private, public }))
}

/// The cold reader's route: a Vibe client of routing's `clients`, or gateway addresses.
fn read_cold_read_routing(fields: &Fields<'_>, clients: &[(String, CriticClient)]) -> Result<ColdReadRouting, ShapeError> {
    let route = read_ask_route(fields, clients, "cold_read")?;
    Ok(ColdReadRouting {
        route,
        max_price_usd: fields.number("max_price_usd")?,
        time_limit_s: fields.number("time_limit_s")?,
    })
}
