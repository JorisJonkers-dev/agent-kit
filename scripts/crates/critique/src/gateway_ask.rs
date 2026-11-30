//! Putting a plain question (triage's yes/no, the cold read's three answers) to a model by gateway address
//! (`paid/qwen3.8-flash`, `auto/deepseek-flash`). The gateway's planner picks the chain for the repository's data, and
//! the question goes to the first planned step that runs on OpenCode, read-only, with no tool beyond reading its packet.
//! Vibe is never a step of this path: a question reaches Vibe only when the owner's routing names a `vibe-*` client.
//!
//! The seam to the gateway's chain runner is `ask_step`: it launches one planned step and says which step ran. When the
//! runner exists it replaces `ask_step` (and the walk down the chain that `plan_ask` leaves to it), and `AskStep` stays
//! what the ledger and the reports record.

use crate::clients::{CriticTokens, ModelAnswer, ModelAnswerReport, ModelQuestion};
use crate::error::CritiqueError;
use crate::flow_budget::{GatewayClient, LedgerClient};
use crate::plan::plan_limit;
use crate::routing::{AskRoute, GatewayAddresses, VibeCriticClient};
use crate::runtime::Runtime;
use crate::vibe_client::{launch_error, on_path, vibe_ask, vibe_readiness};
use model_gateway::chain::{plan_address, Conditions, Data};
use model_gateway::client_run::{ClientRun, ClientRunRequest};
use model_gateway::extras::RunExtras;
use model_gateway::launchers::LaunchRequest;
use model_gateway::outputs::open_code_output;
use model_gateway::ports::ProcessResult;
use model_gateway::run::{RunClient, RunMode};
use model_gateway::text::js_trim;
use std::collections::BTreeMap;

/// The only client a question reaches through a gateway address, and its program.
pub const CLIENT: &str = "opencode";

/// What OpenCode's `read` shows of one file before it cuts the text short: 2000 lines or 50 KB. A file beyond either is
/// not asked about, since the model could answer from part of it.
pub const READ_LINES: usize = 2000;
pub const READ_BYTES: usize = 50 * 1024;

/// The step a question goes to, as the chain planned it.
#[derive(Clone, Debug, PartialEq)]
pub struct AskStep {
    /// The address that was planned, such as `paid/qwen3.8-flash`.
    pub address: String,
    /// The chain step that serves it, such as `go`.
    pub step: String,
    /// The model string OpenCode is launched with, such as `litellm-opencode-go/qwen3.8-flash`, formed as the gateway forms OpenCode model ids.
    pub model: String,
    /// The model's family, which the repository's allowlist must name unless the repository is public.
    pub family: String,
}

/// A question's step, or why it has none.
#[derive(Clone, Debug, PartialEq)]
pub enum Planned {
    Step(AskStep),
    Unavailable(String),
}

/// Whether a file's text is more than one `read` shows: such a file is not put to a model.
pub fn too_long_to_read(text: &str) -> bool {
    text.len() > READ_BYTES || text.split('\n').count() > READ_LINES
}

/// Plans the address for the repository's data, read-only, and takes the first step that runs on OpenCode. Steps of
/// another client (Vibe's plan, agy) are passed over, as a question never goes to them by address.
pub fn plan_ask(runtime: &Runtime, addresses: &GatewayAddresses, public: bool) -> Planned {
    let address = addresses.for_repository(public);
    let conditions = Conditions { mode: Some(RunMode::ReadOnly), effort: None, data: if public { Data::Public } else { Data::Private }, blocked: BTreeMap::new() };
    let chain = match plan_address(&runtime.gateway, address, &conditions) {
        Ok(chain) => chain,
        Err(error) => return Planned::Unavailable(format!("{address}: {}", error.message)),
    };
    let step = chain.steps.iter().find(|step| step.skip.is_none() && step.client == CLIENT);
    match (step, chain.family.as_ref()) {
        (Some(step), Some(family)) => match &step.launch_model {
            Some(model) => Planned::Step(AskStep { address: address.to_string(), step: step.step.clone(), model: model.clone(), family: family.clone() }),
            None => Planned::Unavailable(format!("{address}: the {} step names no provider to launch on", step.step)),
        },
        _ => Planned::Unavailable(format!("no step of the chain can ask: {}", chain.summary())),
    }
}

/// Where a question goes: the Vibe client the owner's routing names, or the step the gateway planned.
pub enum Via<'a> {
    Vibe { client: &'a str, config: &'a VibeCriticClient },
    Gateway(AskStep),
}

impl Via<'_> {
    /// The name the ledger and the reports call the route by: the Vibe client's, or the gateway address.
    pub fn name(&self) -> &str {
        match self {
            Via::Vibe { client, .. } => client,
            Via::Gateway(step) => &step.address,
        }
    }

    /// The model the route runs: Vibe's own, or the string OpenCode is launched with.
    pub fn model(&self) -> &str {
        match self {
            Via::Vibe { config, .. } => &config.model,
            Via::Gateway(step) => &step.model,
        }
    }

    pub fn family(&self) -> &str {
        match self {
            Via::Vibe { config, .. } => &config.family,
            Via::Gateway(step) => &step.family,
        }
    }

    /// The step of the chain that ran, for a gateway route.
    pub fn step(&self) -> Option<String> {
        match self {
            Via::Vibe { .. } => None,
            Via::Gateway(step) => Some(step.step.clone()),
        }
    }

    /// The client as the ledger records it.
    pub fn ledger_client(&self) -> LedgerClient {
        match self {
            Via::Vibe { config, .. } => LedgerClient { kind: "vibe".to_string(), gateway: config.gateway.as_ref().map(gateway_client) },
            Via::Gateway(step) => LedgerClient { kind: CLIENT.to_string(), gateway: Some(GatewayClient { client: CLIENT.to_string(), model: step.model.clone() }) },
        }
    }

    /// What Vibe itself priced the run at, which only a Vibe route has.
    pub fn vibe_cost(&self, report: &ModelAnswerReport) -> Option<Option<f64>> {
        matches!(self, Via::Vibe { .. }).then_some(report.vibe_cost_usd)
    }

    /// Puts the question to the route.
    pub fn ask(&self, runtime: &Runtime, question: &ModelQuestion) -> Result<ModelAnswerReport, CritiqueError> {
        match self {
            Via::Vibe { config, .. } => vibe_ask(runtime, question, config),
            Via::Gateway(step) => ask_step(runtime, question, step),
        }
    }
}

/// The gateway client model a critic client is pinned to, as the ledger records it.
pub(crate) fn gateway_client(gateway: &crate::routing::GatewayModel) -> GatewayClient {
    GatewayClient { client: gateway.client.clone(), model: gateway.model.clone() }
}

/// Why a question may not be asked: the repository's allowlist does not name the family, the client is at its plan
/// limit, or it cannot run (no step to ask, the client not installed or not signed in).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Barred {
    Family,
    Budget,
    Unavailable,
}

/// The route a question goes through, or why it may not run, with the family for `Family` and the reason otherwise.
/// A gateway address is planned for the repository's data, and the step it plans is held to the allowlist as a Vibe
/// client is.
pub fn route_via<'a>(runtime: &Runtime, route: &'a AskRoute, allowed: &[String], public: bool) -> Result<Result<Via<'a>, (Barred, String)>, CritiqueError> {
    let (via, limited) = match route {
        AskRoute::Vibe { client, config } => (Via::Vibe { client, config }, "vibe"),
        AskRoute::Gateway(addresses) => match plan_ask(runtime, addresses, public) {
            Planned::Step(step) => (Via::Gateway(step), CLIENT),
            Planned::Unavailable(reason) => return Ok(Err((Barred::Unavailable, reason))),
        },
    };
    if !allowed.iter().any(|family| family == via.family()) {
        return Ok(Err((Barred::Family, via.family().to_string())));
    }
    if let Some(reason) = plan_limit(runtime, limited)?.unable_to_start {
        return Ok(Err((Barred::Budget, reason)));
    }
    let unready = match &via {
        Via::Vibe { config, .. } => Some(vibe_readiness(runtime, config)?).filter(|ready| !ready.ready).map(|ready| ready.detail.unwrap_or_default()),
        Via::Gateway(_) => installed(runtime),
    };
    Ok(match unready {
        Some(detail) => Err((Barred::Unavailable, detail)),
        None => Ok(via),
    })
}

/// Why OpenCode cannot run here, or `None` while it can.
fn installed(runtime: &Runtime) -> Option<String> {
    (!on_path(runtime, CLIENT)).then(|| format!("{CLIENT} is not installed on this machine"))
}

/// Launches the step with the question, read-only in the question's working directory, and reads OpenCode's stream.
pub fn ask_step(runtime: &Runtime, question: &ModelQuestion, step: &AskStep) -> Result<ModelAnswerReport, CritiqueError> {
    let paths = crate::paths::launch_paths(runtime, &question.output_dir, &question.prompt_path, &question.work_dir)?;
    let request = ClientRunRequest {
        launch: LaunchRequest { model: step.model.clone(), time_limit_s: question.time_limit_s, max_price_usd: Some(question.max_price_usd), mode: Some(RunMode::ReadOnly), provider: None },
        binary: CLIENT.to_string(),
        client: RunClient::Opencode,
        prompt: runtime.files.read_text(&paths.prompt_path).map_err(CritiqueError::from_fs)?,
        paths,
        // The question's content is in its packet: the run reads it and nothing else, with no web or search tool.
        extras: RunExtras { tools: Some(vec!["read".to_string()]), ..RunExtras::default() },
    };
    let gateway = ClientRun { process: runtime.gateway.process.as_ref(), files: runtime.gateway.files.as_ref(), env: &runtime.gateway.env, clock: runtime.clock.as_ref() };
    let launched = gateway.launch(&request).map_err(launch_error)?;
    Ok(report_of(&launched.result, question.time_limit_s))
}

/// What a run's exit code and stream say: the model's final message, or why there is none. OpenCode exits 0 after a
/// provider error too, so the stream's own failure counts. Nothing is charged to Vibe's cap: the run's own price, where
/// the stream carries one, is its cost.
pub fn report_of(result: &ProcessResult, time_limit_s: f64) -> ModelAnswerReport {
    let output = open_code_output(&result.stdout);
    let failed = |failure: &str, detail: String| ModelAnswer::Failed { failure: failure.to_string(), detail, cost_usd: output.charged };
    let said = js_trim(result.stderr.split('\n').find(|line| !js_trim(line).is_empty()).unwrap_or("")).to_string();
    let answer = if result.timed_out {
        failed("timeout", format!("opencode did not return within {}s, so the outer timer killed it", model_gateway::json::number_text(time_limit_s)))
    } else if result.exit_code != 0 {
        failed(&format!("exit-{}", result.exit_code), format!("opencode exited {}: {said}", result.exit_code))
    } else if let Some(error) = &output.error {
        failed("client-error", format!("opencode reported an error: {}", error.text))
    } else if output.failure.is_some() {
        failed("client-error", "opencode reported an error".to_string())
    } else {
        match &output.answer {
            Some(text) => ModelAnswer::Answered { text: text.clone(), cost_usd: output.charged },
            None => failed("empty-output", "opencode ended without a final message".to_string()),
        }
    };
    let tokens = (output.tokens.input > 0.0 || output.tokens.output > 0.0).then(|| CriticTokens { cached: output.tokens.cached, input: output.tokens.input, output: output.tokens.output });
    ModelAnswerReport { exit_code: result.exit_code, stdout: result.stdout.clone(), stderr: result.stderr.clone(), answer, charged_usd: 0.0, tokens, vibe_cost_usd: None }
}
