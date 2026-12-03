//! The data policy: what a delegation may reach and carry.
//!
//! The scope is what a delegation would carry — a repository's content, or only
//! what the caller declares — and the decision is per client model: whether a
//! delegation may reach it at all, and whether it may carry code and history.

use crate::allowlist::{load_allowlist, AllowlistEntry};
use crate::config::{CostClass, GatewayConfig};
use crate::employer::EmployerAccess;
use crate::error::GatewayError;
use crate::git_remote::{identify_repository, RepositoryIdentity};
use crate::json::{object, Value};
use crate::models::{ListedModel, MissingClient, ModelListing, SkippedModel};
use crate::ports::Runtime;
use crate::visibility::repository_visibility;

/// What a delegation to one client model may carry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SendPermission {
    pub code: bool,
    pub history: bool,
}

/// One listed model with what the policy lets a delegation to it carry.
#[derive(Clone, Debug, PartialEq)]
pub struct PermittedModel {
    pub listed: ListedModel,
    pub inline_only: bool,
    pub may_send: SendPermission,
}

/// What the `models` command lists: the permitted models, the clients that are missing and the models skipped.
#[derive(Clone, Debug, PartialEq)]
pub struct PolicyListing {
    pub models: Vec<PermittedModel>,
    pub missing: Vec<MissingClient>,
    pub skipped: Vec<SkippedModel>,
}

/// What the data policy says about one client model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelPermission {
    pub client: String,
    pub model: String,
    /// Whether a delegation may reach this client model at all.
    pub permitted: bool,
    /// True when the delegation carries only what the caller declares, never a repository.
    pub inline_only: bool,
    pub may_send: SendPermission,
}

/// The data policy's decision for every client model, and one line saying why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PolicyDecision {
    pub reason: String,
    pub permissions: Vec<ModelPermission>,
}

/// What a delegation would carry: a repository's content, or only what the
/// caller declares. A repository with no remote, one owned by `nedap`, and one
/// GitHub says is public are decided by their own rule rather than by an
/// allowlist entry; any other repository, including one whose visibility could
/// not be read, is decided by its entry. A `nedap` repository reaches only the
/// employer's own clients, and only when this machine opts in (`employer`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DataScope {
    Outside,
    NoRemote,
    Nedap,
    Public { key: String },
    /// No repository, and the caller declares the prompt holds only public material (`"data_scope": "public"`).
    Declared,
    Repository { key: String, entry: Option<AllowlistEntry> },
}

/// One client model the policy decides about: the client that serves it, its
/// id, and the family it belongs to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PolicySubject {
    pub client: String,
    pub model: String,
    pub family: String,
}

/// The cost classes a delegation outside any repository may reach.
const INLINE_COST_CLASSES: [CostClass; 3] = [CostClass::Free, CostClass::Subsidised, CostClass::MeteredPersonal];

const NOTHING: SendPermission = SendPermission { code: false, history: false };
const EVERYTHING: SendPermission = SendPermission { code: true, history: true };

/// The key the override's `disabled` list names a model by.
fn model_key(client: &str, model: &str) -> String {
    format!("{client}:{model}")
}

/// The data policy for one scope: per client model, whether a delegation may
/// reach it and what it may carry. A model the owner disabled is left out.
pub fn decide_policy(config: &GatewayConfig, scope: &DataScope, subjects: &[PolicySubject]) -> PolicyDecision {
    let permissions = subjects
        .iter()
        .filter(|subject| !config.disabled.contains(&model_key(&subject.client, &subject.model)))
        .map(|subject| permission(config, subject, scope))
        .collect();
    PolicyDecision { reason: reason_for(scope, config.settings.employer_repositories.as_ref()), permissions }
}

fn permission(config: &GatewayConfig, subject: &PolicySubject, scope: &DataScope) -> ModelPermission {
    let base = |inline_only: bool, may_send: SendPermission, permitted: bool| ModelPermission {
        client: subject.client.clone(),
        model: subject.model.clone(),
        permitted,
        inline_only,
        may_send,
    };
    match scope {
        DataScope::Outside => {
            let permitted = config.clients.get(&subject.client).is_some_and(|client| INLINE_COST_CLASSES.contains(&client.cost_class));
            base(true, NOTHING, permitted)
        }
        DataScope::NoRemote => base(false, NOTHING, false),
        // A nedap repository sends nothing to any client, whatever its visibility or an entry says, unless this
        // machine opts in; then only to the employer's own clients it lists, by name, never by cost class or binary.
        // A client on a public-only route stays refused, as it is for any repository that is not public.
        DataScope::Nedap => match &config.settings.employer_repositories {
            Some(access) if access.reaches(&subject.client) && config.clients.get(&subject.client).is_some_and(|client| !client.public_only) => {
                base(false, SendPermission { code: access.code, history: access.history }, true)
            }
            _ => base(false, NOTHING, false),
        },
        // A public repository is not held to the allowlist: every client, a public-only route among them, with code and history.
        DataScope::Public { .. } => base(false, EVERYTHING, true),
        // Public material the caller declared: no repository, so inline like any other repository-less run, and to the
        // same cost classes. What the caller vouches for is that the prompt is public, never that employer money may be spent.
        DataScope::Declared => {
            let permitted = config.clients.get(&subject.client).is_some_and(|client| INLINE_COST_CLASSES.contains(&client.cost_class));
            base(true, EVERYTHING, permitted)
        }
        DataScope::Repository { entry, .. } => {
            let may_send = match entry {
                None => NOTHING,
                Some(entry) => SendPermission { code: entry.code, history: entry.history },
            };
            // A client on a public-only route never reaches a repository that is not public, whatever its entry lists.
            // OpenCode's own free models run on the Zen service, whose terms let it keep or train on prompts, so
            // they are public-only like any other free model, whatever the rest of the OpenCode client reaches.
            let zen_free = subject.client == "opencode" && crate::run::is_zen_free(&subject.model);
            let public_only = zen_free || crate::run::is_public_only_route(&subject.client, &subject.model) || config.clients.get(&subject.client).is_some_and(|client| client.public_only);
            let allows_family = entry.as_ref().is_some_and(|entry| entry.families.contains(&subject.family));
            base(false, may_send, allows_family && !public_only)
        }
    }
}

/// One line saying why the policy decided what it did; `employer` is this machine's opt-in for a nedap repository.
fn reason_for(scope: &DataScope, employer: Option<&EmployerAccess>) -> String {
    match scope {
        DataScope::Outside => "no repository: only inline content, to subsidised and metered-personal clients".to_string(),
        DataScope::NoRemote => "the repository has no remote, so nothing is sent".to_string(),
        DataScope::Nedap => match employer {
            None => "a nedap repository: nothing is sent to any model".to_string(),
            Some(access) => format!("a nedap repository: only the employer's clients ({})", access.clients.join(", ")),
        },
        DataScope::Public { key } => format!("{key} is public on GitHub, so the allowlist does not apply: every client, with code and history"),
        DataScope::Declared => "data_scope public: the caller declares the prompt holds only public material, so a public-only route may be sent it inline, to subsidised and metered-personal clients".to_string(),
        DataScope::Repository { key, entry } => match entry {
            None => format!("{key} has no allowlist entry, so nothing is sent"),
            Some(entry) if entry.families.is_empty() => format!("{key}: the entry allows no family"),
            Some(entry) => format!("{key}: the entry allows {}", entry.families.join(", ")),
        },
    }
}

/// The listed models the policy permits, each with what it may carry; the
/// missing and skipped lists stay as they were.
pub fn permitted_models(listing: ModelListing, decision: &PolicyDecision) -> PolicyListing {
    let models = listing
        .models
        .into_iter()
        .filter_map(|model| {
            let permission = decision
                .permissions
                .iter()
                .rev()
                .find(|permission| permission.client == model.client && permission.model == model.model)?;
            if !permission.permitted {
                return None;
            }
            Some(PermittedModel { listed: model, inline_only: permission.inline_only, may_send: permission.may_send })
        })
        .collect();
    PolicyListing { models, missing: listing.missing, skipped: listing.skipped }
}

/// What a delegation from `repo` would carry: a repository's content, or only
/// what the caller declares. No `repo`, and a path in no repository, both mean
/// the caller declares its content itself; a path git cannot read is an error,
/// never a permissive scope. A `nedap` remote decides before visibility is
/// asked; a repository is public only when GitHub says so, and one whose
/// visibility cannot be read is held to its allowlist entry.
pub fn resolve_scope(runtime: &Runtime, repo: Option<&str>) -> Result<DataScope, GatewayError> {
    let Some(repo) = repo else {
        return Ok(DataScope::Outside);
    };
    let Some(root) = git_or_fail(repo, runtime.git.root(repo))? else {
        return Ok(DataScope::Outside);
    };
    match identify_repository(&git_or_fail(repo, runtime.git.remotes(&root))?) {
        RepositoryIdentity::DeniedOwner { .. } => Ok(DataScope::Nedap),
        RepositoryIdentity::NoRemote => Ok(DataScope::NoRemote),
        RepositoryIdentity::Identified { key, location } => {
            if repository_visibility(runtime, &location).is_public() {
                return Ok(DataScope::Public { key });
            }
            let allowlist = load_allowlist(runtime)?;
            Ok(DataScope::Repository { entry: allowlist.repositories.get(&key).cloned(), key })
        }
    }
}

/// The only `data_scope` a delegation may declare: its prompt holds public material only.
pub const DECLARED_PUBLIC: &str = "public";

/// Reads a `data_scope` member: absent, or `"public"`.
pub fn read_data_scope(value: Option<&crate::json::Value>) -> Result<Option<String>, GatewayError> {
    match value {
        None => Ok(None),
        Some(Value::Str(scope)) if scope == DECLARED_PUBLIC => Ok(Some(scope.clone())),
        Some(_) => Err(GatewayError::invalid_input(format!("data_scope must be \"{DECLARED_PUBLIC}\" (the prompt holds only public material), or left out"))),
    }
}

/// What a delegation carries when it may declare its content public: `repo` as [`resolve_scope`] has it, except
/// that a delegation with no repository that declares `data_scope: "public"` carries declared public material.
/// A declaration never overrules a repository: one that is not public (a private one, a `nedap` one, one with no
/// remote) refuses it, and so does a `repo` git cannot resolve to a repository, which is not "no repository".
pub fn resolve_declared_scope(runtime: &Runtime, repo: Option<&str>, declared: Option<&str>) -> Result<DataScope, GatewayError> {
    let scope = resolve_scope(runtime, repo)?;
    if declared.is_none() {
        return Ok(scope);
    }
    match scope {
        DataScope::Outside if repo.is_none() => Ok(DataScope::Declared),
        DataScope::Outside => Err(GatewayError::new(
            "policy-refused",
            "data_scope public is refused: the path is in no repository, so nothing shows what it holds, and a declaration covers a prompt, never a directory".to_string(),
        )),
        DataScope::Public { key } => Ok(DataScope::Public { key }),
        // Said without the machine's opt-in, which this refusal does not read: a nedap repository is never public material.
        DataScope::Nedap => Err(GatewayError::new(
            "policy-refused",
            "data_scope public is refused: the repository is not public (a nedap repository), and a declaration never overrules a repository".to_string(),
        )),
        other => Err(GatewayError::new(
            "policy-refused",
            format!("data_scope public is refused: the repository is not public ({}), and a declaration never overrules a repository", reason_for(&other, None)),
        )),
    }
}

/// A git that cannot read the path is an error naming the path and git's message.
fn git_or_fail<T>(repo: &str, result: Result<T, String>) -> Result<T, GatewayError> {
    result.map_err(|message| GatewayError::new("repository-unreadable", format!("{repo}: {message}")))
}

/// One permitted model as the `models` command prints it.
pub fn permitted_model_json(model: &PermittedModel) -> Value {
    let free = if model.listed.free { vec![("free", Value::Bool(true))] } else { Vec::new() };
    object([
        ("client", Value::str(&model.listed.client)),
        ("cost_class", Value::str(model.listed.cost_class.as_str())),
        ("family", Value::str(&model.listed.family)),
        ("model", Value::str(&model.listed.model)),
        ("notes", Value::str(&model.listed.notes)),
        ("source", Value::str(model.listed.source.as_str())),
        ("tier", model.listed.tier.map_or(Value::Null, |tier| Value::str(tier.as_str()))),
    ]
    .into_iter()
    .chain(free)
    .chain([
        ("inline_only", Value::Bool(model.inline_only)),
        ("may_send", object(vec![("code", Value::Bool(model.may_send.code)), ("history", Value::Bool(model.may_send.history))])),
    ])
    .collect())
}

/// The `models` command's result: the policy line, the status, and the listing.
pub fn models_result_json(policy_reason: &str, listing: &PolicyListing, profiles: &Value, warning: Option<&str>) -> Value {
    let missing = listing
        .missing
        .iter()
        .map(|missing| object(vec![("client", Value::str(&missing.client)), ("reason", Value::str(&missing.reason))]))
        .collect();
    let skipped = listing
        .skipped
        .iter()
        .map(|skipped| {
            object(vec![
                ("client", Value::str(&skipped.client)),
                ("model", Value::str(&skipped.model)),
                ("reason", Value::str(&skipped.reason)),
            ])
        })
        .collect();
    object(
        [
        ("policy", Value::str(policy_reason)),
        ("status", Value::str("ok")),
        ("missing", Value::Arr(missing)),
        ("models", Value::Arr(listing.models.iter().map(permitted_model_json).collect())),
        ("skipped", Value::Arr(skipped)),
        ("profiles", profiles.clone()),
    ]
    .into_iter()
    .chain(warning.map(|warning| ("warnings", Value::Arr(vec![Value::str(warning)]))))
    .collect())
}
