//! routing's own pieces: what the goldens reach only through a command's error text.

use crate::fields::Fields;
use crate::prepared_json::client_value;
use crate::routing::{data_scope_bar, read_critic_client, CriticClient};
use model_gateway::json::parse;

#[test]
fn a_client_names_the_kind_it_was_read_as() {
    let clients = [
        (r#"{"kind":"vibe","binary":"v","agent":"a","model":"m","family":"mistral"}"#, "vibe"),
        (r#"{"kind":"agy","binary":"a","model":"gemini-1","family":"google"}"#, "agy"),
        (r#"{"kind":"codex","binary":"c","model":"m","family":"openai"}"#, "codex"),
        (r#"{"kind":"claude","binary":"c","model":"m","family":"anthropic"}"#, "claude"),
    ];
    for (text, kind) in clients {
        let value = parse(text).expect("json");
        let client = read_critic_client(&Fields::of(&value, "").expect("object")).expect("client");
        assert_eq!(client.kind(), kind);
    }
}

fn client(text: &str) -> Result<CriticClient, String> {
    let value = parse(text).expect("json");
    read_critic_client(&Fields::of(&value, "").expect("object")).map_err(|error| error.0)
}

const OPENCODE: &str = r#"{"kind":"opencode","model":"litellm-free/free/gemini-3.8-flash","family":"google","data_scope":"public","free":true}"#;

#[test]
fn an_opencode_client_names_its_route_data_scope() {
    assert_eq!(client(OPENCODE).map(|client| client.kind()), Ok("opencode"));
    assert_eq!(client(&OPENCODE.replace(",\"data_scope\":\"public\"", "")), Err("data_scope must be one of any, public".to_string()));
    assert_eq!(client(&OPENCODE.replace("\"data_scope\":\"public\"", "\"data_scope\":\"private\"")), Err("data_scope must be one of any, public".to_string()));
}

#[test]
fn only_a_public_scope_opencode_client_is_barred_and_only_from_a_private_repository() {
    let public = client(OPENCODE).expect("client");
    let any = client(r#"{"kind":"opencode","model":"litellm-opencode-go/glm-5.3-flash","family":"zhipu","data_scope":"any"}"#).expect("client");
    let vibe = client(r#"{"kind":"vibe","binary":"v","agent":"a","model":"m","family":"mistral"}"#).expect("client");
    assert_eq!([data_scope_bar(&public, false), data_scope_bar(&public, true)], [true, false]);
    assert_eq!([data_scope_bar(&any, false), data_scope_bar(&vibe, false)], [false, false]);
}

/// Routing whose spec stage's free roster is `free` and whose `oc-free` client and fallbacks are as given.
fn free_routing(free_client: &str, free_slots: &str, fallbacks: &str) -> Result<crate::routing::Routing, String> {
    let slot = |client: &str| format!(r#"{{"client":"{client}","role":"gap-critic","lenses":[],"max_price_usd":0.05,"time_limit_s":240}}"#);
    let text = format!(
        r#"{{"version":1,"clients":{{"oc-free":{free_client},"oc-also-free":{{"kind":"opencode","model":"litellm-free/free/b","family":"cohere","data_scope":"public","free":true}},"oc-paid":{{"kind":"opencode","model":"litellm-opencode-go/c","family":"google","data_scope":"any"}}}},"fallbacks":{{{fallbacks}}},"stages":{{"spec":{{"distinct_families":true,"base":[{}],"free":[{free_slots}]}}}}}}"#,
        slot("oc-paid")
    );
    crate::routing::parse_routing(&parse(&text).expect("json")).map_err(|error| error.0)
}

const FREE_CLIENT: &str = r#"{"kind":"opencode","model":"litellm-free/free/a","family":"nvidia","data_scope":"public","free":true}"#;

#[test]
fn a_free_roster_holds_free_opencode_clients_whose_fallbacks_are_free_too() {
    let slot = r#"{"client":"oc-free","role":"gap-critic","lenses":[],"max_price_usd":0.05,"time_limit_s":240}"#;
    let routing = free_routing(FREE_CLIENT, slot, r#""oc-free":["oc-also-free"],"oc-paid":["oc-free"]"#).expect("routing");
    let stage = &routing.stages[0].1;
    assert_eq!(stage.free.iter().map(|slot| slot.client.as_str()).collect::<Vec<_>>(), ["oc-free"]);
    assert!(matches!(&routing.clients[0].1, CriticClient::OpenCode(oc) if oc.free));
    // A paid client may fall back to a free one; it is the free roster's clients that may not fall back to a paid one.
    assert_eq!(free_routing(FREE_CLIENT, slot, r#""oc-free":["oc-paid"]"#).expect_err("paid fallback"), "fallbacks.oc-free names oc-paid, which is not a free client: the client is in a free-only roster");
    let paid_slot = slot.replace("oc-free", "oc-paid");
    assert_eq!(free_routing(FREE_CLIENT, &paid_slot, "").expect_err("paid slot"), "stages.spec.free names oc-paid, which is not a free client: a free-only roster holds nothing else");
    let private = FREE_CLIENT.replace("\"public\"", "\"any\"");
    assert_eq!(free_routing(&private, slot, "").expect_err("free on a private route"), "a free model is marked free: true with data_scope public, and no other model is: a free-only roster is for public material alone");
}

#[test]
fn a_free_model_is_reached_only_as_free_model_on_the_free_route_or_as_an_opencode_free_model() {
    let refusal = "a free model is marked free: true with data_scope public, and no other model is: a free-only roster is for public material alone";
    assert!(matches!(client(FREE_CLIENT), Ok(CriticClient::OpenCode(ref oc)) if oc.free));
    // Unmarked, on another name or on a paid route: each is refused.
    assert_eq!(client(&FREE_CLIENT.replace(",\"free\":true", "")).map(|_| ()), Err(refusal.to_string()));
    assert_eq!(
        client(&FREE_CLIENT.replace("litellm-free/free/a", "litellm-free/a")).map(|_| ()),
        Err("a model on litellm-free is free: name it litellm-free/free/<id>".to_string())
    );
    assert_eq!(client(&FREE_CLIENT.replace("litellm-free/free/a", "litellm-opencode-go/a")).map(|_| ()), Err(refusal.to_string()));
    assert!(matches!(client(&FREE_CLIENT.replace("litellm-free/free/a", "opencode/a-free")), Ok(CriticClient::OpenCode(ref oc)) if oc.free));
    // A paid client on an account route is not touched by the rule.
    let paid = r#"{"kind":"opencode","model":"litellm-opencode-go/c","family":"google","data_scope":"any"}"#;
    assert!(matches!(client(paid), Ok(CriticClient::OpenCode(ref oc)) if !oc.free));
}

#[test]
fn a_free_runs_refuters_are_its_free_slots_and_their_fallbacks_only() {
    let slot = r#"{"client":"oc-free","role":"gap-critic","lenses":[],"max_price_usd":0.05,"time_limit_s":240}"#;
    let routing = free_routing(FREE_CLIENT, slot, r#""oc-free":["oc-also-free"]"#).expect("routing");
    let names = |free: bool| crate::refute_round::refuter_candidates(&routing, "spec", false, free).expect("candidates").into_iter().map(|candidate| candidate.client).collect::<Vec<_>>();
    assert_eq!(names(true), ["oc-free", "oc-also-free"]);
    assert_eq!(names(false), ["oc-paid"]);
}

#[test]
fn a_stage_that_names_refuters_refutes_with_those_alone() {
    let slot = |client: &str| format!(r#"{{"client":"{client}","role":"gap-critic","lenses":[],"max_price_usd":0.05,"time_limit_s":240}}"#);
    let clients = r#""weak":{"kind":"opencode","model":"litellm-vibe-api/a","family":"mistral","data_scope":"any"},"strong":{"kind":"opencode","model":"litellm-opencode-go/b","family":"google","data_scope":"any"}"#;
    let routing = |refuters: &str| {
        let text = format!(r#"{{"version":1,"clients":{{{clients}}},"stages":{{"decisions":{{"distinct_families":true,"base":[{}]{refuters}}}}}}}"#, slot("weak"));
        crate::routing::parse_routing(&parse(&text).expect("json")).map_err(|error| error.0)
    };
    let names = |routing: &crate::routing::Routing| {
        crate::refute_round::refuter_candidates(routing, "decisions", false, false).expect("candidates").into_iter().map(|candidate| candidate.client).collect::<Vec<_>>()
    };
    assert_eq!(names(&routing("").expect("routing")), ["weak"]);
    assert_eq!(names(&routing(&format!(r#","refuters":[{}]"#, slot("strong"))).expect("routing")), ["strong"]);
    let unknown = routing(&format!(r#","refuters":[{}]"#, slot("nobody"))).expect("routing");
    assert!(crate::refute_round::refuter_candidates(&unknown, "decisions", false, false).is_err());
}

const OPENCODE_GO: &str = r#"{"kind":"opencode","model":"litellm-opencode-go/glm-5.3-flash","family":"zhipu","data_scope":"any"}"#;
const OPENCODE_FREE: &str = r#"{"kind":"opencode","model":"litellm-free/free/gemma-4-31b-it","family":"google","data_scope":"public","free":true}"#;
const OPENCODE_ZEN: &str = r#"{"kind":"opencode","binary":"/bin/oc","model":"opencode/beam-free","family":"reflection","data_scope":"public","free":true}"#;

#[test]
fn an_opencode_client_names_its_model_as_opencode_launches_it() {
    let go = client(OPENCODE_GO).expect("client");
    assert_eq!((go.kind(), go.family(), go.model(), go.gateway()), ("opencode", "zhipu", "litellm-opencode-go/glm-5.3-flash", None));
    assert!(matches!(&go, CriticClient::OpenCode(opencode) if opencode.binary == "opencode" && !opencode.free && opencode.data_scope == "any"));
    assert!(matches!(client(OPENCODE_FREE), Ok(CriticClient::OpenCode(ref opencode)) if opencode.free && opencode.data_scope == "public"));
    assert!(matches!(client(OPENCODE_ZEN), Ok(CriticClient::OpenCode(ref opencode)) if opencode.free && opencode.binary == "/bin/oc"));
    assert!(client(&OPENCODE_GO.replace("litellm-opencode-go/glm-5.3-flash", "litellm-vibe-api/glm-5.3")).is_ok());
    // The client reads back as it is written into a manifest.
    for text in [OPENCODE_GO, OPENCODE_FREE, OPENCODE_ZEN] {
        let value = client_value(&client(text).expect("client"));
        assert_eq!(client(&model_gateway::json::compact(&value)).map(|client| client_value(&client)), Ok(value));
    }
}

#[test]
fn a_vibe_plan_account_is_never_a_route_of_an_opencode_critic() {
    let refusal = "model must be <provider>/<id> on one of litellm-opencode-go, litellm-vibe-api, litellm-free, opencode: a Vibe plan account is never reached through OpenCode";
    for model in ["litellm-vibe/glm-5.3", "litellm-vibe-study/glm-5.3", "litellm-paid/paid/glm-5.3", "glm-5.3", "litellm-tier-vibe/tier-vibe"] {
        assert_eq!(client(&OPENCODE_GO.replace("litellm-opencode-go/glm-5.3-flash", model)).map(|_| ()), Err(refusal.to_string()), "{model}");
    }
    // Go does not serve Mistral models, and the account route that lists one may reach a plan account.
    let mistral = OPENCODE_GO.replace("zhipu", "mistral").replace("glm-5.3-flash", "mistral-small");
    assert_eq!(client(&mistral).map(|_| ()), Err("a Mistral model is not served by OpenCode Go: name it on litellm-vibe-api".to_string()));
    assert!(client(&mistral.replace("litellm-opencode-go", "litellm-vibe-api")).is_ok());
}

#[test]
fn a_free_opencode_model_is_marked_free_and_public_and_no_other_is() {
    let marked = "a free model is marked free: true with data_scope public, and no other model is: a free-only roster is for public material alone";
    assert_eq!(client(&OPENCODE_FREE.replace(",\"free\":true", "")).map(|_| ()), Err(marked.to_string()));
    assert_eq!(client(&OPENCODE_FREE.replace("\"public\"", "\"any\"")).map(|_| ()), Err(marked.to_string()));
    assert_eq!(client(&OPENCODE_GO.replace("\"any\"}", "\"public\"}")).map(|_| ()), Err(marked.to_string()));
    assert_eq!(client(&OPENCODE_GO.replace("\"any\"}", "\"any\",\"free\":true}")).map(|_| ()), Err(marked.to_string()));
    assert_eq!(client(&OPENCODE_GO.replace(",\"data_scope\":\"any\"", "")), Err("data_scope must be one of any, public".to_string()));
    // The free proxy and OpenCode's own free models are named as such.
    assert_eq!(client(&OPENCODE_FREE.replace("free/gemma", "gemma")).map(|_| ()), Err("a model on litellm-free is free: name it litellm-free/free/<id>".to_string()));
    assert_eq!(client(&OPENCODE_ZEN.replace("beam-free", "beam")).map(|_| ()), Err("a model on opencode is free: name it opencode/<id>-free".to_string()));
}

#[test]
fn an_opencode_client_on_a_public_route_is_barred_from_a_private_repository_and_may_fill_a_free_roster() {
    let (free, go) = (client(OPENCODE_FREE).expect("client"), client(OPENCODE_GO).expect("client"));
    assert_eq!([data_scope_bar(&free, false), data_scope_bar(&free, true), data_scope_bar(&go, false)], [true, false, false]);
    let slot = r#"{"client":"oc-free","role":"gap-critic","lenses":[],"max_price_usd":0.05,"time_limit_s":240}"#;
    let text = |fallbacks: &str, slots: &str| {
        let text = format!(
            r#"{{"version":1,"clients":{{"oc-free":{OPENCODE_FREE},"oc-zen":{OPENCODE_ZEN},"oc-go":{OPENCODE_GO}}},"fallbacks":{{{fallbacks}}},"stages":{{"spec":{{"distinct_families":true,"base":[{}],"free":[{slots}]}}}}}}"#,
            slot.replace("oc-free", "oc-go")
        );
        crate::routing::parse_routing(&parse(&text).expect("json")).map(|_| ()).map_err(|error| error.0)
    };
    assert_eq!(text(r#""oc-free":["oc-zen"]"#, slot), Ok(()));
    assert_eq!(text(r#""oc-free":["oc-go"]"#, slot), Err("fallbacks.oc-free names oc-go, which is not a free client: the client is in a free-only roster".to_string()));
    assert_eq!(text("", &slot.replace("oc-free", "oc-go")), Err("stages.spec.free names oc-go, which is not a free client: a free-only roster holds nothing else".to_string()));
}
