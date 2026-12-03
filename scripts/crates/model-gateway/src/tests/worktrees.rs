//! `worktrees clean` over a git that records what it is asked: what the node
//! runner's own goldens cannot reach, a kept file whose entries are not whole.

use super::scenarios::{FixedClock, Sandbox, FIXED_NOW};
use crate::adapters::fs::SystemFiles;
use crate::cli::run_cli;
use crate::json::{parse, Value};
use crate::kept_file::KeptStore;
use crate::ports::{FileStamp, Files, FsError, Git, GitRemote, LockTimings, Runtime};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// A git that answers for no repository, fails the paths and branches it is told to, and notes every call.
struct RecordingGit {
    calls: Arc<Mutex<Vec<String>>>,
    /// The common directory every repository has.
    common: String,
}

impl Git for RecordingGit {
    fn common_dir(&self, _path: &str) -> Result<String, String> {
        // Asked only for the run directories of the sessions kept between rounds.
        Ok(self.common.clone())
    }

    fn add_worktree(&self, _repo: &str, _path: &str) -> Result<(), String> {
        unreachable!("the test adds no worktree")
    }

    fn root(&self, _path: &str) -> Result<Option<String>, String> {
        Ok(None)
    }

    fn remotes(&self, _path: &str) -> Result<Vec<GitRemote>, String> {
        Ok(Vec::new())
    }

    fn remove_worktree(&self, repo: &str, path: &str) -> Result<(), String> {
        self.calls.lock().expect("the calls").push(format!("remove {repo} {path}"));
        if path.contains("stuck") {
            return Err("fatal: stuck".to_string());
        }
        Ok(())
    }

    fn delete_branch(&self, repo: &str, branch: &str) -> Result<(), String> {
        self.calls.lock().expect("the calls").push(format!("branch {repo} {branch}"));
        if branch.contains("keep") {
            return Err("error: branch is checked out".to_string());
        }
        Ok(())
    }

    fn git_dir(&self, _path: &str) -> Result<String, String> {
        unreachable!("the test asks for no git directory")
    }

    fn create_worktree(&self, _repo: &str, _path: &str, _branch: &str, _base: &str) -> Result<(), String> {
        unreachable!("the test creates no worktree")
    }

    fn stage_all(&self, _path: &str) -> Result<(), String> {
        unreachable!("the test stages nothing")
    }

    fn added_files(&self, _path: &str, _base: &str) -> Result<Vec<String>, String> {
        unreachable!("the test adds no file")
    }

    fn staged_files(&self, _path: &str, _base: Option<&str>) -> Result<Vec<String>, String> {
        unreachable!("the test lists nothing")
    }

    fn list_worktrees(&self, _repo: &str) -> Result<Vec<String>, String> {
        unreachable!("the test watches no worktree")
    }

    fn status(&self, _path: &str) -> Result<String, String> {
        unreachable!("the test reads no status")
    }
}

fn runtime(sandbox: &Sandbox, calls: &Arc<Mutex<Vec<String>>>) -> Runtime {
    let root = sandbox.text();
    std::fs::create_dir_all(format!("{root}/state/agent-kit/model-gateway")).expect("state");
    let env = HashMap::from([("HOME".to_string(), format!("{root}/home")), ("XDG_STATE_HOME".to_string(), format!("{root}/state"))]);
    Runtime {
        clock: Box::new(FixedClock(FIXED_NOW)),
        files: Box::new(SystemFiles { cwd: root }),
        lock: LockTimings::default(),
        process: Box::new(crate::adapters::process::SystemProcess { env: env.clone() }),
        git: Box::new(RecordingGit { calls: Arc::clone(calls), common: format!("{}/common", sandbox.text()) }),
        env,
        defaults: crate::SHIPPED_DEFAULTS.to_string(),
        defaults_path: "defaults.json".to_string(),
        routing: crate::SHIPPED_ROUTING.to_string(),
    }
}

fn clean(runtime: &Runtime, input: &str) -> Value {
    let argv: Vec<String> = ["worktrees", "clean", "--json", input].iter().map(|word| word.to_string()).collect();
    let result = run_cli(&argv, runtime);
    parse(result.stdout.trim()).expect("one JSON object")
}

fn kept_file(sandbox: &Sandbox) -> String {
    std::fs::read_to_string(format!("{}/state/agent-kit/model-gateway/kept-worktrees.json", sandbox.text())).expect("the kept file")
}

fn write_kept(sandbox: &Sandbox, text: &str) {
    std::fs::create_dir_all(format!("{}/state/agent-kit/model-gateway", sandbox.text())).expect("state");
    std::fs::write(format!("{}/state/agent-kit/model-gateway/kept-worktrees.json", sandbox.text()), text).expect("kept file");
}

#[test]
fn adding_a_worktree_appends_it_to_the_kept_list_under_the_lock() {
    let sandbox = Sandbox::new();
    let calls = Arc::new(Mutex::new(Vec::new()));
    write_kept(&sandbox, r#"{"version":1,"worktrees":[{"run_id":"a","workflow":"w","repo":"/r","path":"/a","branch":"ba"}]}"#);
    let runtime = runtime(&sandbox, &calls);
    let entry = parse(r#"{"at":"2026-11-04T10:00:00.000Z","branch":"gateway/b","path":"/b","repo":"/r","run_id":"b","workflow":"w"}"#).expect("an entry");

    (KeptStore { runtime: &runtime }).add(&entry).expect("added");

    let kept = kept_file(&sandbox);
    assert!(kept.contains("\"run_id\": \"a\"") && kept.contains("\"run_id\": \"b\""), "{kept}");
    assert!(kept.contains("\"version\": 1"), "{kept}");
    assert_eq!((KeptStore { runtime: &runtime }).list().expect("listed").len(), 2);
}

#[test]
fn an_entry_without_a_path_fails_and_stays_kept_and_one_without_a_repository_is_handed_to_git_as_javascript_spells_it() {
    let sandbox = Sandbox::new();
    let calls = Arc::new(Mutex::new(Vec::new()));
    write_kept(
        &sandbox,
        r#"{"version":1,"worktrees":[null,{"run_id":"r1","workflow":"w","path":"/p","branch":["x",null,2]},{"run_id":"r2","workflow":"w","repo":"/r"},{"run_id":"r3","workflow":"w","repo":false,"path":"/ok","branch":{"a":1}},{"run_id":"r4","repo":null,"path":"/q","branch":true}]}"#,
    );

    let printed = clean(&runtime(&sandbox, &calls), r#"{"all":true}"#);

    let expected = parse(
        r#"{"branch_kept":[],"failed":[
            {"reason":"the kept worktree names no path"},
            {"reason":"the kept worktree names no path","run_id":"r2"}],
          "removed":[
            {"branch":["x",null,2],"run_id":"r1","workflow":"w","worktree":"/p"},
            {"branch":{"a":1},"run_id":"r3","workflow":"w","worktree":"/ok"},
            {"branch":true,"run_id":"r4","worktree":"/q"}],"status":"ok"}"#,
    )
    .expect("expected");
    assert_eq!(printed, expected);
    let asked: Vec<String> = ["remove undefined /p", "branch undefined x,,2", "remove false /ok", "branch false [object Object]", "remove null /q", "branch null true"].iter().map(|call| call.to_string()).collect();
    assert_eq!(*calls.lock().expect("the calls"), asked);
    assert!(kept_file(&sandbox).contains("\"run_id\": \"r2\"") && !kept_file(&sandbox).contains("\"run_id\": \"r3\""));
}

#[test]
fn a_named_workflow_leaves_entries_of_other_workflows_and_entries_without_one() {
    let sandbox = Sandbox::new();
    let calls = Arc::new(Mutex::new(Vec::new()));
    write_kept(
        &sandbox,
        r#"{"version":1,"worktrees":[{"run_id":"a","workflow":"w","repo":"/r","path":"/stuck","branch":"ba"},{"run_id":"b","workflow":"other","repo":"/r","path":"/b","branch":"bb"},{"run_id":"c","repo":"/r","path":"/c","branch":"bc"},{"run_id":"d","workflow":"w","repo":"/r","path":"/d","branch":"keep-d"}]}"#,
    );

    let printed = clean(&runtime(&sandbox, &calls), r#"{"workflow":"w"}"#);

    let expected = parse(
        r#"{"branch_kept":[{"branch":"keep-d","reason":"error: branch is checked out","run_id":"d"}],
          "failed":[{"reason":"fatal: stuck","run_id":"a","worktree":"/stuck"}],
          "removed":[{"branch":"keep-d","run_id":"d","workflow":"w","worktree":"/d"}],"status":"ok"}"#,
    )
    .expect("expected");
    assert_eq!(printed, expected);
    let kept = kept_file(&sandbox);
    assert!(kept.contains("\"run_id\": \"a\"") && kept.contains("\"run_id\": \"b\"") && kept.contains("\"run_id\": \"c\"") && !kept.contains("\"run_id\": \"d\""), "{kept}");
}

#[test]
fn an_entry_whose_run_id_is_not_text_is_removed_and_forgotten_like_any_other() {
    // The second entry has no run id and the first has the number 5; a number is spelled as JavaScript spells it.
    let sandbox = Sandbox::new();
    let calls = Arc::new(Mutex::new(Vec::new()));
    write_kept(&sandbox, r#"{"version":1,"worktrees":[{"run_id":5,"workflow":"w","repo":1.5,"path":"/p","branch":"b"},{"workflow":"w","repo":"/r","path":"/q"}]}"#);

    let printed = clean(&runtime(&sandbox, &calls), r#"{"all":true}"#);

    let removed = printed.as_object().and_then(|object| object.get("removed")).expect("removed");
    let Value::Arr(removed) = removed else { panic!("removed is a list") };
    assert_eq!(removed.len(), 2);
    assert_eq!(kept_file(&sandbox).matches("\"repo\"").count(), 0);
}

#[test]
fn a_kept_file_that_is_not_a_list_of_worktrees_is_refused() {
    let sandbox = Sandbox::new();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let runtime = runtime(&sandbox, &calls);
    for (text, message) in [
        ("not json", "kept-worktrees.json: not JSON: "),
        ("{}", "kept-worktrees.json: must be {\"version\": 1, \"worktrees\": [...]}"),
        ("[]", "kept-worktrees.json: must be {\"version\": 1, \"worktrees\": [...]}"),
        (r#"{"worktrees":{}}"#, "kept-worktrees.json: must be {\"version\": 1, \"worktrees\": [...]}"),
    ] {
        write_kept(&sandbox, text);
        let printed = clean(&runtime, r#"{"all":true}"#);
        let object = printed.as_object().expect("object");
        assert_eq!(object.get("code").and_then(Value::as_str), Some("invalid-config"), "{text}");
        assert!(object.get("message").and_then(Value::as_str).unwrap_or_default().contains(message), "{text}: {printed:?}");
    }
    assert!(calls.lock().expect("the calls").is_empty());
}

#[test]
fn a_kept_file_that_cannot_be_read_is_an_error() {
    let sandbox = Sandbox::new();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let runtime = runtime(&sandbox, &calls);
    // A directory where the file belongs reads as an error that is not "no such file".
    std::fs::create_dir_all(format!("{}/state/agent-kit/model-gateway/kept-worktrees.json", sandbox.text())).expect("directory");

    let printed = clean(&runtime, r#"{"all":true}"#);

    assert_eq!(printed.as_object().and_then(|object| object.get("code")).and_then(Value::as_str), Some("unexpected"));
}

/// The real files, except that a file can no longer be replaced: the disk is full.
struct FullDisk(SystemFiles);

impl Files for FullDisk {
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
        self.0.read_text(path)
    }

    fn write_atomic(&self, _path: &str, _content: &str) -> Result<(), FsError> {
        Err(FsError { code: "ENOSPC".into(), message: "ENOSPC: no space left on device, write".into() })
    }

    fn mkdir_all(&self, path: &str) -> Result<(), FsError> {
        self.0.mkdir_all(path)
    }

    fn create_exclusive(&self, path: &str) -> Result<bool, FsError> {
        self.0.create_exclusive(path)
    }

    fn remove_file(&self, path: &str) -> Result<(), FsError> {
        self.0.remove_file(path)
    }

    fn modified_ms(&self, path: &str) -> Option<i64> {
        self.0.modified_ms(path)
    }

    fn exists(&self, path: &str) -> Result<bool, FsError> {
        self.0.exists(path)
    }

    fn append(&self, path: &str, content: &str) -> Result<(), FsError> {
        self.0.append(path, content)
    }

    fn stamp(&self, path: &str) -> Option<FileStamp> {
        self.0.stamp(path)
    }

    fn write_private(&self, path: &str, content: &str) -> Result<(), FsError> {
        self.0.write_private(path, content)
    }
}

#[test]
fn a_kept_file_that_cannot_be_written_is_an_error_after_the_worktrees_were_removed() {
    let sandbox = Sandbox::new();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let mut runtime = runtime(&sandbox, &calls);
    runtime.files = Box::new(FullDisk(SystemFiles { cwd: sandbox.text() }));
    write_kept(&sandbox, r#"{"version":1,"worktrees":[{"run_id":"a","workflow":"w","repo":"/r","path":"/p","branch":"b"}]}"#);

    let printed = clean(&runtime, r#"{"all":true}"#);

    let object = printed.as_object().expect("object");
    assert_eq!(object.get("code").and_then(Value::as_str), Some("unexpected"));
    assert_eq!(object.get("message").and_then(Value::as_str), Some("ENOSPC: no space left on device, write"));
    assert_eq!(*calls.lock().expect("the calls"), vec!["remove /r /p".to_string(), "branch /r b".to_string()]);
    assert!(kept_file(&sandbox).contains("\"run_id\":\"a\""), "the file is as it was");
}

fn plant_kept_home(sandbox: &Sandbox, run_id: &str) -> String {
    let dir = format!("{}/common/model-gateway/runs/{run_id}/kept-home/sessions", sandbox.text());
    std::fs::create_dir_all(&dir).expect("kept home");
    std::fs::write(format!("{dir}/s1.jsonl"), "round 1").expect("a session");
    format!("{}/common/model-gateway/runs/{run_id}/kept-home", sandbox.text())
}

fn with_tmp(sandbox: &Sandbox, runtime: &mut Runtime) {
    std::fs::create_dir_all(format!("{}/tmp", sandbox.text())).expect("tmp");
    runtime.env.insert("TMPDIR".to_string(), format!("{}/tmp", sandbox.text()));
}

const ID_A: &str = "20261104T100000Z-00000a";
const ID_B: &str = "20261104T100001Z-00000b";

#[test]
fn clean_removes_the_kept_homes_a_dead_gateway_left_for_the_workflows_runs() {
    let sandbox = Sandbox::new();
    let calls = Arc::new(Mutex::new(Vec::new()));
    write_kept(
        &sandbox,
        &format!(r#"{{"version":1,"worktrees":[{{"run_id":"{ID_A}","workflow":"w","repo":"/r","path":"/a","branch":"ba"}},{{"run_id":"{ID_B}","workflow":"other","repo":"/r","path":"/b","branch":"bb"}}]}}"#),
    );
    let mut runtime = runtime(&sandbox, &calls);
    with_tmp(&sandbox, &mut runtime);
    let (mine, theirs) = (plant_kept_home(&sandbox, ID_A), plant_kept_home(&sandbox, ID_B));
    // A directory in the temporary directory that only looks like a ladder's is never the gateway's to delete.
    let stranger = format!("{}/tmp/model-gateway-ladder-w-abc123", sandbox.text());
    std::fs::create_dir_all(&stranger).expect("a stranger");

    let result = clean(&runtime, r#"{"workflow":"w"}"#);

    assert!(!std::path::Path::new(&mine).exists());
    assert!(std::path::Path::new(&theirs).exists());
    let removed = match result.as_object().and_then(|object| object.get("kept_homes_removed")) {
        Some(Value::Arr(items)) => items.len(),
        other => panic!("{other:?}"),
    };
    assert_eq!(removed, 1);
    // `all` takes the rest, and nothing else.
    clean(&runtime, r#"{"all":true}"#);
    assert!(!std::path::Path::new(&theirs).exists());
    assert!(std::path::Path::new(&stranger).exists());
}

#[test]
fn clean_never_builds_a_path_from_an_id_that_is_not_a_run_id() {
    let sandbox = Sandbox::new();
    let calls = Arc::new(Mutex::new(Vec::new()));
    write_kept(&sandbox, r#"{"version":1,"worktrees":[{"run_id":"../../x","workflow":"w","repo":"/r","path":"/a","branch":"ba"},{"run_id":"/etc","workflow":"w","repo":"/r","path":"/b","branch":"bb"}]}"#);
    let mut runtime = runtime(&sandbox, &calls);
    with_tmp(&sandbox, &mut runtime);
    let victim = format!("{}/common/x/kept-home", sandbox.text());
    std::fs::create_dir_all(&victim).expect("a directory an escaping id would reach");

    clean(&runtime, r#"{"workflow":"w"}"#);

    assert!(std::path::Path::new(&victim).exists());
}

#[test]
fn a_kept_list_that_cannot_be_read_is_a_warning_and_not_a_silent_nothing() {
    let sandbox = Sandbox::new();
    let calls = Arc::new(Mutex::new(Vec::new()));
    write_kept(&sandbox, "not json");
    let runtime = runtime(&sandbox, &calls);

    let (removed, warnings) = crate::worktrees::discard_kept_homes(&runtime, &crate::worktrees::Selection::All);

    assert!(removed.is_empty());
    assert!(warnings.iter().any(|warning| warning.contains("could not be listed")), "{warnings:?}");
}

#[test]
fn run_ids_are_exactly_the_shape_the_gateway_makes() {
    let made = crate::run::run_id(1_793_786_400_123, "0a1b2c");
    assert!(crate::run::is_run_id(&made), "{made}");
    for bad in ["", ".", "..", "../x", "a/b", "20261104T100000Z-00000a/x", "-rf", ".hidden", "a b", "a\n", "/20261104T100000Z-00000a", "a..b", &"x".repeat(65)] {
        assert!(!crate::run::is_run_id(bad), "{bad:?}");
    }
}

#[test]
fn workflow_end_removes_the_kept_homes_of_the_workflows_runs() {
    let sandbox = Sandbox::new();
    let calls = Arc::new(Mutex::new(Vec::new()));
    write_kept(&sandbox, &format!(r#"{{"version":1,"worktrees":[{{"run_id":"{ID_A}","workflow":"w","repo":"/r","path":"/a","branch":"ba"}}]}}"#));
    let mut runtime = runtime(&sandbox, &calls);
    with_tmp(&sandbox, &mut runtime);
    let home = plant_kept_home(&sandbox, ID_A);
    let argv: Vec<String> = ["workflow", "start", "--json", r#"{"name":"w"}"#].iter().map(|word| word.to_string()).collect();
    run_cli(&argv, &runtime);

    let argv: Vec<String> = ["workflow", "end", "--json", r#"{"name":"w"}"#].iter().map(|word| word.to_string()).collect();
    let result = run_cli(&argv, &runtime);

    assert!(result.stdout.contains(r#""status": "ok""#) || result.stdout.contains(r#""status":"ok""#), "{}", result.stdout);
    assert!(!std::path::Path::new(&home).exists());
    // The worktree itself is still kept for `worktrees clean`.
    assert!(kept_file(&sandbox).contains(ID_A));
}

#[test]
fn a_git_that_records_nothing_seals_and_verifies_nothing() {
    let git = RecordingGit { calls: Arc::new(Mutex::new(Vec::new())), common: String::new() };

    assert_eq!(git.seal("/repo", "/repo/work"), Ok(()));
    assert_eq!(git.verify_worktree("/repo/work"), Ok(()));
}

#[test]
fn a_kept_home_that_cannot_be_removed_is_a_warning_on_workflow_end_and_on_clean() {
    use std::os::unix::fs::PermissionsExt;
    let sandbox = Sandbox::new();
    let calls = Arc::new(Mutex::new(Vec::new()));
    write_kept(&sandbox, &format!(r#"{{"version":1,"worktrees":[{{"run_id":"{ID_A}","workflow":"w","repo":"/r","path":"/a","branch":"ba"}}]}}"#));
    let mut runtime = runtime(&sandbox, &calls);
    with_tmp(&sandbox, &mut runtime);
    let home = plant_kept_home(&sandbox, ID_A);
    // A directory entry cannot be removed from a directory that may not be written to.
    let run_dir = format!("{}/common/model-gateway/runs/{ID_A}", sandbox.text());
    std::fs::set_permissions(&run_dir, std::fs::Permissions::from_mode(0o555)).expect("a read-only run directory");
    let argv = |words: [&str; 4]| -> Vec<String> { words.iter().map(|word| word.to_string()).collect() };
    run_cli(&argv(["workflow", "start", "--json", r#"{"name":"w"}"#]), &runtime);

    let ended = run_cli(&argv(["workflow", "end", "--json", r#"{"name":"w"}"#]), &runtime);
    let cleaned = clean(&runtime, r#"{"workflow":"w"}"#);

    std::fs::set_permissions(&run_dir, std::fs::Permissions::from_mode(0o755)).expect("writable again");
    assert!(std::path::Path::new(&home).exists());
    assert!(ended.stdout.contains("was not removed"), "{}", ended.stdout);
    let warnings = match cleaned.as_object().and_then(|object| object.get("warnings")) {
        Some(Value::Arr(items)) => items.len(),
        other => panic!("{other:?}"),
    };
    assert_eq!(warnings, 1);
}
