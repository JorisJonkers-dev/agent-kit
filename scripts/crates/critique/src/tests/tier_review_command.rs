//! The spec critique on the tiers, end to end: `critique tier-review` through the command line, with stubbed harnesses. The
//! stubs are real programs: an `opencode` that records the model it is asked for and answers with one finding, and the
//! secret tool its launch reads a key from. The reviewers run through the gateway's client run on the host backend.

use super::scenarios::{run_git, shipped_folder, FixedClock, Sandbox, EXEC_LOCK, FIXED_NOW};
use crate::cli::{run_cli, CliResult};
use crate::git::SystemGit;
use crate::Runtime;
use model_gateway::adapters::fs::SystemFiles;
use model_gateway::json::{self, parse, Value};
use std::collections::HashMap;

const SPEC: &str = "# Spec\n\nThe retry budget is unbounded.\n";

/// The `opencode` the harness stubs: a reviewer that notes the model it was asked for and answers with one finding, or
/// with a rate-limit error when the model is listed in `limited`.
const OPENCODE: &str = r#"#!/bin/sh
model=""
while [ $# -gt 0 ]; do
  if [ "$1" = "--model" ]; then model=$2; fi
  shift
done
bare=${model##*/}
printf '%s\n' "$model" >> "@SANDBOX@/asked.txt"
if [ -f "@SANDBOX@/limited" ] && grep -qx "$bare" "@SANDBOX@/limited"; then
  printf '%s\n' '{"type":"error","error":{"name":"APIError","message":"429 rate limit exceeded","statusCode":429}}'
  exit 0
fi
printf '%s\n' '{"type":"step_start","part":{}}'
printf '{"type":"text","part":{"text":"Review.\\n```json\\n{\\"findings\\":[{\\"category\\":\\"failure-mode\\",\\"check\\":\\"dependency-fails\\",\\"claim\\":\\"finding from %s\\",\\"evidence\\":[{\\"kind\\":\\"quote\\",\\"value\\":\\"The retry budget is unbounded.\\"}],\\"id\\":\\"a\\",\\"location\\":\\"artifact/spec.md\\",\\"severity\\":\\"major\\"}]}\\n```"}}\n' "$bare"
printf '%s\n' '{"type":"step_finish","part":{"cost":0.001,"tokens":{"input":10,"output":5,"cache":{"read":0,"write":0}}}}'
"#;

/// The plan program a confined launch runs through: it runs what it confines.
const LAUNCHER: &str = r#"#!/bin/sh
case " $* " in *" --check "*) exit 0;; esac
while [ "$1" != "--" ]; do shift; done
shift
exec "$@"
"#;

/// The secret tool the launch's wrapper asks for the route's key.
const SECRET_TOOL: &str = "#!/bin/sh\necho sk-test\n";

/// The owner's OpenCode config setup writes: the free proxy's provider and the Go account's.
const OPENCODE_CONFIG: &str = r#"{"provider":{"litellm-free":{"npm":"@ai-sdk/openai-compatible","options":{"baseURL":"http://127.0.0.1:9/v1"},"models":{}},"litellm-opencode-go":{"npm":"@ai-sdk/openai-compatible","options":{"baseURL":"http://127.0.0.1:9/v1"},"models":{}}}}"#;

/// One sandboxed machine: a repository on GitHub, the family allowlist, the OpenCode providers and the stubbed programs.
struct Machine {
    sandbox: Sandbox,
}

struct Setup<'a> {
    families: &'a [&'a str],
    public: bool,
    remote: &'a str,
    /// The `opencode` program.
    opencode: &'a str,
}

impl Setup<'_> {
    const ALL: [&'static str; 8] = ["nvidia", "google", "zhipu", "openai", "deepseek", "alibaba", "minimax", "xiaomi"];
}

fn setup() -> Setup<'static> {
    Setup { families: &Setup::ALL, public: true, remote: "git@github.com:JorisJonkers-dev/example.git", opencode: OPENCODE }
}

impl Machine {
    fn new(setup: &Setup<'_>) -> Machine {
        let sandbox = Sandbox::new();
        let root = sandbox.path.clone();
        let write = |path: &str, text: &str| {
            let target = root.join(path);
            std::fs::create_dir_all(target.parent().expect("parent")).expect("parent dir");
            std::fs::write(target, text).expect("write");
        };
        let _held = EXEC_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        write("work/.keep", "");
        write("repos/k1/docs/agents/issue-tracker.md", "# Issue tracker: Local Markdown\n\nTickets live in .scratch.\n");
        write("repos/k1/docs/spec.md", SPEC);
        let git = |args: &[&str]| run_git(&root, &args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>());
        git(&["init", "-q", "--template=", "repos/k1"]);
        git(&["-C", "repos/k1", "remote", "add", "origin", setup.remote]);
        git(&["-C", "repos/k1", "add", "-A"]);
        git(&["-C", "repos/k1", "commit", "-q", "-m", "base #12"]);
        let families: Vec<String> = setup.families.iter().map(|family| format!("\"{family}\"")).collect();
        write(
            "home/.config/agent-kit/critique-allowlist.json",
            &format!("{{\"repositories\":{{\"github.com/jorisjonkers-dev/example\":{{\"code\":false,\"families\":[{}],\"history\":false,\"updated_at\":\"2026-11-01T00:00:00.000Z\"}}}},\"version\":1}}\n", families.join(",")),
        );
        // What GitHub says about the repository's visibility, through the gh the runner asks.
        write("bin/gh", &format!("#!/bin/sh\necho {}\n", if setup.public { "public" } else { "private" }));
        write("home/.config/opencode/opencode.json", OPENCODE_CONFIG);
        write("bin/opencode", &setup.opencode.replace("@SANDBOX@", &sandbox.text()));
        write("bin/agent-kit-secret", SECRET_TOOL);
        write("bin/sbx-plan", LAUNCHER);
        for program in ["opencode", "agent-kit-secret", "sbx-plan", "gh"] {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(root.join("bin").join(program), std::fs::Permissions::from_mode(0o755)).expect("chmod");
        }
        Machine { sandbox }
    }

    /// The step models the stubbed `opencode` was asked for, without their provider, in order.
    fn asked(&self) -> Vec<String> {
        std::fs::read_to_string(self.sandbox.path.join("asked.txt")).unwrap_or_default().lines().map(unprovided).collect()
    }

    fn put(&self, path: &str, text: &str) {
        let target = self.sandbox.path.join(path);
        std::fs::create_dir_all(target.parent().expect("parent")).expect("parent dir");
        std::fs::write(target, text).expect("write");
    }

    fn runtime(&self) -> Runtime {
        let sandbox = &self.sandbox.path;
        let path = format!("{}:{}", sandbox.join("bin").to_string_lossy(), std::env::var("PATH").unwrap_or_default());
        let mut env: HashMap<String, String> = HashMap::new();
        env.insert("PATH".into(), path);
        env.insert("HOME".into(), sandbox.join("home").to_string_lossy().into_owned());
        env.insert("XDG_STATE_HOME".into(), sandbox.join("state").to_string_lossy().into_owned());
        env.insert("AGENT_KIT_SANDBOX".into(), "host".into());
        let cwd = sandbox.join("work").to_string_lossy().into_owned();
        Runtime {
            gateway: model_gateway::ports::Runtime {
                clock: Box::new(FixedClock(FIXED_NOW)),
                files: Box::new(SystemFiles { cwd: cwd.clone() }),
                lock: model_gateway::ports::LockTimings::default(),
                process: Box::new(model_gateway::adapters::process::SystemProcess { env: env.clone() }),
                git: Box::new(model_gateway::adapters::git::SystemGit { env: env.clone(), timeout_ms: model_gateway::adapters::git::TIMEOUT_MS }),
                env: env.clone(),
                defaults: model_gateway::SHIPPED_DEFAULTS.to_string(),
                defaults_path: "defaults.json".to_string(),
                routing: model_gateway::SHIPPED_ROUTING.to_string(),
            },
            clock: Box::new(FixedClock(FIXED_NOW)),
            files: Box::new(SystemFiles { cwd }),
            dirs: Box::new(crate::dirs::SystemDirs),
            git: Box::new(SystemGit { env: env.clone() }),
            gh: Box::new(crate::gh::SystemGh { env: env.clone() }),
            env,
            assets_root: shipped_folder(),
            stdin: Box::new(String::new),
            search: None,
        }
    }

    fn tier_review(&self, extra: &str) -> (CliResult, Value) {
        let input = format!("{{\"repo\":\"{}/repos/k1\",\"spec\":\"docs/spec.md\"{extra}}}", self.sandbox.text());
        let _held = EXEC_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let result = run_cli(&["tier-review".to_string(), "--json".to_string(), input], &self.runtime());
        let value = parse(&result.stdout).expect("the command prints JSON");
        (result, value)
    }

    fn ledger(&self) -> Vec<Value> {
        let text = std::fs::read_to_string(self.sandbox.path.join("state/agent-kit/model-gateway/ledger.jsonl")).unwrap_or_default();
        text.lines().filter_map(|line| parse(line).ok()).collect()
    }
}

/// A model as the tier names it: the OpenCode provider cut off (`litellm-free/free/x` is `free/x`).
fn unprovided(model: &str) -> String {
    model.split_once('/').map_or(model, |(_, step)| step).to_string()
}

/// The step models the reviewers of a result were launched with, in the order the result lists them.
fn reviewed_with(value: &Value) -> Vec<String> {
    list(value, "reviewers").iter().map(|reviewer| unprovided(text(reviewer, "model"))).collect()
}

fn field<'a>(value: &'a Value, key: &str) -> &'a Value {
    value.as_object().and_then(|object| object.get(key)).unwrap_or_else(|| panic!("no {key} in {value:?}"))
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    field(value, key).as_str().unwrap_or_else(|| panic!("{key} is not text"))
}

fn list<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    match field(value, key) {
        Value::Arr(items) => items,
        other => panic!("{key} is {other:?}"),
    }
}

fn families(value: &Value) -> Vec<&str> {
    list(value, "families").iter().filter_map(Value::as_str).collect()
}

#[test]
fn one_command_resolves_three_families_without_the_writers_and_writes_the_synthesis_and_the_ledger_holds_a_line_per_reviewer() {
    let machine = Machine::new(&setup());
    let (result, value) = machine.tier_review("");
    assert_eq!((result.exit_code, text(&value, "status")), (0, "reviewed"), "{}", result.stdout);
    // Free first, in ladder order: Nemotron, Gemma, GLM-4.7 Flash; never the writer's own family.
    assert_eq!(families(&value), ["nvidia", "google", "zhipu"]);
    assert_eq!(reviewed_with(&value), ["free/nemotron-3-ultra-550b-a55b", "free/gemma-4-31b-it", "free/glm-4.7-flash"]);
    let mut asked = machine.asked();
    asked.sort();
    assert_eq!(asked, ["free/gemma-4-31b-it", "free/glm-4.7-flash", "free/nemotron-3-ultra-550b-a55b"]);
    // The ledger holds a line for each reviewer, under OpenCode and with the model it was launched with.
    let lines: Vec<Value> = machine.ledger().into_iter().filter(|line| line.as_object().and_then(|line| line.get("run_id")).is_some()).collect();
    assert_eq!(lines.len(), 3);
    for line in &lines {
        assert_eq!(text(line, "client"), "opencode");
        assert!(text(line, "model").starts_with("litellm-free/free/"), "{line:?}");
    }
    let synthesis = std::fs::read_to_string(text(&value, "synthesis_path")).expect("the synthesis");
    assert!(synthesis.contains("| c1-free-nemotron-3-ultra-550b-a55b | nvidia |") && synthesis.contains("finding from nemotron-3-ultra-550b-a55b"), "{synthesis}");
    // The three reviewers raised the one finding, and the synthesis says who from which family.
    assert!(synthesis.contains("Raised by c1-free-nemotron-3-ultra-550b-a55b (nvidia), c2-free-gemma-4-31b-it (google), c3-free-glm-4.7-flash (zhipu).") && synthesis.contains("## For the coordinator"), "{synthesis}");
}

#[test]
fn a_review_whose_reviewers_span_fewer_than_three_families_fails_and_says_so() {
    // A private repository allows three families and nothing is left to retry through, so a rate-limited reviewer
    // leaves two. A public one is not held to its entry, so only a private one can be short of families.
    let machine = Machine::new(&Setup { families: &["alibaba", "minimax", "xiaomi"], public: false, ..setup() });
    machine.put("limited", "qwen3.8-flash\n");
    let (result, value) = machine.tier_review("");
    assert_eq!((result.exit_code, text(&value, "status")), (3, "failed"), "{}", result.stdout);
    assert_eq!(families(&value), ["minimax", "xiaomi"]);
    assert!(text(&value, "message").contains("only 2 of 3 families reviewed"), "{value:?}");
    assert!(std::path::Path::new(text(&value, "synthesis_path")).exists());
}

#[test]
fn a_private_repository_never_sees_a_free_step_and_the_ladder_skips_the_vibe_plan_steps_for_go() {
    let machine = Machine::new(&Setup { public: false, ..setup() });
    let (result, value) = machine.tier_review("");
    assert_eq!((result.exit_code, text(&value, "status")), (0, "reviewed"), "{}", result.stdout);
    assert_eq!(families(&value), ["alibaba", "minimax", "xiaomi"]);
    assert_eq!(reviewed_with(&value), ["qwen3.8-flash", "minimax-m3.1-flash", "mimo-v2.6-flash"]);
    // A Vibe plan account is spent only by the Vibe CLI, so no Vibe step is a reviewer.
    let dropped: Vec<(&str, &str)> = list(&value, "dropped").iter().map(|dropped| (text(dropped, "client"), text(dropped, "reason"))).collect();
    assert!(dropped.contains(&("vibe-tier-zai-glm-5-3-flash", "vibe-plan-account")), "{dropped:?}");
}

#[test]
fn a_step_the_ledger_holds_as_rate_limited_is_left_for_the_next_family() {
    let machine = Machine::new(&setup());
    let limited = "{\"at\":\"2026-11-03T11:00:00.000Z\",\"client\":\"opencode\",\"cost_class\":\"subsidised\",\"cost_usd\":0,\"model\":\"free/nemotron-3-ultra-550b-a55b\",\"outcome\":\"failed\",\"reason\":\"rate-limited\",\"run_id\":\"earlier\",\"workflow\":\"w\"}\n";
    machine.put("state/agent-kit/model-gateway/ledger.jsonl", limited);
    let (_, value) = machine.tier_review("");
    assert_eq!(families(&value), ["google", "zhipu", "openai"]);
}

#[test]
fn a_run_that_cannot_have_three_families_is_refused_with_what_was_passed_over() {
    let machine = Machine::new(&Setup { families: &["alibaba", "minimax"], public: false, ..setup() });
    let (result, value) = machine.tier_review("");
    assert_eq!((result.exit_code, text(&value, "status")), (0, "refused"), "{}", result.stdout);
    let message = text(&value, "message");
    assert!(message.starts_with("tier-review resolved 2 of 3 families that are neither anthropic nor barred; passed over: "), "{message}");
    // A free step is barred because the repository is not public, and a paid one because its family is not allowed.
    assert!(message.contains("free-glm-4.7-flash (data-scope)") && message.contains("opencode-go-tier-mimo-v2.6-flash (family-not-allowed)"), "{message}");
}

#[test]
fn a_tier_whose_route_is_not_in_the_opencode_config_is_refused_before_anything_is_frozen() {
    let machine = Machine::new(&setup());
    machine.put("home/.config/opencode/opencode.json", "{\"provider\":{}}");
    let (_, value) = machine.tier_review("");
    assert_eq!(text(&value, "status"), "refused");
    assert!(text(&value, "message").contains("has no litellm-free provider"), "{value:?}");
}

#[test]
fn the_roster_is_the_tiers_to_pick_and_a_nedap_repository_is_refused() {
    let machine = Machine::new(&setup());
    let (result, value) = machine.tier_review(",\"roster\":\"free\"");
    assert_eq!((result.exit_code, text(&value, "code")), (1, "invalid-input"));
    let (_, value) = machine.tier_review(",\"stage\":\"tickets\"");
    assert_eq!(text(&value, "code"), "invalid-input");
    // GitHub says it is public, and it is still refused: a nedap repository sends nothing, whatever its visibility.
    let work = Machine::new(&Setup { remote: "git@github.com:nedap/example.git", ..setup() });
    let (_, value) = work.tier_review("");
    assert_eq!(text(&value, "status"), "refused");
    assert_eq!(text(&value, "reason"), "nedap", "{value:?}");
    assert!(text(&value, "message").contains("nothing is sent to any critic"), "{value:?}");
}

#[test]
fn a_public_repository_is_reviewed_without_an_allowlist_entry() {
    let machine = Machine::new(&setup());
    std::fs::remove_file(machine.sandbox.path.join("home/.config/agent-kit/critique-allowlist.json")).expect("no allowlist");
    let (result, value) = machine.tier_review("");
    assert_eq!((result.exit_code, text(&value, "status")), (0, "reviewed"), "{}", result.stdout);
}

#[test]
fn a_repository_whose_visibility_cannot_be_read_is_private_and_needs_its_entry() {
    let machine = Machine::new(&setup());
    machine.put("bin/gh", "#!/bin/sh\necho 'gh: Not Found (HTTP 404)' >&2\nexit 1\n");
    // With its entry it is held to it like a private repository: no free step reviews it.
    let (result, value) = machine.tier_review("");
    assert_eq!((result.exit_code, text(&value, "status")), (0, "reviewed"), "{}", result.stdout);
    assert!(reviewed_with(&value).iter().all(|model| !model.starts_with("free/")), "{:?}", reviewed_with(&value));
    // Without one it is refused.
    std::fs::remove_file(machine.sandbox.path.join("home/.config/agent-kit/critique-allowlist.json")).expect("no allowlist");
    let (_, value) = machine.tier_review("");
    assert_eq!((text(&value, "status"), text(&value, "reason")), ("refused", "not-opted-in"), "{value:?}");
}

#[test]
fn a_stage_that_routes_no_critics_gives_the_reviewers_no_roles() {
    let machine = Machine::new(&setup());
    machine.put("home/.config/agent-kit/critique-routing.json", "{\"stages\":{\"spec\":{\"base\":[],\"deep\":[]}}}\n");
    let (_, value) = machine.tier_review("");
    assert_eq!(text(&value, "status"), "refused");
    assert!(text(&value, "message").contains("routing names no critics"), "{value:?}");
}

#[test]
fn a_rate_limited_reviewer_is_retried_through_another_family_and_its_step_is_cooled_for_the_next_run() {
    let machine = Machine::new(&setup());
    machine.put("limited", "gemma-4-31b-it\n");
    let (result, value) = machine.tier_review("");
    assert_eq!((result.exit_code, text(&value, "status")), (0, "reviewed"), "{}", result.stdout);
    assert_eq!(families(&value), ["nvidia", "zhipu", "openai"]);
    let limited = list(&value, "reviewers").iter().find(|reviewer| text(reviewer, "critic_id") == "c2-free-gemma-4-31b-it").expect("gemma's reviewer");
    assert_eq!(text(limited, "failure"), "rate-limited");
    let line = machine.ledger().into_iter().find(|line| line.as_object().and_then(|line| line.get("reason")).and_then(Value::as_str) == Some("rate-limited")).expect("the refusal is in the ledger");
    assert_eq!((text(&line, "client"), text(&line, "model")), ("opencode", "litellm-free/free/gemma-4-31b-it"));
    // The next run does not ask gemma at all: its refusal stands, and the roster says so.
    let asked_before = machine.asked().len();
    let (_, again) = machine.tier_review("");
    assert_eq!(text(&again, "status"), "reviewed");
    assert!(!machine.asked()[asked_before..].contains(&"free/gemma-4-31b-it".to_string()));
    let dropped: Vec<(&str, &str)> = list(&again, "dropped").iter().map(|dropped| (text(dropped, "client"), text(dropped, "reason"))).collect();
    assert_eq!(dropped, [("free-gemma-4-31b-it", "unavailable"), ("vibe-tier-deepseek-v4-1-flash-1017", "vibe-plan-account"), ("vibe-tier-zai-glm-5-3-flash", "vibe-plan-account")]);
}

#[test]
fn a_reviewer_that_cannot_be_confined_is_no_review() {
    use crate::clients::{review_with, CriticLaunch};
    use crate::critic_tools::CriticToolset;
    use crate::roster::RosterCritic;
    use crate::routing::{CriticClient, OpenCodeCriticClient};
    let machine = Machine::new(&setup());
    // A machine whose sbx does not work: the sandbox's `sbx` fails, whatever the host has.
    {
        use std::os::unix::fs::PermissionsExt;
        let sbx = machine.sandbox.path.join("bin/sbx");
        std::fs::write(&sbx, "#!/bin/sh\nexit 1\n").expect("a failing sbx");
        std::fs::set_permissions(&sbx, std::fs::Permissions::from_mode(0o755)).expect("chmod sbx");
    }
    let config = OpenCodeCriticClient { binary: "opencode".into(), model: "litellm-free/free/gemma-4-31b-it".into(), family: "google".into(), data_scope: "public".into(), free: true };
    let critic = RosterCritic { client: "c".into(), role: "spec-redteam".into(), lenses: Vec::new(), max_price_usd: 1.0, time_limit_s: 30.0, critic_id: "c1".into(), client_config: CriticClient::OpenCode(config), fallbacks: Vec::new() };
    machine.put("critic/prompt.md", "review");
    let root = machine.sandbox.text();
    let launch = CriticLaunch { critic: &critic, packet_dir: format!("{root}/critic/packet"), prompt_path: format!("{root}/critic/prompt.md"), critic_dir: format!("{root}/critic"), schema_path: String::new(), toolset: CriticToolset::OpenCode };
    let _held = EXEC_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    // Sandboxes are the default: with no host backend named, the launch asks sbx, which does not answer, and nothing starts.
    let mut runtime = machine.runtime();
    runtime.gateway.env.remove("AGENT_KIT_SANDBOX");
    let report = review_with(&runtime, &launch).expect("a report");
    match report.outcome {
        crate::clients::CriticOutcome::Failed { failure, .. } => assert_eq!(failure, "unconfined"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_finding_names_each_reviewers_family_and_says_its_suggestion_and_pre_verdict_when_it_has_them() {
    use crate::tier_review_command::finding_lines;
    let critics = vec![json::object(vec![("critic_id", Value::str("c1")), ("family", Value::str("nvidia"))])];
    let with = json::object(vec![
        ("id", Value::str("f1")),
        ("severity", Value::str("major")),
        ("location", Value::str("spec.md")),
        ("claim", Value::str("the claim")),
        ("raised_by", Value::Arr(vec![Value::str("c1"), Value::str("gone")])),
        ("suggestion", Value::str("fix it")),
        ("pre_verdict", json::object(vec![("verdict", Value::str("kept")), ("reason_code", Value::str("rc")), ("reason", Value::str("because"))])),
    ]);
    let lines = finding_lines(with.as_object().expect("finding"), &critics);
    assert!(lines.contains(&"Raised by c1 (nvidia), gone (?).".to_string()), "{lines:?}");
    assert!(lines.contains(&"Pre-verdict: kept (rc): because".to_string()), "{lines:?}");
    assert!(lines.contains(&"Suggestion: fix it".to_string()), "{lines:?}");
    // Without raised_by, suggestion or pre_verdict the finding still reads, with no reviewers named.
    let bare = json::object(vec![("id", Value::str("f2")), ("claim", Value::str("bare"))]);
    let lines = finding_lines(bare.as_object().expect("finding"), &critics);
    assert!(lines.contains(&"Raised by .".to_string()), "{lines:?}");
    assert!(!lines.iter().any(|line| line.starts_with("Suggestion:") || line.starts_with("Pre-verdict:")), "{lines:?}");
}

#[test]
fn a_family_that_reviewed_twice_is_named_once_and_a_failed_reviewer_is_not_a_family_that_reviewed() {
    use crate::tier_review_command::families_that_reviewed;
    let critic = |family: &str, status: &str| json::object(vec![("family", Value::str(family)), ("status", Value::str(status))]);
    let critics = vec![critic("nvidia", "ok"), critic("zhipu", "failed"), critic("nvidia", "ok"), critic("openai", "ok")];
    assert_eq!(families_that_reviewed(&critics), ["nvidia", "openai"]);
}

#[test]
fn a_ledger_refusal_of_another_client_does_not_cool_a_step_for_the_tier() {
    let machine = Machine::new(&setup());
    let other = "{\"at\":\"2026-11-03T11:00:00.000Z\",\"client\":\"claude\",\"cost_class\":\"subsidised\",\"cost_usd\":0,\"model\":\"free/gemma-4-31b-it\",\"outcome\":\"failed\",\"reason\":\"rate-limited\",\"run_id\":\"earlier\",\"workflow\":\"w\"}\n";
    machine.put("state/agent-kit/model-gateway/ledger.jsonl", other);
    let (result, value) = machine.tier_review("");
    assert_eq!((result.exit_code, text(&value, "status")), (0, "reviewed"), "{}", result.stdout);
    assert!(machine.asked().contains(&"free/gemma-4-31b-it".to_string()), "gemma was asked although another client refused it");
}

#[test]
fn an_orchestrator_family_the_caller_names_is_kept_and_the_review_still_runs() {
    let machine = Machine::new(&setup());
    let (result, value) = machine.tier_review(",\"orchestrator_family\":\"anthropic\"");
    assert_eq!((result.exit_code, text(&value, "status")), (0, "reviewed"), "{}", result.stdout);
}

#[test]
fn a_ledger_that_cannot_be_read_stops_the_review_before_any_run_is_frozen() {
    let machine = Machine::new(&setup());
    // A directory where the ledger file should be: the ledger cannot be read, so the cooled steps cannot be known.
    std::fs::create_dir_all(machine.sandbox.path.join("state/agent-kit/model-gateway/ledger.jsonl")).expect("the directory");
    let (result, value) = machine.tier_review("");
    assert_ne!(result.exit_code, 0, "{}", result.stdout);
    assert_eq!(text(&value, "code"), "unexpected", "{value:?}");
}

#[test]
fn a_string_field_given_as_a_number_is_an_invalid_input_whichever_field_it_is() {
    let machine = Machine::new(&setup());
    for field in ["head", "base", "decision_summary", "feature", "flow", "spec", "plan", "ticket"] {
        let (result, value) = machine.tier_review(&format!(",\"{field}\":5"));
        assert_eq!((result.exit_code, text(&value, "code")), (1, "invalid-input"), "{field}: {}", result.stdout);
    }
}

const MIXED_ALLOWLIST: &str = r#"{"version":1,"repositories":{
  "github.com/jorisjonkers-dev/example":{"code":false,"families":["google","tencent","nvidia","zhipuu"],"history":false,"updated_at":"2026-11-01T00:00:00.000Z"},
  "github.com/jorisjonkers-dev/other":{"families":["opencode","alibaba","baidu"],"updated_at":"2026-11-01T00:00:00.000Z"},
  "github.com/jorisjonkers-dev/third":{"families":["liquid","openrouter","inclusionai"],"updated_at":"2026-11-01T00:00:00.000Z"}}}"#;

fn prepare(machine: &Machine, extra: &str) -> Value {
    let input = format!("{{\"repo\":\"{}/repos/k1\",\"stage\":\"spec\",\"spec\":\"docs/spec.md\",\"orchestrator_family\":\"anthropic\"{extra}}}", machine.sandbox.text());
    let _held = EXEC_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let result = run_cli(&["prepare".to_string(), "--json".to_string(), input], &machine.runtime());
    parse(&result.stdout).expect("the command prints JSON")
}

fn unrouted(value: &Value) -> Vec<&str> {
    list(value, "unrouted_families").iter().filter_map(Value::as_str).collect()
}

#[test]
fn an_allowlist_mixing_known_and_gateway_only_families_prepares_and_lists_the_names_it_cannot_route() {
    let machine = Machine::new(&Setup { public: false, ..setup() });
    machine.put("home/.config/agent-kit/critique-allowlist.json", MIXED_ALLOWLIST);
    let value = prepare(&machine, "");
    assert_eq!(text(&value, "status"), "ready", "{value:?}");
    // The prepared repository's own gateway-only and misspelt names are listed, in file order; the others' are not.
    assert_eq!(unrouted(&value), ["tencent", "zhipuu"]);
    // They allowed no critic: every critic is of a family the entry names that a client serves.
    let manifest = parse(&std::fs::read_to_string(text(&value, "manifest_path")).expect("manifest")).expect("json");
    assert_eq!(list(&manifest, "allowed_families").iter().filter_map(Value::as_str).collect::<Vec<_>>(), ["google", "nvidia"]);
    // A repository whose entry holds only gateway-only names is held to nothing: no critic, but no failure either.
    let other = Machine::new(&Setup { public: false, remote: "git@github.com:JorisJonkers-dev/third.git", ..setup() });
    other.put("home/.config/agent-kit/critique-allowlist.json", MIXED_ALLOWLIST);
    let value = prepare(&other, "");
    assert_eq!((text(&value, "status"), unrouted(&value), list(&value, "critics").len()), ("ready", vec!["liquid", "openrouter", "inclusionai"], 0), "{value:?}");
}

#[test]
fn a_public_repository_lists_its_unrouted_names_and_ignores_an_allowlist_that_does_not_read() {
    let machine = Machine::new(&setup());
    machine.put("home/.config/agent-kit/critique-allowlist.json", MIXED_ALLOWLIST);
    let value = prepare(&machine, "");
    assert_eq!((text(&value, "status"), unrouted(&value)), ("ready", vec!["tencent", "zhipuu"]), "{value:?}");
    machine.put("home/.config/agent-kit/critique-allowlist.json", "{");
    assert_eq!(text(&prepare(&machine, ""), "status"), "ready");
}

#[test]
fn a_malformed_allowlist_is_still_refused_for_a_private_repository() {
    let machine = Machine::new(&Setup { public: false, ..setup() });
    for body in ["{", "{\"version\":1,\"repositories\":{\"github.com/jorisjonkers-dev/other\":{\"families\":\"tencent\",\"updated_at\":\"x\"}}}", "{\"version\":1,\"repositories\":{\"github.com/jorisjonkers-dev/other\":{\"families\":[1],\"updated_at\":\"x\"}}}", "{\"version\":1,\"repositories\":{\"github.com/jorisjonkers-dev/other\":{\"families\":[\"\"],\"updated_at\":\"x\"}}}"] {
        machine.put("home/.config/agent-kit/critique-allowlist.json", body);
        let input = format!("{{\"repo\":\"{}/repos/k1\",\"stage\":\"spec\",\"spec\":\"docs/spec.md\",\"orchestrator_family\":\"anthropic\"}}", machine.sandbox.text());
        let result = run_cli(&["prepare".to_string(), "--json".to_string(), input], &machine.runtime());
        assert!(result.stdout.contains("invalid-allowlist"), "{body}: {}", result.stdout);
    }
}
