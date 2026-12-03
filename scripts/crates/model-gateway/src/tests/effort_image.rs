//! Tests for the check that a sandbox image's client takes the effort option: how its help and version are read, what
//! the throwaway sandbox is made with and how it is removed, what is saved, and when a check is made again. Every
//! program is a fake: nothing here starts sbx.

use super::machine::{now_ms, FakeProcess, Machine, DEFAULTS};
use crate::effort_image::{
    compare_versions, deny_confirmed, digest_of, ensure_checked, evaluate, listed_words, listing, looks_like_help, min_version, option_entry, parse_version, read_check, record_path, require_launch_digest, run_check,
    saved_refusal, sweep_orphans, Check, CHECKER, DENIES, FORMAT, PROBES, PROTOCOLS,
};
use crate::ports::{Process, ProcessResult};
use std::cmp::Ordering;
use std::sync::{Arc, Mutex};

pub(super) const DIGEST: &str = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const OTHER: &str = "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const REFERENCE: &str = "docker.io/sbx/claude-image@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

/// The help of claude 2.1.332 where it names the effort option, as `claude --help` prints it.
pub(super) const CLAUDE_HELP: &str = "Usage: claude [options] [command] [prompt]\n\nOptions:\n  --disallowedTools <tools...>          Deny list of tools. Use --effort sparingly\n  --effort <level>                      Effort level for the current session\n                                        (low, medium, high, xhigh, max)\n  --environment <environment_id>        Create a new cloud session\n  -h, --help                            Display help for command\n";

/// What a fake sbx and its registry answer, and what was asked of them.
#[derive(Clone)]
pub(super) struct FakeSbx {
    pub calls: Arc<Mutex<Vec<Vec<String>>>>,
    pub version: Arc<Mutex<String>>,
    pub help: Arc<Mutex<String>>,
    pub digest: Arc<Mutex<String>>,
    /// How `sbx policy check network --json` answers: `deny` (the real answer of a sandbox created with the denies, exit
    /// 1), or one of the wrong answers `probe_answer` knows.
    pub check_mode: Arc<Mutex<String>>,
    pub secrets: Arc<Mutex<String>>,
    /// The sbx subcommands that fail, by their first word (`create`, `exec`, `rm`, `deny`).
    pub failing: Arc<Mutex<Vec<String>>>,
    pub timing_out: Arc<Mutex<Vec<String>>>,
    /// The sbx subcommands that cannot be started at all.
    pub unrunnable: Arc<Mutex<Vec<String>>>,
    /// The client launches the run made (the fake's stand-in for the sandbox), unwrapped, and what the client prints.
    pub launched: Arc<Mutex<Vec<crate::ports::ProcessCommand>>>,
    pub printed: Arc<Mutex<String>>,
}

/// What a real sbx 0.54.1 printed for a target of a sandbox created with the denies, member for member (measured on
/// one sandbox: every probe exited 1 with `allowed` false and an explicit deny by `sandbox:<name>`); `mode` bends one
/// part of it. `words` are the arguments of `sbx policy check network --sandbox N --json --protocol P TARGET`.
fn probe_answer(mode: &str, words: &[String]) -> Result<ProcessResult, String> {
    let (name, protocol, asked) = (&words[4], &words[7], &words[8]);
    let target = PROBES.iter().find(|(probe, _)| probe == asked).map_or("?", |(_, answered)| *answered);
    let (mut allowed, mut context, mut kind, mut action, mut shown) = ("false".to_string(), format!("\"sandbox:{name}\""), "\"explicit\"".to_string(), format!("\"net:connect:{protocol}\""), format!("\"{target}\""));
    let (mut exit, mut timed_out, mut suffix, mut drop_kind) = (1, false, String::new(), false);
    match mode {
        "deny" => {}
        "exit0" => exit = 0,
        "timeout" => timed_out = true,
        "allowed" => allowed = "true".to_string(),
        "global" => context = "\"global\"".to_string(),
        "other" => context = "\"sandbox:another\"".to_string(),
        "implicit" => kind = "\"implicit\"".to_string(),
        "missing" => drop_kind = true,
        "wrongtype" => allowed = "\"false\"".to_string(),
        "udp-for-tcp" => action = "\"net:connect:tcp\"".replace("tcp", if protocol == "tcp" { "udp" } else { "tcp" }),
        "target" => shown = "\"other.example:443\"".to_string(),
        "extra" => suffix = "\nsandbox note".to_string(),
        "cut" => suffix = " ".repeat(70_000),
        other => panic!("no such mode {other}"),
    }
    let kind_member = if drop_kind { String::new() } else { format!("\"deny_kind\":{kind},") };
    let body = format!(r#"{{"action":{action},"allowed":{allowed},"context":{context},{kind_member}"governance":{{"active":false}},"origin":"local","reason":"Denied by local rule","resource_type":"net:domain","resource_value":{shown},"rule":"local:00000000-0000-0000-0000-000000000000","target":{shown},"type":"network"}}{suffix}"#);
    Ok(ProcessResult { stdout: body, stderr: String::new(), exit_code: exit, timed_out })
}

pub(super) fn answered(stdout: &str, exit_code: i32, timed_out: bool) -> Result<ProcessResult, String> {
    Ok(ProcessResult { stdout: stdout.to_string(), stderr: String::new(), exit_code, timed_out })
}

impl FakeSbx {
    pub fn new() -> FakeSbx {
        let cell = |text: &str| Arc::new(Mutex::new(text.to_string()));
        FakeSbx {
            calls: Arc::default(),
            version: cell("2.1.332 (Claude Code)\n"),
            help: cell(CLAUDE_HELP),
            digest: cell(DIGEST),
            check_mode: cell("deny"),
            secrets: cell(r#"{"secrets":[]}"#),
            failing: Arc::default(),
            timing_out: Arc::default(),
            unrunnable: Arc::default(),
            launched: Arc::default(),
            printed: cell(r#"{"type":"result","result":"done\nSUMMARY: fine","usage":{"input_tokens":10,"output_tokens":5}}"#),
        }
    }

    pub fn calls_of(&self, word: &str) -> Vec<Vec<String>> {
        self.calls.lock().expect("the calls").iter().filter(|call| call.first().is_some_and(|first| first == word)).cloned().collect()
    }

    fn tags(&self) -> String {
        let digest = self.digest.lock().expect("the digest").clone();
        format!(r#"{{"results":[{{"name":"20261101-{}","digest":"{digest}","last_updated":"2026-11-01T00:00:00Z"}}]}}"#, "c".repeat(40))
    }
}

impl Process for FakeSbx {
    fn resolve(&self, binary: &str) -> Option<String> {
        Some(format!("/bin/{binary}"))
    }

    fn exec(&self, command: &str, args: &[&str], _timeout_ms: Option<u64>) -> Result<ProcessResult, String> {
        if command == "curl" {
            self.calls.lock().expect("the calls").push(vec!["curl".to_string()]);
            return answered(&self.tags(), 0, false);
        }
        let words: Vec<String> = args.iter().map(|word| (*word).to_string()).collect();
        self.calls.lock().expect("the calls").push(words.clone());
        let first = words.first().map_or("", String::as_str);
        let key = match (first, words.get(1).map(String::as_str)) {
            ("policy", Some(second)) => second,
            (first, _) => first,
        };
        if self.unrunnable.lock().expect("the list").iter().any(|name| name == key) {
            return Err("no such program".to_string());
        }
        if self.timing_out.lock().expect("the list").iter().any(|name| name == key) {
            return answered("", 124, true);
        }
        if self.failing.lock().expect("the list").iter().any(|name| name == key) {
            return answered("", 1, false);
        }
        match (first, words.get(1).map(String::as_str)) {
            ("secret", _) => answered(&self.secrets.lock().expect("the secrets"), 0, false),
            ("policy", Some("check")) => probe_answer(&self.check_mode.lock().expect("the mode"), &words),
            ("exec", _) if words.last().is_some_and(|word| word == "--version") => answered(&self.version.lock().expect("the version"), 0, false),
            ("exec", _) => answered(&self.help.lock().expect("the help"), 0, false),
            _ => answered("", 0, false),
        }
    }

    fn run(&self, command: &crate::ports::ProcessCommand) -> Result<ProcessResult, String> {
        let (unwrapped, _) = super::confined::unwrapped(command);
        self.calls.lock().expect("the calls").push(vec!["<launch>".to_string()]);
        self.launched.lock().expect("the launches").push(unwrapped);
        answered(&self.printed.lock().expect("the output"), 0, false)
    }
}

/// A machine whose programs are the fake sbx.
pub(super) fn machine(sbx: &FakeSbx) -> Machine {
    machine_for(sbx, DEFAULTS)
}

/// A machine with the shipped test defaults replaced by `defaults`, whose programs are the fake sbx.
pub(super) fn machine_for(sbx: &FakeSbx, defaults: &str) -> Machine {
    let mut machine = Machine::with_process(defaults, now_ms(), FakeProcess::default(), Box::new(sbx.clone()));
    let tmp = format!("{}/tmp", machine.sandbox.text());
    std::fs::create_dir_all(&tmp).expect("tmp");
    machine.runtime.env.insert("TMPDIR".to_string(), tmp);
    machine
}

fn words(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_string()).collect()
}

#[test]
fn a_version_is_the_first_dotted_number_of_the_first_line_and_unreadable_when_there_is_none() {
    assert_eq!(parse_version("2.1.332 (Claude Code)\n").as_deref(), Some("2.1.332"));
    assert_eq!(parse_version("\n\nvibe 3.1.4\nmore 9.9.9").as_deref(), Some("3.1.4"));
    assert_eq!(parse_version("tool v1.6.0.").as_deref(), Some("1.6.0"));
    for none in ["", "   \n", "no number here", "build 7", "version 3"] {
        assert_eq!(parse_version(none), None, "{none:?}");
    }
}

#[test]
fn versions_compare_number_by_number_and_the_minimums_are_the_ones_the_docs_name() {
    assert_eq!(compare_versions("2.1.332", "2.1.284"), Ordering::Greater);
    assert_eq!(compare_versions("2.1.9", "2.1.10"), Ordering::Less);
    assert_eq!(compare_versions("2.1", "2.1.0"), Ordering::Less);
    assert_eq!(compare_versions("2.1.284", "2.1.284"), Ordering::Equal);
    assert_eq!(min_version("claude", "claude-opus-5-5"), Some("2.1.280"));
    assert_eq!(min_version("claude", "claude-sonnet-5-5"), Some("2.1.284"));
    assert_eq!(min_version("claude", "claude-haiku-5-5"), Some("2.1.293"));
    assert_eq!(min_version("claude", "claude-opus-5"), None);
    assert_eq!(min_version("vibe", "claude-opus-5-5"), None);
}

#[test]
fn the_option_is_found_by_its_own_entry_and_not_by_the_text_appearing_anywhere_in_the_help() {
    let entry = option_entry(CLAUDE_HELP, "--effort").expect("claude's entry");
    assert_eq!(entry, "--effort <level> Effort level for the current session (low, medium, high, xhigh, max)");
    // The mention in another entry's description is not an entry; nor is a longer flag with the same start.
    let mentioned = "Options:\n  --disallowedTools <tools...>   Use --effort sparingly\n  --effort-budget <n>   A budget\n";
    assert_eq!(option_entry(mentioned, "--effort"), None);
    // A short alias beside the long flag, an `=` form, and the entry's end at the next flag or a blank line.
    let aliased = "  -e, --effort=<level>   Set it\n      more words\n\n  --other  x\n";
    assert_eq!(option_entry(aliased, "--effort").as_deref(), Some("-e, --effort=<level> Set it more words"));
    assert_eq!(option_entry("no flags at all", "--effort"), None);
    assert_eq!(option_entry("--thinking [level]  x", "--thinking").as_deref(), Some("--thinking [level] x"));
}

#[test]
fn the_words_an_entry_lists_are_read_from_its_own_text_and_nothing_else() {
    assert_eq!(listed_words("--effort <level> Effort level (low, medium, high, xhigh, max)"), words(&["low", "medium", "high", "xhigh", "max"]));
    assert_eq!(listed_words("--thinking <level> Set thinking level: off, minimal, low."), words(&["off", "minimal", "low"]));
    assert_eq!(listed_words("--mode <m> The mode [possible values: a, b-c]"), words(&["a", "b-c"]));
    assert_eq!(listed_words("--mode <m> choices: a|b)"), words(&["a", "b"]));
    assert_eq!(listed_words("--mode <m> pick [x, y]"), words(&["x", "y"]));
    // One word, prose in the list, or no list at all: no words are listed, and the option alone is what was found.
    for none in ["--effort <level> Effort level", "--mode <m> possible values: only", "--effort <level> (just one)", "--thinking <l> (off, or a level the model lists)", "--x y: only"] {
        assert!(listed_words(none).is_empty(), "{none}");
    }
}

fn check(found: bool, version: &str, listed: &[&str]) -> Check {
    Check { client: "claude".into(), digest: DIGEST.into(), version: version.into(), option: "--effort".into(), found, words: words(listed), checked_at: 1 }
}

#[test]
fn a_check_lets_an_effort_through_only_with_the_option_the_minimum_version_and_a_listed_word() {
    let good = check(true, "2.1.332", &["low", "medium"]);
    assert_eq!(evaluate(&good, "claude", "claude-sonnet-5-5", Some("low")), Ok(()));
    assert_eq!(evaluate(&good, "claude", "claude-sonnet-5-5", None), Ok(()));
    let missing = evaluate(&check(false, "2.1.332", &[]), "claude", "claude-sonnet-5-5", Some("low")).expect_err("no entry");
    assert!(missing.contains("has no entry for --effort in its --help") && missing.contains(DIGEST), "{missing}");
    let old = evaluate(&check(true, "2.1.283", &[]), "claude", "claude-sonnet-5-5", Some("low")).expect_err("too old");
    assert!(old.contains("older than 2.1.284") && old.contains("claude-sonnet-5-5"), "{old}");
    assert_eq!(evaluate(&check(true, "2.1.283", &[]), "claude", "claude-opus-5-5", Some("low")), Ok(()), "the minimum is per model");
    let other = evaluate(&good, "claude", "claude-sonnet-5-5", Some("xhigh")).expect_err("not listed");
    assert!(other.contains("lists low, medium for --effort, not xhigh"), "{other}");
    assert_eq!(evaluate(&check(true, "9.9", &[]), "claude", "claude-sonnet-5-5", Some("anything")), Ok(()), "an entry that lists no words asks nothing of the word");
}

#[test]
fn a_saved_check_is_one_file_per_client_and_digest_and_a_damaged_or_old_record_is_not_a_check() {
    let machine = Machine::new(DEFAULTS);
    let env = &machine.runtime.env;
    let path = record_path(env, "claude", DIGEST).expect("a path");
    assert!(path.ends_with(&format!("/effort-images/claude-{}.json", DIGEST.strip_prefix("sha256:").expect("a prefix"))), "{path}");
    assert_ne!(path, record_path(env, "claude", OTHER).expect("a path"));
    let good = r#"{"checked_at":5,"checker":2,"client":"claude","digest":"DIGEST","format":1,"found":true,"option":"--effort","version":"2.1.332","words":["low"]}"#.replace("DIGEST", DIGEST);
    machine.write_at(&path, &good);
    let read = read_check(machine.runtime.files.as_ref(), env, "claude", DIGEST).expect("a check");
    assert_eq!((read.version.as_str(), read.found, read.words.clone(), read.checked_at), ("2.1.332", true, words(&["low"]), 5));
    let damaged = [
        "{".to_string(),
        good.replace(r#""format":1"#, r#""format":2"#),
        // A record an older (or newer) check made is checked again, whatever it says: a failed result of a parsing bug never sticks.
        good.replace(r#""checker":2"#, r#""checker":1"#),
        good.replace(r#""checker":2"#, r#""checker":3"#),
        good.replace(r#""checker":2,"#, ""),
        good.replace(r#""format":1,"#, ""),
        good.replace(r#""found":true"#, r#""found":"yes""#),
        good.replace(r#""checked_at":5"#, r#""checked_at":"now""#),
        good.replace(r#""words":["low"]"#, r#""words":[3]"#),
        good.replace(r#""words":["low"]"#, r#""words":"low""#),
        good.replace(r#""version":"2.1.332","#, ""),
        good.replace(r#""client":"claude""#, r#""client":"vibe""#),
        good.replace(DIGEST, OTHER),
    ];
    for text in damaged {
        machine.write_at(&path, &text);
        assert_eq!(read_check(machine.runtime.files.as_ref(), env, "claude", DIGEST), None, "{text}");
    }
    assert_eq!(read_check(machine.runtime.files.as_ref(), env, "claude", OTHER), None, "no such file");
    assert_eq!((FORMAT, CHECKER), (1.0, 2.0));
    assert_eq!(digest_of(REFERENCE), Some(DIGEST));
    assert_eq!(digest_of("docker.io/sbx/claude-image:latest"), None);
    assert_eq!(digest_of("docker.io/sbx/claude-image@md5:1"), None);
}

fn commands(sbx: &FakeSbx) -> Vec<String> {
    sbx.calls.lock().expect("the calls").iter().map(|call| call.join(" ")).collect()
}

fn check_with(sbx: &FakeSbx, machine: &Machine) -> Result<Check, String> {
    run_check(sbx, machine.runtime.files.as_ref(), &machine.runtime.env, 77, "claude", REFERENCE)
}

#[test]
fn a_check_runs_only_version_and_help_in_a_sandbox_created_with_no_network_whose_closed_network_is_confirmed_first() {
    let sbx = FakeSbx::new();
    let machine = machine(&sbx);
    let found = check_with(&sbx, &machine).expect("a check");
    assert_eq!((found.client.as_str(), found.digest.as_str(), found.version.as_str(), found.option.as_str(), found.found, found.checked_at), ("claude", DIGEST, "2.1.332", "--effort", true, 77));
    assert_eq!(found.words, words(&["low", "medium", "high", "xhigh", "max"]));

    let calls = commands(&sbx);
    let name = calls[2].split(' ').nth(2).expect("the sandbox name").to_string();
    assert!(name.starts_with(&format!("mg-{}-", std::process::id())), "{name}: the orphan sweep can find it");
    let work = calls[2].rsplit(' ').next().expect("the empty directory").to_string();
    assert!(work.contains(&format!("/model-gateway-effort-{name}-")), "{work}: its name carries the sandbox's, so a sweep can find it");
    let denies = DENIES.iter().map(|deny| format!("--deny-network {deny}")).collect::<Vec<_>>().join(" ");
    let mut expected = vec![
        "version".to_string(),
        "secret ls -g --json".to_string(),
        // The network is closed by the create itself, before the sandbox has ever run: nothing is denied afterwards.
        format!("create --name {name} --no-input --pull missing --skills off --static-mcp none {denies} -t {REFERENCE} shell {work}"),
    ];
    for (target, _) in PROBES {
        for protocol in PROTOCOLS {
            expected.push(format!("policy check network --sandbox {name} --json --protocol {protocol} {target}"));
        }
    }
    expected.extend([format!("exec -w {work} {name} claude --version"), format!("exec -w {work} {name} claude --help"), format!("rm --force {name}")]);
    assert_eq!(calls, expected);
    assert_eq!(sbx.calls_of("policy").len(), 16, "eight targets over both protocols, each with --protocol");
    assert!(sbx.calls_of("policy").iter().all(|call| call[1] == "check"), "no allow, no deny, no list: only read-only checks");
    assert!(!calls.iter().any(|call| call.contains("--env") || call.contains("secret set") || call.contains(" -v ") || call.contains("--mount") || call.contains("--kit")));
    assert!(!std::path::Path::new(&work).exists(), "the empty directory is gone");
    assert_eq!(PROBES.len() * PROTOCOLS.len(), 16);
    assert!(DENIES.contains(&"**") && DENIES.contains(&"0.0.0.0/0") && DENIES.contains(&"::/0"), "names, IPv4 and IPv6 literals");
}

/// What a real sbx 0.54.1 answered, as it was printed, for a sandbox created with the denies (names changed to the test's).
const REAL_GITHUB_TCP: &str = r#"{"action":"net:connect:tcp","allowed":false,"context":"sandbox:mgprobe-86678-1796033834","deny_kind":"explicit","governance":{"active":false},"origin":"local","reason":"Denied by local rule","resource_type":"net:domain","resource_value":"github.com:443","rule":"local:a14132ef-bde4-4eae-9fd7-e79ab6ee3bfc","target":"github.com:443","type":"network"}"#;
const REAL_IPV6_UDP: &str = r#"{"action":"net:connect:udp","allowed":false,"context":"sandbox:mgprobe-86678-1796033834","deny_kind":"explicit","governance":{"active":false},"origin":"local","reason":"Denied by local rule","resource_type":"net:domain","resource_value":"2001:db8::1:443","rule":"local:a14132ef-bde4-4eae-9fd7-e79ab6ee3bfc","target":"[2001:db8::1]:443","type":"network"}"#;

fn probe(stdout: &str, exit_code: i32, timed_out: bool) -> crate::ports::ProcessResult {
    crate::ports::ProcessResult { stdout: stdout.to_string(), stderr: String::new(), exit_code, timed_out }
}

#[test]
fn a_deny_is_read_from_what_a_real_sbx_printed_and_nothing_less_is_one() {
    let name = "mgprobe-86678-1796033834";
    assert!(deny_confirmed(&probe(REAL_GITHUB_TCP, 1, false), name, "tcp", "github.com:443"));
    assert!(deny_confirmed(&probe(REAL_IPV6_UDP, 1, false), name, "udp", "[2001:db8::1]:443"));
    let wrong = |stdout: &str, exit: i32, timed_out: bool, protocol: &str, target: &str| deny_confirmed(&probe(stdout, exit, timed_out, ), name, protocol, target);
    assert!(!wrong(REAL_GITHUB_TCP, 0, false, "tcp", "github.com:443"), "exit 0 with allowed false");
    assert!(!wrong(REAL_GITHUB_TCP, 2, false, "tcp", "github.com:443"));
    assert!(!wrong(REAL_GITHUB_TCP, 1, true, "tcp", "github.com:443"), "a timeout");
    assert!(!wrong(REAL_GITHUB_TCP, 1, false, "udp", "github.com:443"), "the protocol asked for is the one answered");
    assert!(!wrong(REAL_GITHUB_TCP, 1, false, "tcp", "example.com:443"), "the target asked for is the one answered");
    assert!(!deny_confirmed(&probe(REAL_GITHUB_TCP, 1, false), "another-sandbox", "tcp", "github.com:443"), "another sandbox's context");
    for (from, to) in [
        (r#""allowed":false"#, r#""allowed":true"#),
        (r#""allowed":false"#, r#""allowed":"false""#),
        (r#""context":"sandbox:mgprobe-86678-1796033834""#, r#""context":"global""#),
        (r#""deny_kind":"explicit""#, r#""deny_kind":"implicit""#),
        (r#""deny_kind":"explicit","#, ""),
        (r#""deny_kind":"explicit""#, r#""deny_kind":true"#),
        (r#""action":"net:connect:tcp","#, ""),
    ] {
        assert!(!wrong(&REAL_GITHUB_TCP.replace(from, to), 1, false, "tcp", "github.com:443"), "{to}");
    }
    assert!(!wrong(&format!("{REAL_GITHUB_TCP}\nextra"), 1, false, "tcp", "github.com:443"), "extra text");
    assert!(!wrong("not json", 1, false, "tcp", "github.com:443") && !wrong("[]", 1, false, "tcp", "github.com:443") && !wrong("", 1, false, "tcp", "github.com:443"));
    assert!(!wrong(&format!("{REAL_GITHUB_TCP}{}", " ".repeat(70_000)), 1, false, "tcp", "github.com:443"), "an answer cut at the limit is not complete");
}

#[test]
fn a_network_that_is_not_shown_closed_removes_the_sandbox_refuses_and_saves_nothing() {
    let machine = machine(&FakeSbx::new());
    for mode in ["exit0", "timeout", "allowed", "global", "other", "implicit", "missing", "wrongtype", "udp-for-tcp", "target", "extra", "cut"] {
        let sbx = FakeSbx::new();
        *sbx.check_mode.lock().expect("the mode") = mode.to_string();
        let why = check_with(&sbx, &machine).expect_err("not shown closed");
        assert!(why.contains("does not show an explicit deny by the sandbox's own policy for github.com over") && why.contains("not shown closed"), "{mode}: {why}");
        assert!(sbx.calls_of("exec").is_empty(), "{mode}: neither program ran");
        assert_eq!(sbx.calls_of("rm").len(), 1, "{mode}");
        assert_eq!(sbx.calls_of("policy").len(), 1, "{mode}: the first wrong answer stops the probes");
    }
    // The last target over the last protocol is asked too: only that answer is wrong.
    let sbx = FakeSbx::new();
    assert!(check_with(&sbx, &machine).is_ok());
    let sbx = FakeSbx::new();
    sbx.failing.lock().expect("the list").push("check".to_string());
    assert!(check_with(&sbx, &machine).expect_err("the check failed").contains("does not show an explicit deny"));
    let sbx = FakeSbx::new();
    sbx.unrunnable.lock().expect("the list").push("check".to_string());
    assert!(check_with(&sbx, &machine).expect_err("did not run").contains("did not run: no such program"));
    assert!(sbx.calls_of("exec").is_empty() && sbx.calls_of("rm").len() == 1);
}

#[test]
fn a_check_that_cannot_be_made_is_an_error_and_the_sandbox_is_removed_whatever_went_wrong() {
    let machine = machine(&FakeSbx::new());
    let run = |setup: &dyn Fn(&FakeSbx)| {
        let sbx = FakeSbx::new();
        setup(&sbx);
        let result = check_with(&sbx, &machine);
        (result, sbx)
    };
    let fail = |name: &'static str| move |sbx: &FakeSbx| sbx.failing.lock().expect("the list").push(name.to_string());
    let hang = |name: &'static str| move |sbx: &FakeSbx| sbx.timing_out.lock().expect("the list").push(name.to_string());
    let unrun = |name: &'static str| move |sbx: &FakeSbx| sbx.unrunnable.lock().expect("the list").push(name.to_string());

    let (result, sbx) = run(&fail("create"));
    assert!(result.expect_err("create failed").starts_with("sbx create exited 1"));
    assert_eq!(sbx.calls_of("rm").len(), 1, "a sandbox sbx refused is removed anyway");
    let (result, sbx) = run(&unrun("create"));
    assert!(result.expect_err("create did not run").contains("sbx create did not run: no such program"));
    assert_eq!(sbx.calls_of("rm").len(), 1);
    let (result, sbx) = run(&unrun("exec"));
    assert!(result.expect_err("exec did not run").contains("did not run in the check sandbox: no such program"));
    assert_eq!(sbx.calls_of("rm").len(), 1);
    let (result, sbx) = run(&hang("exec"));
    assert!(result.expect_err("a timeout").contains("exited 124 after the time limit"));
    assert_eq!(sbx.calls_of("rm").len(), 1);
    let (result, sbx) = run(&|sbx| *sbx.version.lock().expect("the version") = "no version\n".to_string());
    assert!(result.expect_err("no version").contains("printed no version"));
    assert_eq!(sbx.calls_of("rm").len(), 1);
    let (result, _) = run(&fail("version"));
    assert!(result.expect_err("no sbx").contains("sbx is not usable"));
    let (result, sbx) = run(&|sbx| *sbx.secrets.lock().expect("the secrets") = r#"{"secrets":[{"name":"github","type":"service"}]}"#.to_string());
    assert!(result.expect_err("a stored service secret").contains("global service secret (github)"));
    assert!(sbx.calls_of("create").is_empty());

    let sbx = FakeSbx::new();
    assert!(run_check(&sbx, machine.runtime.files.as_ref(), &machine.runtime.env, 1, "mystery", REFERENCE).expect_err("no option").contains("no effort option"));
    assert!(run_check(&sbx, machine.runtime.files.as_ref(), &machine.runtime.env, 1, "claude", "docker.io/sbx/claude-image:latest").expect_err("not pinned").contains("not pinned by digest"));
    assert!(sbx.calls.lock().expect("the calls").is_empty());
    let leftovers: Vec<_> = std::fs::read_dir(machine.runtime.env.get("TMPDIR").expect("a tmp")).expect("tmp").flatten().collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

#[test]
fn a_help_that_is_empty_cut_off_or_not_a_help_makes_no_check_and_nothing_is_saved() {
    let machine = machine(&FakeSbx::new());
    for (help, why) in [("", "was empty"), ("   \n", "was empty"), ("just some words about --effort <level> (low, high)", "does not read as the client's help"), (&format!("Usage: claude\n{}", "x".repeat(70_000)), "was cut off at the output limit")] {
        let sbx = FakeSbx::new();
        *sbx.help.lock().expect("the help") = help.to_string();
        let error = check_with(&sbx, &machine).expect_err("no check");
        assert!(error.contains(why) && error.contains("nothing is saved"), "{why}: {error}");
        assert_eq!(sbx.calls_of("rm").len(), 1);
    }
    assert!(looks_like_help("Usage: Claude [options]", "claude") && !looks_like_help("Usage: other", "claude") && !looks_like_help("claude only", "claude"));
}

#[test]
fn what_cannot_be_removed_is_reported_beside_the_error_that_came_first_with_the_sandbox_name() {
    use crate::ports::{FileStamp, Files, FsError};
    struct Stuck(crate::adapters::fs::SystemFiles);
    impl Files for Stuck {
        fn read_text(&self, path: &str) -> Result<String, FsError> { self.0.read_text(path) }
        fn write_atomic(&self, path: &str, content: &str) -> Result<(), FsError> { self.0.write_atomic(path, content) }
        fn mkdir_all(&self, path: &str) -> Result<(), FsError> { self.0.mkdir_all(path) }
        fn create_exclusive(&self, path: &str) -> Result<bool, FsError> { self.0.create_exclusive(path) }
        fn remove_file(&self, path: &str) -> Result<(), FsError> { self.0.remove_file(path) }
        fn modified_ms(&self, path: &str) -> Option<i64> { self.0.modified_ms(path) }
        fn exists(&self, path: &str) -> Result<bool, FsError> { self.0.exists(path) }
        fn append(&self, path: &str, content: &str) -> Result<(), FsError> { self.0.append(path, content) }
        fn stamp(&self, path: &str) -> Option<FileStamp> { self.0.stamp(path) }
        fn write_private(&self, path: &str, content: &str) -> Result<(), FsError> { self.0.write_private(path, content) }
        fn write_text(&self, path: &str, content: &str) -> Result<(), FsError> { self.0.write_text(path, content) }
        fn temp_dir(&self, parent: &str, prefix: &str) -> Result<String, FsError> { self.0.temp_dir(parent, prefix) }
        fn remove(&self, _path: &str) -> Result<(), FsError> { Err(FsError { code: "EBUSY".into(), message: "busy".into() }) }
    }
    let sbx = FakeSbx::new();
    let machine = machine(&sbx);
    let files = Stuck(crate::adapters::fs::SystemFiles { cwd: machine.sandbox.text() });
    // A check that passed but left its directory is an error naming the directory and the sandbox.
    let why = run_check(&sbx, &files, &machine.runtime.env, 1, "claude", REFERENCE).expect_err("not removed");
    assert!(why.contains("was not removed: busy") && why.contains("(sandbox mg-"), "{why}");
    // A check that failed, whose sandbox and directory both failed to go, keeps all three messages.
    let sbx = FakeSbx::new();
    sbx.failing.lock().expect("the list").push("exec".to_string());
    sbx.failing.lock().expect("the list").push("rm".to_string());
    let why = run_check(&sbx, &files, &machine.runtime.env, 1, "claude", REFERENCE).expect_err("everything failed");
    assert!(why.starts_with("`claude --version` exited 1 in the check sandbox; also the check sandbox mg-"), "{why}");
    assert!(why.contains("was not removed; remove it with sbx rm --force mg-") && why.contains("was not removed: busy"), "{why}");
    // No temporary root to make a directory in is a check that is not made.
    let mut bare = machine.runtime.env.clone();
    bare.insert("TMPDIR".to_string(), "/nonexistent-root/none".to_string());
    let sbx = FakeSbx::new();
    let why = run_check(&sbx, machine.runtime.files.as_ref(), &bare, 1, "claude", REFERENCE).expect_err("no directory");
    assert!(why.contains("empty directory was not made"), "{why}");
    assert!(sbx.calls_of("create").is_empty());
}

#[test]
fn the_orphan_sweep_finds_the_sandbox_by_its_name_and_the_directory_by_the_sandboxs_name_in_it() {
    let sbx = FakeSbx::new();
    let machine = machine(&sbx);
    let tmp = machine.runtime.env.get("TMPDIR").expect("a tmp").clone();
    let (own, dead, alive) = (std::process::id(), 4_000_001_u32, 4_000_002_u32);
    for name in [format!("model-gateway-effort-mg-{own}-1-abc"), format!("model-gateway-effort-mg-{dead}-1-abc"), format!("model-gateway-effort-mg-{alive}-1-abc"), "model-gateway-effort-other".to_string(), "unrelated".to_string()] {
        std::fs::create_dir_all(format!("{tmp}/{name}")).expect("a directory");
    }
    struct Alive(FakeSbx, u32);
    impl Process for Alive {
        fn resolve(&self, binary: &str) -> Option<String> { self.0.resolve(binary) }
        fn exec(&self, command: &str, args: &[&str], timeout_ms: Option<u64>) -> Result<ProcessResult, String> { self.0.exec(command, args, timeout_ms) }
        fn run(&self, command: &crate::ports::ProcessCommand) -> Result<ProcessResult, String> { self.0.run(command) }
        fn is_alive(&self, pid: u32) -> bool { pid == self.1 }
    }
    sweep_orphans(&Alive(sbx.clone(), alive), machine.runtime.files.as_ref(), &machine.runtime.env);
    let mut left: Vec<String> = std::fs::read_dir(&tmp).expect("tmp").flatten().map(|entry| entry.file_name().to_string_lossy().into_owned()).collect();
    left.sort();
    let mut expected = vec![format!("model-gateway-effort-mg-{own}-1-abc"), format!("model-gateway-effort-mg-{alive}-1-abc"), "model-gateway-effort-other".to_string(), "unrelated".to_string()];
    expected.sort();
    assert_eq!(left, expected, "only the directory of a gateway that is gone was removed");
    // The sandbox itself is the existing sweep's: `sbx ls -q` names `mg-<pid>-<time>`, and a dead pid's is removed.
    let mut ls = FakeSbx::new();
    ls.calls = Arc::default();
    let swept = crate::sbx_launch::orphans(&Alive(ls, alive));
    assert!(swept.is_empty(), "the fake lists no sandbox");
    // A file system that cannot list is left alone.
    let bare = Machine::new(DEFAULTS);
    sweep_orphans(&sbx, &super::sandbox::Disk::default(), &bare.runtime.env);
}

fn claude_low(machine: &Machine) -> Result<(), crate::error::GatewayError> {
    ensure_checked(&machine.runtime, "claude", "claude-sonnet-5-5", "low")
}

#[test]
fn the_check_is_made_once_per_client_and_digest_and_the_next_request_reads_what_was_saved() {
    let sbx = FakeSbx::new();
    let machine = machine(&sbx);
    claude_low(&machine).expect("passes");
    assert_eq!(sbx.calls_of("create").len(), 1);
    assert!(read_check(machine.runtime.files.as_ref(), &machine.runtime.env, "claude", DIGEST).is_some_and(|check| check.found));
    claude_low(&machine).expect("passes again");
    ensure_checked(&machine.runtime, "claude", "claude-opus-5-5", "low").expect("another model of the same client");
    assert_eq!(sbx.calls_of("create").len(), 1, "nothing is started the second time");
    // A client that does not run in an image has nothing to check.
    ensure_checked(&machine.runtime, "agy", "gemini-3.8-flash-low", "low").expect("no image");
    assert_eq!(sbx.calls_of("create").len(), 1);
}

#[test]
fn claude_personal_is_checked_as_claude_in_the_one_image_both_share() {
    let sbx = FakeSbx::new();
    let machine = machine(&sbx);
    ensure_checked(&machine.runtime, "claude-personal", "claude-sonnet-5-5", "low").expect("passes");
    // The probe ran the image's own `claude`, never a program named after the client id.
    let calls = commands(&sbx);
    assert!(calls.iter().any(|call| call.ends_with("claude --version")) && !calls.iter().any(|call| call.contains("claude-personal ")), "{calls:?}");
    // One check and one image record serve both ids, whichever asks first.
    ensure_checked(&machine.runtime, "claude", "claude-sonnet-5-5", "low").expect("claude reads the same check");
    assert_eq!(sbx.calls_of("create").len(), 1);
    assert!(read_check(machine.runtime.files.as_ref(), &machine.runtime.env, "claude-personal", DIGEST).is_some_and(|check| check.client == "claude"));
    let records = std::fs::read_to_string(crate::sbx_images::records_path(&machine.runtime.env).expect("path")).expect("the image records");
    assert!(records.contains("\"claude\"") && !records.contains("claude-personal"), "{records}");
}

#[test]
fn a_digest_that_moved_since_the_last_check_is_checked_before_the_effort_goes_to_it() {
    let sbx = FakeSbx::new();
    let machine = machine(&sbx);
    claude_low(&machine).expect("passes");
    // The image record ages past a day, the registry names another digest, and the refresh in `ensure` pins it.
    *sbx.digest.lock().expect("the digest") = OTHER.to_string();
    let mut later = machine_at(&sbx, now_ms() + 2 * 24 * 3_600_000);
    later.runtime.env = machine.runtime.env.clone();
    later.sandbox = machine.sandbox;
    ensure_checked(&later.runtime, "claude", "claude-sonnet-5-5", "low").expect("the new digest passes");
    assert_eq!(sbx.calls_of("create").len(), 2, "a second check, for the new digest");
    assert!(sbx.calls_of("create")[1].iter().any(|word| word.ends_with(OTHER)));
    assert!(read_check(later.runtime.files.as_ref(), &later.runtime.env, "claude", OTHER).is_some());
    assert!(read_check(later.runtime.files.as_ref(), &later.runtime.env, "claude", DIGEST).is_some(), "the old record stays");
}

fn machine_at(sbx: &FakeSbx, now: i64) -> Machine {
    Machine::with_process(DEFAULTS, now, FakeProcess::default(), Box::new(sbx.clone()))
}

#[test]
fn a_check_that_found_no_option_is_saved_as_failed_and_refuses_every_request_after_it_without_starting_anything() {
    let sbx = FakeSbx::new();
    *sbx.help.lock().expect("the help") = "Usage: claude [options]\nOptions:\n  --model <m>  The model\n".to_string();
    let machine = machine(&sbx);
    let error = claude_low(&machine).expect_err("refused");
    assert_eq!(error.code, "effort-refused");
    assert!(error.message.contains("has no entry for --effort in its --help"), "{}", error.message);
    let again = claude_low(&machine).expect_err("still refused");
    assert_eq!(again.message, error.message);
    assert_eq!(sbx.calls_of("create").len(), 1);
    assert_eq!(listing(&machine.runtime, "claude", "claude-sonnet-5-5").word(), "failed");
}

#[test]
fn a_check_that_could_not_be_made_refuses_this_request_saves_nothing_and_the_next_request_tries_again() {
    let sbx = FakeSbx::new();
    sbx.timing_out.lock().expect("the list").push("exec".to_string());
    let machine = machine(&sbx);
    let error = claude_low(&machine).expect_err("refused");
    assert!(error.message.contains("its image could not be checked") && error.message.contains("tries again"), "{}", error.message);
    assert_eq!(read_check(machine.runtime.files.as_ref(), &machine.runtime.env, "claude", DIGEST), None);
    assert_eq!(listing(&machine.runtime, "claude", "claude-sonnet-5-5").word(), "not checked");
    sbx.timing_out.lock().expect("the list").clear();
    claude_low(&machine).expect("passes now");
    assert_eq!(sbx.calls_of("create").len(), 2);
}

#[test]
fn an_image_older_than_the_models_minimum_version_and_a_word_the_help_does_not_list_are_refused() {
    let sbx = FakeSbx::new();
    *sbx.version.lock().expect("the version") = "2.1.250 (Claude Code)\n".to_string();
    let machine = machine(&sbx);
    let error = ensure_checked(&machine.runtime, "claude", "claude-haiku-5-5", "low").expect_err("too old");
    assert!(error.message.contains("older than 2.1.293"), "{}", error.message);
    // The same saved check, for a model whose first version it meets or for none, still lets the word through.
    assert!(ensure_checked(&machine.runtime, "claude", "claude-opus-5", "low").is_ok());
    *sbx.help.lock().expect("the help") = "Usage: claude [options]\n  --effort <level>  Level (medium, high)\n".to_string();
    let other = Machine::new(DEFAULTS);
    let _ = other;
    let words_machine = {
        let narrow = FakeSbx::new();
        *narrow.help.lock().expect("the help") = "Usage: claude [options]\n  --effort <level>  Level (medium, high)\n".to_string();
        (machine_with_state(&narrow), narrow)
    };
    let error = ensure_checked(&words_machine.0.runtime, "claude", "claude-sonnet-5-5", "low").expect_err("not listed");
    assert!(error.message.contains("lists medium, high for --effort, not low"), "{}", error.message);
}

fn machine_with_state(sbx: &FakeSbx) -> Machine {
    machine(sbx)
}

#[test]
fn an_image_that_cannot_be_recorded_or_pinned_refuses_the_request() {
    let sbx = FakeSbx::new();
    let machine = machine(&sbx);
    // The registry names no tag old enough: no image is recorded, so none can be checked.
    *sbx.digest.lock().expect("the digest") = "not-a-digest".to_string();
    let error = claude_low(&machine).expect_err("no image");
    assert_eq!(error.code, "sandbox-unavailable");
    assert!(sbx.calls_of("create").is_empty());
}

#[test]
fn the_launch_runs_only_the_digest_that_was_checked() {
    let sbx = FakeSbx::new();
    let machine = machine(&sbx);
    claude_low(&machine).expect("passes");
    let files = machine.runtime.files.as_ref();
    let env = &machine.runtime.env;
    assert_eq!(require_launch_digest(files, env, "claude", "claude-sonnet-5-5", "low", REFERENCE), Ok(()));
    let moved = REFERENCE.replace(DIGEST, OTHER);
    let error = require_launch_digest(files, env, "claude", "claude-sonnet-5-5", "low", &moved).expect_err("unchecked");
    assert!(error.message.contains(OTHER) && error.message.contains("not the one that was checked"), "{}", error.message);
    assert_eq!(require_launch_digest(files, env, "claude", "claude-sonnet-5-5", "low", "docker.io/sbx/claude-image:latest").expect_err("not pinned").code, "effort-refused");
    let narrow = require_launch_digest(files, env, "claude", "claude-haiku-5-5", "xhigh", REFERENCE);
    assert_eq!(narrow, Ok(()), "the saved entry lists words, and the launch passes what it was checked for");
}

#[test]
fn candidates_and_the_listing_read_what_was_saved_and_never_start_anything() {
    let sbx = FakeSbx::new();
    let machine = machine(&sbx);
    let before = saved_refusal(&machine.runtime, "claude", "claude-sonnet-5-5", "low").expect("not checked");
    assert!(before.starts_with("effort low is refused for claude:claude-sonnet-5-5: the sandbox image of its client is not checked"), "{before}");
    assert_eq!(listing(&machine.runtime, "claude", "claude-sonnet-5-5").word(), "not checked");
    assert!(sbx.calls.lock().expect("the calls").is_empty(), "reading starts nothing, and not even the registry is asked");
    // Once an image is recorded and checked, both read it.
    claude_low(&machine).expect("passes");
    let calls = sbx.calls.lock().expect("the calls").len();
    assert_eq!(saved_refusal(&machine.runtime, "claude", "claude-sonnet-5-5", "low"), None);
    assert_eq!(saved_refusal(&machine.runtime, "agy", "m", "low"), None, "a client with no image has no check to read");
    let seen = listing(&machine.runtime, "claude", "claude-sonnet-5-5");
    assert_eq!((seen.word(), seen.version().as_deref(), seen.blocks()), ("passed", Some("2.1.332"), None));
    assert_eq!(listing(&machine.runtime, "agy", "m").word(), "not applicable");
    assert!(listing(&machine.runtime, "agy", "m").version().is_none());
    assert_eq!(sbx.calls.lock().expect("the calls").len(), calls);
    let failing = saved_refusal(&machine.runtime, "claude", "claude-sonnet-5-5", "xhigh");
    assert_eq!(failing, None, "the word is the saved entry's to judge, and it lists them all");
    // A client whose image is not recorded says so.
    let bare = Machine::new(DEFAULTS);
    assert!(listing(&bare.runtime, "claude", "claude-sonnet-5-5").blocks().expect("blocked").contains("no image of its client is recorded"));
}

#[test]
fn two_checks_at_the_same_time_leave_one_valid_record() {
    let sbx = FakeSbx::new();
    let machine = machine(&sbx);
    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..4).map(|_| scope.spawn(|| claude_low(&machine))).collect();
        for handle in handles {
            handle.join().expect("a thread").expect("passes");
        }
    });
    let saved = read_check(machine.runtime.files.as_ref(), &machine.runtime.env, "claude", DIGEST).expect("a valid record");
    assert_eq!((saved.version.as_str(), saved.found), ("2.1.332", true));
    let leftovers: Vec<_> = std::fs::read_dir(machine.runtime.env.get("TMPDIR").expect("a tmp")).expect("tmp").flatten().collect();
    assert!(leftovers.is_empty(), "every check removed its own directory: {leftovers:?}");
    let names: std::collections::BTreeSet<String> = sbx.calls_of("create").iter().map(|call| call[2].clone()).collect();
    assert_eq!(names.len(), sbx.calls_of("create").len(), "no two checks shared a sandbox");
    assert_eq!(sbx.calls_of("rm").len(), sbx.calls_of("create").len());
}
