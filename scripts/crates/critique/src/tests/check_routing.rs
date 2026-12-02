//! `check-routing`: the shipped profiles and routing against the catalogue snapshot, and what it reports when a
//! roster names a model the catalogue refuses.

use super::cli::runtime;
use super::scenarios::Sandbox;
use crate::check_routing::{check, profile_problems, routing_problems, run};
use crate::error::CritiqueError;
use crate::routing::parse_routing;
use model_gateway::json::{parse, Value};
use model_gateway::litellm_catalogue::{parse_catalogue, LiteLlmCatalogue};

const SNAPSHOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../registry/litellm-catalogue.json");

fn json(text: &str) -> Value {
    parse(text).expect("json")
}

fn snapshot() -> LiteLlmCatalogue {
    parse_catalogue(&json(&std::fs::read_to_string(SNAPSHOT).expect("the repository's catalogue snapshot"))).expect("a catalogue")
}

/// A catalogue with one route, `google`, probing the given models, and one group per model served by it.
fn catalogue(models: &[(&str, &str)]) -> LiteLlmCatalogue {
    let listed: Vec<String> = models.iter().map(|(id, status)| format!("{{\"id\":\"google/{id}\",\"metadata\":{{\"status\":\"{status}\",\"free\":false}}}}")).collect();
    let groups: Vec<String> = models
        .iter()
        .map(|(id, _)| format!("\"paid/{id}\":{{\"public\":true,\"deployments\":[{{\"route\":\"google\",\"upstream_id\":\"{id}\",\"order\":1}}]}}"))
        .collect();
    let text = format!("{{\"updated_at\":\"2026-11-15T21:17:08Z\",\"providers\":{{\"google\":{{\"models\":[{}]}}}},\"groups\":{{{}}}}}", listed.join(","), groups.join(","));
    parse_catalogue(&json(&text)).expect("a catalogue")
}

fn routing(model: &str, extra_stage: &str, fallbacks: &str) -> crate::routing::Routing {
    let slot = |client: &str| format!("{{\"client\":\"{client}\",\"role\":\"gap-critic\",\"lenses\":[],\"max_price_usd\":0.3,\"time_limit_s\":240}}");
    let text = format!(
        "{{\"version\":1,\"clients\":{{\
         \"oc-a\":{{\"kind\":\"opencode\",\"model\":\"litellm-opencode-go/{model}\",\"family\":\"google\",\"data_scope\":\"any\"}},\
         \"oc-b\":{{\"kind\":\"opencode\",\"model\":\"litellm-opencode-go/bad\",\"family\":\"zhipu\",\"data_scope\":\"any\"}},\
         \"oc-unrouted\":{{\"kind\":\"opencode\",\"model\":\"litellm-opencode-go/bad\",\"family\":\"alibaba\",\"data_scope\":\"any\"}},\
         \"claude-w\":{{\"kind\":\"claude\",\"binary\":\"claude\",\"model\":\"m\",\"family\":\"anthropic\"}}}},\
         \"fallbacks\":{{{fallbacks}}},\
         \"stages\":{{\"spec\":{{\"distinct_families\":true,\"base\":[{}],\"work\":[{}]{extra_stage}}}}}}}",
        slot("oc-a"),
        slot("claude-w")
    );
    parse_routing(&json(&text)).expect("routing")
}

#[test]
fn the_shipped_routing_names_only_models_the_snapshot_can_run() {
    let routing = parse_routing(&json(model_gateway::SHIPPED_ROUTING)).expect("the shipped routing");
    assert_eq!(routing_problems(&snapshot(), &routing), Vec::<String>::new());
}

#[test]
fn a_routing_client_that_a_roster_names_and_the_catalogue_refuses_is_reported() {
    let found = catalogue(&[("good", "usable"), ("bad", "error")]);
    // oc-a is in a base slot; oc-b only as a fallback; oc-unrouted nowhere; claude-w is not an OpenCode client.
    let named = routing("bad", "", "\"oc-a\":[\"oc-b\"]");
    assert_eq!(
        routing_problems(&found, &named),
        vec![
            "routing client oc-a: litellm-opencode-go/bad on opencode cannot run: the LiteLLM catalogue marks it error on route google".to_string(),
            "routing client oc-b: litellm-opencode-go/bad on opencode cannot run: the LiteLLM catalogue marks it error on route google".to_string(),
        ]
    );
    let usable = routing("good", "", "");
    assert_eq!(routing_problems(&found, &usable), Vec::<String>::new());
}

#[test]
fn deep_and_adr_slots_count_as_named() {
    let found = catalogue(&[("bad", "error")]);
    let slot = "{\"client\":\"oc-b\",\"role\":\"gap-critic\",\"lenses\":[],\"max_price_usd\":0.3,\"time_limit_s\":240}";
    let deep = routing("good", &format!(",\"deep\":[{slot}]"), "");
    assert_eq!(routing_problems(&found, &deep).len(), 1);
    let adr = routing("good", &format!(",\"adr\":[{slot}]"), "");
    assert_eq!(routing_problems(&found, &adr).len(), 1);
}

#[test]
fn check_routing_passes_on_the_snapshot_and_fails_on_a_catalogue_that_refuses_a_shipped_model() {
    let runtime = runtime("");
    let passed = run(&json(&format!("{{\"catalogue\":\"{SNAPSHOT}\"}}")), &runtime).expect("a result");
    assert_eq!(passed, json("{\"problems\":[],\"status\":\"passed\"}"));

    let sandbox = Sandbox::new();
    let text = std::fs::read_to_string(SNAPSHOT).expect("snapshot").replace("\"status\": \"usable\"", "\"status\": \"blocked\"");
    let path = format!("{}/blocked.json", sandbox.text());
    std::fs::write(&path, text).expect("write");
    let failed = run(&json(&format!("{{\"catalogue\":\"{path}\"}}")), &runtime).expect("a result");
    let object = failed.as_object().expect("an object");
    assert_eq!(object.get("status").and_then(Value::as_str), Some("failed"));
    assert!(matches!(object.get("problems"), Some(Value::Arr(problems)) if !problems.is_empty()));
}

#[test]
fn check_routing_refuses_input_it_cannot_read() {
    let runtime = runtime("");
    let sandbox = Sandbox::new();
    let broken = format!("{}/broken.json", sandbox.text());
    std::fs::write(&broken, "{").expect("write");
    let not_catalogue = format!("{}/array.json", sandbox.text());
    std::fs::write(&not_catalogue, "[]").expect("write");
    let error = |input: String| run(&json(&input), &runtime).expect_err("an error");
    assert_eq!(error("{}".to_string()).code, "invalid-input");
    assert_eq!(error(format!("{{\"catalogue\":\"{}/missing.json\"}}", sandbox.text())).code, "unexpected");
    assert_eq!(error(format!("{{\"catalogue\":\"{broken}\"}}")).code, "invalid-input");
    assert_eq!(error(format!("{{\"catalogue\":\"{not_catalogue}\"}}")), CritiqueError::new("invalid-input", format!("check-routing input: {not_catalogue}: not a JSON object")));
}

#[test]
fn a_shipped_file_that_is_not_what_it_should_be_is_named() {
    let found = catalogue(&[("good", "usable")]);
    assert_eq!(check(&found, "{", "{}").expect_err("bad routing").code, "unexpected");
    assert_eq!(check(&found, "{}", "{}").expect_err("incomplete routing").code, "invalid-routing");
    assert_eq!(check(&found, model_gateway::SHIPPED_ROUTING, "{").expect_err("bad defaults").code, "unexpected");
}

/// A catalogue with one route, `openrouter`, probing each model with its free flag, and one `free/<model>` group per
/// model that does not name its access groups, so its probes decide; a model marked `None` has a group but no probe.
fn free_catalogue(models: &[(&str, Option<bool>)]) -> LiteLlmCatalogue {
    let listed: Vec<String> = models
        .iter()
        .filter_map(|(id, free)| free.map(|free| format!("{{\"id\":\"openrouter/{id}\",\"metadata\":{{\"status\":\"usable\",\"free\":{free}}}}}")))
        .collect();
    let groups: Vec<String> = models
        .iter()
        .map(|(id, _)| format!("\"free/{id}\":{{\"public\":true,\"deployments\":[{{\"route\":\"openrouter\",\"upstream_id\":\"{id}\",\"order\":1}}]}}"))
        .collect();
    let text = format!("{{\"updated_at\":\"2026-11-15T21:17:08Z\",\"providers\":{{\"openrouter\":{{\"models\":[{}]}}}},\"groups\":{{{}}}}}", listed.join(","), groups.join(","));
    parse_catalogue(&json(&text)).expect("a catalogue")
}

/// Routing with three free clients, each on a model named after it, in the spec stage's free roster or a fallback.
fn free_routing() -> crate::routing::Routing {
    let client = |model: &str, family: &str| format!("{{\"kind\":\"opencode\",\"model\":\"litellm-free/free/{model}\",\"family\":\"{family}\",\"data_scope\":\"public\",\"free\":true}}");
    let slot = |client: &str| format!("{{\"client\":\"{client}\",\"role\":\"gap-critic\",\"lenses\":[],\"max_price_usd\":0.05,\"time_limit_s\":240}}");
    let text = format!(
        "{{\"version\":1,\"clients\":{{\"oc-paid\":{{\"kind\":\"opencode\",\"model\":\"litellm-opencode-go/good\",\"family\":\"google\",\"data_scope\":\"any\"}},\"oc-free\":{},\"oc-billed\":{},\"oc-unprobed\":{}}},\
         \"fallbacks\":{{\"oc-free\":[\"oc-unprobed\"]}},\
         \"stages\":{{\"spec\":{{\"distinct_families\":true,\"base\":[{}],\"free\":[{},{}]}}}}}}",
        client("free", "nvidia"),
        client("billed", "cohere"),
        client("unprobed", "reflection"),
        slot("oc-paid"),
        slot("oc-free"),
        slot("oc-billed"),
    );
    parse_routing(&json(&text)).expect("routing")
}

#[test]
fn a_free_client_must_be_a_model_the_catalogue_calls_free() {
    let found = free_catalogue(&[("free", Some(true)), ("billed", Some(false)), ("unprobed", None)]);
    assert_eq!(
        routing_problems(&found, &free_routing()),
        vec![
            "routing client oc-billed: litellm-free/free/billed on opencode is marked free but the LiteLLM catalogue does not mark every deployment of it free".to_string(),
            "routing client oc-unprobed: litellm-free/free/unprobed on opencode is marked free but the LiteLLM catalogue has no probe of it, so nothing says it is free".to_string(),
        ]
    );
    // A model the catalogue has no group for is no more free than one it never probed; the paid client's unknown model passes.
    let empty = free_catalogue(&[]);
    assert_eq!(routing_problems(&empty, &free_routing()).len(), 3);
}

#[test]
fn the_shipped_free_clients_are_free_in_the_snapshot() {
    let routing = parse_routing(&json(model_gateway::SHIPPED_ROUTING)).expect("the shipped routing");
    let free: Vec<&str> = routing.clients.iter().filter(|(_, client)| matches!(client, crate::routing::CriticClient::OpenCode(opencode) if opencode.free)).map(|(name, _)| name.as_str()).collect();
    assert_eq!(free, ["opencode-free-gemini-flash", "opencode-free-nemotron-ultra", "opencode-free-gemma", "opencode-free-north-mini-code", "opencode-free-beam"]);
    // Every free client is a model on the free proxy or OpenCode's own free models, and no other client is.
    for (name, client) in &routing.clients {
        if let crate::routing::CriticClient::OpenCode(opencode) = client {
            assert_eq!(opencode.free, opencode.model.starts_with("litellm-free/free/") || opencode.model.starts_with("opencode/"), "{name}");
        }
    }
    // No critic reaches a Vibe plan account through OpenCode.
    assert!(routing.clients.iter().all(|(_, client)| !(matches!(client, crate::routing::CriticClient::OpenCode(opencode) if opencode.model.starts_with("litellm-vibe/") || opencode.model.starts_with("litellm-vibe-study/")))), "a plan-account route is shipped");
    assert!(routing.stages.iter().all(|(_, stage)| !stage.free.is_empty()), "every stage has a free roster");
}

#[test]
fn an_opencode_client_is_judged_by_the_proxy_group_its_model_comes_from_and_a_zen_model_is_not_judged() {
    let group = |name: &str| format!("\"{name}/bad\":{{\"public\":true,\"deployments\":[{{\"route\":\"google\",\"upstream_id\":\"bad\",\"order\":1}}]}}");
    let text = format!(
        "{{\"updated_at\":\"2026-11-15T21:17:08Z\",\"providers\":{{\"google\":{{\"models\":[{{\"id\":\"google/bad\",\"metadata\":{{\"status\":\"error\",\"free\":false}}}}]}}}},\"groups\":{{{},{}}}}}",
        group("paid"),
        group("free")
    );
    let found = parse_catalogue(&json(&text)).expect("a catalogue");
    let client = |model: &str, family: &str, free: bool| {
        let scope = if free { "public" } else { "any" };
        format!("{{\"kind\":\"opencode\",\"model\":\"{model}\",\"family\":\"{family}\",\"data_scope\":\"{scope}\",\"free\":{free}}}")
    };
    let slot = |client: &str| format!("{{\"client\":\"{client}\",\"role\":\"gap-critic\",\"lenses\":[],\"max_price_usd\":0.3,\"time_limit_s\":240}}");
    let text = format!(
        "{{\"version\":1,\"clients\":{{\"oc-go\":{},\"oc-api\":{},\"oc-zen\":{},\"oc-free\":{}}},\"fallbacks\":{{\"oc-go\":[\"oc-api\",\"oc-zen\"]}},\"stages\":{{\"spec\":{{\"distinct_families\":true,\"base\":[{}],\"free\":[{}]}}}}}}",
        client("litellm-opencode-go/bad", "zhipu", false),
        client("litellm-vibe-api/bad", "mistral", false),
        client("opencode/bad-free", "reflection", true),
        client("litellm-free/free/bad", "google", true),
        slot("oc-go"),
        slot("oc-free"),
    );
    let routing = parse_routing(&json(&text)).expect("routing");
    let problems = routing_problems(&found, &routing);
    let refused = "the LiteLLM catalogue marks it error on route google";
    assert_eq!(
        problems,
        vec![
            format!("routing client oc-go: litellm-opencode-go/bad on opencode cannot run: {refused}"),
            format!("routing client oc-api: litellm-vibe-api/bad on opencode cannot run: {refused}"),
            format!("routing client oc-free: litellm-free/free/bad on opencode cannot run: {refused}"),
            "routing client oc-free: litellm-free/free/bad on opencode is marked free but the LiteLLM catalogue does not mark every deployment of it free".to_string(),
        ]
    );
}

/// Defaults with one profile `p` naming the given models.
fn profile_of(models: &[&str]) -> Value {
    let listed: Vec<String> = models.iter().map(|model| format!("\"{model}\"")).collect();
    json(&format!("{{\"profiles\":{{\"p\":{{\"models\":[{}]}}}}}}", listed.join(",")))
}

#[test]
fn the_shipped_profiles_name_no_model_the_snapshot_lacks_or_refuses() {
    let defaults = json(model_gateway::SHIPPED_DEFAULTS);
    assert_eq!(profile_problems(&snapshot(), &defaults), Vec::<String>::new());
    let checked = check(&snapshot(), model_gateway::SHIPPED_ROUTING, model_gateway::SHIPPED_DEFAULTS).expect("a result");
    assert_eq!(checked, json("{\"problems\":[],\"status\":\"passed\"}"));
}

#[test]
fn a_profile_model_the_catalogue_lacks_refuses_or_does_not_call_free_is_reported_with_its_profile() {
    let found = free_catalogue(&[("here", Some(true)), ("billed", Some(false)), ("unprobed", None)]);
    let problems = profile_problems(
        &found,
        &profile_of(&[
            "opencode:litellm-free/free/here",
            "opencode:litellm-free/free/gone",
            "opencode:litellm-free/free/billed",
            "opencode:litellm-free/free/unprobed",
            // Not proxy groups, or not on a proxy route: never judged.
            "claude:claude-haiku-5-5",
            "opencode:opencode-go/glm-5.3",
            "opencode:litellm-free/paid/mixed",
            "opencode:litellm-other/free/x",
            "opencode:bare",
        ]),
    );
    assert_eq!(
        problems,
        vec![
            "profile p: opencode:litellm-free/free/gone is not in the catalogue".to_string(),
            "profile p: opencode:litellm-free/free/billed is on the free route but the LiteLLM catalogue does not mark every deployment of it free".to_string(),
            "profile p: opencode:litellm-free/free/unprobed is on the free route but the LiteLLM catalogue has no probe of it, so nothing says it is free".to_string(),
        ]
    );
}

#[test]
fn a_paid_profile_model_is_judged_by_its_paid_group_or_the_canonical_group_beneath_it() {
    let found = catalogue(&[("good", "usable"), ("bad", "error")]);
    // `catalogue` serves `paid/<id>` groups; the canonical id alone is not a group of it.
    let problems = profile_problems(&found, &profile_of(&["opencode:litellm-paid/paid/good", "opencode:litellm-paid/paid/bad", "opencode:litellm-paid/paid/none"]));
    assert_eq!(
        problems,
        vec![
            "profile p: opencode:litellm-paid/paid/bad cannot run: the LiteLLM catalogue marks it error on route google".to_string(),
            "profile p: opencode:litellm-paid/paid/none is not in the catalogue".to_string(),
        ]
    );
    let canonical = json("{\"updated_at\":\"2026-11-15T21:17:08Z\",\"providers\":{\"google\":{\"models\":[]}},\"groups\":{\"kimi\":{\"public\":true,\"deployments\":[{\"route\":\"google\",\"upstream_id\":\"kimi\",\"order\":1}]}}}");
    let canonical = parse_catalogue(&canonical).expect("a catalogue");
    assert_eq!(profile_problems(&canonical, &profile_of(&["opencode:litellm-paid/paid/kimi"])), Vec::<String>::new());
}

#[test]
fn a_catalogue_with_no_groups_is_the_problem_not_a_pass_and_odd_defaults_name_nothing() {
    let empty = parse_catalogue(&json("{\"updated_at\":\"2026-11-15T21:17:08Z\",\"providers\":{\"google\":{\"models\":[]}}}")).expect("a catalogue");
    assert_eq!(profile_problems(&empty, &profile_of(&["opencode:litellm-free/free/x"])), vec!["the catalogue lists no groups, so no profile model can be judged".to_string()]);
    let found = free_catalogue(&[("here", Some(true))]);
    for defaults in ["[]", "{}", "{\"profiles\":{\"p\":{}}}", "{\"profiles\":{\"p\":{\"models\":5}}}", "{\"profiles\":{\"p\":{\"models\":[1]}}}", "{\"profiles\":{\"p\":5}}"] {
        assert_eq!(profile_problems(&found, &json(defaults)), Vec::<String>::new(), "{defaults}");
    }
}
