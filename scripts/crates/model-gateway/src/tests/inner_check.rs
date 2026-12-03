//! Tests for the inner check's bridge: the shim the delegate runs, the gateway's answers to it, and the files
//! each client's configuration gets so it may run that one command and no other.

use crate::adapters::fs::SystemFiles;
use crate::adapters::clock::SystemClock;
use crate::inner_check::{command_of, note, refuse_unsupported, shim, shim_path, supports, vibe_agent, Bridge, InnerCheckReport, CANNOT_ANSWER_EXIT, CANNOT_START_EXIT, MAX_CHECKS, REFUSED_EXIT, TIMED_OUT_EXIT};
use crate::json::{self, Value};
use crate::ports::{FileStamp, Files, FsError, Process, ProcessCommand, ProcessResult};
use crate::run_home::opencode_with_inner_check;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};

/// A process that answers every run with one result and remembers what it was asked.
struct Answers {
    result: Result<ProcessResult, String>,
    asked: Mutex<Vec<ProcessCommand>>,
}

impl Answers {
    fn new(result: Result<ProcessResult, String>) -> Answers {
        Answers { result, asked: Mutex::new(Vec::new()) }
    }
}

impl Process for Answers {
    fn resolve(&self, binary: &str) -> Option<String> {
        (binary == "agent-launcher").then(|| "/bin/agent-launcher".to_string())
    }

    fn exec(&self, _command: &str, _args: &[&str], _timeout_ms: Option<u64>) -> Result<ProcessResult, String> {
        Err("a check goes through run".to_string())
    }

    fn run(&self, command: &ProcessCommand) -> Result<ProcessResult, String> {
        // The launcher's own probe of what this machine can confine.
        if command.args.iter().any(|arg| arg == "--check") {
            return done("confine: ok", "", 0, false);
        }
        self.asked.lock().expect("the asks").push(command.clone());
        self.result.clone()
    }
}

/// The caller's command and the grants as the launcher was given them: the words before and after its `--`.
fn confinement(command: &ProcessCommand) -> (Vec<String>, Vec<String>) {
    assert_eq!(command.command, "/bin/agent-launcher");
    let at = command.args.iter().position(|arg| arg == "--").expect("a command after the dashes");
    (command.args[..at].to_vec(), command.args[at + 1..].to_vec())
}

fn no_env() -> &'static HashMap<String, String> {
    static ENV: OnceLock<HashMap<String, String>> = OnceLock::new();
    ENV.get_or_init(HashMap::new)
}

fn no_temp() -> String {
    std::env::temp_dir().to_string_lossy().into_owned()
}

fn done(stdout: &str, stderr: &str, exit_code: i32, timed_out: bool) -> Result<ProcessResult, String> {
    Ok(ProcessResult { stdout: stdout.to_string(), stderr: stderr.to_string(), exit_code, timed_out })
}

/// Real files, with the removal of one request refused.
struct Stubborn {
    inner: SystemFiles,
}

impl Files for Stubborn {
    fn read_text(&self, path: &str) -> Result<String, FsError> {
        self.inner.read_text(path)
    }
    fn write_atomic(&self, path: &str, content: &str) -> Result<(), FsError> {
        self.inner.write_atomic(path, content)
    }
    fn mkdir_all(&self, path: &str) -> Result<(), FsError> {
        self.inner.mkdir_all(path)
    }
    fn create_exclusive(&self, path: &str) -> Result<bool, FsError> {
        self.inner.create_exclusive(path)
    }
    fn remove_file(&self, path: &str) -> Result<(), FsError> {
        if path.ends_with("req-stuck") {
            return Err(FsError { code: "EACCES".to_string(), message: "EACCES".to_string() });
        }
        self.inner.remove_file(path)
    }
    fn modified_ms(&self, path: &str) -> Option<i64> {
        self.inner.modified_ms(path)
    }
    fn exists(&self, path: &str) -> Result<bool, FsError> {
        self.inner.exists(path)
    }
    fn append(&self, path: &str, content: &str) -> Result<(), FsError> {
        self.inner.append(path, content)
    }
    fn stamp(&self, path: &str) -> Option<FileStamp> {
        self.inner.stamp(path)
    }
    fn write_private(&self, path: &str, content: &str) -> Result<(), FsError> {
        self.inner.write_private(path, content)
    }
    fn write_text(&self, path: &str, content: &str) -> Result<(), FsError> {
        self.inner.write_text(path, content)
    }
    fn temp_dir(&self, parent: &str, prefix: &str) -> Result<String, FsError> {
        self.inner.temp_dir(parent, prefix)
    }
    fn remove(&self, path: &str) -> Result<(), FsError> {
        self.inner.remove(path)
    }
    fn list_dir(&self, path: &str) -> Result<Vec<String>, FsError> {
        self.inner.list_dir(path)
    }
}

fn temp() -> String {
    let dir = std::env::temp_dir().join(format!("inner-check-{}-{}", std::process::id(), crate::commands::random_suffix()));
    std::fs::create_dir_all(&dir).expect("a directory");
    dir.to_string_lossy().to_string()
}

/// Plays the delegate: leaves a request and waits for its answer files, as the shim does.
fn ask(run_dir: &str, id: &str) -> (String, String) {
    let dir = format!("{run_dir}/inner-check");
    std::fs::write(format!("{dir}/req-{id}"), "").expect("a request");
    for _ in 0..200 {
        if let Ok(code) = std::fs::read_to_string(format!("{dir}/res-{id}.code")) {
            return (std::fs::read_to_string(format!("{dir}/res-{id}.out")).expect("the output"), code);
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    ("no answer".to_string(), "none".to_string())
}

fn bridge<'a>(files: &'a dyn Files, process: &'a dyn Process, run_dir: &'a str) -> Bridge<'a> {
    static TEMP: OnceLock<String> = OnceLock::new();
    let temp = TEMP.get_or_init(no_temp);
    Bridge { files, process, clock: &SystemClock, env: no_env(), temp, command: "cargo check", run_dir, work_dir: "/work", time_limit_s: 600.0, activity: None, channel: Default::default() }
}

#[test]
fn only_claude_vibe_and_opencode_take_an_inner_check_and_the_others_are_refused_with_a_code() {
    for client in ["claude", "vibe", "opencode"] {
        assert!(supports(client));
        assert!(refuse_unsupported(client).is_ok());
    }
    for client in ["codex", "hermes", "agy"] {
        assert!(!supports(client));
        let refused = refuse_unsupported(client).expect_err("refused");
        assert_eq!(refused.code, "inner-check-unsupported");
        assert!(refused.message.contains(client), "{}", refused.message);
    }
}

#[test]
fn the_delegate_is_given_one_fixed_command_that_names_no_check_and_no_gateway_tool() {
    assert_eq!(shim_path("/run/1"), "/run/1/inner-check/inner-check.sh");
    assert_eq!(command_of("/run/1"), "sh /run/1/inner-check/inner-check.sh");
    let told = note("sh /x");
    assert!(told.contains("`sh /x`") && told.contains("only command"), "{told}");
    // Neither the shim nor the agent names the caller's command or the gateway.
    let files = SystemFiles { cwd: "/".to_string() };
    let run_dir = temp();
    let process = Answers::new(done("", "", 0, false));
    bridge(&files, &process, &run_dir).prepare().expect("the shim");
    let shim = std::fs::read_to_string(shim_path(&run_dir)).expect("the shim");
    assert!(!shim.contains("cargo") && !shim.contains("model-gateway") && !shim.contains("mcp"), "{shim}");
    let agent = vibe_agent("sh /x");
    // Vibe 3.1 refuses a tool permission an agent sets, so the command is the only tool setting the file carries.
    assert!(agent.contains("[tools.bash]\nallowlist = [\"sh /x\"]") && agent.contains("\"bash\"]") && !agent.contains("permission"), "{agent}");
    assert!(!agent.to_lowercase().contains("mcp ") && !agent.contains("model-gateway") && agent.contains("enable_subagents = false"));
}

#[test]
fn the_vibe_agent_is_the_write_agent_setup_installs() {
    let installed = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../registry/generated/vibe/agents/delegate-write.toml")).expect("the generated agent");
    let body = |text: &str| -> Vec<String> {
        text.lines().filter(|line| !line.starts_with('#') && !line.starts_with("display_name") && !line.starts_with("description") && !line.is_empty()).map(str::to_string).collect()
    };
    let mut got = body(&vibe_agent("sh /x"));
    // The one setting of its own: the `bash` table holding the check's command.
    got.retain(|line| !line.starts_with("allowlist") && line.as_str() != "[tools.bash]");
    assert_eq!(got, body(&installed));
}

#[test]
fn the_bridge_runs_the_command_in_the_worktree_and_tells_the_delegate_its_output_and_exit_code() {
    let files = SystemFiles { cwd: "/".to_string() };
    let run_dir = temp();
    let process = Answers::new(done("out ", "err", 3, false));
    let bridge = bridge(&files, &process, &run_dir);
    bridge.prepare().expect("the shim");

    let (answer, report) = bridge.serving(|| {
        let first = ask(&run_dir, "a");
        let second = ask(&run_dir, "b");
        (first, second)
    });

    assert_eq!(answer.0, ("out err".to_string(), "3".to_string()));
    assert_eq!(answer.1, ("out err".to_string(), "3".to_string()));
    assert_eq!(report, InnerCheckReport { command: "cargo check".to_string(), runs: 2, last_exit_code: Some(3) });
    let asked = process.asked.lock().expect("the asks");
    // The command runs behind the launcher's confinement: no network, the worktree and a private directory written.
    let (grants, command) = confinement(&asked[0]);
    assert_eq!(command, ["/bin/sh", "-c", "cargo check"]);
    assert!(grants.windows(2).any(|pair| pair == ["--write", "/work"]), "{grants:?}");
    assert!(grants.iter().any(|arg| arg == "--no-network"), "{grants:?}");
    assert!(!grants.iter().any(|arg| arg == "--net-connect" || arg == "--keychain" || arg == "--net-loopback"), "{grants:?}");
    assert_eq!(asked[0].cwd.as_deref(), Some("/work"));
    assert_eq!(asked[0].env.get("AGENT_KIT_DELEGATION").map(String::as_str), Some("1"));
    assert!(asked[0].timeout_ms.is_some_and(|ms| ms <= 600_000));
    assert_eq!(report.to_json(), json::parse(r#"{"command":"cargo check","runs":2,"last_exit_code":3}"#).expect("JSON"));
}

#[test]
fn a_run_whose_delegate_never_asked_reports_no_runs_and_no_exit_code() {
    let files = SystemFiles { cwd: "/".to_string() };
    let run_dir = temp();
    let process = Answers::new(done("", "", 0, false));
    let bridge = bridge(&files, &process, &run_dir);
    bridge.prepare().expect("the shim");
    // The client lasts long enough for the answering thread to look once.
    let (value, report) = bridge.serving(|| {
        std::thread::sleep(std::time::Duration::from_millis(200));
        7
    });
    assert_eq!(value, 7);
    assert_eq!(report.runs, 0);
    assert_eq!(report.last_exit_code, None);
    assert_eq!(report.to_json(), json::parse(r#"{"command":"cargo check","runs":0,"last_exit_code":null}"#).expect("JSON"));
    assert!(process.asked.lock().expect("the asks").is_empty());
}

#[test]
fn a_check_that_runs_out_of_time_or_cannot_start_ends_with_the_code_a_shell_gives() {
    let files = SystemFiles { cwd: "/".to_string() };
    let run_dir = temp();
    let slow = Answers::new(done("partial", "", 0, true));
    let (answer, report) = {
        let bridge = bridge(&files, &slow, &run_dir);
        bridge.prepare().expect("the shim");
        bridge.serving(|| ask(&run_dir, "t"))
    };
    assert!(answer.0.contains("partial") && answer.0.contains("ran out of time"), "{}", answer.0);
    assert_eq!(answer.1, TIMED_OUT_EXIT.to_string());
    assert_eq!(report.last_exit_code, Some(TIMED_OUT_EXIT));

    let broken = Answers::new(Err("no sh".to_string()));
    let broken_bridge = bridge(&files, &broken, &run_dir);
    broken_bridge.prepare().expect("the shim");
    let (answer, report) = broken_bridge.serving(|| ask(&run_dir, "u"));
    assert_eq!(report.runs, 0, "a check that could not start is no run");
    assert!(answer.0.contains("cannot start: no sh"), "{}", answer.0);
    assert_eq!(answer.1, CANNOT_START_EXIT.to_string());
}

#[test]
fn a_long_output_is_cut_to_its_last_characters_and_says_so() {
    let files = SystemFiles { cwd: "/".to_string() };
    let run_dir = temp();
    let loud = Answers::new(done(&format!("{}END", "x".repeat(20_000)), "", 1, false));
    let bridge = bridge(&files, &loud, &run_dir);
    bridge.prepare().expect("the shim");
    let (answer, _) = bridge.serving(|| ask(&run_dir, "l"));
    assert!(answer.0.starts_with("[the output is cut to its last 16000 characters]\n"), "{}", &answer.0[..60]);
    assert!(answer.0.ends_with("xxEND"));
    assert!(answer.0.len() < 16_100);
}

#[test]
fn a_half_written_request_and_a_request_that_cannot_be_removed_are_not_answered() {
    let files = Stubborn { inner: SystemFiles { cwd: "/".to_string() } };
    let run_dir = temp();
    let process = Answers::new(done("", "", 0, false));
    let bridge = bridge(&files, &process, &run_dir);
    bridge.prepare().expect("the shim");
    let dir = format!("{run_dir}/inner-check");
    std::fs::write(format!("{dir}/req-half.tmp"), "").expect("a half request");
    std::fs::write(format!("{dir}/req-stuck"), "").expect("a stuck request");
    std::fs::write(format!("{dir}/other"), "").expect("another file");
    let (_, report) = bridge.serving(|| std::thread::sleep(std::time::Duration::from_millis(350)));
    assert_eq!(report.runs, 0);
    assert!(process.asked.lock().expect("the asks").is_empty());
    assert!(!std::path::Path::new(&format!("{dir}/res-stuck.code")).exists());
}

#[test]
fn a_shim_that_cannot_be_written_is_the_runs_error() {
    let files = SystemFiles { cwd: "/".to_string() };
    let process = Answers::new(done("", "", 0, false));
    let bridge = bridge(&files, &process, "/proc/not-here");
    assert!(bridge.prepare().is_err());
}

#[test]
fn the_shim_script_itself_asks_waits_and_exits_with_the_check_s_code() {
    let files = SystemFiles { cwd: "/".to_string() };
    let run_dir = temp();
    let process = Answers::new(done("compiled\n", "", 2, false));
    let bridge = bridge(&files, &process, &run_dir);
    bridge.prepare().expect("the shim");
    let (ran, report) = bridge.serving(|| {
        std::process::Command::new("sh").arg(shim_path(&run_dir)).output().expect("the shim runs")
    });
    assert_eq!(String::from_utf8_lossy(&ran.stdout), "compiled\n");
    assert_eq!(ran.status.code(), Some(2));
    assert_eq!(report.runs, 1);
}

#[test]
fn an_opencode_config_may_run_the_one_command_and_nothing_else() {
    let config = json::parse(
        r#"{"permissions":[{"action":"*","resource":"*","effect":"deny"},{"action":"shell","resource":"*","effect":"deny"}],"permission":{"*":"deny","bash":"deny"},"tools":{"bash":false,"task":false},"autoupdate":false}"#,
    )
    .expect("JSON");
    let changed = json::compact(&opencode_with_inner_check(&config, "sh /x").expect("a config"));
    // OpenCode names its shell tool `shell` in a rule (it maps `bash` to it), and the rule that allows the one
    // command comes after the one that denies the shell, since the last matching rule decides.
    let deny = changed.find(r#"{"action":"shell","resource":"*","effect":"deny"}"#).expect("the deny");
    let allow = changed.find(r#"{"action":"shell","resource":"sh /x","effect":"allow"}"#).expect("the allow");
    assert!(deny < allow, "{changed}");
    assert!(!changed.contains(r#""action":"bash""#), "{changed}");
    assert!(changed.contains(r#""bash":{"*":"deny","sh /x":"allow"}"#), "{changed}");
    assert!(changed.contains(r#""bash":true"#) && changed.contains(r#""task":false"#) && changed.contains(r#""autoupdate":false"#), "{changed}");
    assert!(!changed.contains("mcp"));
}

#[test]
fn an_opencode_config_that_cannot_take_the_allow_is_an_error_not_a_config_that_grants_nothing() {
    assert!(opencode_with_inner_check(&Value::Null, "sh /x").is_err());
    let no_rules = json::parse(r#"{"permission":{"*":"deny"},"tools":{}}"#).expect("JSON");
    let error = opencode_with_inner_check(&no_rules, "sh /x").expect_err("no permissions array");
    assert!(error.contains("permissions"), "{error}");
}

#[test]
fn the_generated_opencode_config_takes_the_allow_only_after_its_own_shell_deny() {
    use crate::run::RunMode;
    let config = crate::run_home::opencode_config_with(Some(RunMode::Write), None, false);
    let changed = opencode_with_inner_check(&config, "sh /x").expect("the generated config takes it");
    let text = json::compact(&changed);
    let rules = match &changed {
        Value::Obj(object) => match object.get("permissions") {
            Some(Value::Arr(rules)) => rules.iter().map(json::compact).collect::<Vec<_>>(),
            other => panic!("{other:?}"),
        },
        other => panic!("{other:?}"),
    };
    let deny = rules.iter().position(|rule| rule.contains(r#""action":"shell""#) && rule.contains(r#""effect":"deny""#)).expect("the shell deny");
    let allow = rules.iter().position(|rule| rule.contains(r#""action":"shell""#) && rule.contains(r#""effect":"allow""#)).expect("the shell allow");
    assert!(deny < allow, "{text}");
    // Every other command stays denied: the one allow names one command.
    assert_eq!(rules.iter().filter(|rule| rule.contains(r#""effect":"allow""#) && rule.contains("sh /x")).count(), 1);
}

#[test]
fn a_machine_that_cannot_confine_refuses_the_run_before_it_starts_with_a_code() {
    struct Cannot;
    impl Process for Cannot {
        fn resolve(&self, _binary: &str) -> Option<String> {
            None
        }
        fn exec(&self, _command: &str, _args: &[&str], _timeout_ms: Option<u64>) -> Result<ProcessResult, String> {
            Err("no".to_string())
        }
        fn run(&self, _command: &ProcessCommand) -> Result<ProcessResult, String> {
            panic!("nothing is run on a machine that cannot confine")
        }
    }
    let files = SystemFiles { cwd: "/".to_string() };
    let run_dir = temp();
    let refused = bridge(&files, &Cannot, &run_dir).prepare().expect_err("refused");
    assert_eq!(refused.code, "inner-check-unconfined");
    assert!(!std::path::Path::new(&shim_path(&run_dir)).exists(), "no shim is left for a run that does not start");
    // A launcher that says it cannot hold the profile is refused the same way.
    let process = Answers::new(done("", "", 0, false));
    struct Says(Answers);
    impl Process for Says {
        fn resolve(&self, binary: &str) -> Option<String> {
            self.0.resolve(binary)
        }
        fn exec(&self, command: &str, args: &[&str], timeout_ms: Option<u64>) -> Result<ProcessResult, String> {
            self.0.exec(command, args, timeout_ms)
        }
        fn run(&self, _command: &ProcessCommand) -> Result<ProcessResult, String> {
            done("", "agent-launcher: confine: Landlock ABI 3 cannot limit the network\n", 125, false)
        }
    }
    let says = Says(process);
    let refused = bridge(&files, &says, &run_dir).prepare().expect_err("refused");
    assert_eq!(refused.code, "inner-check-unconfined");
    assert!(refused.message.contains("Landlock ABI 3"), "{}", refused.message);
}

/// A launcher that confines the run's own grants when asked once (`prepare`), then refuses each `--check` after it.
struct RefusesLater {
    checks: AtomicU32,
    ran: AtomicU32,
}

impl Process for RefusesLater {
    fn resolve(&self, binary: &str) -> Option<String> {
        (binary == "agent-launcher").then(|| "/bin/agent-launcher".to_string())
    }
    fn exec(&self, _command: &str, _args: &[&str], _timeout_ms: Option<u64>) -> Result<ProcessResult, String> {
        Err("a check goes through run".to_string())
    }
    fn run(&self, command: &ProcessCommand) -> Result<ProcessResult, String> {
        if command.args.iter().any(|arg| arg == "--check") {
            return if self.checks.fetch_add(1, Ordering::SeqCst) == 0 { done("confine: ok", "", 0, false) } else { done("", "agent-launcher: confine: a grant vanished; nothing started\n", 125, false) };
        }
        self.ran.fetch_add(1, Ordering::SeqCst);
        done("ran", "", 0, false)
    }
}

#[test]
fn a_confinement_the_launcher_refuses_at_check_time_answers_the_delegate_and_runs_nothing() {
    let files = SystemFiles { cwd: "/".to_string() };
    let run_dir = temp();
    let process = RefusesLater { checks: AtomicU32::new(0), ran: AtomicU32::new(0) };
    let bridge = bridge(&files, &process, &run_dir);
    bridge.prepare().expect("the shim");
    let (answer, report) = bridge.serving(|| ask(&run_dir, "r"));
    assert!(answer.0.contains("inner-check-unconfined") && answer.0.contains("a grant vanished"), "{}", answer.0);
    assert_eq!(answer.1, CANNOT_START_EXIT.to_string());
    assert_eq!(process.ran.load(Ordering::SeqCst), 0, "the check was never started");
    assert_eq!(report.runs, 0, "a refusal is not a run of the check");
    assert_eq!(report.last_exit_code, None);
}

#[test]
fn a_check_whose_own_output_looks_like_a_launcher_refusal_is_its_own_output() {
    let files = SystemFiles { cwd: "/".to_string() };
    let run_dir = temp();
    let process = Answers::new(done("", "agent-launcher: confine: forged\n", 125, false));
    let bridge = bridge(&files, &process, &run_dir);
    bridge.prepare().expect("the shim");
    let (answer, report) = bridge.serving(|| ask(&run_dir, "f"));
    assert!(!answer.0.contains("inner-check-unconfined") && answer.0.contains("forged"), "{}", answer.0);
    assert_eq!(answer.1, "125");
    assert_eq!((report.runs, report.last_exit_code), (1, Some(125)));
}

#[test]
fn the_answer_loop_ends_with_the_client_and_answers_nothing_after_it() {
    let files = SystemFiles { cwd: "/".to_string() };
    let run_dir = temp();
    let process = Answers::new(done("", "", 0, false));
    let bridge = bridge(&files, &process, &run_dir);
    bridge.prepare().expect("the shim");
    let dir = format!("{run_dir}/inner-check");
    // The delegate leaves requests and the client ends at once: they are removed, not run after it.
    let (_, report) = bridge.serving(|| {
        for n in 0..20 {
            std::fs::write(format!("{dir}/req-late{n}"), "").expect("a request");
        }
    });
    assert!(report.runs <= 20);
    let left: Vec<String> = std::fs::read_dir(&dir).expect("the dir").flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    assert_eq!(left, ["inner-check.sh"], "no request or answer outlives the run");
    let asked = process.asked.lock().expect("the asks").len();
    assert_eq!(asked as u32, report.runs, "every check that ran was counted, and none ran after the client");
}

#[test]
fn a_stop_before_the_walk_leaves_every_listed_request_unanswered() {
    let files = SystemFiles { cwd: "/".to_string() };
    let run_dir = temp();
    let process = Answers::new(done("ran", "", 0, false));
    let bridge = bridge(&files, &process, &run_dir);
    bridge.prepare().expect("the shim");
    let dir = format!("{run_dir}/inner-check");
    std::fs::write(format!("{dir}/req-after"), "").expect("a request");
    // The client has ended before the gateway walked the directory: what it holds is left for the cleanup, never run.
    let stop = AtomicBool::new(true);
    let tally = Mutex::new((0u32, None));
    let mut refused = 0;
    let channel = bridge.channel.get().expect("the directory prepare opened");
    bridge.answer_all(&**channel, 0.0, &stop, &tally, &mut refused);
    assert_eq!(tally.lock().expect("the tally").0, 0);
    assert_eq!(refused, 0);
    assert!(process.asked.lock().expect("the asks").is_empty(), "no check ran for a client that had ended");
    assert!(std::path::Path::new(&format!("{dir}/req-after")).exists(), "the request is left to clear");
}

#[test]
fn a_run_may_have_only_so_many_checks_and_the_rest_are_refused_not_run() {
    let files = SystemFiles { cwd: "/".to_string() };
    let run_dir = temp();
    let process = Answers::new(done("ok", "", 0, false));
    let bridge = bridge(&files, &process, &run_dir);
    bridge.prepare().expect("the shim");
    let dir = format!("{run_dir}/inner-check");
    // Many requests at once, as a delegate could leave; the gateway never runs more than the cap.
    let (answers, report) = bridge.serving(|| {
        for n in 0..(MAX_CHECKS + 5) {
            std::fs::write(format!("{dir}/req-{n:04}"), "").expect("a request");
        }
        let mut refused = 0;
        for _ in 0..400 {
            refused = (0..(MAX_CHECKS + 5)).filter(|n| std::fs::read_to_string(format!("{dir}/res-{n:04}.code")).is_ok_and(|code| code == REFUSED_EXIT.to_string())).count();
            if refused == 5 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        refused
    });
    assert_eq!(answers, 5, "the five past the cap are refused");
    assert_eq!(process.asked.lock().expect("the asks").len() as u32, MAX_CHECKS);
    assert_eq!(report.runs, MAX_CHECKS, "a refusal is no run of the check");
    assert_eq!(report.last_exit_code, Some(0), "and not the run's last exit code either");
}

#[test]
fn a_check_asked_for_after_the_runs_time_is_spent_is_not_run() {
    let files = SystemFiles { cwd: "/".to_string() };
    let run_dir = temp();
    let process = Answers::new(done("ran", "", 0, false));
    let mut late = bridge(&files, &process, &run_dir);
    late.time_limit_s = 0.2;
    late.prepare().expect("the shim");
    let (answer, _) = late.serving(|| {
        std::thread::sleep(std::time::Duration::from_millis(400));
        ask(&run_dir, "late")
    });
    assert!(answer.0.contains("time is spent"), "{}", answer.0);
    assert_eq!(answer.1, TIMED_OUT_EXIT.to_string());
    assert!(process.asked.lock().expect("the asks").is_empty(), "no check was given a free second");
}

#[test]
fn a_work_closure_that_panics_does_not_hang_the_run() {
    // Leaked, so the thread that runs it can outlive this test if the run did hang.
    let files: &'static SystemFiles = Box::leak(Box::new(SystemFiles { cwd: "/".to_string() }));
    let run_dir: &'static str = Box::leak(temp().into_boxed_str());
    let process: &'static Answers = Box::leak(Box::new(Answers::new(done("", "", 0, false))));
    let bridge = bridge(files, process, run_dir);
    bridge.prepare().expect("the shim");
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            bridge.serving(|| -> u32 {
                std::thread::sleep(std::time::Duration::from_millis(200));
                panic!("the client failed")
            });
        }));
        let _ = sender.send(outcome.is_err());
    });
    assert_eq!(receiver.recv_timeout(std::time::Duration::from_secs(10)), Ok(true), "the panic reached the caller instead of hanging");
}

#[test]
fn the_shim_has_a_deadline_and_gives_up_when_no_answer_comes() {
    let text = shim(3.0);
    assert!(text.contains("+ 3 ))") && text.contains("exit 124"), "{text}");
    assert!(shim(0.0).contains("+ 1 ))"));
    let run_dir = temp();
    let dir = format!("{run_dir}/inner-check");
    std::fs::create_dir_all(&dir).expect("a directory");
    std::fs::write(format!("{dir}/inner-check.sh"), shim(1.0)).expect("the shim");
    let started = std::time::Instant::now();
    let ran = std::process::Command::new("sh").arg(format!("{dir}/inner-check.sh")).output().expect("the shim runs");
    assert_eq!(ran.status.code(), Some(124), "{}", String::from_utf8_lossy(&ran.stderr));
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
    assert!(String::from_utf8_lossy(&ran.stderr).contains("no answer"));
    assert!(std::fs::read_dir(&dir).expect("the dir").flatten().all(|entry| !entry.file_name().to_string_lossy().starts_with("req-")), "its request is withdrawn");
}

/// Real files whose answer writes fail for one id.
struct NoAnswers {
    inner: SystemFiles,
    fail: &'static str,
}

impl Files for NoAnswers {
    fn read_text(&self, path: &str) -> Result<String, FsError> {
        self.inner.read_text(path)
    }
    fn write_atomic(&self, path: &str, content: &str) -> Result<(), FsError> {
        if path.contains(self.fail) {
            return Err(FsError { code: "ENOSPC".to_string(), message: "ENOSPC".to_string() });
        }
        self.inner.write_atomic(path, content)
    }
    fn mkdir_all(&self, path: &str) -> Result<(), FsError> {
        self.inner.mkdir_all(path)
    }
    fn create_exclusive(&self, path: &str) -> Result<bool, FsError> {
        self.inner.create_exclusive(path)
    }
    fn remove_file(&self, path: &str) -> Result<(), FsError> {
        self.inner.remove_file(path)
    }
    fn modified_ms(&self, path: &str) -> Option<i64> {
        self.inner.modified_ms(path)
    }
    fn exists(&self, path: &str) -> Result<bool, FsError> {
        self.inner.exists(path)
    }
    fn append(&self, path: &str, content: &str) -> Result<(), FsError> {
        self.inner.append(path, content)
    }
    fn stamp(&self, path: &str) -> Option<FileStamp> {
        self.inner.stamp(path)
    }
    fn write_private(&self, path: &str, content: &str) -> Result<(), FsError> {
        self.inner.write_private(path, content)
    }
    fn write_text(&self, path: &str, content: &str) -> Result<(), FsError> {
        self.inner.write_text(path, content)
    }
    fn temp_dir(&self, parent: &str, prefix: &str) -> Result<String, FsError> {
        self.inner.temp_dir(parent, prefix)
    }
    fn remove(&self, path: &str) -> Result<(), FsError> {
        self.inner.remove(path)
    }
    fn list_dir(&self, path: &str) -> Result<Vec<String>, FsError> {
        self.inner.list_dir(path)
    }
}

#[test]
fn an_answer_that_cannot_be_written_is_answered_with_an_exit_code_that_says_so() {
    let files = NoAnswers { inner: SystemFiles { cwd: "/".to_string() }, fail: ".out" };
    let run_dir = temp();
    let process = Answers::new(done("out", "", 0, false));
    let bridge = bridge(&files, &process, &run_dir);
    bridge.prepare().expect("the shim");
    let (answer, report) = bridge.serving(|| {
        let dir = format!("{run_dir}/inner-check");
        std::fs::write(format!("{dir}/req-w"), "").expect("a request");
        for _ in 0..200 {
            if let Ok(code) = std::fs::read_to_string(format!("{dir}/res-w.code")) {
                return code;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        "none".to_string()
    });
    assert_eq!(answer, CANNOT_ANSWER_EXIT.to_string());
    assert_eq!(report.last_exit_code, Some(CANNOT_ANSWER_EXIT), "the report says what the delegate was told");
}

#[test]
fn an_answer_is_written_beside_a_link_the_delegate_planted_not_through_it() {
    let files = SystemFiles { cwd: "/".to_string() };
    let run_dir = temp();
    let process = Answers::new(done("answer", "", 0, false));
    let bridge = bridge(&files, &process, &run_dir);
    bridge.prepare().expect("the shim");
    let dir = format!("{run_dir}/inner-check");
    let victim = format!("{run_dir}/victim.txt");
    std::fs::write(&victim, "keep").expect("a victim");
    std::os::unix::fs::symlink(&victim, format!("{dir}/res-l.out")).expect("a planted link");
    std::os::unix::fs::symlink(&victim, format!("{dir}/res-l.code")).expect("a planted link");
    let (answer, _) = bridge.serving(|| {
        std::fs::write(format!("{dir}/req-l"), "").expect("a request");
        // Until the gateway has answered, both names are still the delegate's links.
        for _ in 0..200 {
            let replaced = |name: &str| std::fs::symlink_metadata(format!("{dir}/{name}")).is_ok_and(|meta| !meta.file_type().is_symlink());
            if replaced("res-l.out") && replaced("res-l.code") {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        (std::fs::read_to_string(format!("{dir}/res-l.out")).unwrap_or_default(),)
    });
    assert_eq!(answer.0, "answer");
    assert_eq!(std::fs::read_to_string(&victim).expect("the victim"), "keep", "the link was replaced, not written through");
}

#[test]
fn a_running_check_tells_the_stall_policy_the_client_is_not_silent() {
    let files = SystemFiles { cwd: "/".to_string() };
    let run_dir = temp();
    let slow = SlowCheck;
    let beats = AtomicU32::new(0);
    let beat = || {
        beats.fetch_add(1, Ordering::SeqCst);
    };
    let mut bridge = bridge(&files, &slow, &run_dir);
    bridge.activity = Some(&beat);
    bridge.prepare().expect("the shim");
    let (answer, _) = bridge.serving(|| ask(&run_dir, "s"));
    assert_eq!(answer.1, "0");
    assert!(beats.load(Ordering::SeqCst) >= 2, "{} beats during a 1.5 s check", beats.load(Ordering::SeqCst));
}

/// A launcher whose check takes a second and a half.
struct SlowCheck;

impl Process for SlowCheck {
    fn resolve(&self, binary: &str) -> Option<String> {
        (binary == "agent-launcher").then(|| "/bin/agent-launcher".to_string())
    }
    fn exec(&self, _command: &str, _args: &[&str], _timeout_ms: Option<u64>) -> Result<ProcessResult, String> {
        Err("run".to_string())
    }
    fn run(&self, command: &ProcessCommand) -> Result<ProcessResult, String> {
        if !command.args.iter().any(|arg| arg == "--check") {
            std::thread::sleep(std::time::Duration::from_millis(1_500));
        }
        done("", "", 0, false)
    }
}

#[test]
fn a_directory_swapped_for_a_link_after_the_run_started_leads_nowhere_the_gateway_writes() {
    let files = SystemFiles { cwd: "/".to_string() };
    let run_dir = temp();
    let elsewhere = temp();
    let victim = format!("{elsewhere}/res-x.code");
    std::fs::write(format!("{elsewhere}/req-planted"), "").expect("a request the gateway must not touch");
    let process = Answers::new(done("ran", "", 0, false));
    let bridge = bridge(&files, &process, &run_dir);
    bridge.prepare().expect("the shim");
    let dir = format!("{run_dir}/inner-check");
    let (_, report) = bridge.serving(|| {
        // The delegate moves the directory away and puts a link to another place where it was.
        std::fs::rename(&dir, format!("{run_dir}/moved")).expect("move the directory");
        std::os::unix::fs::symlink(&elsewhere, &dir).expect("a link in its place");
        std::fs::write(format!("{dir}/req-x"), "").expect("a request through the link");
        std::thread::sleep(std::time::Duration::from_millis(600));
    });
    assert_eq!(report.runs, 0, "nothing is answered once the name leads elsewhere");
    assert!(process.asked.lock().expect("the asks").is_empty());
    assert!(!std::path::Path::new(&victim).exists(), "no answer was written where the link leads");
    assert!(std::path::Path::new(&format!("{elsewhere}/req-x")).exists() && std::path::Path::new(&format!("{elsewhere}/req-planted")).exists(), "and nothing there was removed");
}

#[test]
fn the_shim_names_each_request_with_a_random_id_and_an_answer_file_is_made_new() {
    let text = shim(60.0);
    assert!(text.contains("/dev/urandom"), "{text}");
    // An answer file that is already there (placed by the delegate) is replaced by the gateway's, never written through.
    let files = SystemFiles { cwd: "/".to_string() };
    let run_dir = temp();
    let process = Answers::new(done("real", "", 0, false));
    let bridge = bridge(&files, &process, &run_dir);
    bridge.prepare().expect("the shim");
    let dir = format!("{run_dir}/inner-check");
    let target = format!("{run_dir}/target.txt");
    std::fs::write(&target, "untouched").expect("a file");
    std::os::unix::fs::symlink(&target, format!("{dir}/res-p.out")).expect("a planted link at the answer's name");
    let (answer, _) = bridge.serving(|| ask(&run_dir, "p"));
    assert_eq!(answer.0, "real");
    assert_eq!(std::fs::read_to_string(&target).expect("the target"), "untouched");
}

#[test]
fn a_request_with_a_name_that_is_no_id_is_removed_and_not_answered() {
    let files = SystemFiles { cwd: "/".to_string() };
    let run_dir = temp();
    let process = Answers::new(done("", "", 0, false));
    let bridge = bridge(&files, &process, &run_dir);
    bridge.prepare().expect("the shim");
    let dir = format!("{run_dir}/inner-check");
    std::fs::write(format!("{dir}/req-has.a.dot"), "").expect("a request");
    let (_, report) = bridge.serving(|| {
        for _ in 0..400 {
            if !std::path::Path::new(&format!("{dir}/req-has.a.dot")).exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    });
    assert_eq!(report.runs, 0);
    assert!(process.asked.lock().expect("the asks").is_empty());
    assert!(!std::path::Path::new(&format!("{dir}/req-has.a.dot")).exists(), "the request is removed");
    assert!(!std::fs::read_dir(&dir).expect("the directory").any(|entry| entry.expect("an entry").file_name().to_string_lossy().starts_with("res-")));
}

#[test]
fn requests_past_the_refusals_are_removed_and_not_answered_at_all() {
    let files = SystemFiles { cwd: "/".to_string() };
    let run_dir = temp();
    let process = Answers::new(done("ok", "", 0, false));
    let bridge = bridge(&files, &process, &run_dir);
    bridge.prepare().expect("the shim");
    let dir = format!("{run_dir}/inner-check");
    let total = MAX_CHECKS + 50 + 3;
    let count = |name: &dyn Fn(u32) -> String| (0..total).filter(|n| std::path::Path::new(&name(*n)).exists()).count() as u32;
    // The answer files go when the run ends, so they are counted while it runs.
    let (answered, _) = bridge.serving(|| {
        for n in 0..total {
            std::fs::write(format!("{dir}/req-{n:04}"), "").expect("a request");
        }
        for _ in 0..400 {
            if count(&|n| format!("{dir}/req-{n:04}")) == 0 && count(&|n| format!("{dir}/res-{n:04}.code")) == MAX_CHECKS + 50 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        std::thread::sleep(std::time::Duration::from_millis(300));
        (count(&|n| format!("{dir}/req-{n:04}")), count(&|n| format!("{dir}/res-{n:04}.code")))
    });
    assert_eq!(answered, (0, MAX_CHECKS + 50), "every request is taken, and the three past the refusals get no answer");
}

#[test]
fn an_exit_code_that_cannot_be_written_is_the_last_the_delegate_could_be_told_and_it_gets_none() {
    let files = NoAnswers { inner: SystemFiles { cwd: "/".to_string() }, fail: ".code" };
    let run_dir = temp();
    let process = Answers::new(done("out", "", 0, false));
    let bridge = bridge(&files, &process, &run_dir);
    bridge.prepare().expect("the shim");
    let dir = format!("{run_dir}/inner-check");
    let (_, report) = bridge.serving(|| {
        std::fs::write(format!("{dir}/req-w"), "").expect("a request");
        // The output is written first, and the exit code that then cannot be written is the last thing the run does.
        for _ in 0..400 {
            if std::path::Path::new(&format!("{dir}/res-w.out")).exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        std::thread::sleep(std::time::Duration::from_millis(300));
    });
    assert_eq!(report.last_exit_code, Some(CANNOT_ANSWER_EXIT));
    assert!(!std::path::Path::new(&format!("{dir}/res-w.code")).exists());
}

#[test]
fn a_channel_directory_that_is_a_link_is_refused_when_the_run_starts() {
    let files = SystemFiles { cwd: "/".to_string() };
    let run_dir = temp();
    let elsewhere = temp();
    std::os::unix::fs::symlink(&elsewhere, format!("{run_dir}/inner-check")).expect("a planted link");
    let process = Answers::new(done("", "", 0, false));
    assert!(bridge(&files, &process, &run_dir).prepare().is_err());
}

#[test]
fn a_bridge_that_was_never_prepared_answers_nothing() {
    let files = SystemFiles { cwd: "/".to_string() };
    let process = Answers::new(done("", "", 0, false));
    let (value, report) = bridge(&files, &process, "/never/prepared").serving(|| 7);
    assert_eq!((value, report.runs, report.last_exit_code), (7, 0, None));
}
