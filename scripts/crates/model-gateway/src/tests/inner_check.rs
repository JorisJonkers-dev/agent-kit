//! Tests for the inner check's bridge: the shim the delegate runs, the gateway's answers to it, and the files
//! each client's configuration gets so it may run that one command and no other.

use crate::adapters::fs::SystemFiles;
use crate::adapters::clock::SystemClock;
use crate::inner_check::{command_of, note, refuse_unsupported, shim_path, supports, vibe_agent, Bridge, InnerCheckReport, CANNOT_START_EXIT, TIMED_OUT_EXIT};
use crate::json::{self, Value};
use crate::ports::{FileStamp, Files, FsError, Process, ProcessCommand, ProcessResult};
use crate::run_home::opencode_with_inner_check;
use std::sync::Mutex;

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
    fn resolve(&self, _binary: &str) -> Option<String> {
        None
    }

    fn exec(&self, _command: &str, _args: &[&str], _timeout_ms: Option<u64>) -> Result<ProcessResult, String> {
        Err("a check goes through run".to_string())
    }

    fn run(&self, command: &ProcessCommand) -> Result<ProcessResult, String> {
        self.asked.lock().expect("the asks").push(command.clone());
        self.result.clone()
    }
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
    panic!("no answer to {id}");
}

fn bridge<'a>(files: &'a dyn Files, process: &'a dyn Process, run_dir: &'a str) -> Bridge<'a> {
    Bridge { files, process, clock: &SystemClock, command: "cargo check", run_dir, work_dir: "/work", time_limit_s: 600.0 }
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
    assert!(agent.contains("allowlist = [\"sh /x\"]") && agent.contains("\"bash\"]"), "{agent}");
    assert!(!agent.to_lowercase().contains("mcp ") && !agent.contains("model-gateway") && agent.contains("enable_subagents = false"));
}

#[test]
fn the_vibe_agent_is_the_write_agent_setup_installs_with_one_more_tool() {
    let installed = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../registry/generated/vibe/agents/delegate-write.toml")).expect("the generated agent");
    let body = |text: &str| -> Vec<String> {
        text.lines().filter(|line| !line.starts_with('#') && !line.starts_with("display_name") && !line.starts_with("description") && !line.is_empty()).map(str::to_string).collect()
    };
    let mut want = body(&installed);
    want.retain(|line| !line.starts_with("enabled_tools"));
    let mut got = body(&vibe_agent("sh /x"));
    got.retain(|line| !line.starts_with("enabled_tools") && !line.starts_with("[tools.bash]") && !line.starts_with("permission = \"ask\"") && !line.starts_with("allowlist"));
    assert_eq!(got, want);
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
    assert_eq!(asked[0].command, "sh");
    assert_eq!(asked[0].args, ["-c", "cargo check"]);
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
    let (value, report) = bridge.serving(|| 7);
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
    let (answer, _) = bridge(&files, &broken, &run_dir).serving(|| ask(&run_dir, "u"));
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
        r#"{"permissions":[{"action":"*","resource":"*","effect":"deny"}],"permission":{"*":"deny","bash":"deny"},"tools":{"bash":false,"task":false},"autoupdate":false}"#,
    )
    .expect("JSON");
    let changed = json::compact(&opencode_with_inner_check(&config, "sh /x"));
    assert!(changed.contains(r#"{"action":"bash","resource":"sh /x","effect":"allow"}"#), "{changed}");
    assert!(changed.contains(r#""bash":{"*":"deny","sh /x":"allow"}"#), "{changed}");
    assert!(changed.contains(r#""bash":true"#) && changed.contains(r#""task":false"#) && changed.contains(r#""autoupdate":false"#), "{changed}");
    assert!(!changed.contains("mcp"));
    // Anything that is not a config object is left as it is.
    assert_eq!(opencode_with_inner_check(&Value::Null, "sh /x"), Value::Null);
}
