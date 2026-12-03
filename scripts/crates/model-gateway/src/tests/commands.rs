//! What the goldens cannot reach in the commands: a ledger that reads once and then fails.

use super::scenarios::{FixedClock, Sandbox, FIXED_NOW};
use crate::adapters::fs::SystemFiles;
use crate::adapters::git::{SystemGit, TIMEOUT_MS};
use crate::adapters::process::SystemProcess;
use crate::cli::run_cli;
use crate::ports::{FileStamp, Files, FsError, LockTimings, Runtime};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};

/// The real files, except that the ledger can be read only so many times: then it fails as a disk would.
struct FlakyLedger {
    inner: SystemFiles,
    reads: AtomicUsize,
    readable: usize,
}

impl Files for FlakyLedger {
    fn write_text(&self, _path: &str, _content: &str) -> Result<(), FsError> {
        unreachable!("the test does not write text")
    }

    fn temp_dir(&self, _parent: &str, _prefix: &str) -> Result<String, FsError> {
        unreachable!("the test makes no temporary directory")
    }

    fn remove(&self, _path: &str) -> Result<(), FsError> {
        unreachable!("the test removes nothing")
    }

    fn read_text(&self, path: &str) -> Result<String, FsError> {
        if path.ends_with("ledger.jsonl") {
            let reads = self.reads.fetch_add(1, Ordering::SeqCst) + 1;
            if reads > self.readable {
                return Err(FsError { code: "EIO".into(), message: "EIO: i/o error, read".into() });
            }
        }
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
}

fn runtime(sandbox: &Sandbox, readable: usize) -> Runtime {
    let root = sandbox.text();
    std::fs::create_dir_all(format!("{root}/home")).expect("home");
    let env = HashMap::from([
        ("HOME".to_string(), format!("{root}/home")),
        ("XDG_STATE_HOME".to_string(), format!("{root}/state")),
        ("PATH".to_string(), std::env::var("PATH").unwrap_or_default()),
    ]);
    Runtime {
        clock: Box::new(FixedClock(FIXED_NOW)),
        files: Box::new(FlakyLedger { inner: SystemFiles { cwd: root.clone() }, reads: AtomicUsize::new(0), readable }),
        lock: LockTimings::default(),
        process: Box::new(SystemProcess { env: env.clone() }),
        git: Box::new(SystemGit { env: env.clone(), timeout_ms: TIMEOUT_MS }),
        env,
        defaults: crate::SHIPPED_DEFAULTS.to_string(),
        defaults_path: "defaults.json".to_string(),
        routing: crate::SHIPPED_ROUTING.to_string(),
    }
}

fn grant_write_input() -> Vec<String> {
    let input = r#"{"workflow":"w","client":"codex","cap_usd":2,"question":"q","answer":"a"}"#;
    ["grant", "write", "--json", input].iter().map(|word| word.to_string()).collect()
}

#[test]
fn a_ledger_that_fails_after_the_grant_was_written_is_a_warning_not_an_error() {
    // Reads of the ledger in order: the settle (two), the standing-grant check, then the report.
    let sandbox = Sandbox::new();
    let result = run_cli(&grant_write_input(), &runtime(&sandbox, 3));
    assert_eq!(result.exit_code, 0, "{}", result.stderr);
    assert!(result.stdout.contains("\"room\": null"), "{}", result.stdout);
    assert!(result.stdout.contains("\"warning\": \"the grant is written, but the ledger could not be read, so what it has left is unknown: EIO: i/o error, read\""), "{}", result.stdout);
    let written = std::fs::read_to_string(format!("{}/home/.config/agent-kit/model-gateway-grants.json", sandbox.text())).expect("the grant was written");
    assert!(written.contains("\"cap_usd\": 2"));
}

#[test]
fn a_ledger_that_cannot_be_read_before_the_write_refuses_it() {
    let sandbox = Sandbox::new();
    let result = run_cli(&grant_write_input(), &runtime(&sandbox, 2));
    assert_eq!(result.exit_code, 1);
    assert!(result.stdout.contains("\"code\":\"ledger-unreadable\""), "{}", result.stdout);
    assert!(result.stdout.contains("a standing grant cannot be ruled out and no grant is written: EIO: i/o error, read"), "{}", result.stdout);
    assert!(!std::path::Path::new(&format!("{}/home/.config/agent-kit/model-gateway-grants.json", sandbox.text())).exists());
}

#[test]
fn models_with_no_arguments_is_models_with_an_empty_object_and_free_alone_filters() {
    let sandbox = Sandbox::new();
    let runtime = super::catalog::sandbox_runtime(&sandbox, None);
    let bare = super::catalog::cli(&runtime, &["models"]);
    let empty = super::catalog::cli(&runtime, &["models", "--json", "{}"]);
    assert_eq!(bare.exit_code, 0, "{}", bare.stdout);
    assert_eq!(bare.stdout, empty.stdout);
    assert!(bare.stdout.contains("\"status\": \"ok\""), "{}", bare.stdout);
    assert_eq!(super::catalog::cli(&runtime, &["models", "--free"]).exit_code, 0);
    // Anything else that is not one of --json or --input is still refused, and says no arguments is allowed.
    let refused = super::catalog::cli(&runtime, &["models", "extra"]);
    assert_eq!(refused.exit_code, 1);
    assert!(refused.stdout.contains("models takes one of --json '<object>' or --input <file>, or no arguments"), "{}", refused.stdout);
}

#[test]
fn claude_personal_is_available_only_when_claude_is_installed_and_the_personal_profile_has_a_login_of_its_own() {
    use crate::claude_accounts::{available, personal_dir};
    let machine = super::machine::Machine::new(crate::SHIPPED_DEFAULTS);
    machine.process.install("claude");
    let (process, files, env) = (machine.runtime.process.as_ref(), machine.runtime.files.as_ref(), &machine.runtime.env);
    assert!(available(process, files, env, 0, "claude", "claude"));
    // No login of the personal profile: the work account's login does not make the personal client available.
    machine.write_at(&format!("{}/.claude/.credentials.json", env["HOME"]), r#"{"claudeAiOauth":{"accessToken":"work"}}"#);
    assert!(!available(process, files, env, 0, "claude-personal", "claude"));
    machine.write_at(&format!("{}/.credentials.json", personal_dir(env).expect("a home")), r#"{"claudeAiOauth":{"accessToken":"personal"}}"#);
    assert!(available(process, files, env, 0, "claude-personal", "claude"));
    // Not installed: neither.
    assert!(!available(process, files, env, 0, "claude-personal", "claude-not-here"));
}

#[test]
fn claude_personal_with_an_expired_login_is_unavailable_and_says_why() {
    use crate::claude_accounts::{available, personal_dir, unavailable_reason};
    let machine = super::machine::Machine::new(crate::SHIPPED_DEFAULTS);
    machine.process.install("claude");
    let (process, files, env) = (machine.runtime.process.as_ref(), machine.runtime.files.as_ref(), &machine.runtime.env);
    let login = |expires: &str| format!(r#"{{"claudeAiOauth":{{"accessToken":"personal","expiresAt":{expires}}}}}"#);
    let file = format!("{}/.credentials.json", personal_dir(env).expect("a home"));
    machine.write_at(&file, &login("1000"));
    assert!(!available(process, files, env, 2000, "claude-personal", "claude"));
    let reason = unavailable_reason(process, files, env, 2000, "claude-personal", "claude").expect("a reason");
    assert!(reason.contains("expired"), "{reason}");
    // The work account is untouched by it, and a login that has not lapsed is available.
    assert!(available(process, files, env, 2000, "claude", "claude"));
    assert!(available(process, files, env, 500, "claude-personal", "claude"));
    machine.write_at(&file, &login("\"soon\""));
    assert!(!available(process, files, env, 500, "claude-personal", "claude"));
    machine.write_at(&file, &login("9999999999999"));
    assert!(available(process, files, env, 2000, "claude-personal", "claude"));
}

/// A `security` whose keychain item the test chooses: `-w` prints `shown`, and every call ends with `exit`.
struct Keychain {
    shown: &'static str,
    exit: i32,
}

impl crate::ports::Process for Keychain {
    fn resolve(&self, binary: &str) -> Option<String> {
        Some(format!("/bin/{binary}"))
    }

    fn exec(&self, command: &str, args: &[&str], _timeout_ms: Option<u64>) -> Result<crate::ports::ProcessResult, String> {
        assert_eq!(command, "/usr/bin/security");
        let stdout = if args.contains(&"-w") { self.shown.to_string() } else { String::new() };
        Ok(crate::ports::ProcessResult { stdout, stderr: String::new(), exit_code: self.exit, timed_out: false })
    }

    fn run(&self, _command: &crate::ports::ProcessCommand) -> Result<crate::ports::ProcessResult, String> {
        unreachable!("the test runs no launch")
    }
}

#[test]
fn the_personal_login_is_read_from_its_keychain_item_first_and_an_item_that_holds_no_login_still_exists() {
    use crate::claude_accounts::{personal_login, LoginState};
    let machine = super::machine::Machine::new(crate::SHIPPED_DEFAULTS);
    let mut env = machine.runtime.env.clone();
    env.insert("USER".to_string(), "me".to_string());
    let files = machine.runtime.files.as_ref();
    let state = |shown: &'static str, exit: i32| personal_login(&Keychain { shown, exit }, files, &env, 2000);
    assert_eq!(state(r#"{"claudeAiOauth":{"accessToken":"t","expiresAt":9999999999999}}"#, 0), LoginState::Valid);
    assert_eq!(state(r#"{"claudeAiOauth":{"accessToken":"t","expiresAt":1000}}"#, 0), LoginState::Expired);
    // An item that holds no login the gateway can read is still a login that is there, to be read by the client.
    assert_eq!(state("not a login", 0), LoginState::Valid);
    // No item, and no credentials file either: there is no login.
    assert_eq!(state("", 44), LoginState::Missing);
    // A `security` that cannot be started (no keychain, as on Linux) is no item either.
    assert_eq!(personal_login(machine.runtime.process.as_ref(), files, &env, 2000), LoginState::Missing);
}
