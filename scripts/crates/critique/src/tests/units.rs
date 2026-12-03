//! Each module's own behaviour, beside the replay of the goldens.

use super::cli::runtime;
use super::scenarios::Sandbox;
use crate::allow;
use crate::allowlist::{parse_allowlist, Allowlist, Entry};
use crate::error::{CritiqueError, ShapeError};
use crate::fields::Fields;
use crate::git::{failure_words, git_search_dirs, locate_git, parse_remote_line, Git, SystemGit};
use std::os::unix::fs::PermissionsExt;
use crate::repository::{read_allowlist, resolve, Resolution};
use crate::Runtime;
use model_gateway::json::{parse, Value};
use model_gateway::ports::GitRemote;
use std::collections::HashMap;

fn json(text: &str) -> Value {
    parse(text).expect("json")
}

fn shape(text: &str, read: impl Fn(&Fields) -> Result<String, ShapeError>) -> String {
    let value = json(text);
    match Fields::of(&value, "").and_then(|fields| read(&fields)) {
        Ok(found) => found,
        Err(error) => error.0,
    }
}

#[test]
fn fields_name_the_path_of_the_wrong_field() {
    let string = |fields: &Fields| fields.string("a");
    assert_eq!(shape("{\"a\":\"x\"}", string), "x");
    assert_eq!(shape("{\"a\":\"  \"}", string), "a must be a non-empty string");
    assert_eq!(shape("{\"a\":5}", string), "a must be a non-empty string");
    assert_eq!(shape("{}", string), "a must be a non-empty string");
    assert_eq!(shape("[]", string), "the value must be a JSON object");
    assert_eq!(shape("{\"a\":{\"b\":5}}", |fields| fields.object("a")?.string("b")), "a.b must be a non-empty string");
    assert_eq!(shape("{\"a\":5}", |fields| fields.object("a").map(|_| String::new())), "a must be a JSON object");
    assert_eq!(shape("{}", |fields| fields.object("a").map(|_| String::new())), "a must be a JSON object");
    assert_eq!(shape("{\"a\":null}", |fields| Ok(fields.has("a").to_string())), "true");
    assert_eq!(shape("{}", |fields| Ok(fields.has("a").to_string())), "false");
    assert_eq!(shape("{\"a\":true}", |fields| fields.boolean("a").map(|flag| flag.to_string())), "true");
    assert_eq!(shape("{\"a\":\"true\"}", |fields| fields.boolean("a").map(|flag| flag.to_string())), "a must be true or false");
    assert_eq!(shape("{\"a\":1}", |fields| fields.literal("a", 1.0).map(|()| "ok".to_string())), "ok");
    assert_eq!(shape("{\"a\":2}", |fields| fields.literal("a", 1.0).map(|()| "ok".to_string())), "a must be 1");
    assert_eq!(shape("{\"a\":\"1\"}", |fields| fields.literal("a", 1.0).map(|()| "ok".to_string())), "a must be 1");
    let families = |fields: &Fields| fields.one_of_list("a", &["x", "y"]).map(|found| found.join("+"));
    assert_eq!(shape("{\"a\":[\"x\",\"y\"]}", families), "x+y");
    assert_eq!(shape("{\"a\":\"x\"}", families), "a must be a list");
    assert_eq!(shape("{\"a\":[\"x\",\"z\"]}", families), "a[1] must be one of x, y");
    assert_eq!(shape("{\"a\":[1]}", families), "a[0] must be one of x, y");
    let entries = |fields: &Fields| fields.entries("m", |entry, name| entry.string("s").map(|text| format!("{name}={text}"))).map(|found| found.into_iter().map(|(_, text)| text).collect::<Vec<_>>().join(","));
    assert_eq!(shape("{\"m\":{\"b\":{\"s\":\"1\"},\"2\":{\"s\":\"2\"}}}", entries), "2=2,b=1");
    assert_eq!(shape("{\"m\":{\"b\":5}}", entries), "m.b must be a JSON object");
    assert_eq!(shape("{\"m\":{\"b\":{}}}", entries), "m.b.s must be a non-empty string");
}

#[test]
fn an_error_is_worded_with_its_place_and_a_file_failure_is_unexpected() {
    let error = ShapeError("x must be a list".to_string()).into_error("invalid-input", "allow input");
    assert_eq!((error.code.as_str(), error.message.as_str()), ("invalid-input", "allow input: x must be a list"));
    let fs = CritiqueError::from_fs(model_gateway::ports::FsError { code: "ENOENT".to_string(), message: "ENOENT: gone".to_string() });
    assert_eq!((fs.code.as_str(), fs.message.as_str()), ("unexpected", "ENOENT: gone"));
}

fn entry(families: &[&str], code: bool, history: bool, at: &str) -> Entry {
    Entry { families: families.iter().map(|family| (*family).to_string()).collect(), unrouted: Vec::new(), code, history, updated_at: at.to_string() }
}

#[test]
fn the_allowlist_reads_and_writes_the_file_the_node_runner_does() {
    let list = Allowlist::default().with_entry("b", entry(&["zhipu"], true, false, "t1")).with_entry("a", entry(&[], false, true, "t2")).with_entry("b", entry(&["google"], false, false, "t3"));
    let keys: Vec<&str> = list.repositories.iter().map(|(key, _)| key.as_str()).collect();
    assert_eq!(keys, ["b", "a"]);
    assert_eq!(list.get("b").map(|found| found.updated_at.as_str()), Some("t3"));
    assert!(list.get("c").is_none());
    let text = list.to_text();
    assert!(text.starts_with("{\n  \"version\": 1,\n  \"repositories\": {\n    \"b\": {\n      \"code\": false,\n      \"families\": [\n        \"google\"\n      ],"), "{text}");
    assert!(text.ends_with("  }\n}\n"), "{text}");
    assert_eq!(parse_allowlist(&text), Ok(list));
    let older = parse_allowlist("{\"version\":1,\"repositories\":{\"a\":{\"families\":[\"openai\"],\"updated_at\":\"x\"}}}").expect("parses");
    assert_eq!(older.get("a"), Some(&entry(&["openai"], false, false, "x")));
    // A `public` flag an older `allow` recorded is read past, whatever it holds, and is not written back.
    let flagged = parse_allowlist("{\"version\":1,\"repositories\":{\"a\":{\"families\":[\"mistral\"],\"updated_at\":\"t4\",\"public\":true},\"b\":{\"families\":[],\"updated_at\":\"x\",\"public\":null}}}").expect("parses");
    assert_eq!(flagged.get("a"), Some(&entry(&["mistral"], false, false, "t4")));
    assert!(!flagged.to_text().contains("public"), "{}", flagged.to_text());
    for (text, message) in [
        ("{", "Expected property name or '}' in JSON at position 1 (line 1 column 2)"),
        ("[]", "the value must be a JSON object"),
        ("{\"version\":1}", "repositories must be a JSON object"),
        ("{\"version\":2,\"repositories\":{}}", "version must be 1"),
        ("{\"version\":1,\"repositories\":{\"a\":{\"families\":[],\"updated_at\":\"x\",\"code\":null}}}", "repositories.a.code must be true or false"),
        ("{\"version\":1,\"repositories\":{\"a\":{\"families\":[],\"updated_at\":\"x\",\"history\":null}}}", "repositories.a.history must be true or false"),
    ] {
        assert_eq!(parse_allowlist(text), Err(ShapeError(message.to_string())), "{text}");
    }
}

#[test]
fn a_family_no_client_serves_is_kept_apart_not_refused_and_survives_a_rewrite() {
    let text = "{\"version\":1,\"repositories\":{\"a\":{\"families\":[\"tencent\",\"google\",\"zhipuu\"],\"updated_at\":\"x\"},\"b\":{\"families\":[\"opencode\"],\"updated_at\":\"y\"}}}";
    let list = parse_allowlist(text).expect("the gateway's families parse");
    let a = list.get("a").expect("a");
    assert_eq!((a.families.as_slice(), a.unrouted.as_slice()), (&["google".to_string()][..], &["tencent".to_string(), "zhipuu".to_string()][..]));
    assert_eq!(list.get("b").map(|b| (b.families.len(), b.unrouted.clone())), Some((0, vec!["opencode".to_string()])));
    // Rewriting the file for another repository keeps the names the gateway reads.
    let rewritten = list.with_entry("c", entry(&["openai"], false, false, "z")).to_text();
    assert!(rewritten.contains("\"tencent\"") && rewritten.contains("\"opencode\""), "{rewritten}");
    assert_eq!(parse_allowlist(&rewritten).expect("reads back").get("a"), list.get("a"));
    for (body, message) in [("\"x\"", "repositories.a.families must be a list"), ("[1]", "repositories.a.families[0] must be a non-empty string"), ("[\"\"]", "repositories.a.families[0] must be a non-empty string"), ("[null]", "repositories.a.families[0] must be a non-empty string")] {
        let text = format!("{{\"version\":1,\"repositories\":{{\"a\":{{\"families\":{body},\"updated_at\":\"x\"}}}}}}");
        assert_eq!(parse_allowlist(&text), Err(ShapeError(message.to_string())), "{body}");
    }
}

#[test]
fn a_remote_line_is_read_as_the_node_runner_reads_it() {
    let remote = |name: &str, url: &str| Some(GitRemote { name: name.to_string(), url: url.to_string() });
    assert_eq!(parse_remote_line("remote.origin.url git@github.com:a/b.git"), remote("origin", "git@github.com:a/b.git"));
    assert_eq!(parse_remote_line("remote.my.url.name.url https://x/y z"), remote("my.url.name", "https://x/y z"));
    assert_eq!(parse_remote_line("remote.a.url b.url c"), remote("a.url b", "c"));
    assert_eq!(parse_remote_line("remote.a.url  b"), remote("a", " b"));
    for line in ["origin.url x", "remote.origin.url", "remote.origin.url ", "remote..url x", "remote.origin.pushurl x", "remote.o\r.url x", "remote.o.url x\u{2028}y", ""] {
        assert_eq!(parse_remote_line(line), None, "{line:?}");
    }
}

#[test]
fn what_git_said_is_what_a_failure_reports() {
    assert_eq!(failure_words(&["rev-parse", "--x"], "/r", 128, "out", " err \n"), "git rev-parse --x failed in /r: err");
    assert_eq!(failure_words(&["a"], "/r", 1, " out ", ""), "git a failed in /r: out");
    assert_eq!(failure_words(&["a"], "/r", 7, "", " "), "git a failed in /r: exit code 7");
}

fn system_git(sandbox: &Sandbox, path: &str) -> SystemGit {
    let env: HashMap<String, String> = [("PATH".to_string(), path.to_string()), ("HOME".to_string(), sandbox.text())].into_iter().collect();
    SystemGit { env }
}

fn host_path() -> String {
    std::env::var("PATH").unwrap_or_default()
}

#[test]
fn the_system_git_reads_a_repository_and_words_its_failures_as_the_node_adapter_does() {
    let _held = super::scenarios::EXEC_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let sandbox = Sandbox::new();
    let git = system_git(&sandbox, &host_path());
    let repo = format!("{}/repo", sandbox.text());
    std::fs::create_dir_all(&repo).expect("dir");
    let init = std::process::Command::new("git").args(["init", "-q", &repo]).env("HOME", sandbox.text()).output().expect("git init");
    assert!(init.status.success());
    assert_eq!(git.remotes(&repo), Ok(vec![]));
    let added = std::process::Command::new("git").args(["-C", &repo, "remote", "add", "origin", "git@github.com:a/b.git"]).env("HOME", sandbox.text()).output().expect("git remote");
    assert!(added.status.success());
    assert_eq!(git.remotes(&repo), Ok(vec![GitRemote { name: "origin".to_string(), url: "git@github.com:a/b.git".to_string() }]));
    let real = std::fs::canonicalize(&repo).expect("canonical").to_string_lossy().into_owned();
    assert_eq!(git.root(&repo), Ok(real.clone()));
    assert_eq!(git.common_dir(&repo), Ok(format!("{real}/.git")));
    // Status lists untracked files one by one, each with its code.
    std::fs::create_dir_all(format!("{repo}/d")).expect("dir");
    std::fs::write(format!("{repo}/d/new.txt"), "x").expect("file");
    let listed = git.porcelain_status(&repo).expect("a status");
    assert_eq!(listed.iter().map(|entry| (entry.code.as_str(), entry.path.as_str())).collect::<Vec<_>>(), [("??", "d/new.txt")]);
    let plain = sandbox.text();
    let error = git.root(&plain).expect_err("not a repository");
    assert!(error.starts_with(&format!("git rev-parse --show-toplevel failed in {plain}: fatal: not a git repository")), "{error}");
    let missing = format!("{plain}/missing");
    assert_eq!(git.root(&missing), Err(format!("git cannot run in {missing}: the directory does not exist")));
    // A program named git that is executable but cannot be run: the platform's own code. An empty file is a program
    // macOS runs as nothing at all, so the fake names an interpreter no system has, which no system can start.
    let bin = format!("{plain}/bin");
    std::fs::create_dir_all(&bin).expect("bin");
    let broken = format!("{bin}/git");
    std::fs::write(&broken, "#!/nonexistent/interpreter\n").expect("file");
    std::fs::set_permissions(&broken, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let error = system_git(&sandbox, &bin).root(&plain).expect_err("not runnable");
    assert!(error.starts_with("spawn git "), "{error}");
}

#[test]
fn git_is_found_on_path_then_in_the_usual_places_and_a_miss_says_where_it_looked() {
    let sandbox = Sandbox::new();
    let root = sandbox.text();
    let make = |dir: &str, mode: u32| {
        std::fs::create_dir_all(format!("{root}/{dir}")).expect("dir");
        std::fs::write(format!("{root}/{dir}/git"), "#!/bin/sh\n").expect("file");
        std::fs::set_permissions(format!("{root}/{dir}/git"), std::fs::Permissions::from_mode(mode)).expect("chmod");
    };
    make("plain", 0o644);
    make("bin", 0o755);
    make("profile", 0o755);
    std::fs::create_dir_all(format!("{root}/git/git")).expect("a directory named git");
    let env = |path: Option<String>| -> HashMap<String, String> { path.map(|path| ("PATH".to_string(), path)).into_iter().collect() };
    let fallback = vec![format!("{root}/nowhere"), format!("{root}/profile")];
    // PATH wins, skipping what is not executable and empty entries.
    assert_eq!(locate_git(&env(Some(format!("::{root}/git:{root}/plain:{root}/bin"))), &fallback), Ok(format!("{root}/bin/git")));
    // No PATH at all: the usual places.
    assert_eq!(locate_git(&env(None), &fallback), Ok(format!("{root}/profile/git")));
    assert_eq!(
        locate_git(&env(Some(format!("{root}/plain"))), &fallback[..1]),
        Err(format!("git was not found on PATH ({root}/plain) or in {root}/nowhere"))
    );
}

#[test]
fn the_usual_places_for_git_follow_the_user_and_home() {
    let with = |pairs: &[(&str, &str)]| git_search_dirs(&pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect());
    assert_eq!(
        with(&[("HOME", "/home/a"), ("USER", "a")]),
        ["/run/current-system/sw/bin", "/etc/profiles/per-user/a/bin", "/home/a/.nix-profile/bin", "/nix/var/nix/profiles/default/bin", "/usr/local/bin", "/usr/bin", "/bin", "/opt/homebrew/bin"]
    );
    assert_eq!(with(&[]), ["/run/current-system/sw/bin", "/nix/var/nix/profiles/default/bin", "/usr/local/bin", "/usr/bin", "/bin", "/opt/homebrew/bin"]);
}

struct Scripted {
    remotes: Result<Vec<GitRemote>, String>,
    common: Result<String, String>,
    root: Result<String, String>,
}

impl Git for Scripted {
    fn remotes(&self, _cwd: &str) -> Result<Vec<GitRemote>, String> {
        self.remotes.clone()
    }

    fn common_dir(&self, _cwd: &str) -> Result<String, String> {
        self.common.clone()
    }

    fn root(&self, _cwd: &str) -> Result<String, String> {
        self.root.clone()
    }

    fn resolve_commit(&self, _cwd: &str, _revision: &str) -> Result<String, String> {
        Err("unused".to_string())
    }

    fn last_change(&self, _cwd: &str, _path: &str) -> Result<Option<crate::git::LastChange>, String> {
        Err("unused".to_string())
    }

    fn file_commits(&self, _cwd: &str, _revision: &str, _path: &str) -> Result<Vec<crate::git::LastChange>, String> {
        Err("unused".to_string())
    }

    fn file_at(&self, _cwd: &str, _commit: &str, _path: &str) -> Result<String, String> {
        Err("unused".to_string())
    }

    fn tree_files(&self, _cwd: &str, _commit: &str) -> Result<Vec<String>, String> {
        Err("unused".to_string())
    }

    fn untracked_paths(&self, _cwd: &str) -> Result<Vec<String>, String> {
        Err("unused".to_string())
    }

    fn merge_base(&self, _cwd: &str, _a: &str, _b: &str) -> Result<String, String> {
        Err("unused".to_string())
    }

    fn diff_commits(&self, _cwd: &str, _base: &str, _head: &str) -> Result<String, String> {
        Err("unused".to_string())
    }

    fn changed_paths(&self, _cwd: &str, _base: &str, _head: &str) -> Result<Vec<String>, String> {
        Err("unused".to_string())
    }

    fn staged_entries(&self, _cwd: &str) -> Result<String, String> {
        Err("unused".to_string())
    }

    fn tree_of(&self, _cwd: &str, _revision: &str) -> Result<String, String> {
        Err("unused".to_string())
    }

    fn write_index_tree(&self, _cwd: &str) -> Result<String, String> {
        Err("unused".to_string())
    }

    fn commit_log(&self, _cwd: &str, _revision: &str, _paths: &[String], _limit: usize) -> Result<Vec<crate::recovery::HistoryEntry>, String> {
        Err("unused".to_string())
    }

    fn commit_tree(&self, _cwd: &str, _tree: &str, _parent: &str, _message: &str) -> Result<String, String> {
        Err("unused".to_string())
    }

    fn commits_between(&self, _cwd: &str, _base: &str, _head: &str) -> Result<Vec<crate::git::CommitLink>, String> {
        Err("unused".to_string())
    }

    fn tree_entries(&self, _cwd: &str, _revision: &str) -> Result<String, String> {
        Err("unused".to_string())
    }

    fn merge_tree(&self, _cwd: &str, _ours: &str, _theirs: &str) -> Result<crate::git::MergeTree, String> {
        Err("unused".to_string())
    }

    fn diff_against_head(&self, _cwd: &str, _staged: bool) -> Result<String, String> {
        Err("unused".to_string())
    }

    fn paths_against_head(&self, _cwd: &str, _staged: bool) -> Result<Vec<String>, String> {
        Err("unused".to_string())
    }

    fn current_branch(&self, _cwd: &str) -> Result<String, String> {
        Err("unused".to_string())
    }

    fn porcelain_status(&self, _cwd: &str) -> Result<Vec<crate::git::PorcelainEntry>, String> {
        Err("unused".to_string())
    }
}

fn origin() -> Vec<GitRemote> {
    vec![GitRemote { name: "origin".to_string(), url: "git@github.com:Owner/Repo.git".to_string() }]
}

fn runtime_with(git: Scripted, sandbox: &Sandbox) -> Runtime {
    let mut base = runtime("");
    base.git = Box::new(git);
    base.files = Box::new(model_gateway::adapters::fs::SystemFiles { cwd: sandbox.text() });
    base.env = [("HOME".to_string(), sandbox.text())].into_iter().collect();
    base
}

#[test]
fn a_repository_resolves_through_its_remotes_then_its_directories() {
    let sandbox = Sandbox::new();
    let good = Scripted { remotes: Ok(origin()), common: Ok("/r/.git".to_string()), root: Ok("/r".to_string()) };
    let Ok(Resolution::Resolved(found)) = resolve(&runtime_with(good, &sandbox), "/r") else {
        panic!("a repository with an origin resolves");
    };
    assert_eq!((found.key.as_str(), found.root.as_str(), found.common_dir.as_str()), ("github.com/owner/repo", "/r", "/r/.git"));
    let broken = |remotes: Result<Vec<GitRemote>, String>, common: Result<String, String>, root: Result<String, String>| resolve(&runtime_with(Scripted { remotes, common, root }, &sandbox), "/r").err();
    assert_eq!(broken(Err("boom".to_string()), Ok(String::new()), Ok(String::new())), Some(CritiqueError::unexpected("boom")));
    assert_eq!(broken(Ok(origin()), Err("no common".to_string()), Ok(String::new())), Some(CritiqueError::unexpected("no common")));
    assert_eq!(broken(Ok(origin()), Ok(String::new()), Err("no root".to_string())), Some(CritiqueError::unexpected("no root")));
}

#[test]
fn allow_reports_what_it_could_not_read_or_write() {
    let sandbox = Sandbox::new();
    let git = || Scripted { remotes: Ok(origin()), common: Ok("/r/.git".to_string()), root: Ok("/r".to_string()) };
    let input = json("{\"repo\":\"/r\",\"families\":[\"zhipu\"]}");
    let mut runtime = runtime_with(git(), &sandbox);
    runtime.env.clear();
    assert_eq!(allow::run(&input, &runtime), Err(CritiqueError::unexpected("required environment variable is missing: HOME")));
    assert_eq!(read_allowlist(&runtime).err(), Some(CritiqueError::unexpected("required environment variable is missing: HOME")));
    let runtime = runtime_with(git(), &sandbox);
    let file = format!("{}/.config/agent-kit/critique-allowlist.json", sandbox.text());
    std::fs::create_dir_all(&file).expect("a directory where the file would be");
    let error = read_allowlist(&runtime).expect_err("a directory is not a file");
    assert_eq!(error.code, "unexpected");
    let error = allow::run(&input, &runtime).expect_err("nor can it be written");
    assert_eq!(error.code, "unexpected");
    std::fs::remove_dir_all(&file).expect("clear");
    std::fs::create_dir_all(format!("{}/.config/agent-kit", sandbox.text())).expect("dir");
    std::fs::write(&file, "{").expect("file");
    assert_eq!(read_allowlist(&runtime).err().map(|error| error.code), Some("invalid-allowlist".to_string()));
    let refused = allow::run(&input, &runtime_with(Scripted { remotes: Ok(vec![]), common: Ok(String::new()), root: Ok(String::new()) }, &sandbox)).expect("a refusal is a result");
    assert_eq!(model_gateway::json::pretty(&refused), "{\n  \"message\": \"the repository has no remote, so it counts as not opted in\",\n  \"reason\": \"no-remote\",\n  \"status\": \"refused\"\n}");
}

#[test]
fn the_real_runtime_is_built_from_the_environment() {
    let runtime = crate::default_runtime();
    assert_eq!(runtime.env.get("PATH").cloned().unwrap_or_default(), host_path());
    assert!(runtime.clock.now_ms() > 1_700_000_000_000);
}

#[test]
fn the_output_goes_to_the_two_streams_and_the_exit_code_comes_back() {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = crate::run_with(["bogus".to_string()].into_iter(), &runtime(""), &mut std::io::empty(), &mut out, &mut err);
    assert_eq!((code, out.len(), String::from_utf8_lossy(&err).starts_with("usage: critique ")), (2, 0, true));
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = crate::run_with(["-h".to_string()].into_iter(), &runtime(""), &mut std::io::empty(), &mut out, &mut err);
    assert_eq!((code, err.len(), String::from_utf8_lossy(&out).starts_with("usage: critique ")), (0, 0, true));
}

/// The child of `standard_input_is_read_whole`: it reads the real standard input through the real runtime.
#[test]
fn standard_input_child() {
    if std::env::var("CRITIQUE_STDIN_CHILD").is_ok() {
        println!("stdin<<{}>>", (crate::default_runtime().stdin)());
    }
}

#[test]
fn standard_input_is_read_whole() {
    use std::io::Write;
    let mut child = std::process::Command::new(std::env::current_exe().expect("this test binary"))
        .args(["--exact", "tests::units::standard_input_child", "--nocapture", "--test-threads=1"])
        .env("CRITIQUE_STDIN_CHILD", "1")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("run the child");
    child.stdin.take().expect("stdin").write_all("h\u{e9}llo\n".as_bytes()).expect("write");
    let output = child.wait_with_output().expect("child ends");
    assert!(String::from_utf8_lossy(&output.stdout).contains("stdin<<h\u{e9}llo\n>>"), "{}", String::from_utf8_lossy(&output.stdout));
}

#[test]
fn a_check_id_is_a_lower_case_slug() {
    use crate::checks::is_check_id;
    assert!(is_check_id(Some("no-rollback")));
    assert!(is_check_id(Some("a1")));
    assert!(!is_check_id(Some("No-Rollback")));
    assert!(!is_check_id(Some("a--b")));
    assert!(!is_check_id(None));
}

#[test]
fn a_commit_log_is_read_as_records_of_a_commit_its_message_and_its_files() {
    let listing = "\u{1e}c1\u{0}2026-11-01T10:00:00+00:00\u{0}fix #1\u{0} body \u{0}a.ts\u{0} b.ts \u{0}\u{0}\u{1e}\n\u{1e}c2\u{0}2026-11-02T10:00:00+00:00\u{0}plain\u{0}\u{0}c.ts\u{0}\u{0}";
    let entries = crate::git::parse_commit_log(listing);
    assert_eq!(entries.len(), 2);
    assert_eq!((entries[0].commit.as_str(), entries[0].subject.as_str(), entries[0].body.as_str()), ("c1", "fix #1", "body"));
    assert_eq!(entries[0].files, vec!["a.ts".to_string(), "b.ts".to_string()]);
    assert_eq!((entries[1].commit.as_str(), entries[1].body.as_str(), entries[1].files.clone()), ("c2", "", vec!["c.ts".to_string()]));
    assert!(crate::git::parse_commit_log("  \u{1e} \n").is_empty());
}

#[test]
fn the_history_of_a_path_is_what_git_logs_for_it() {
    let sandbox = Sandbox::new();
    let dir = sandbox.text();
    let run = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(&dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .expect("git runs");
        assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
    };
    run(&["init", "-q"]);
    std::fs::write(sandbox.path.join("a.ts"), "1").expect("write");
    std::fs::write(sandbox.path.join("b.ts"), "1").expect("write");
    run(&["add", "."]);
    run(&["commit", "-q", "-m", "first #7", "-m", "the body"]);
    std::fs::write(sandbox.path.join("a.ts"), "2").expect("write");
    run(&["commit", "-q", "-am", "second"]);
    let git = SystemGit { env: std::env::vars().collect() };
    assert_eq!(git.commit_log(&dir, "HEAD", &[], 5).unwrap(), Vec::new());
    let log = git.commit_log(&dir, "HEAD", &["a.ts".to_string()], 5).unwrap();
    assert_eq!(log.iter().map(|entry| entry.subject.as_str()).collect::<Vec<_>>(), vec!["second", "first #7"]);
    assert_eq!(log[1].body, "the body");
    assert_eq!(log[1].files, vec!["a.ts".to_string()]);
    assert_eq!(git.commit_log(&dir, "HEAD", &["a.ts".to_string(), "b.ts".to_string()], 1).unwrap().len(), 1);
    assert!(git.commit_log(&dir, "no-such-revision", &["a.ts".to_string()], 5).is_err());
}

#[test]
fn a_diff_prefix_alone_names_no_repository_path() {
    let candidates = |path: &str| crate::evidence::packet_candidates(path, "tree");
    assert_eq!(candidates("a/"), ["a/", "tree/a/", "artifact/a/", "references/a/"]);
    assert_eq!(candidates("b/src/x.rs"), ["b/src/x.rs", "tree/b/src/x.rs", "tree/src/x.rs", "artifact/b/src/x.rs", "references/b/src/x.rs"]);
}

#[test]
fn a_goal_that_ends_on_behaviour_says_it_changes() {
    use crate::refactoring_plan::goal_changes_behaviour;
    assert!(goal_changes_behaviour("It changes behaviour"));
}

#[test]
fn a_field_given_three_times_is_one_duplicate_field_error() {
    use crate::refactoring_plan::check_plan;
    let fields = "- **Kind**: tidy\n- **Technique**: extract function\n- **Anchor**: `src/a.ts#fooBar`\n- **Touches**: src/a.ts\n- **Safety net**: the unit tests of a\n- **Main stays green because**: nothing observable changes\n- **Rollback**: revert the commit\n- **Transitional element**: none\n- **Blocked by**: none\n- **Done when**: the tests pass\n";
    let plan = format!(
        "# Plan\n\n## Goal\nTidy the parser. Behaviour does not change.\n\n## Target\nThe parser has its own module.\n\n## Safety net\nThe unit tests.\n\n## Steps\n\n### S01: Do the thing\n{fields}- **Kind**: tidy\n- **Kind**: tidy\n\n## Not doing\nNothing else.\n\n## Open decisions\nNone.\n"
    );
    let check = check_plan(&plan, &crate::tickets::default_ticket_size(), None);
    let duplicates: Vec<&str> = check.errors.iter().filter(|error| error.rule == "duplicate-field").map(|error| error.message.as_str()).collect();
    assert_eq!(duplicates, ["step S01 gives \"Kind\" more than once"], "{:?}", check.errors);
}

#[test]
fn a_caller_that_names_a_symbol_twice_is_one_caller_slice() {
    use crate::context_slices::{context_slices, ChangedFile};
    use crate::repo_map::SourceGraph;
    let a = "export function shared() {\n  return 1\n}\n".to_string();
    let b = "import { shared } from './a'\n\nexport function twice() {\n  shared()\n  shared()\n}\n".to_string();
    let graph = SourceGraph::build(&[("src/a.ts".to_string(), a.clone()), ("src/b.ts".to_string(), b)]);
    let slices = context_slices(&graph, &[ChangedFile { path: "src/a.ts".to_string(), text: a, before: None }]);
    let callers: Vec<(&str, Option<&str>)> = slices.iter().filter(|slice| slice.reason == "caller").map(|slice| (slice.path.as_str(), slice.symbol.as_deref())).collect();
    assert_eq!(callers, [("src/b.ts", Some("twice"))], "{slices:?}");
}

#[test]
fn a_change_that_touches_a_submodule_is_read_with_the_pointer_left_out() {
    let sandbox = Sandbox::new();
    let dir = sandbox.text();
    let run = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(&dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .expect("git runs");
        assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
    };
    run(&["init", "-q"]);
    std::fs::write(sandbox.path.join("a.ts"), "1\n").expect("write");
    std::fs::write(sandbox.path.join("x.lock"), "1\n").expect("write");
    run(&["add", "."]);
    run(&["update-index", "--add", "--cacheinfo", "160000,1111111111111111111111111111111111111111,vendor/sub"]);
    run(&["commit", "-q", "-m", "first"]);
    run(&["tag", "base"]);
    std::fs::write(sandbox.path.join("a.ts"), "1\n2\n").expect("write");
    std::fs::write(sandbox.path.join("x.lock"), "1\n2\n").expect("write");
    run(&["update-index", "--cacheinfo", "160000,2222222222222222222222222222222222222222,vendor/sub"]);
    run(&["commit", "-q", "-am", "second"]);
    let mut runtime = runtime("");
    runtime.git = Box::new(SystemGit { env: std::env::vars().collect() });
    let mut limits = crate::repository_packet::default_packet_limits();
    limits.exclude = vec![("lock".to_string(), vec!["*.lock".to_string()])];
    let read = crate::code_change::read_change(&runtime, &dir, "base", "HEAD", &limits).expect("a submodule pointer does not fail the read");
    assert_eq!(read.change.paths, vec!["a.ts".to_string(), "vendor/sub".to_string(), "x.lock".to_string()]);
    assert_eq!(read.change.changed_lines, 1.0);
    assert_eq!(read.left_out.iter().map(|left| left.path.as_str()).collect::<Vec<_>>(), vec!["vendor/sub", "x.lock"]);
    assert!(!read.diff.contains("Subproject commit"), "{}", read.diff);
}
