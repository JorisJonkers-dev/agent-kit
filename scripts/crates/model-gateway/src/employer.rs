//! Employer repositories (docs/adr/0022): a repository owned by the employer's GitHub organisation sends nothing to
//! any client, unless this machine opts in, and then only to the employer's own clients.
//!
//! The employer's clients are named here, in code, and never derived from a cost class or a binary: `claude` and
//! `claude-personal` share both, and only `claude` is signed in to the employer's account. The opt-in lives in the
//! machine override alone (`settings.employer_repositories`), is off when absent, and may list only clients of
//! `EMPLOYER_CLIENTS`; any other client it names is an `invalid-config` error, never quietly ignored.

use crate::config_parse::{invalid, refuse_unknown_fields, require_strings};
use crate::error::GatewayError;
use crate::git_remote::DENIED_OWNER;
use crate::json::Value;

/// The only clients an employer repository may ever reach: Codex on the employer's OpenAI account, and Claude Code on
/// the employer's Claude account. `claude-personal` is left out although it runs the same `claude` program.
pub const EMPLOYER_CLIENTS: [&str; 2] = ["codex", "claude"];

/// The fields one organisation's opt-in has.
const FIELDS: [&str; 3] = ["clients", "code", "history"];

/// What this machine lets an employer repository send: to which of the employer's clients, and whether code and
/// history go with it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EmployerAccess {
    pub clients: Vec<String>,
    pub code: bool,
    pub history: bool,
}

impl EmployerAccess {
    /// Whether a delegation from an employer repository may reach `client`: one of the employer's clients, and one
    /// the opt-in lists.
    pub fn reaches(&self, client: &str) -> bool {
        EMPLOYER_CLIENTS.contains(&client) && self.clients.iter().any(|listed| listed == client)
    }
}

/// `settings.employer_repositories` of the machine override over `base`: absent keeps `base`, an object keyed by the
/// employer's organisation replaces it, and an object that names no organisation turns the opt-in off.
pub fn merge(base: Option<&EmployerAccess>, raw: Option<&Value>) -> Result<Option<EmployerAccess>, GatewayError> {
    let where_ = "settings.employer_repositories";
    let Some(raw) = raw else { return Ok(base.cloned()) };
    let Some(object) = raw.as_object() else {
        return Err(invalid(format!("{where_} must be an object keyed by the employer's GitHub organisation ({DENIED_OWNER})")));
    };
    refuse_unknown_fields(object, where_, &[DENIED_OWNER], "an employer organisation")?;
    object.get(DENIED_OWNER).map(|access| read(access, &format!("{where_}.{DENIED_OWNER}"))).transpose()
}

/// One organisation's opt-in: `clients` (each one of `EMPLOYER_CLIENTS`), `code`, and `history` (false when left out).
fn read(raw: &Value, where_: &str) -> Result<EmployerAccess, GatewayError> {
    let Some(object) = raw.as_object() else {
        return Err(invalid(format!("{where_} must be an object with clients, code and history")));
    };
    refuse_unknown_fields(object, where_, &FIELDS, "a field an employer opt-in has")?;
    let clients = require_strings(object.get("clients"), &format!("{where_}.clients"))?;
    if let Some(other) = clients.iter().find(|client| !EMPLOYER_CLIENTS.contains(&client.as_str())) {
        return Err(invalid(format!(
            "{where_}.clients names {other}, which is not one of the employer's clients ({}): an employer repository never reaches any other",
            EMPLOYER_CLIENTS.join(", ")
        )));
    }
    let flag = |name: &str, default: Option<bool>| match (object.get(name), default) {
        (Some(Value::Bool(stated)), _) => Ok(*stated),
        (None, Some(default)) => Ok(default),
        _ => Err(invalid(format!("{where_}.{name} must be true or false"))),
    };
    Ok(EmployerAccess { clients, code: flag("code", None)?, history: flag("history", Some(false))? })
}

/// The refusal of an opt-in in the shipped defaults: it is this machine's own, so no release can turn it on.
pub fn refuse_in_defaults(raw: Option<&Value>) -> Result<(), GatewayError> {
    match raw {
        None => Ok(()),
        Some(_) => Err(invalid("settings.employer_repositories is the machine's own opt-in: the shipped defaults never set it")),
    }
}
