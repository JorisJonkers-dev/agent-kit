//! The routing record: what the gateway can say of how LiteLLM routed a run. It stands in front of no client, so it
//! records why it saw nothing.

use crate::json::Value;
use crate::routing::{Capture, Routing};

#[test]
fn a_client_the_gateway_does_not_stand_in_front_of_records_why_nothing_was_seen() {
    for client in ["claude", "codex", "agy"] {
        assert_eq!(Routing::unseen(client).capture, Capture::NotLitellm, "{client}");
    }
    for client in ["vibe", "hermes", "opencode"] {
        assert_eq!(Routing::unseen(client).capture, Capture::Hidden, "{client}");
    }
    let names: Vec<&str> = [Capture::Hidden, Capture::NotLitellm].iter().map(|capture| capture.as_str()).collect();
    assert_eq!(names, ["hidden", "not-litellm"]);
}

#[test]
fn the_routing_report_says_how_the_route_was_known_and_leaves_what_the_gateway_could_not_see_null() {
    let report = Routing::unseen("opencode").report("opencode", "litellm-free/free/glm", true);
    let object = report.as_object().expect("an object");
    let get = |key: &str| object.get(key).cloned();
    assert_eq!(get("capture"), Some(Value::str("hidden")));
    assert_eq!(get("gateway_fallback"), Some(Value::Bool(true)));
    assert_eq!(get("requested"), Some(Value::str("opencode litellm-free/free/glm")));
    for unseen in ["litellm_model_id", "api_base", "served_model", "attempted_fallbacks", "fallback_fired"] {
        assert_eq!(get(unseen), Some(Value::Null), "{unseen}");
    }
}
