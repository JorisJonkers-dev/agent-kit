//! What a run's routing looked like to LiteLLM: whether the gateway could see which model served it and whether a
//! fallback fired.
//!
//! LiteLLM says so in the headers of its responses, and a delegate client talks to the proxy itself and shows the
//! gateway none of that. So a run records that it could not see (`hidden`), and a run on a client that never goes
//! through LiteLLM records `not-litellm`: the ledger says what it could not see, it does not guess.

use crate::json::{self, Value};

/// The clients that never call LiteLLM: their routing is not LiteLLM's to report.
const NOT_LITELLM: [&str; 3] = ["claude", "codex", "agy"];

/// How the gateway knew a run's routing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Capture {
    /// The client talks to LiteLLM itself and hides its headers from the gateway.
    Hidden,
    /// The client does not use LiteLLM.
    NotLitellm,
}

impl Capture {
    pub fn as_str(self) -> &'static str {
        match self {
            Capture::Hidden => "hidden",
            Capture::NotLitellm => "not-litellm",
        }
    }
}

/// A run's routing, as the ledger line writes it: what the gateway could not see is null.
#[derive(Clone, Debug, PartialEq)]
pub struct Routing {
    pub capture: Capture,
}

impl Routing {
    /// The routing of a run the gateway did not stand in front of: nothing seen, and why.
    pub fn unseen(client: &str) -> Routing {
        Routing { capture: if NOT_LITELLM.contains(&crate::run::harness_of(client)) { Capture::NotLitellm } else { Capture::Hidden } }
    }

    /// What the run's result and its `routing` event say: how the gateway knew the route, and whether the gateway
    /// itself fell back to another client model. What LiteLLM's headers would name is null: the gateway cannot see it.
    pub fn report(&self, client: &str, model: &str, gateway_fallback: bool) -> Value {
        json::object(vec![
            ("api_base", Value::Null),
            ("attempted_fallbacks", Value::Null),
            ("capture", Value::str(self.capture.as_str())),
            ("fallback_fired", Value::Null),
            ("gateway_fallback", Value::Bool(gateway_fallback)),
            ("litellm_model_id", Value::Null),
            ("requested", Value::Str(format!("{client} {model}"))),
            ("served_model", Value::Null),
        ])
    }
}
