//! Delegation profiles: how the shipped seeds hold against a private, a public and a nedap repository, how a
//! profile is read and refused, and the limits a client cannot enforce. The goldens carry the runs and the
//! `models` listing; these tests carry what no golden reaches.

use crate::allowlist::AllowlistEntry;
use crate::config::{CostClass, GatewayConfig, Tier, ToolList, ToolScope};
use crate::config_parse::parse_defaults;
use crate::json::{self, parse};
use crate::policy::{decide_policy, DataScope, PolicyDecision, PolicySubject};
use crate::profiles::{explain, verdicts, Blocked, Standing, CONFINED_CLIENTS, effective_tools, hold_to_profile, list_profiles, profile_models, require_profile, resolve_profile, run_scope, tools_json, unenforceable, Narrowing, ProfileModel};

fn shipped() -> GatewayConfig {
    parse_defaults(&parse(crate::SHIPPED_DEFAULTS).expect("JSON")).expect("the shipped defaults")
}

/// Three clients and a few models of three families: enough to state any profile.
fn custom(profiles: &str) -> Result<GatewayConfig, crate::error::GatewayError> {
    let text = format!(
        r#"{{
  "version": 1,
  "clients": {{
    "claude": {{"binary": "claude", "cost_class": "subsidised", "model_source": "declared"}},
    "opencode": {{"binary": "opencode", "cost_class": "subsidised", "model_source": "live"}},
    "vibe": {{"binary": "vibe", "cost_class": "metered-personal", "model_source": "declared"}}
  }},
  "models": [
    {{"client": "claude", "model": "opus", "family": "anthropic", "tier": "frontier", "notes": "n"}},
    {{"client": "claude", "model": "haiku", "family": "anthropic", "tier": "routine", "notes": "n"}},
    {{"client": "opencode", "model": "litellm-vibe/small", "family": "mistral", "tier": "trivial", "notes": "n"}},
    {{"client": "opencode", "model": "litellm-vibe/big", "family": "zhipu", "tier": "hard", "notes": "n"}},
    {{"client": "vibe", "model": "paid", "family": "zhipu", "tier": "trivial", "notes": "n"}}
  ],
  "profiles": {profiles},
  "settings": {{
    "availability_window_minutes": 60, "max_batch_delegations": 50, "max_parallel_per_client": 3,
    "metered_personal_caps": {{"per_day_usd": 5, "per_workflow_usd": 2}},
    "output_allowance_tokens": {{"frontier": 16000, "hard": 6000, "routine": 2000, "trivial": 500}},
    "plan_warning_ratio": 0.8, "summary_max_chars": 1500
  }}
}}"#
    );
    parse_defaults(&parse(&text).expect("JSON"))
}

fn refused_config(profiles: &str) -> String {
    custom(profiles).expect_err("a refused profile").message
}

fn decision(config: &GatewayConfig, scope: &DataScope) -> PolicyDecision {
    let subjects: Vec<PolicySubject> =
        config.models.iter().map(|model| PolicySubject { client: model.client.clone(), model: model.model.clone(), family: model.family.clone() }).collect();
    decide_policy(config, scope, &subjects)
}

fn repository(families: &[&str]) -> DataScope {
    let entry = AllowlistEntry { families: families.iter().map(|family| family.to_string()).collect(), code: true, history: false };
    DataScope::Repository { key: "github.com/owner/repo".to_string(), entry: Some(entry) }
}

fn keys(models: &[ProfileModel]) -> Vec<String> {
    models.iter().map(|model| format!("{}:{}", model.client, model.model)).collect()
}

fn models_of(config: &GatewayConfig, name: &str, scope: &DataScope, narrow: Option<&Narrowing>) -> crate::profiles::Resolution {
    profile_models(config, &decision(config, scope), name, narrow, &Standing::default()).expect("a known profile")
}

const EVERY_FAMILY: [&str; 6] = ["zhipu", "mistral", "deepseek", "moonshot", "alibaba", "google"];

#[test]
fn the_shipped_defaults_state_the_seed_profiles_and_the_roles() {
    let config = shipped();
    let names: Vec<&str> = config.profiles.keys().map(String::as_str).collect();
    assert_eq!(
        names,
        vec![
            "cheap-research", "critique", "cross-critic", "implement", "implement-cheap", "public-gemini", "red-team", "refute", "research", "triage"
        ]
    );
    // Every profile is deny-all on tools and capped in spend.
    for profile in config.profiles.values() {
        assert!(profile.max_spend_usd.is_some(), "{}", profile.name);
        assert_eq!(profile.tools, ToolScope { mcp: ToolList::Only(vec![]), plugins: ToolList::Only(vec![]), skills: ToolList::Only(vec![]) });
    }
    assert_eq!(config.profiles["cross-critic"].distinct_families, Some(2.0));
    assert_eq!(config.profiles["cross-critic"].exclude_writer_family, Some(true));
    assert_eq!(config.profiles["implement-cheap"].ladder.as_ref().map(Vec::len), Some(4));
}

#[test]
fn every_seed_profile_has_a_model_with_no_repository_or_a_public_one_and_none_for_a_narrow_private_or_nedap_one() {
    let config = shipped();
    let writer = Narrowing { writer_family: Some("mistral".to_string()), ..Narrowing::default() };
    for name in ["cheap-research", "cross-critic", "implement-cheap", "public-gemini"] {
        let narrow = (name == "cross-critic").then_some(&writer);
        // No repository: only inline content, to subsidised clients.
        assert!(models_of(&config, name, &DataScope::Outside, narrow).error.is_none(), "{name} outside");
        // A private repository allowed Anthropic alone: no model is a family it allows.
        let private = models_of(&config, name, &repository(&["anthropic"]), narrow);
        assert!(private.models.is_empty(), "{name} private");
        assert!(private.error.expect("an error").contains(&format!("profile {name} has no allowed model")));
        // A nedap repository reaches no client at all.
        let nedap = models_of(&config, name, &DataScope::Nedap, narrow);
        assert!(nedap.models.is_empty(), "{name} nedap");
        assert!(nedap.error.expect("an error").contains("a nedap repository"));
        // A private repository allowed every family: the profiles on a private route get it, the public route never does.
        let private_every = models_of(&config, name, &repository(&EVERY_FAMILY), narrow);
        assert_eq!(private_every.models.is_empty(), name == "public-gemini", "{name} private, every family");
        // A repository GitHub says is public: every profile gets a model, the public route's among them.
        let public = models_of(&config, name, &DataScope::Public { key: "github.com/owner/repo".to_string() }, narrow);
        assert!(!public.models.is_empty() && public.error.is_none(), "{name} public");
    }
}

#[test]
fn with_the_employer_opt_in_a_profile_in_a_nedap_repository_keeps_only_its_employer_models() {
    let opt_in = parse(r#"{"settings": {"employer_repositories": {"nedap": {"clients": ["codex", "claude"], "code": true}}}}"#).expect("JSON");
    let config = crate::config_parse::apply_override(&shipped(), &opt_in).expect("the override");
    for name in ["implement", "research", "critique", "refute", "triage", "red-team"] {
        let writer = Narrowing { writer_family: Some("mistral".to_string()), ..Narrowing::default() };
        let listed = models_of(&config, name, &DataScope::Nedap, Some(&writer));
        let clients: std::collections::BTreeSet<&str> = listed.models.iter().map(|model| model.client.as_str()).collect();
        assert!(!clients.is_empty(), "{name}: {:?}", listed.error);
        assert!(clients.iter().all(|client| crate::employer::EMPLOYER_CLIENTS.contains(client)), "{name}: {clients:?}");
    }
    // A profile with no employer model has nothing in a nedap repository, opted in or not.
    let cheap = models_of(&config, "implement-cheap", &DataScope::Nedap, None);
    assert!(cheap.models.is_empty() && cheap.error.expect("an error").contains("a nedap repository: only the employer's clients (codex, claude)"));
}

#[test]
fn a_seed_profile_lists_its_models_cheapest_first_inside_its_own_models() {
    let config = shipped();
    let listed = models_of(&config, "implement-cheap", &repository(&EVERY_FAMILY), None);
    assert_eq!(keys(&listed.models), vec!["opencode:litellm-paid/paid/deepseek-v4.1-flash", "opencode:litellm-paid/paid/glm-5.3-flash", "opencode:litellm-paid/paid/mistral-large-4", "opencode:litellm-paid/paid/glm-5.3"]);
    let narrow = Narrowing { models: Some(vec!["opencode:litellm-paid/paid/glm-5.3".to_string()]), ..Narrowing::default() };
    assert_eq!(keys(&models_of(&config, "implement-cheap", &repository(&EVERY_FAMILY), Some(&narrow)).models), vec!["opencode:litellm-paid/paid/glm-5.3"]);
}

#[test]
fn a_profile_that_leaves_out_the_writers_family_and_spans_two_families() {
    let config = shipped();
    let scope = repository(&EVERY_FAMILY);
    let mistral = Narrowing { writer_family: Some("mistral".to_string()), ..Narrowing::default() };
    let left = models_of(&config, "cross-critic", &scope, Some(&mistral));
    assert!(left.models.iter().all(|model| model.family != "mistral"));
    assert!(left.error.is_none());
    // Without the writer named, a listing keeps every model; a run is refused.
    assert!(models_of(&config, "cross-critic", &scope, None).error.expect("a run needs the writer").contains("narrow.writer_family"));
    // Leaving out the one family that remains leaves nothing; two families are needed.
    let only_zhipu = repository(&["zhipu"]);
    let writer = Narrowing { writer_family: Some("zhipu".to_string()), ..Narrowing::default() };
    assert!(models_of(&config, "cross-critic", &only_zhipu, Some(&writer)).error.expect("none left").contains("once the writer's family zhipu is left out"));
    let other = Narrowing { writer_family: Some("mistral".to_string()), ..Narrowing::default() };
    assert!(models_of(&config, "cross-critic", &only_zhipu, Some(&other)).error.expect("one family").contains("needs 2 distinct families but only 1 remain (zhipu)"));
}

#[test]
fn a_profile_is_read_with_its_tool_scope_and_every_field() {
    let config = custom(
        r#"{"all": {"description": "d", "models": ["opencode:litellm-vibe/small", "opencode:litellm-vibe/big"], "pin": "opencode:litellm-vibe/big", "ladder": ["opencode:litellm-vibe/small", "opencode:litellm-vibe/big"],
            "distinct_families": 2, "exclude_writer_family": false, "max_spend_usd": 1.5,
            "tools": {"mcp": "any", "skills": ["review"]}},
           "bare": {"description": "d", "models": ["opencode:litellm-vibe/small"]}}"#,
    )
    .expect("two profiles");
    let all = &config.profiles["all"];
    assert_eq!(all.tools, ToolScope { mcp: ToolList::Any, plugins: ToolList::Only(vec![]), skills: ToolList::Only(vec!["review".to_string()]) });
    assert_eq!(all.pin.as_deref(), Some("opencode:litellm-vibe/big"));
    assert_eq!(config.profiles["bare"].tools.mcp, ToolList::Only(vec![]));
    assert!(custom("{}").expect("none").profiles.is_empty());
}

#[test]
fn a_profile_that_is_malformed_is_refused_with_what_is_wrong() {
    let one = |body: &str| format!(r#"{{"p": {body}}}"#);
    let ok = r#""description": "d", "models": ["opencode:litellm-vibe/small"]"#;
    assert_eq!(refused_config("[]"), "profiles must be an object keyed by profile name");
    assert!(refused_config(r#"{"Bad_Name": {}}"#).contains("a profile name is lowercase letters, digits and hyphens"));
    assert!(refused_config(r#"{"": {}}"#).contains("a profile name is lowercase"));
    assert_eq!(refused_config(r#"{"p": 1}"#), "profiles.p must be an object");
    assert!(refused_config(&one(&format!("{{{ok}, \"surprise\": 1}}"))).contains("profiles.p.surprise is not a field a profile has"));
    assert_eq!(refused_config(&one(r#"{"models": ["opencode:litellm-vibe/small"]}"#)), "profiles.p.description must be a non-empty string");
    assert_eq!(refused_config(&one(r#"{"description": "", "models": ["opencode:litellm-vibe/small"]}"#)), "profiles.p.description must be a non-empty string");
    assert_eq!(refused_config(&one(r#"{"description": "d"}"#)), "profiles.p.models must be a list of non-empty strings");
    assert_eq!(refused_config(&one(r#"{"description": "d", "models": [""]}"#)), "profiles.p.models must be a list of non-empty strings");
    assert_eq!(refused_config(&one(r#"{"description": "d", "models": []}"#)), "profiles.p.models must not be empty");
    assert_eq!(refused_config(&one(r#"{"description": "d", "models": ["opencode:litellm-vibe/small", "opencode:litellm-vibe/small"]}"#)), "profiles.p.models must not repeat an entry");
    assert_eq!(refused_config(&one(r#"{"description": "d", "models": ["opencode:litellm-vibe/nothing"]}"#)), "profiles.p.models names opencode:litellm-vibe/nothing, which is no model of the catalogue");
    assert_eq!(refused_config(&one(&format!("{{{ok}, \"pin\": \"opencode:litellm-vibe/big\"}}"))), "profiles.p.pin must name one of the profile's models");
    assert_eq!(refused_config(&one(&format!("{{{ok}, \"pin\": 3}}"))), "profiles.p.pin must name one of the profile's models");
    assert_eq!(refused_config(&one(&format!("{{{ok}, \"ladder\": [\"opencode:litellm-vibe/big\"]}}"))), "profiles.p.ladder must name one of the profile's models");
    assert_eq!(refused_config(&one(&format!("{{{ok}, \"ladder\": \"x\"}}"))), "profiles.p.ladder must be a list of non-empty strings");
    assert_eq!(refused_config(&one(&format!("{{{ok}, \"distinct_families\": 0}}"))), "profiles.p.distinct_families must be a whole number of at least 1");
    assert_eq!(refused_config(&one(&format!("{{{ok}, \"distinct_families\": \"2\"}}"))), "profiles.p.distinct_families must be a whole number of at least 1");
    assert_eq!(refused_config(&one(&format!("{{{ok}, \"exclude_writer_family\": 1}}"))), "profiles.p.exclude_writer_family must be true or false");
    assert_eq!(refused_config(&one(&format!("{{{ok}, \"max_spend_usd\": 0}}"))), "profiles.p.max_spend_usd must be a number above 0");
    assert_eq!(refused_config(&one(&format!("{{{ok}, \"tools\": 1}}"))), "profiles.p.tools must be an object");
    assert!(refused_config(&one(&format!("{{{ok}, \"tools\": {{\"shell\": []}}}}"))).contains("profiles.p.tools.shell is not a kind of tool"));
    assert_eq!(refused_config(&one(&format!("{{{ok}, \"tools\": {{\"mcp\": [1]}}}}"))), "profiles.p.tools.mcp must be a list of non-empty strings");
}

#[test]
fn a_profile_pinned_to_one_model_allows_only_it() {
    let config = custom(r#"{"pinned": {"description": "d", "models": ["opencode:litellm-vibe/small", "opencode:litellm-vibe/big"], "pin": "opencode:litellm-vibe/big"}}"#).expect("pinned");
    let scope = repository(&["zhipu", "mistral"]);
    assert_eq!(keys(&models_of(&config, "pinned", &scope, None).models), vec!["opencode:litellm-vibe/big"]);
    let elsewhere = models_of(&config, "pinned", &repository(&["mistral"]), None);
    assert!(elsewhere.error.expect("pinned out").contains("(pinned to opencode:litellm-vibe/big)"));
    let small = Narrowing { models: Some(vec!["opencode:litellm-vibe/small".to_string()]), ..Narrowing::default() };
    assert!(models_of(&config, "pinned", &scope, Some(&small)).models.is_empty());
}

#[test]
fn the_delegate_picks_by_cost_class_then_tier_then_the_profiles_order() {
    let config = custom(r#"{"mixed": {"description": "d", "models": ["vibe:paid", "claude:opus", "opencode:litellm-vibe/big", "claude:haiku", "opencode:litellm-vibe/small"]}}"#).expect("mixed");
    let scope = repository(&["zhipu", "mistral", "anthropic"]);
    // vibe is metered-personal, so it sorts after the three subsidised clients, then by tier.
    assert_eq!(keys(&models_of(&config, "mixed", &scope, None).models), vec!["opencode:litellm-vibe/small", "claude:haiku", "opencode:litellm-vibe/big", "claude:opus", "vibe:paid"]);
    let unknown_tier = ProfileModel { client: "opencode".into(), model: "litellm-vibe/big".into(), family: "zhipu".into(), tier: None, cost_class: CostClass::Subsidised };
    let known_tier = ProfileModel { client: "opencode".into(), model: "litellm-vibe/small".into(), family: "mistral".into(), tier: Some(Tier::Trivial), cost_class: CostClass::Subsidised };
    let profile = require_profile(&config, "mixed").expect("mixed");
    let resolution = resolve_profile(profile, &[unknown_tier, known_tier], "reason", None, true);
    assert_eq!(keys(&resolution.models), vec!["opencode:litellm-vibe/small", "opencode:litellm-vibe/big"]);
}

#[test]
fn a_profile_that_is_not_stated_is_unknown_and_the_error_says_what_is() {
    let config = shipped();
    let error = require_profile(&config, "nowhere").expect_err("unknown");
    assert_eq!(error.code, "unknown-profile");
    assert!(error.message.ends_with("the defaults state cheap-research, critique, cross-critic, implement, implement-cheap, public-gemini, red-team, refute, research, triage"));
    let none = custom("{}").expect("none");
    assert!(require_profile(&none, "x").expect_err("unknown").message.ends_with("the defaults state none"));
}

#[test]
fn a_client_that_cannot_enforce_a_restricted_scope_is_refused_and_a_confined_one_holds_the_empty_scope() {
    let config = custom(
        r#"{"deny": {"description": "d", "models": ["claude:haiku", "opencode:litellm-vibe/small"]},
            "open": {"description": "d", "models": ["claude:haiku"], "tools": {"mcp": "any", "skills": "any", "plugins": "any"}},
            "grants": {"description": "d", "models": ["opencode:litellm-vibe/small"], "tools": {"mcp": ["github"], "skills": ["a", "b"]}},
            "mixed": {"description": "d", "models": ["opencode:litellm-vibe/small"], "tools": {"mcp": "any"}},
            "listed": {"description": "d", "models": ["opencode:litellm-vibe/small"], "tools": {"plugins": ["hello"], "skills": ["a", "b"]}}}"#,
    )
    .expect("profiles");
    let decision = decision(&config, &repository(&["anthropic", "mistral"]));
    let hold = |name: &str, client: &str, model: &str, narrow: Option<&Narrowing>| hold_to_profile(&config, &decision, name, narrow, client, model, None, &Standing::default());
    // Deny-all on a client that is not confined: refused, naming every restricted kind.
    let deny_all = ToolScope { mcp: ToolList::Only(vec![]), skills: ToolList::Only(vec![]), plugins: ToolList::Only(vec![]) };
    assert_eq!(
        unenforceable("deny", "agy", &deny_all).as_deref(),
        Some("profile deny restricts mcp, plugins, skills (a scope is deny-all unless the profile lists it), and agy cannot enforce a tool scope")
    );
    // A client confined in a home with no MCP server, skill or plugin holds the deny-all scope (#903), and no list.
    for client in CONFINED_CLIENTS {
        assert_eq!(unenforceable("deny", client, &deny_all), None, "{client}");
    }
    assert!(hold("deny", "claude", "haiku", None).is_ok());
    assert!(hold("deny", "opencode", "litellm-vibe/small", None).is_ok());
    let list = unenforceable("p", "claude", &ToolScope { mcp: ToolList::Only(vec![]), skills: ToolList::Only(vec!["a".into()]), plugins: ToolList::Any });
    assert_eq!(
        list.as_deref(),
        Some("profile p grants skills, and claude cannot enforce a list: its per-run home holds no MCP server, skill or plugin, so only a scope that grants none holds")
    );
    // A scope that is `any` everywhere restricts nothing, so any client holds it.
    assert!(hold("open", "claude", "haiku", None).is_ok());
    // No client holds a list, a server or an `any` beside a restriction.
    for name in ["grants", "listed"] {
        let refused = hold(name, "opencode", "litellm-vibe/small", None).expect_err("no client enforces a list");
        assert!(refused.message.contains("cannot enforce"), "{name}: {}", refused.message);
    }
    // Narrowing takes the scope away, and the deny-all that is left holds.
    let none = Narrowing { mcp: Some(vec![]), skills: Some(vec![]), ..Narrowing::default() };
    assert!(hold("grants", "opencode", "litellm-vibe/small", Some(&none)).is_ok());
    // The scope a run holds is the profile's narrowed, in a fixed order, and none without a profile.
    let narrowed = run_scope(&config, Some("listed"), Some(&Narrowing { skills: Some(vec!["a".to_string()]), ..Narrowing::default() })).expect("scope");
    assert_eq!(json::compact(&tools_json(&narrowed)), r#"{"mcp":[],"plugins":["hello"],"skills":["a"]}"#);
    assert_eq!(json::compact(&tools_json(&run_scope(&config, Some("open"), None).expect("open"))), r#"{"mcp":"any","plugins":"any","skills":"any"}"#);
    assert!(run_scope(&config, None, None).is_none() && run_scope(&config, Some("nowhere"), None).is_none());
    // A narrowing may name a subset of what a profile grants, never more.
    let subset = Narrowing { skills: Some(vec!["a".to_string()]), mcp: Some(vec![]), ..Narrowing::default() };
    let tools = effective_tools(require_profile(&config, "grants").expect("grants"), Some(&subset));
    assert_eq!(tools.skills, ToolList::Only(vec!["a".to_string()]));
    let wider = Narrowing { skills: Some(vec!["c".to_string()]), ..Narrowing::default() };
    let widened = hold("grants", "opencode", "litellm-vibe/small", Some(&wider)).expect_err("never widen");
    assert!(widened.message.contains("narrow.skills names c, which profile grants does not grant (its skills scope is a, b)"));
    // `any` in the profile lets a request narrow to a list, which no client holds.
    let to_list = Narrowing { mcp: Some(vec!["github".to_string()]), ..Narrowing::default() };
    assert!(hold("mixed", "opencode", "litellm-vibe/small", Some(&to_list)).is_err());
    assert!(unenforceable("mixed", "opencode", &effective_tools(require_profile(&config, "mixed").expect("mixed"), Some(&to_list))).is_some());
    // An unknown profile and a model outside the profile.
    assert_eq!(hold("nowhere", "opencode", "litellm-vibe/small", None).expect_err("unknown").code, "unknown-profile");
    let outside = hold("deny", "opencode", "litellm-vibe/big", None).expect_err("not the profile's model");
    assert!(outside.message.starts_with("opencode:litellm-vibe/big is not allowed by profile deny here"));
    let empty = hold("deny", "opencode", "litellm-vibe/small", Some(&Narrowing { models: Some(vec!["claude:haiku".to_string()]), ..Narrowing::default() }));
    assert!(empty.expect_err("narrowed away").message.contains("is not allowed by profile deny here"));
}

#[test]
fn the_listing_carries_every_field_a_profile_has_and_why_it_is_empty() {
    let config = custom(
        r#"{"full": {"description": "d", "models": ["opencode:litellm-vibe/small", "opencode:litellm-vibe/big"], "pin": "opencode:litellm-vibe/small", "ladder": ["opencode:litellm-vibe/small"],
            "distinct_families": 1, "exclude_writer_family": true, "max_spend_usd": 2, "tools": {"mcp": "any", "plugins": ["p"]}}}"#,
    )
    .expect("full");
    let available = vec![ProfileModel { client: "opencode".into(), model: "litellm-vibe/small".into(), family: "mistral".into(), tier: Some(Tier::Trivial), cost_class: CostClass::Subsidised }];
    let listed = crate::json::pretty(&list_profiles(&config, &available, "the policy", &Default::default()));
    for expected in ["\"pin\": \"opencode:litellm-vibe/small\"", "\"ladder\": [", "\"distinct_families\": 1", "\"exclude_writer_family\": true", "\"max_spend_usd\": 2", "\"mcp\": \"any\"", "\"plugins\": [\n        \"p\"\n      ]", "\"tier\": \"trivial\""] {
        assert!(listed.contains(expected), "{expected} in {listed}");
    }
    assert!(!listed.contains("\"error\""));
    let empty = crate::json::pretty(&list_profiles(&config, &[], "the policy", &Default::default()));
    assert!(empty.contains("\"models\": []") && empty.contains("\"error\": \"profile full has no allowed model (pinned to opencode:litellm-vibe/small): none of its 1 models is both usable now and permitted by the data policy (the policy)\""));
}

#[test]
fn every_role_is_deny_all_capped_and_names_the_harnesses_that_run_it_unenforced() {
    let config = shipped();
    for role in ["research", "implement", "critique", "red-team", "refute", "triage"] {
        let profile = &config.profiles[role];
        assert_eq!(profile.tools, ToolScope { mcp: ToolList::Only(vec![]), plugins: ToolList::Only(vec![]), skills: ToolList::Only(vec![]) }, "{role}");
        assert!(profile.max_spend_usd.is_some(), "{role}");
        assert!(profile.unenforced_clients.is_some(), "{role} names the harnesses it runs on unenforced");
        assert!(profile.models.iter().any(|key| key.starts_with("opencode:litellm-paid/paid/")), "{role} runs on OpenCode's paid provider");
    }
    for role in ["critique", "red-team", "refute"] {
        assert_eq!(config.profiles[role].exclude_writer_family, Some(true), "{role}");
        assert!(config.profiles[role].distinct_families.is_some(), "{role}");
    }
    // A repository never reaches the public routes, so the free models the research roles list are cut by the data policy for one.
    let scope = repository(&["mistral", "zhipu", "deepseek", "alibaba", "google", "anthropic", "openai", "moonshot", "xiaomi"]);
    let decided = decision(&config, &scope);
    let left = profile_models(&config, &decided, "research", None, &Standing::default()).expect("research");
    assert!(left.models.iter().all(|model| !model.model.starts_with("litellm-free/")));
    assert!(config.profiles["research"].models.iter().any(|key| key.starts_with("opencode:litellm-free/free/")));
}

#[test]
fn a_client_a_profile_names_as_unenforced_is_held_to_its_models_but_not_to_the_tool_scope() {
    let config = custom(
        r#"{"role": {"description": "d", "models": ["claude:haiku", "opencode:litellm-vibe/small", "vibe:paid"], "unenforced_clients": ["claude"]}}"#,
    )
    .expect("role");
    let scope = repository(&["anthropic", "mistral", "zhipu"]);
    let decided = decision(&config, &scope);
    assert!(hold_to_profile(&config, &decided, "role", None, "claude", "haiku", None, &Standing::default()).is_ok());
    let refused = hold_to_profile(&config, &decided, "role", None, "vibe", "paid", None, &Standing::default()).expect_err("vibe is not named");
    assert!(refused.message.contains("cannot enforce a tool scope"));
    // A confined client still holds the empty scope, and the listing says which clients the profile leaves unenforced.
    assert!(hold_to_profile(&config, &decided, "role", None, "opencode", "litellm-vibe/small", None, &Standing::default()).is_ok());
    let listed = json::compact(&list_profiles(&config, &[], "r", &Default::default()));
    assert!(listed.contains(r#""unenforced_clients":["claude"]"#));
}

#[test]
fn unenforced_clients_must_be_clients_the_profiles_models_run_on() {
    for (field, why) in [(r#"["codex"]"#, "codex"), (r#"[]"#, "must not be empty"), (r#""claude""#, "must be a list")] {
        let message = refused_config(&format!(r#"{{"role": {{"description": "d", "models": ["claude:haiku", "opencode:litellm-vibe/small"], "unenforced_clients": {field}}}}}"#));
        assert!(message.contains(why), "{field}: {message}");
    }
    // Hermes runs an OpenCode model of a LiteLLM route, so a profile with one may name it.
    assert!(custom(r#"{"role": {"description": "d", "models": ["opencode:litellm-vibe/small"], "unenforced_clients": ["hermes"]}}"#).is_ok());
}

#[test]
fn hermes_reaches_only_the_litellm_routes_for_any_data() {
    for provider in ["litellm-vibe", "litellm-vibe-study", "litellm-opencode-go", "litellm-local", "litellm-paid"] {
        assert_eq!(crate::run::hermes_model_of(provider, "glm-5.3"), Some(format!("{provider}/glm-5.3")), "{provider}");
    }
    // Public-only routes hold their runs to rules the data policy applies, and a name that is no route is none.
    for provider in ["litellm-free", "litellm-auto", "litellm-", "openrouter", "vibe"] {
        assert_eq!(crate::run::hermes_model_of(provider, "glm-5.3"), None, "{provider}");
    }
    let runtime = super::config::runtime(super::config::StubFiles::new(), super::config::StubGit::new(None, &[]), super::config::home_env("/home/someone"));
    let config = crate::config_parse::load_config(&runtime).expect("the shipped defaults load");
    // Every route Hermes reaches is one its machine allowlist lets a run name.
    for provider in ["litellm-vibe", "litellm-vibe-study", "litellm-opencode-go", "litellm-local"] {
        assert!(config.clients["hermes"].providers.as_deref().unwrap_or_default().iter().any(|allowed| allowed == provider), "{provider}");
    }
}

fn profile_model(client: &str, model: &str) -> ProfileModel {
    ProfileModel { client: client.to_string(), model: model.to_string(), family: "zhipu".to_string(), tier: Some(Tier::Routine), cost_class: CostClass::Subsidised }
}

#[test]
fn a_litellm_group_is_what_follows_the_provider_of_an_opencode_model_on_a_litellm_route() {
    assert_eq!(crate::run::opencode_litellm_group("opencode", "litellm-vibe/glm-5.3"), Some("glm-5.3"));
    assert_eq!(crate::run::opencode_litellm_group("opencode", "litellm-free/free/glm-5.3"), Some("free/glm-5.3"));
    assert_eq!(crate::run::opencode_litellm_group("opencode", "opencode-go/glm-5.3"), None);
    assert_eq!(crate::run::opencode_litellm_group("hermes", "litellm-vibe/glm-5.3"), None);
    assert_eq!(crate::run::opencode_litellm_group("opencode", "litellm-vibe/"), None);
    assert_eq!(crate::run::opencode_litellm_group("opencode", "glm-5.3"), None);
    assert!(crate::run::is_public_only_route("opencode", "litellm-free/free/glm-5.3") && crate::run::is_free_only("opencode", "litellm-free/free/glm-5.3"));
    assert!(crate::run::is_public_only_route("opencode", "litellm-auto/auto/glm-5.3") && !crate::run::is_free_only("opencode", "litellm-auto/auto/glm-5.3"));
    assert!(!crate::run::is_public_only_route("opencode", "litellm-paid/paid/glm-5.3") && !crate::run::is_public_only_route("claude", "litellm-free/x"));
}

#[test]
fn the_opencode_harness_takes_the_first_model_opencode_can_run() {
    let pick = |models: Vec<ProfileModel>| crate::harness::opencode_pick(models).map(|model| format!("{}:{}", model.client, model.model));
    assert_eq!(pick(vec![profile_model("claude", "haiku"), profile_model("opencode", "litellm-paid/paid/glm-5.3-flash")]).as_deref(), Some("opencode:litellm-paid/paid/glm-5.3-flash"));
    assert_eq!(pick(vec![profile_model("claude", "haiku"), profile_model("agy", "gemini")]), None);
}

#[test]
fn an_opencode_run_on_a_litellm_provider_is_held_to_the_profiles_model_and_runs_unenforced() {
    let config = custom(
        r#"{"role": {"description": "d", "models": ["opencode:litellm-vibe/small"], "unenforced_clients": ["opencode"]}}"#,
    )
    .expect("role");
    let decided = decision(&config, &repository(&["anthropic", "mistral", "zhipu"]));
    assert!(hold_to_profile(&config, &decided, "role", None, "opencode", "litellm-vibe/small", None, &Standing::default()).is_ok());
    let refused = hold_to_profile(&config, &decided, "role", None, "opencode", "litellm-vibe/large", None, &Standing::default()).expect_err("not the profile's model");
    assert!(refused.message.contains("opencode:litellm-vibe/large is not allowed by profile role"), "{}", refused.message);
    // A Hermes run on the route's provider is the same OpenCode model.
    let hermes = custom(r#"{"role": {"description": "d", "models": ["opencode:litellm-vibe/small"], "unenforced_clients": ["hermes"]}}"#).expect("role");
    assert!(hold_to_profile(&hermes, &decided, "role", None, "hermes", "small", Some("litellm-vibe"), &Standing::default()).is_ok());
}

fn pair_profile() -> GatewayConfig {
    custom(r#"{"pair": {"description": "d", "models": ["opencode:litellm-vibe/small", "opencode:litellm-vibe/big", "claude:haiku", "vibe:paid"], "tools": {}, "max_spend_usd": 1}}"#).expect("pair")
}

fn model(client: &str, name: &str, family: &str) -> ProfileModel {
    ProfileModel { client: client.into(), model: name.into(), family: family.into(), tier: Some(Tier::Routine), cost_class: CostClass::Subsidised }
}

fn blocked(kind: &'static str, reason: &str) -> Blocked {
    Blocked { kind, reason: reason.into() }
}

#[test]
fn each_model_of_a_profile_is_refused_for_its_own_reason_or_allowed() {
    let config = pair_profile();
    let profile = &config.profiles["pair"];
    let mut standing = Standing::default();
    standing.blocked.insert("opencode:litellm-vibe/small".to_string(), blocked("unavailable", "rate-limited at T"));
    standing.blocked.insert("opencode:litellm-vibe/big".to_string(), blocked("provider-refused", "the provider refused free use: add a credit card in the Vercel dashboard"));
    // The policy permits the Claude model and nothing else.
    let available = vec![model("claude", "haiku", "anthropic")];
    let each = verdicts(profile, &available, "no repository", None, None, &standing);
    let seen: Vec<(&str, bool, &str)> = each.iter().map(|verdict| (verdict.model.as_str(), verdict.allowed, verdict.kind)).collect();
    assert_eq!(
        seen,
        [
            ("opencode:litellm-vibe/small", false, "unavailable"),
            ("opencode:litellm-vibe/big", false, "provider-refused"),
            ("claude:haiku", true, ""),
            ("vibe:paid", false, "policy"),
        ]
    );
    let text = explain("profile pair has no usable model", &each);
    for part in [
        "opencode:litellm-vibe/small (unavailable: rate-limited at T)",
        "opencode:litellm-vibe/big (provider-refused: the provider refused free use: add a credit card in the Vercel dashboard)",
        "vibe:paid (policy: not permitted for this run: no repository)",
        "Would be allowed: claude:haiku",
    ] {
        assert!(text.contains(part), "{part} in {text}");
    }
}

#[test]
fn the_harness_and_the_narrowing_each_refuse_with_their_own_kind() {
    let config = pair_profile();
    let profile = &config.profiles["pair"];
    let available = vec![model("opencode", "litellm-vibe/small", "mistral"), model("opencode", "litellm-vibe/big", "zhipu"), model("claude", "haiku", "anthropic")];
    let on_claude = verdicts(profile, &available, "r", None, Some("claude"), &Standing::default());
    let kinds: Vec<&str> = on_claude.iter().map(|verdict| verdict.kind).collect();
    assert_eq!(kinds, ["not-on-harness", "not-on-harness", "", "policy"]);
    assert!(on_claude[0].reason.contains("runs on opencode, not on the claude harness"), "{}", on_claude[0].reason);
    let narrow = Narrowing { models: Some(vec!["claude:haiku".to_string()]), ..Narrowing::default() };
    let narrowed = verdicts(profile, &available, "r", Some(&narrow), None, &Standing::default());
    assert_eq!(narrowed.iter().map(|verdict| verdict.kind).collect::<Vec<_>>(), ["not-in-narrow-set", "not-in-narrow-set", "", "not-in-narrow-set"]);
    let hermes = verdicts(profile, &available, "r", None, Some("hermes"), &Standing::default());
    assert!(hermes.iter().all(|verdict| !verdict.allowed || verdict.model.starts_with("opencode:")), "{hermes:?}");
}

#[test]
fn a_refused_run_lists_every_model_of_the_profile_with_its_reason_and_the_ones_allowed() {
    let config = shipped();
    let scope = repository(&["mistral"]);
    let decision = decision(&config, &scope);
    let narrow = Narrowing { models: Some(vec!["opencode:litellm-paid/paid/ministral-8b".to_string(), "opencode:litellm-paid/paid/glm-5.3-flash".to_string()]), ..Narrowing::default() };
    let refused = hold_to_profile(&config, &decision, "cheap-research", Some(&narrow), "claude", "claude-haiku-5-5", None, &Standing::default()).expect_err("not among the models");
    assert_eq!(refused.code, "profile-refused");
    for part in [
        "claude:claude-haiku-5-5 is not allowed by profile cheap-research here (it is not one of the profile's models). Refused: ",
        "opencode:litellm-paid/paid/glm-5.3-flash (policy: not permitted for this run: github.com/owner/repo: the entry allows mistral)",
        "opencode:litellm-paid/paid/qwen3.8-flash (not-in-narrow-set: the request narrows the profile to other models)",
        "Would be allowed: opencode:litellm-paid/paid/ministral-8b",
    ] {
        assert!(refused.message.contains(part), "{part} in {}", refused.message);
    }
}

#[test]
fn the_profile_listing_says_which_models_are_usable_now_and_flags_the_stale_ones() {
    let config = pair_profile();
    let available = vec![model("claude", "haiku", "anthropic")];
    let mut standing = Standing::default();
    standing.blocked.insert("opencode:litellm-vibe/small".to_string(), blocked("absent", "not in the live catalogue"));
    standing.blocked.insert("opencode:litellm-vibe/big".to_string(), blocked("unavailable", "rate-limited"));
    let listed = list_profiles(&config, &available, "the policy", &standing);
    let text = json::compact(&listed);
    for part in [
        r#""stale":["opencode:litellm-vibe/small"]"#,
        r#"{"allowed":false,"model":"opencode:litellm-vibe/small","kind":"absent","reason":"not in the live catalogue"}"#,
        r#"{"allowed":true,"model":"claude:haiku"}"#,
        r#"{"allowed":false,"model":"vibe:paid","kind":"policy","reason":"not permitted for this run: the policy"}"#,
    ] {
        assert!(text.contains(part), "{part} in {text}");
    }
}

/// A machine whose only client is a live OpenCode that lists `litellm-paid/paid/here` and not `.../gone`, with a profile naming both.
fn stale_machine() -> super::machine::Machine {
    let defaults = super::machine::DEFAULTS.replace(
        r#""opencode": {"binary": "opencode", "cost_class": "metered-personal", "model_source": "declared","#,
        r#""opencode": {"binary": "opencode", "cost_class": "metered-personal", "model_source": "live","#,
    );
    let defaults = defaults.replace(
        r#"{"client": "opencode", "family": "moonshot", "model": "opencode-go/kimi-k2", "notes": "n", "tier": "hard"}"#,
        r#"{"client": "opencode", "family": "mistral", "model": "litellm-paid/paid/here", "notes": "n", "tier": "routine"},
    {"client": "opencode", "family": "mistral", "model": "litellm-paid/paid/gone", "notes": "n", "tier": "routine"}"#,
    );
    let defaults = defaults.replace(
        r#""settings": {"#,
        r#""profiles": {"seed": {"description": "d", "models": ["opencode:litellm-paid/paid/gone", "opencode:litellm-paid/paid/here"], "tools": {"mcp": [], "plugins": [], "skills": []}, "max_spend_usd": 1}},
  "settings": {"#,
    );
    let machine = super::machine::Machine::new(&defaults);
    machine.process.install("opencode");
    machine.process.answer("opencode", Ok(crate::ports::ProcessResult { stdout: "litellm-paid/paid/here\n".to_string(), stderr: String::new(), exit_code: 0, timed_out: false }));
    machine
}

#[test]
fn models_reports_a_profile_model_the_live_catalogue_no_longer_lists_as_stale() {
    let machine = stale_machine();
    let result = crate::commands::run(crate::commands::Command::Models, "models", &crate::json::Object::new(), &machine.runtime).expect("models");
    let text = json::compact(&result);
    assert!(text.contains(r#""stale":["opencode:litellm-paid/paid/gone"]"#), "{text}");
    assert!(text.contains(r#"{"allowed":false,"model":"opencode:litellm-paid/paid/gone","kind":"absent","reason":"not in the live catalogue or the client's own list: the profile names a model that left it"}"#), "{text}");
    assert!(text.contains(r#"{"allowed":true,"model":"opencode:litellm-paid/paid/here"}"#), "{text}");
}

#[test]
fn a_run_by_harness_that_finds_no_usable_model_names_each_model_and_why() {
    let machine = stale_machine();
    let input = parse(r#"{"profile":"seed","harness":"opencode","workflow":"w","mode":"read-only","prompt":"p"}"#).expect("JSON");
    let chosen = crate::harness::choose(input.as_object().expect("object"), &machine.runtime).expect("here is listed");
    assert_eq!(chosen.get("model").and_then(|model| model.as_str()), Some("litellm-paid/paid/here"));
    // On a harness that runs none of them, every model is refused with its own reason.
    let refused = crate::harness::choose(parse(r#"{"profile":"seed","harness":"claude","workflow":"w","mode":"read-only","prompt":"p"}"#).expect("JSON").as_object().expect("object"), &machine.runtime).expect_err("no claude model");
    assert_eq!(refused.code, "profile-refused");
    assert!(refused.message.contains("opencode:litellm-paid/paid/gone (absent: "), "{}", refused.message);
    assert!(refused.message.contains("opencode:litellm-paid/paid/here (not-on-harness: it runs on opencode, not on the claude harness)"), "{}", refused.message);
    assert!(refused.message.ends_with("Would be allowed: none"), "{}", refused.message);
}

#[test]
fn a_model_whose_provider_refused_free_use_is_unavailable_in_the_providers_words_until_the_record_lapses() {
    let machine = stale_machine();
    let now = machine.runtime.clock.now_ms();
    let line = |at: i64, until: i64| {
        format!(
            r#"{{"at":"{}","client":"opencode","cost_class":"metered-personal","cost_usd":0,"detail":"the provider refused free use: the provider requires a payment method for free use","model":"litellm-paid/paid/here","outcome":"failed","reason":"model-unavailable","run_id":"r1","unavailable_until":"{}","workflow":"w"}}"#,
            crate::timestamps::to_iso(at),
            crate::timestamps::to_iso(until)
        )
    };
    machine.write_ledger(&[line(now - 60_000, now + crate::health::TTL_MS)]);
    let listed = |machine: &super::machine::Machine| {
        json::compact(&crate::commands::run(crate::commands::Command::Models, "models", &crate::json::Object::new(), &machine.runtime).expect("models"))
    };
    let text = listed(&machine);
    assert!(text.contains(r#""model":"opencode:litellm-paid/paid/here","kind":"provider-refused","reason":"model-unavailable at "#), "{text}");
    assert!(text.contains("the provider refused free use: the provider requires a payment method for free use"), "{text}");
    // Once the record's hour has passed the model is tried again.
    machine.write_ledger(&[line(now - 2 * crate::health::TTL_MS, now - crate::health::TTL_MS)]);
    assert!(listed(&machine).contains(r#"{"allowed":true,"model":"opencode:litellm-paid/paid/here"}"#));
}

fn standing_of(entries: &[(&str, &'static str, &str)]) -> Standing {
    let mut standing = Standing::default();
    for (key, kind, reason) in entries {
        standing.blocked.insert(key.to_string(), blocked(kind, reason));
    }
    standing
}

#[test]
fn the_writers_family_is_refused_with_its_own_kind_when_the_profile_leaves_it_out() {
    let config = custom(r#"{"pair": {"description": "d", "models": ["claude:haiku", "opencode:litellm-vibe/small"], "tools": {}, "exclude_writer_family": true, "max_spend_usd": 1}}"#).expect("pair");
    let profile = &config.profiles["pair"];
    let available = vec![model("claude", "haiku", "anthropic"), model("opencode", "litellm-vibe/small", "mistral")];
    let narrow = Narrowing { writer_family: Some("anthropic".to_string()), ..Narrowing::default() };
    let each = verdicts(profile, &available, "r", Some(&narrow), None, &Standing::default());
    assert_eq!(each.iter().map(|verdict| (verdict.model.as_str(), verdict.kind)).collect::<Vec<_>>(), [("claude:haiku", "writer-family"), ("opencode:litellm-vibe/small", "")]);
    assert!(each[0].reason.contains("the writer's family, anthropic"), "{}", each[0].reason);
}

#[test]
fn a_pinned_profile_refuses_its_other_models_as_pinned_not_as_narrowed() {
    let config = custom(r#"{"pair": {"description": "d", "models": ["claude:haiku", "opencode:litellm-vibe/small"], "tools": {}, "pin": "claude:haiku", "max_spend_usd": 1}}"#).expect("pair");
    let available = vec![model("claude", "haiku", "anthropic"), model("opencode", "litellm-vibe/small", "mistral")];
    let each = verdicts(&config.profiles["pair"], &available, "r", None, None, &Standing::default());
    assert_eq!((each[1].kind, each[1].reason.as_str()), ("pinned", "the profile is pinned to claude:haiku"));
}

#[test]
fn a_rule_of_the_profile_as_a_whole_is_refused_once_and_the_listing_agrees_with_it() {
    let config = custom(r#"{"pair": {"description": "d", "models": ["claude:haiku", "opencode:litellm-vibe/small"], "tools": {}, "distinct_families": 2, "max_spend_usd": 1}}"#).expect("pair");
    let available = vec![model("claude", "haiku", "anthropic")];
    // The refusal carries no per-model account: it contradicts nothing.
    let resolution = resolve_profile(&config.profiles["pair"], &available, "r", None, true);
    let each = verdicts(&config.profiles["pair"], &available, "r", None, None, &Standing::default());
    let refusal = resolution.refusal(&each).expect("refused");
    assert_eq!(refusal, "profile pair needs 2 distinct families but only 1 remain (anthropic)");
    // `models` says the same of the profile and of its models: none is usable.
    let listed = json::compact(&list_profiles(&config, &available, "r", &Standing::default()));
    assert!(listed.contains(r#""models":[]"#) && listed.contains(r#"{"allowed":false,"model":"claude:haiku","kind":"profile","reason":"profile pair needs 2 distinct families"#), "{listed}");
    assert!(!listed.contains(r#""allowed":true"#), "{listed}");
    // The writer's family left unnamed is a rule of the profile too, and says no models are allowed after it.
    let writer = custom(r#"{"pair": {"description": "d", "models": ["claude:haiku"], "tools": {}, "exclude_writer_family": true, "max_spend_usd": 1}}"#).expect("pair");
    let refused = profile_models(&writer, &decision(&writer, &DataScope::Public { key: "github.com/o/r".to_string() }), "pair", None, &Standing::default()).expect("known").error.expect("refused");
    assert!(refused.ends_with("narrow.writer_family") && !refused.contains("Would be allowed"), "{refused}");
}

#[test]
fn a_run_holds_itself_to_the_same_standing_the_listing_does() {
    let config = pair_profile();
    let scope = DataScope::Public { key: "github.com/o/r".to_string() };
    let decided = decision(&config, &scope);
    let standing = standing_of(&[("opencode:litellm-vibe/small", "provider-refused", "the provider refused free use: the provider requires payment for free use (HTTP 402)")]);
    let left = profile_models(&config, &decided, "pair", None, &standing).expect("pair");
    assert!(!keys(&left.models).contains(&"opencode:litellm-vibe/small".to_string()), "{:?}", keys(&left.models));
    assert!(!keys(&left.models).is_empty());
    // A model the ledger holds unavailable is refused to a run that names it, with the short reason.
    let refused = hold_to_profile(&config, &decided, "pair", None, "opencode", "litellm-vibe/small", None, &standing).expect_err("held unavailable");
    assert!(refused.message.contains("opencode:litellm-vibe/small (provider-refused: the provider refused free use: the provider requires payment for free use (HTTP 402))"), "{}", refused.message);
    // The models the standing lets through are listed as allowed in the same message, and the blocked one is not.
    let allowed = refused.message.rsplit("Would be allowed: ").next().expect("a list");
    assert!(!allowed.contains("litellm-vibe/small"), "{allowed}");
    // Everything blocked: the profile has nothing, and every model says why.
    let all = standing_of(&[
        ("opencode:litellm-vibe/small", "unavailable", "rate-limited"),
        ("opencode:litellm-vibe/big", "unavailable", "rate-limited"),
        ("claude:haiku", "unavailable", "rate-limited"),
        ("vibe:paid", "unavailable", "rate-limited"),
    ]);
    let none = profile_models(&config, &decided, "pair", None, &all).expect("pair");
    assert!(none.models.is_empty() && none.error.as_deref().is_some_and(|error| error.contains("Would be allowed: none")), "{none:?}");
}

#[test]
fn a_profile_model_the_catalogue_does_not_name_is_absent_to_a_run_not_refused_by_the_policy() {
    let mut config = pair_profile();
    config.profiles.get_mut("pair").expect("pair").models.push("claude:ghost".to_string());
    let scope = DataScope::Public { key: "github.com/o/r".to_string() };
    let decided = decision(&config, &scope);
    let narrow = Narrowing { models: Some(vec!["claude:ghost".to_string()]), ..Narrowing::default() };
    let refused = profile_models(&config, &decided, "pair", Some(&narrow), &Standing::default()).expect("pair").error.expect("nothing left");
    assert!(refused.contains("claude:ghost (absent: "), "{refused}");
    assert!(!refused.contains("claude:ghost (policy"), "{refused}");
}

#[test]
fn the_ledgers_standing_refusals_hold_a_run_to_the_profile_by_client_and_model() {
    let machine = stale_machine();
    let now = machine.runtime.clock.now_ms();
    let line = |model: &str, detail: &str| {
        format!(
            r#"{{"at":"{}","client":"opencode","cost_class":"metered-personal","cost_usd":0,{detail}"model":"{model}","outcome":"failed","reason":"model-unavailable","run_id":"r1","unavailable_until":"{}","workflow":"w"}}"#,
            crate::timestamps::to_iso(now - 60_000),
            crate::timestamps::to_iso(now + crate::health::TTL_MS)
        )
    };
    machine.write_ledger(&[
        line("litellm-paid/paid/here", r#""detail":"the provider refused free use: the provider requires a payment method for free use","#),
        line("litellm-paid/paid/gone", ""),
    ]);
    let standing = crate::commands::ledger_standing(&machine.runtime);
    assert_eq!(standing.blocked["opencode:litellm-paid/paid/here"].kind, "provider-refused");
    assert_eq!(standing.blocked["opencode:litellm-paid/paid/gone"].kind, "unavailable");
}

#[test]
fn a_free_only_listing_says_a_profile_model_the_catalogue_does_not_mark_free_is_not_free() {
    let machine = stale_machine();
    let mut input = crate::json::Object::new();
    input.set("free", crate::json::Value::Bool(true));
    let text = json::compact(&crate::commands::run(crate::commands::Command::Models, "models", &input, &machine.runtime).expect("models"));
    assert!(text.contains(r#""model":"opencode:litellm-paid/paid/here","kind":"not-free","reason":"the listing is free models only, and the catalogue does not mark it free""#), "{text}");
}
