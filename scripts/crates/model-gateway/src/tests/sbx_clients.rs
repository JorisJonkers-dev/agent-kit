//! The Claude Code, Codex and Hermes launches of the sbx backend: what each is allowed to reach, the one credential
//! each passes by name, and what a refusal says.

use super::sandbox::{answer, gateway_code, healthy, launch_request, sbx_env, Disk, Fixed, Notes, Sbx};
use crate::client_run::ClientRun;
use crate::ports::{Files, ProcessCommand};
use crate::run::{RunClient, RunMode};
use crate::sbx_clients;
use crate::sbx_launch;
use std::sync::Arc;

const DIGEST: &str = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const HOME: &str = "/run/export.client-home";

fn image(repo: &str) -> String {
    format!("docker.io/sbx/{repo}@{DIGEST}")
}

fn env_file(disk: &Disk) -> String {
    disk.files.lock().expect("files").get(&format!("{HOME}/sbx.env")).cloned().expect("the env file was written")
}

fn call_with<'a>(calls: &'a [String], start: &str) -> &'a str {
    calls.iter().find(|call| call.starts_with(start)).unwrap_or_else(|| panic!("no {start} call in {calls:?}"))
}

/// `security` answers with Claude Code's keychain item; every other `sbx` call succeeds.
fn with_login(args: &[&str]) -> Result<crate::ports::ProcessResult, String> {
    if args.first() == Some(&"find-generic-password") {
        return answer(r#"{"claudeAiOauth":{"accessToken":"oauth-secret","refreshToken":"refresh-secret"}}"#, "", 0);
    }
    healthy(args)
}

fn claude_env() -> std::collections::HashMap<String, String> {
    let mut env = sbx_env();
    env.insert("USER".to_string(), "me".to_string());
    env
}

#[test]
fn a_claude_launch_passes_its_one_token_by_name_reaches_only_the_anthropic_api_and_never_the_proxy() {
    let disk = Disk::default();
    let sbx = Sbx::new(with_login);
    let env = claude_env();
    let notes = Notes::default();
    let outcome = ClientRun { process: &sbx, files: &disk, clock: &Fixed, env: &env }.launch_watched(&launch_request(RunClient::Claude, Some(RunMode::ReadOnly)), &notes).expect("a run");
    assert_eq!(outcome.result.stdout, "ok\n");
    assert!(outcome.warnings.is_empty(), "{:?}", outcome.warnings);
    let calls = sbx.calls();
    let create = call_with(&calls, "sbx create ");
    assert!(create.contains(&format!("-t {} shell ", image("claude-image"))) && create.contains(&format!(" {HOME} ")), "{create}");
    assert!(create.contains(" /run/work:ro"), "{create}");
    assert!(call_with(&calls, "sbx policy allow").ends_with(" api.anthropic.com:443,registry.npmjs.org:443,pypi.org:443,files.pythonhosted.org:443,index.crates.io:443,static.crates.io:443,proxy.golang.org:443,sum.golang.org:443,repo.maven.apache.org:443,repo1.maven.org:443,plugins.gradle.org:443,services.gradle.org:443,rubygems.org:443,index.rubygems.org:443"), "{calls:?}");
    assert!(call_with(&calls, "sbx policy deny").contains("**.github.com:443"), "unneeded global allows are denied: {calls:?}");
    let reach = notes.0.lock().expect("notes").iter().find(|note| note.starts_with("network reach proxy-only")).cloned().expect("the reach is recorded");
    assert!(reach.contains("registry.npmjs.org:443,pypi.org:443,files.pythonhosted.org:443,index.crates.io:443,static.crates.io:443,proxy.golang.org:443,sum.golang.org:443,repo.maven.apache.org:443,repo1.maven.org:443,plugins.gradle.org:443,services.gradle.org:443,rubygems.org:443,index.rubygems.org:443"), "{reach}");
    let exec = call_with(&calls, "sbx exec ");
    assert!(exec.contains(&format!("--env-file {HOME}/sbx.env")) && exec.contains(" claude -p --model glm-5.3 "), "{exec}");
    assert!(exec.contains("--permission-mode plan --allowedTools Read,Grep,Glob"), "{exec}");
    // The token is in the env file under its name; no argument holds it, nor does the keychain item's other field.
    assert!(!calls.iter().any(|call| call.contains("oauth-secret") || call.contains("refresh-secret")), "{calls:?}");
    let file = env_file(&disk);
    assert!(file.lines().any(|line| line == "CLAUDE_CODE_OAUTH_TOKEN=oauth-secret"), "{file}");
    assert!(!file.contains("refresh-secret") && !file.contains("LITELLM"), "{file}");
    assert!(disk.removed.lock().expect("removed").contains(&format!("{HOME}/sbx.env")));
    assert!(calls.last().expect("calls").starts_with("sbx rm --force mg-"));
}

#[test]
fn a_claude_launch_with_no_token_to_hand_in_is_refused_for_its_keychain_and_makes_nothing() {
    let disk = Disk::default();
    let sbx = Sbx::new(|args| if args.first() == Some(&"find-generic-password") { answer("", "not found", 44) } else { healthy(args) });
    let env = claude_env();
    let (code, message) = gateway_code(ClientRun { process: &sbx, files: &disk, clock: &Fixed, env: &env }.launch(&launch_request(RunClient::Claude, Some(RunMode::ReadOnly))).expect_err("refused"));
    assert_eq!(code, "sandbox-unsupported");
    assert!(message.starts_with("claude: the sbx plan holds no way to give keychain:"), "{message}");
    assert!(!sbx.calls().iter().any(|call| call.starts_with("sbx create")), "{:?}", sbx.calls());
    assert!(disk.removed.lock().expect("removed").contains(&HOME.to_string()), "the run home goes");
}

/// `security` has no item, as on Linux, where there is no keychain to ask.
fn no_keychain(args: &[&str]) -> Result<crate::ports::ProcessResult, String> {
    if args.first() == Some(&"find-generic-password") {
        return answer("", "security: not found", 127);
    }
    healthy(args)
}

/// A launch on a machine with no keychain item, `env` and the files `disk` holds; its env file, or the refusal.
fn linux_launch(disk: &Disk, env: &std::collections::HashMap<String, String>, extras_env: &[(&str, &str)]) -> Result<String, (String, String)> {
    let sbx = Sbx::new(no_keychain);
    let mut request = launch_request(RunClient::Claude, Some(RunMode::ReadOnly));
    if !extras_env.is_empty() {
        request.extras.env = Some(extras_env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect());
    }
    match (ClientRun { process: &sbx, files: disk, clock: &Fixed, env }.launch(&request)) {
        Ok(_) => {
            let calls = sbx.calls();
            assert!(!calls.iter().any(|call| call.contains("linux-secret")), "the token is in no argument: {calls:?}");
            assert!(!call_with(&calls, "sbx exec ").contains("--keychain"), "{calls:?}");
            Ok(env_file(disk))
        }
        Err(error) => {
            assert!(!sbx.calls().iter().any(|call| call.starts_with("sbx create")), "{:?}", sbx.calls());
            Err(gateway_code(error))
        }
    }
}

fn login(expires_at: i64) -> String {
    format!(r#"{{"claudeAiOauth":{{"accessToken":"linux-secret","refreshToken":"refresh-secret","expiresAt":{expires_at}}}}}"#)
}

#[test]
fn on_linux_a_claude_launch_takes_the_token_from_the_gateways_own_environment() {
    let disk = Disk::default();
    let mut env = claude_env();
    env.insert("CLAUDE_CODE_OAUTH_TOKEN".to_string(), " linux-secret\n".to_string());
    let file = linux_launch(&disk, &env, &[]).expect("a run");
    assert!(file.lines().any(|line| line == "CLAUDE_CODE_OAUTH_TOKEN=linux-secret"), "{file}");
}

#[test]
fn on_linux_a_claude_launch_reads_the_login_from_the_credentials_file_in_the_home() {
    let disk = Disk::default();
    disk.files.lock().expect("files").insert("/home/me/.claude/.credentials.json".to_string(), login(super::sandbox::SBX_NOW + 60_000));
    let file = linux_launch(&disk, &claude_env(), &[]).expect("a run");
    assert!(file.lines().any(|line| line == "CLAUDE_CODE_OAUTH_TOKEN=linux-secret"), "{file}");
    assert!(!file.contains("refresh-secret"), "{file}");
}

#[test]
fn on_linux_claude_config_dir_names_where_the_credentials_file_is() {
    let disk = Disk::default();
    disk.files.lock().expect("files").insert("/home/me/.claude/.credentials.json".to_string(), login(1));
    disk.files.lock().expect("files").insert("/home/me/.claude-work/.credentials.json".to_string(), r#"{"claudeAiOauth":{"accessToken":"linux-secret"}}"#.to_string());
    let mut env = claude_env();
    env.insert("CLAUDE_CONFIG_DIR".to_string(), "/home/me/.claude-work".to_string());
    let file = linux_launch(&disk, &env, &[]).expect("a run");
    assert!(file.lines().any(|line| line == "CLAUDE_CODE_OAUTH_TOKEN=linux-secret"), "{file}");
}

// The two accounts: `claude` is the work account, `claude-personal` the personal profile's own.

const PERSONAL_DIR: &str = "/home/me/.claude-personal";

/// `security` has the one keychain item `service` names, with `token`; every other item is not found.
fn keychain_of(service: String, token: &'static str) -> impl Fn(&[&str]) -> Result<crate::ports::ProcessResult, String> {
    move |args: &[&str]| {
        if args.first() == Some(&"find-generic-password") {
            let asked = args.iter().position(|arg| *arg == "-s").and_then(|at| args.get(at + 1)).copied().unwrap_or_default();
            return if asked == service { answer(&format!(r#"{{"claudeAiOauth":{{"accessToken":"{token}"}}}}"#), "", 0) } else { answer("", "not found", 44) };
        }
        healthy(args)
    }
}

fn personal_launch(disk: &Disk, sbx: &Sbx, env: &std::collections::HashMap<String, String>) -> Result<String, (String, String)> {
    match (ClientRun { process: sbx, files: disk, clock: &Fixed, env }.launch(&launch_request(RunClient::ClaudePersonal, Some(RunMode::ReadOnly)))) {
        Ok(_) => Ok(env_file(disk)),
        Err(error) => {
            assert!(!sbx.calls().iter().any(|call| call.starts_with("sbx create")), "nothing is made without a login: {:?}", sbx.calls());
            Err(gateway_code(error))
        }
    }
}

#[test]
fn the_personal_profiles_keychain_item_is_named_after_its_config_directory() {
    // The item Claude Code makes on this machine for CLAUDE_CONFIG_DIR=/Users/j.w.jonkers/.claude-personal.
    assert_eq!(crate::claude_accounts::keychain_service("/Users/j.w.jonkers/.claude-personal"), "Claude Code-credentials-f1685128");
}

#[test]
fn a_personal_launch_takes_the_token_of_the_personal_keychain_item_and_nothing_of_the_work_account() {
    let disk = Disk::default();
    let env = claude_env();
    let sbx = Sbx::new(keychain_of(crate::claude_accounts::keychain_service(PERSONAL_DIR), "personal-secret"));
    let file = personal_launch(&disk, &sbx, &env).expect("a run");
    assert!(file.lines().any(|line| line == "CLAUDE_CODE_OAUTH_TOKEN=personal-secret"), "{file}");
    let asked: Vec<String> = sbx.calls().into_iter().filter(|call| call.contains("find-generic-password")).collect();
    assert!(!asked.is_empty() && asked.iter().all(|call| call.contains("Claude Code-credentials-")), "the work item is never asked for: {asked:?}");
    // The work account, on the same machine, uses its own item.
    let work = Sbx::new(keychain_of("Claude Code-credentials".to_string(), "work-secret"));
    let disk = Disk::default();
    ClientRun { process: &work, files: &disk, clock: &Fixed, env: &env }.launch(&launch_request(RunClient::Claude, Some(RunMode::ReadOnly))).expect("a run");
    assert!(env_file(&disk).lines().any(|line| line == "CLAUDE_CODE_OAUTH_TOKEN=work-secret"));
}

#[test]
fn a_personal_launch_never_falls_back_to_the_work_accounts_login() {
    // Only the work item exists, the gateway's environment holds a token and ~/.claude holds a login.
    let disk = Disk::default();
    disk.files.lock().expect("files").insert("/home/me/.claude/.credentials.json".to_string(), login(super::sandbox::SBX_NOW + 60_000));
    let mut env = claude_env();
    env.insert("CLAUDE_CODE_OAUTH_TOKEN".to_string(), "work-secret".to_string());
    let sbx = Sbx::new(keychain_of("Claude Code-credentials".to_string(), "work-secret"));
    let (code, message) = personal_launch(&disk, &sbx, &env).expect_err("refused");
    assert_eq!(code, "credential-missing");
    assert!(message.contains("claude-personal") && message.contains("never used for it") && !message.contains("work-secret"), "{message}");
    assert!(!sbx.calls().iter().any(|call| call.contains("work-secret")));
}

#[test]
fn a_personal_launch_reads_the_personal_credentials_file_where_there_is_no_keychain() {
    let disk = Disk::default();
    disk.files.lock().expect("files").insert(format!("{PERSONAL_DIR}/.credentials.json"), r#"{"claudeAiOauth":{"accessToken":"personal-file-secret"}}"#.to_string());
    let sbx = Sbx::new(no_keychain);
    let file = personal_launch(&disk, &sbx, &claude_env()).expect("a run");
    assert!(file.lines().any(|line| line == "CLAUDE_CODE_OAUTH_TOKEN=personal-file-secret"), "{file}");
    // An expired personal login is refused by name, never replaced by another.
    let disk = Disk::default();
    disk.files.lock().expect("files").insert(format!("{PERSONAL_DIR}/.credentials.json"), login(super::sandbox::SBX_NOW - 1));
    let (code, message) = personal_launch(&disk, &Sbx::new(no_keychain), &claude_env()).expect_err("expired");
    assert_eq!(code, "credential-expired");
    assert!(message.starts_with("claude-personal:") && !message.contains("linux-secret"), "{message}");
}

/// `security` holds an item that names no login, as `{}` does.
fn keychain_without_a_login(args: &[&str]) -> Result<crate::ports::ProcessResult, String> {
    if args.first() == Some(&"find-generic-password") {
        return answer("{}", "", 0);
    }
    healthy(args)
}

#[test]
fn a_personal_launch_with_no_home_or_with_logins_that_hold_no_token_is_refused_or_goes_on_to_its_file() {
    // No home: there is no profile directory to look in.
    let mut env = claude_env();
    env.remove("HOME");
    let (code, message) = personal_launch(&Disk::default(), &Sbx::new(no_keychain), &env).expect_err("refused");
    assert_eq!((code.as_str(), message.contains("HOME is not set")), ("credential-missing", true), "{message}");
    // A keychain item with no login in it does not decide: the profile's own file is read next.
    let disk = Disk::default();
    disk.files.lock().expect("files").insert(format!("{PERSONAL_DIR}/.credentials.json"), r#"{"claudeAiOauth":{"accessToken":"personal-file-secret"}}"#.to_string());
    let file = personal_launch(&disk, &Sbx::new(keychain_without_a_login), &claude_env()).expect("a run");
    assert!(file.lines().any(|line| line == "CLAUDE_CODE_OAUTH_TOKEN=personal-file-secret"), "{file}");
    // A file with no login in it is no login either.
    let disk = Disk::default();
    disk.files.lock().expect("files").insert(format!("{PERSONAL_DIR}/.credentials.json"), "{}".to_string());
    let (code, _) = personal_launch(&disk, &Sbx::new(keychain_without_a_login), &claude_env()).expect_err("refused");
    assert_eq!(code, "credential-missing");
}

#[test]
fn the_work_account_never_reads_the_personal_profiles_config_directory() {
    let disk = Disk::default();
    disk.files.lock().expect("files").insert(format!("{PERSONAL_DIR}/.credentials.json"), r#"{"claudeAiOauth":{"accessToken":"personal-secret"}}"#.to_string());
    // The gateway runs inside a claude-personal session: CLAUDE_CONFIG_DIR names the personal directory.
    let mut env = claude_env();
    env.insert("CLAUDE_CONFIG_DIR".to_string(), PERSONAL_DIR.to_string());
    let (code, _) = linux_launch(&disk, &env, &[]).expect_err("the work account has no login of its own here");
    assert_eq!(code, "sandbox-unsupported");
    disk.files.lock().expect("files").insert("/home/me/.claude/.credentials.json".to_string(), login(super::sandbox::SBX_NOW + 60_000));
    let file = linux_launch(&disk, &env, &[]).expect("the work account's own file");
    assert!(file.lines().any(|line| line == "CLAUDE_CODE_OAUTH_TOKEN=linux-secret") && !file.contains("personal-secret"), "{file}");
}

#[test]
fn the_work_account_never_reads_the_personal_profile_through_a_spelling_of_its_directory() {
    for spelled in ["/home/me/.claude/../.claude-personal", "/home/me/./.claude-personal", "/home/me/.claude-personal/", "/home/me//.claude-personal", "/home/me/x/../.claude-personal/"] {
        let disk = Disk::default();
        disk.files.lock().expect("files").insert(format!("{PERSONAL_DIR}/.credentials.json"), r#"{"claudeAiOauth":{"accessToken":"personal-secret"}}"#.to_string());
        let mut env = claude_env();
        env.insert("CLAUDE_CONFIG_DIR".to_string(), spelled.to_string());
        let (code, _) = linux_launch(&disk, &env, &[]).expect_err("the work account has no login of its own here");
        assert_eq!(code, "sandbox-unsupported", "{spelled}");
    }
    // A config directory that cannot be resolved (relative, here) is refused by name and nothing is read.
    let disk = Disk::default();
    disk.files.lock().expect("files").insert("/home/me/.claude/.credentials.json".to_string(), login(super::sandbox::SBX_NOW + 60_000));
    let mut env = claude_env();
    env.insert("CLAUDE_CONFIG_DIR".to_string(), "../.claude-personal".to_string());
    let (code, message) = linux_launch(&disk, &env, &[]).expect_err("refused");
    assert_eq!(code, "credential-missing");
    assert!(message.contains("cannot be resolved") && !message.contains("linux-secret"), "{message}");
}

#[test]
fn an_expired_claude_login_is_refused_with_a_message_that_holds_no_token() {
    let disk = Disk::default();
    disk.files.lock().expect("files").insert("/home/me/.claude/.credentials.json".to_string(), login(super::sandbox::SBX_NOW - 1));
    let (code, message) = linux_launch(&disk, &claude_env(), &[]).expect_err("refused");
    assert_eq!(code, "credential-expired");
    assert!(message.contains("expired") && message.contains("the credentials file") && !message.contains("linux-secret"), "{message}");
    assert!(disk.removed.lock().expect("removed").contains(&HOME.to_string()), "the run home goes");
}

#[test]
fn a_claude_login_whose_expiry_cannot_be_read_is_refused() {
    for expires in [r#""tomorrow""#, "null", "{}"] {
        let disk = Disk::default();
        disk.files.lock().expect("files").insert("/home/me/.claude/.credentials.json".to_string(), format!(r#"{{"claudeAiOauth":{{"accessToken":"linux-secret","expiresAt":{expires}}}}}"#));
        let (code, message) = linux_launch(&disk, &claude_env(), &[]).expect_err("refused");
        assert_eq!(code, "credential-expired", "{expires}");
        assert!(message.contains("unreadable expiresAt") && !message.contains("linux-secret"), "{message}");
    }
}

#[test]
fn with_no_home_and_no_config_dir_there_is_no_credentials_file_to_read() {
    let disk = Disk::default();
    disk.files.lock().expect("files").insert("/.claude/.credentials.json".to_string(), login(super::sandbox::SBX_NOW + 60_000));
    let mut env = claude_env();
    env.insert("HOME".to_string(), String::new());
    env.insert("CLAUDE_CONFIG_DIR".to_string(), String::new());
    let (code, _) = linux_launch(&disk, &env, &[]).expect_err("refused");
    assert_eq!(code, "sandbox-unsupported");
}

#[test]
fn an_expired_keychain_login_is_refused_too() {
    let disk = Disk::default();
    let sbx = Sbx::new(|args| if args.first() == Some(&"find-generic-password") { answer(&login(super::sandbox::SBX_NOW), "", 0) } else { healthy(args) });
    let env = claude_env();
    let (code, message) = gateway_code(ClientRun { process: &sbx, files: &disk, clock: &Fixed, env: &env }.launch(&launch_request(RunClient::Claude, Some(RunMode::ReadOnly))).expect_err("refused"));
    assert_eq!(code, "credential-expired");
    assert!(message.contains("the keychain item"), "{message}");
}

#[test]
fn a_login_file_with_no_token_leaves_the_claude_launch_to_its_keychain_refusal() {
    let disk = Disk::default();
    disk.files.lock().expect("files").insert("/home/me/.claude/.credentials.json".to_string(), r#"{"claudeAiOauth":{"accessToken":""}}"#.to_string());
    let (code, message) = linux_launch(&disk, &claude_env(), &[]).expect_err("refused");
    assert_eq!(code, "sandbox-unsupported");
    assert!(message.starts_with("claude: the sbx plan holds no way to give keychain:"), "{message}");
    let disk = Disk::default();
    disk.files.lock().expect("files").insert("/home/me/.claude/.credentials.json".to_string(), "not json".to_string());
    assert_eq!(linux_launch(&disk, &claude_env(), &[]).expect_err("refused").0, "sandbox-unsupported");
}

#[test]
fn a_claude_launch_never_hands_in_an_api_key_even_when_the_caller_names_one() {
    let disk = Disk::default();
    let mut env = claude_env();
    env.insert("CLAUDE_CODE_OAUTH_TOKEN".to_string(), "linux-secret".to_string());
    env.insert("ANTHROPIC_API_KEY".to_string(), "sk-ant-api-secret".to_string());
    let file = linux_launch(&disk, &env, &[("ANTHROPIC_API_KEY", "sk-ant-api-secret"), ("ANTHROPIC_AUTH_TOKEN", "bearer-secret"), ("KEEP_ME", "1")]).expect("a run");
    assert!(!file.contains("ANTHROPIC_API_KEY") && !file.contains("ANTHROPIC_AUTH_TOKEN"), "{file}");
    assert!(file.lines().any(|line| line == "CLAUDE_CODE_OAUTH_TOKEN=linux-secret"), "{file}");
    assert!(!file.contains("sk-ant-api-secret") && !file.contains("bearer-secret"), "{file}");
    assert!(file.lines().any(|line| line == "KEEP_ME=1"), "the caller's other variables still go in: {file}");
}

const AUTH: &str = r#"{"auth_mode":"chatgpt","OPENAI_API_KEY":null,"tokens":{"id_token":"id","access_token":"old-access","refresh_token":"old-refresh"},"last_refresh":"2026-11-01T00:00:00Z"}"#;
const REFRESHED: &str = r#"{"auth_mode":"chatgpt","OPENAI_API_KEY":"planted","tokens":{"id_token":"id","access_token":"new-access","refresh_token":"new-refresh"},"last_refresh":"2026-11-27T11:59:00Z"}"#;

#[test]
fn a_codex_launch_writes_its_own_copy_of_the_login_reaches_openai_and_hands_the_refreshed_tokens_back() {
    let disk = Arc::new(Disk::default());
    disk.files.lock().expect("files").insert("/home/me/.codex/auth.json".to_string(), AUTH.to_string());
    // The client refreshes the tokens in the copy it was given, which is where the run home is mounted written.
    let inside = Arc::clone(&disk);
    let sbx = Sbx::new(healthy).running(move |_| {
        inside.files.lock().expect("files").insert(format!("{HOME}/auth.json"), REFRESHED.to_string());
        answer("ok\n", "", 0)
    });
    let env = sbx_env();
    let notes = Notes::default();
    let outcome = ClientRun { process: &sbx, files: &*disk, clock: &Fixed, env: &env }.launch_watched(&launch_request(RunClient::Codex, Some(RunMode::ReadOnly)), &notes).expect("a run");
    assert!(outcome.warnings.is_empty(), "{:?}", outcome.warnings);
    let calls = sbx.calls();
    let create = call_with(&calls, "sbx create ");
    assert!(create.contains(&format!("-t {} shell ", image("codex-image"))) && create.contains(&format!(" {HOME}")), "{create}");
    assert!(!create.contains("/home/me/.codex"), "the owner's login is never mounted: {create}");
    assert!(call_with(&calls, "sbx policy allow").ends_with(" chatgpt.com:443,api.openai.com:443,auth.openai.com:443,registry.npmjs.org:443,pypi.org:443,files.pythonhosted.org:443,index.crates.io:443,static.crates.io:443,proxy.golang.org:443,sum.golang.org:443,repo.maven.apache.org:443,repo1.maven.org:443,plugins.gradle.org:443,services.gradle.org:443,rubygems.org:443,index.rubygems.org:443"), "{calls:?}");
    assert!(call_with(&calls, "sbx policy deny").contains("**.github.com:443"), "unneeded global allows are denied: {calls:?}");
    let reach = notes.0.lock().expect("notes").iter().find(|note| note.starts_with("network reach proxy-only")).cloned().expect("the reach is recorded");
    assert!(reach.contains("registry.npmjs.org:443,pypi.org:443,files.pythonhosted.org:443,index.crates.io:443,static.crates.io:443,proxy.golang.org:443,sum.golang.org:443,repo.maven.apache.org:443,repo1.maven.org:443,plugins.gradle.org:443,services.gradle.org:443,rubygems.org:443,index.rubygems.org:443"), "{reach}");
    // The microVM is the sandbox: Codex's own is off, as for the confined recipe (ADR-0019).
    let exec = call_with(&calls, "sbx exec ");
    assert!(exec.contains(" codex exec --json ") && exec.contains(" -s danger-full-access "), "{exec}");
    let file = env_file(&disk);
    assert!(file.lines().any(|line| line == format!("CODEX_HOME={HOME}")), "{file}");
    assert!(!file.contains("access"), "no token is in the env file: {file}");
    // Only the tokens and their time go back to the owner's file; the rest of the copy never does.
    let owner = disk.files.lock().expect("files").get("/home/me/.codex/auth.json").cloned().expect("the owner's login");
    let owner = crate::json::parse(&owner).expect("JSON");
    let owner = owner.as_object().expect("an object");
    assert_eq!(owner.get("OPENAI_API_KEY"), Some(&crate::json::Value::Null));
    assert_eq!(owner.get("last_refresh").and_then(|value| value.as_str()), Some("2026-11-27T11:59:00Z"));
    let tokens = owner.get("tokens").and_then(|value| value.as_object()).expect("tokens");
    assert_eq!(tokens.get("access_token").and_then(|value| value.as_str()), Some("new-access"));
    assert_eq!(tokens.get("refresh_token").and_then(|value| value.as_str()), Some("new-refresh"));
}

#[test]
fn a_codex_launch_without_a_login_is_refused_before_any_sandbox() {
    let disk = Disk::default();
    let sbx = Sbx::new(healthy);
    let env = sbx_env();
    let (code, message) = gateway_code(ClientRun { process: &sbx, files: &disk, clock: &Fixed, env: &env }.launch(&launch_request(RunClient::Codex, Some(RunMode::ReadOnly))).expect_err("refused"));
    assert_eq!(code, "unconfined");
    assert!(message.contains("sign in with codex login"), "{message}");
    assert!(!sbx.calls().iter().any(|call| call.starts_with("sbx create")));
}

const HERMES_CONFIG: &str = "providers:\n  litellm-opencode-go:\n    base_url: http://localhost:4000/v1\n    key_env: LITELLM_OPENCODE_KEY\n    api_mode: chat_completions\n";

#[test]
fn a_hermes_launch_on_a_litellm_route_passes_the_key_by_name_and_reaches_the_proxy_by_both_loopback_names() {
    let disk = Disk::default();
    disk.files.lock().expect("files").insert("/home/me/.hermes/config.yaml".to_string(), HERMES_CONFIG.to_string());
    let sbx = Sbx::new(|args| if args.first() == Some(&"get") { answer("proxy-secret\n", "", 0) } else { healthy(args) });
    let env = sbx_env();
    let mut request = launch_request(RunClient::Hermes, Some(RunMode::ReadOnly));
    request.binary = "hermes".to_string();
    let notes = Notes::default();
    let outcome = ClientRun { process: &sbx, files: &disk, clock: &Fixed, env: &env }.launch_watched(&request, &notes).expect("a run");
    assert!(outcome.warnings.is_empty(), "{:?}", outcome.warnings);
    let calls = sbx.calls();
    let create = call_with(&calls, "sbx create ");
    assert!(create.contains(&format!("-t {} shell", image("hermes-agent-image"))), "{create}");
    assert!(call_with(&calls, "sbx policy allow").ends_with(" host.docker.internal:4000,localhost:4000,registry.npmjs.org:443,pypi.org:443,files.pythonhosted.org:443,index.crates.io:443,static.crates.io:443,proxy.golang.org:443,sum.golang.org:443,repo.maven.apache.org:443,repo1.maven.org:443,plugins.gradle.org:443,services.gradle.org:443,rubygems.org:443,index.rubygems.org:443"), "{calls:?}");
    assert!(call_with(&calls, "sbx policy deny").contains("**.github.com:443"), "unneeded global allows are denied: {calls:?}");
    let reach = notes.0.lock().expect("notes").iter().find(|note| note.starts_with("network reach proxy-only")).cloned().expect("the reach is recorded");
    assert!(reach.contains("registry.npmjs.org:443,pypi.org:443,files.pythonhosted.org:443,index.crates.io:443,static.crates.io:443,proxy.golang.org:443,sum.golang.org:443,repo.maven.apache.org:443,repo1.maven.org:443,plugins.gradle.org:443,services.gradle.org:443,rubygems.org:443,index.rubygems.org:443"), "{reach}");
    let exec = call_with(&calls, "sbx exec ");
    assert!(exec.contains(" sh -c ") && exec.contains("exec hermes \"$@\" hermes --usage-file ") && exec.contains("--provider litellm-opencode-go"), "{exec}");
    assert!(!calls.iter().any(|call| call.starts_with("sbx") && call.contains("proxy-secret")), "{calls:?}");
    let file = env_file(&disk);
    assert!(file.lines().any(|line| line.ends_with("=proxy-secret") && line.starts_with("LITELLM_")), "{file}");
    let written = disk.files.lock().expect("files").get(&format!("{HOME}/.hermes/config.yaml")).cloned().expect("the run home's config");
    assert!(written.contains("base_url: http://host.docker.internal:4000/v1"), "{written}");
    assert!(written.ends_with("model:\n  provider: litellm-opencode-go\n  default: glm-5.3\n"), "{written}");
}

#[test]
fn a_hermes_launch_on_a_provider_of_the_owners_home_is_refused_because_no_route_names_a_proxy() {
    let disk = Disk::default();
    let sbx = Sbx::new(healthy);
    let env = sbx_env();
    let mut request = launch_request(RunClient::Hermes, Some(RunMode::ReadOnly));
    request.launch.provider = Some("openrouter".to_string());
    let (code, message) = gateway_code(ClientRun { process: &sbx, files: &disk, clock: &Fixed, env: &env }.launch(&request).expect_err("refused"));
    assert_eq!(code, "sandbox-unsupported");
    assert!(message.contains("hermes: the run home's config.yaml names no base_url"), "{message}");
    assert!(!sbx.calls().iter().any(|call| call.starts_with("sbx create")));
}

#[test]
fn antigravity_is_refused_before_sbx_is_asked_and_says_why() {
    let disk = Disk::default();
    let sbx = Sbx::new(healthy);
    let env = sbx_env();
    let (code, message) = gateway_code(ClientRun { process: &sbx, files: &disk, clock: &Fixed, env: &env }.launch(&launch_request(RunClient::Agy, Some(RunMode::ReadOnly))).expect_err("refused"));
    assert_eq!(code, "sandbox-unsupported");
    assert!(message.starts_with("agy: no sandbox can run this client, and every gateway worker runs in one: its sign-in is the macOS login keychain"), "{message}");
    assert!(sbx.calls().is_empty());
}

#[test]
fn the_fixed_hosts_belong_to_claude_and_codex_alone_and_the_hermes_route_is_read_from_its_yaml() {
    assert_eq!(sbx_clients::fixed_hosts(RunClient::Claude), Some(vec!["api.anthropic.com:443".to_string()]));
    assert_eq!(sbx_clients::fixed_hosts(RunClient::Codex).map(|hosts| hosts.len()), Some(3));
    for client in [RunClient::Opencode, RunClient::Vibe, RunClient::Hermes, RunClient::Agy] {
        assert_eq!(sbx_clients::fixed_hosts(client), None);
    }
    assert_eq!(sbx_launch::program_of(RunClient::Claude), Some("claude"));
    assert_eq!(sbx_launch::program_of(RunClient::Codex), Some("codex"));
    assert_eq!(sbx_launch::program_of(RunClient::Hermes), Some("hermes"));
    assert_eq!(sbx_launch::config_path(RunClient::Hermes, "/run/home"), "/run/home/.hermes/config.yaml");

    assert_eq!(sbx_clients::hermes_allowed("providers:\n  p:\n    base_url: \"https://litellm.example.com/v1\"\n").expect("rules"), ["litellm.example.com:443"]);
    assert_eq!(sbx_clients::hermes_allowed("providers:\n  p:\n    base_url: 'http://127.0.0.1:4000'\n").expect("rules"), ["host.docker.internal:4000", "localhost:4000"]);
    for config in ["mcp_servers: {}\n", "providers:\n  p:\n    base_url:\n", ""] {
        assert!(sbx_clients::hermes_allowed(config).expect_err("refused").message.contains("names no base_url"), "{config}");
    }
    assert!(sbx_clients::hermes_allowed("base_url: ftp://x:21\n").expect_err("refused").message.contains("names no host"));

    assert_eq!(sbx_clients::hermes_rewritten("a:\n  base_url: http://localhost:4000/v1\n").as_deref(), Some("a:\n  base_url: http://host.docker.internal:4000/v1\n"));
    assert_eq!(sbx_clients::hermes_rewritten("base_url: http://127.0.0.1/v1").as_deref(), Some("base_url: http://host.docker.internal/v1"));
    assert_eq!(sbx_clients::hermes_rewritten("base_url: https://litellm.example.com/v1\n"), None);
    assert_eq!(sbx_clients::hermes_rewritten("base_url: nohost\n"), None);
    assert_eq!(sbx_clients::hermes_rewritten("mcp_servers: {}\n"), None);
}

#[test]
fn a_wrapped_hermes_command_is_unwrapped_like_opencodes_and_its_key_is_read_outside() {
    let words = ["-c", crate::launchers::HERMES_KEYED, "hermes-keyed", "agent-kit-secret", "LITELLM_OPENCODE_KEY", "env", "HERMES_HOME=/run/home/.hermes", "sbx-plan", "grants", "--write", "/run/home", "--env", "LITELLM_OPENCODE_KEY", "--env", "HERMES_HOME", "--", "hermes", "-z", "say ok"];
    let command = ProcessCommand { cwd: Some("/run/work".to_string()), ..ProcessCommand::new("/bin/sh", &words) };
    let sbx = sbx_launch::translate(RunClient::Hermes, "mg-test", &command, "base_url: https://litellm.example.com/v1\n", &|key| Ok(format!("value-of-{key}"))).expect("a translation");
    assert_eq!(sbx.program, "hermes");
    assert_eq!(sbx.args, ["-z", "say ok"]);
    assert_eq!(sbx.env, ["LITELLM_OPENCODE_KEY=value-of-LITELLM_OPENCODE_KEY", "HERMES_HOME=/run/home/.hermes"]);
    assert_eq!(sbx.allow, ["litellm.example.com:443"]);
    let _ = Notes::default();
    let _: &dyn Files = &Disk::default();
}

#[test]
fn only_hermes_is_started_through_the_shell_that_links_its_install_state() {
    let args = vec!["-z".to_string(), "say ok".to_string()];
    assert_eq!(sbx_clients::words_of("codex", &args), ["codex", "-z", "say ok"]);
    let words = sbx_clients::words_of("hermes", &args);
    assert_eq!(&words[..2], ["sh", "-c"]);
    assert!(words[2].contains("ln -s \"/home/agent/.hermes/$d\" \"$HERMES_HOME/$d\"") && words[2].ends_with("exec hermes \"$@\""), "{}", words[2]);
    assert_eq!(&words[3..], ["hermes", "-z", "say ok"]);
}

#[test]
fn hermes_gets_the_model_block_its_image_reads_unless_it_has_one_or_the_launch_names_none() {
    let args: Vec<String> = ["-z", "hi", "-m", "m1", "--provider", "p1"].iter().map(|word| (*word).to_string()).collect();
    assert_eq!(sbx_clients::with_model(RunClient::Hermes, "a: 1\n", &args), "a: 1\nmodel:\n  provider: p1\n  default: m1\n");
    assert_eq!(sbx_clients::with_model(RunClient::Hermes, "a: 1", &args), "a: 1\nmodel:\n  provider: p1\n  default: m1\n");
    assert_eq!(sbx_clients::with_model(RunClient::Hermes, "model:\n  provider: x\n", &args), "model:\n  provider: x\n");
    assert_eq!(sbx_clients::with_model(RunClient::Hermes, "a: 1\n", &args[..2]), "a: 1\n");
    assert_eq!(sbx_clients::with_model(RunClient::Opencode, "a: 1\n", &args), "a: 1\n");
}

#[test]
fn a_claude_launch_that_keeps_its_sessions_has_the_sandbox_copy_them_from_and_to_the_claude_state_in_its_home() {
    let disk = Disk::default();
    let sbx = Sbx::new(with_login);
    let env = claude_env();
    let mut request = launch_request(RunClient::Claude, Some(RunMode::ReadOnly));
    request.paths.run_dir = Some("/run".to_string());
    request.extras.keep_home = Some("/run/kept-home".to_string());
    ClientRun { process: &sbx, files: &disk, clock: &Fixed, env: &env }.launch(&request).expect("a run");
    let calls = sbx.calls();
    let copies: Vec<&String> = calls.iter().filter(|call| call.starts_with("sbx exec ") && call.contains("sh -c")).collect();
    assert!(copies.len() == 1 && copies[0].ends_with(" sh /run/client-home/claude-state"), "{calls:?}");
    // The copy-out is bounded before it writes to the host, and copies links as links, never what they point at.
    assert!(copies[0].contains("not copied out") && copies[0].contains("cp -RP"), "{}", copies[0]);
}
