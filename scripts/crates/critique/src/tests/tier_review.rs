//! The tier-review roster and the chain it is read from.

use crate::routing::{CriticClient, RosterSlot};
use crate::tier_review::{family_of, ladder, passed_over, resolve_roster, review_ladder, Request, Step};

fn step(model: &str, cost: &str) -> Step {
    Step { model: model.to_string(), cost: cost.to_string() }
}

fn slots() -> Vec<RosterSlot> {
    ["a", "b"].iter().map(|role| RosterSlot { client: "c".to_string(), role: role.to_string(), lenses: vec![format!("lens-{role}")], max_price_usd: 1.0, time_limit_s: 60.0 }).collect()
}

fn strings(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| name.to_string()).collect()
}

fn request<'a>(allowed: &'a [String], cooled: &'a [String], public: bool) -> Request<'a> {
    Request { allowed_families: allowed, writer_family: "anthropic", public_repository: public, cooled, want: 3 }
}

#[test]
fn the_review_chain_is_the_snapshot_in_ladder_order_from_free_to_vibe_to_go() {
    let steps = review_ladder().expect("the chain");
    let costs: Vec<&str> = steps.iter().map(|step| step.cost.as_str()).collect();
    assert_eq!(steps[0].model, "free/nemotron-3-ultra-550b-a55b");
    let rank = |cost: &str| ["free", "vibe", "go"].iter().position(|known| *known == cost).expect("a known cost");
    assert!(costs.windows(2).all(|pair| rank(pair[0]) <= rank(pair[1])), "{costs:?}");
    // The strong tier's models never come into review: they live only in tier-strong-open.
    assert!(steps.iter().all(|step| family_of(&step.model).is_some() && !step.model.contains("kimi") && !step.model.contains("luna")), "{steps:?}");
}

#[test]
fn a_tier_that_falls_through_to_another_is_read_with_that_tier_in_place() {
    let snapshot = r#"{"tier_groups":{"a":{"steps":[{"model":"x/glm-1","cost":"free"},{"tier":"b"}]},"b":{"steps":[{"model":"y/qwen-1"}]}}}"#;
    assert_eq!(ladder(snapshot, "a").expect("a chain"), [step("x/glm-1", "free"), step("y/qwen-1", "")]);
}

#[test]
fn a_snapshot_that_cannot_be_read_as_a_chain_is_an_error_naming_why() {
    let error = |snapshot: &str, tier: &str| ladder(snapshot, tier).expect_err("an error").message;
    assert!(error("{", "a").contains("not JSON"));
    assert!(error("{}", "a").contains("no tier_groups"));
    assert!(error(r#"{"tier_groups":{}}"#, "a").contains("no tier a with steps"));
    assert!(error(r#"{"tier_groups":{"a":{"steps":[{"cost":"free"}]}}}"#, "a").contains("names neither a model nor a tier"));
    assert!(error(r#"{"tier_groups":{"a":{"steps":[{"tier":"a"}]}}}"#, "a").contains("nests tiers more than 4 deep"));
}

#[test]
fn a_step_model_has_the_family_of_the_name_it_starts_with_once_its_group_is_cut_off() {
    for (model, family) in [("free/nemotron-3-ultra-550b-a55b", "nvidia"), ("vibe-tier/zai-glm-5-3-flash", "zhipu"), ("free/gpt-oss-120b", "openai"), ("opencode-go-tier/qwen3.8-flash", "alibaba")] {
        assert_eq!(family_of(model), Some(family), "{model}");
    }
    assert_eq!(family_of("deepseek-v4"), Some("deepseek"));
    assert_eq!(family_of("free/kimi-k3.1-pro"), Some("moonshot"));
    assert_eq!(family_of("free/unknown-model"), None);
}

#[test]
fn one_step_of_each_of_three_families_is_picked_in_ladder_order_with_the_slots_in_turn() {
    let steps = [step("free/nemotron-x", "free"), step("free/glm-4", "free"), step("free/glm-5", "free"), step("free/gemma-x", "free"), step("free/gpt-oss-x", "free")];
    let allowed = strings(&["nvidia", "zhipu", "google", "openai"]);
    let (roster, unplaced) = resolve_roster(&steps, &slots(), &request(&allowed, &[], true));
    assert!(unplaced.is_empty() && roster.distinct_families && roster.depth == "base");
    let picked: Vec<(&str, &str, &str)> = roster.critics.iter().map(|critic| (critic.critic_id.as_str(), critic.client_config.family(), critic.role.as_str())).collect();
    assert_eq!(picked, [("c1-free-nemotron-x", "nvidia", "a"), ("c2-free-glm-4", "zhipu", "b"), ("c3-free-gemma-x", "google", "a")]);
    // The second GLM is the same family as a pick, and the OSS model is of a family not yet in the review: only it is a fallback.
    assert_eq!(roster.dropped.iter().map(|dropped| (dropped.client.as_str(), dropped.reason.as_str())).collect::<Vec<_>>(), [("free-glm-5", "same-family")]);
    assert_eq!(roster.critics[0].fallbacks.iter().map(|fallback| fallback.client.as_str()).collect::<Vec<_>>(), ["free-gpt-oss-x"]);
    assert_eq!(roster.critics[0].fallbacks, roster.critics[2].fallbacks);
}

#[test]
fn a_step_is_passed_over_for_its_scope_its_family_the_writer_or_a_standing_refusal() {
    let steps = [
        step("free/nemotron-x", "free"),
        step("vibe/gemma-x", "go"),
        step("vibe/deepseek-x", "go"),
        step("go/qwen-x", "go"),
        step("go/glm-x", "go"),
        step("go/mimo-x", "go"),
        step("go/mystery-x", "go"),
        step("go/gpt-oss-x", "go"),
    ];
    let allowed = strings(&["nvidia", "google", "deepseek", "alibaba", "zhipu", "xiaomi", "openai", "anthropic"]);
    let cooled = strings(&["go/glm-x"]);
    let (roster, unplaced) = resolve_roster(&steps, &slots(), &request(&allowed, &cooled, false));
    assert_eq!(unplaced, ["go/mystery-x"]);
    let reasons: Vec<(&str, &str)> = roster.dropped.iter().map(|dropped| (dropped.client.as_str(), dropped.reason.as_str())).collect();
    assert_eq!(reasons, [("free-nemotron-x", "data-scope"), ("go-glm-x", "unavailable")]);
    assert_eq!(roster.critics.iter().map(|critic| critic.client_config.family()).collect::<Vec<_>>(), ["google", "deepseek", "alibaba"]);
    // A family the allowlist does not name is passed over, and the writer's is never reviewed from.
    let (narrow, _) = resolve_roster(&steps, &slots(), &request(&allowed[..2], &[], true));
    let reasons: Vec<&str> = narrow.dropped.iter().map(|dropped| dropped.reason.as_str()).collect();
    assert_eq!(reasons.iter().filter(|reason| **reason == "family-not-allowed").count(), 5);
    let all = strings(&["nvidia", "google", "anthropic", "deepseek"]);
    let writer = [step("x/claude-x", "go")];
    assert!(resolve_roster(&writer, &slots(), &request(&all, &[], true)).0.critics.is_empty());
    let own = Request { writer_family: "google", ..request(&all, &[], true) };
    let (roster, _) = resolve_roster(&steps, &slots(), &own);
    assert!(roster.dropped.iter().any(|dropped| (dropped.client.as_str(), dropped.reason.as_str()) == ("vibe-gemma-x", "orchestrator-family")));
}

#[test]
fn a_refusal_names_each_dropped_critic_then_each_step_with_no_family() {
    let all: Vec<String> = ["deepseek", "zhipu"].iter().map(|f| f.to_string()).collect();
    let steps = [step("free/beam-1.0-501b-a23b", "free"), step("vibe-tier/deepseek-v4-1-flash-1017", "vibe")];
    let (roster, _) = resolve_roster(&steps, &slots(), &request(&all, &[], true));
    let passed = passed_over(&roster, &["x/unplaced".to_string()]);
    assert_eq!(passed.first().map(String::as_str), Some("free-beam-1.0-501b-a23b (family-not-allowed)"), "{passed:?}");
    assert_eq!(passed.last().map(String::as_str), Some("x/unplaced (no known family)"), "{passed:?}");
    assert!(passed_over(&roster, &[]).iter().all(|line| !line.contains("no known family")));
}

#[test]
fn a_free_step_is_an_opencode_client_on_the_free_proxy_and_a_go_step_one_on_the_go_account() {
    let steps = [step("free/gemma-4-31b-it", "free"), step("opencode-go-tier/qwen3.8-flash", "go")];
    let allowed = strings(&["google", "alibaba"]);
    let (roster, _) = resolve_roster(&steps, &slots(), &request(&allowed, &[], true));
    let models: Vec<(&str, &str, bool)> = roster
        .critics
        .iter()
        .map(|critic| match &critic.client_config {
            CriticClient::OpenCode(opencode) => (opencode.model.as_str(), opencode.data_scope.as_str(), opencode.free),
            other => panic!("not an OpenCode client: {other:?}"),
        })
        .collect();
    assert_eq!(models, [("litellm-free/free/gemma-4-31b-it", "public", true), ("litellm-opencode-go/qwen3.8-flash", "any", false)]);
}

#[test]
fn a_vibe_plan_step_is_never_a_reviewer_because_only_the_vibe_cli_spends_that_account() {
    let steps = [step("vibe-tier/deepseek-v4-1-flash-1017", "vibe")];
    let allowed = strings(&["deepseek"]);
    let (roster, _) = resolve_roster(&steps, &slots(), &request(&allowed, &[], true));
    assert!(roster.critics.is_empty());
    assert_eq!(roster.dropped.iter().map(|dropped| dropped.reason.as_str()).collect::<Vec<_>>(), ["vibe-plan-account"]);
}

#[test]
fn a_standing_refusal_cools_a_step_whichever_provider_the_ledger_named_it_under() {
    let steps = [step("free/gemma-4-31b-it", "free")];
    let allowed = strings(&["google"]);
    let cooled = strings(&["litellm-free/free/gemma-4-31b-it"]);
    let (roster, _) = resolve_roster(&steps, &slots(), &request(&allowed, &cooled, true));
    assert_eq!(roster.dropped.iter().map(|dropped| dropped.reason.as_str()).collect::<Vec<_>>(), ["unavailable"]);
}
