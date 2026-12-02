//! The run home kept between rounds (#1065): the session of round one is in the home of round two, a credential
//! is never kept, and the kept state goes when the run ends. A fake file system and a fake client stand in.

use crate::client_run::{ClientRun, ClientRunRequest};
use crate::extras::RunExtras;
use crate::kept_home::{discard, is_credential, keep, kept_dir, restore, state_paths};
use crate::launchers::{GitView, LaunchPaths, LaunchRequest};
use crate::ports::{Files, FsError, Process, ProcessCommand, ProcessResult};
use crate::run::{RunClient, RunMode};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

/// Files in memory with real directories: a path lists what is under it, a copy and a removal take the whole tree.
#[derive(Default, Clone)]
struct Tree(Arc<Mutex<BTreeMap<String, String>>>);

impl Tree {
    fn with(self, path: &str, text: &str) -> Tree {
        self.0.lock().unwrap().insert(path.to_string(), text.to_string());
        self
    }
    fn paths(&self) -> Vec<String> {
        self.0.lock().unwrap().keys().cloned().collect()
    }
    fn has(&self, path: &str) -> bool {
        self.0.lock().unwrap().contains_key(path)
    }
}

fn missing(path: &str) -> FsError {
    FsError { code: "ENOENT".into(), message: format!("ENOENT: {path}") }
}

impl Files for Tree {
    fn read_text(&self, path: &str) -> Result<String, FsError> {
        self.0.lock().unwrap().get(path).cloned().ok_or_else(|| missing(path))
    }
    fn write_atomic(&self, path: &str, content: &str) -> Result<(), FsError> {
        self.write_private(path, content)
    }
    fn mkdir_all(&self, _path: &str) -> Result<(), FsError> {
        Ok(())
    }
    fn create_exclusive(&self, _path: &str) -> Result<bool, FsError> {
        Ok(true)
    }
    fn remove_file(&self, path: &str) -> Result<(), FsError> {
        self.remove(path)
    }
    fn modified_ms(&self, _path: &str) -> Option<i64> {
        None
    }
    fn exists(&self, path: &str) -> Result<bool, FsError> {
        let files = self.0.lock().unwrap();
        Ok(files.contains_key(path) || files.keys().any(|key| key.starts_with(&format!("{path}/"))))
    }
    fn append(&self, _path: &str, _content: &str) -> Result<(), FsError> {
        Ok(())
    }
    fn stamp(&self, _path: &str) -> Option<crate::ports::FileStamp> {
        None
    }
    fn write_private(&self, path: &str, content: &str) -> Result<(), FsError> {
        self.0.lock().unwrap().insert(path.to_string(), content.to_string());
        Ok(())
    }
    fn write_text(&self, path: &str, content: &str) -> Result<(), FsError> {
        self.write_private(path, content)
    }
    fn temp_dir(&self, parent: &str, prefix: &str) -> Result<String, FsError> {
        Ok(format!("{parent}/{prefix}-tmp"))
    }
    fn remove(&self, path: &str) -> Result<(), FsError> {
        self.0.lock().unwrap().retain(|key, _| key != path && !key.starts_with(&format!("{path}/")));
        Ok(())
    }
    fn copy_tree(&self, from: &str, to: &str) -> Result<(), FsError> {
        let mut files = self.0.lock().unwrap();
        let copied: Vec<(String, String)> = files.iter().filter(|(key, _)| key.as_str() == from || key.starts_with(&format!("{from}/"))).map(|(key, text)| (format!("{to}{}", &key[from.len()..]), text.clone())).collect();
        files.extend(copied);
        Ok(())
    }
    fn list_dir(&self, path: &str) -> Result<Vec<String>, FsError> {
        let files = self.0.lock().unwrap();
        let prefix = format!("{path}/");
        let mut names: Vec<String> = files.keys().filter_map(|key| key.strip_prefix(&prefix)).map(|rest| rest.split('/').next().unwrap_or(rest).to_string()).collect();
        names.dedup();
        if names.is_empty() {
            return Err(missing(path));
        }
        Ok(names)
    }
}

#[test]
fn only_sessions_are_kept_and_a_credential_under_them_is_not() {
    let home = Tree::default().with("/run/client-home/sessions/2026/s1.jsonl", "round 1").with("/run/client-home/sessions/2026/auth.json", "token").with("/run/client-home/auth.json", "tokens").with("/run/client-home/.credentials.json", "secret");
    let kept = kept_dir("/run");
    assert_eq!(kept, "/run/kept-home");
    assert!(keep(&home, RunClient::Codex, "/run/client-home", &kept).is_empty());
    assert_eq!(home.paths().into_iter().filter(|path| path.starts_with("/run/kept-home")).collect::<Vec<_>>(), ["/run/kept-home/sessions/2026/s1.jsonl"]);
    // A client with no session state, and a home without it, keep nothing.
    assert!(state_paths(RunClient::Agy).is_empty());
    let none = Tree::default().with("/h/other", "x");
    assert!(keep(&none, RunClient::Opencode, "/h", "/k").is_empty() && !none.has("/k"));
    for name in [".credentials.json", "auth.json", "mcp-auth.json", "api.key", "id_token", ".env"] {
        assert!(is_credential(name), "{name}");
    }
    assert!(!is_credential("rollout-1.jsonl") && !is_credential("ses_abc.json"));
}

#[test]
fn what_the_next_round_gets_is_what_the_last_kept_and_the_kept_state_goes_with_the_run() {
    let disk = Tree::default().with("/run/kept-home/sessions/s1.jsonl", "round 1");
    assert!(restore(&disk, RunClient::Codex, "/run/kept-home", "/run/client-home").is_empty());
    assert_eq!(disk.read_text("/run/client-home/sessions/s1.jsonl").unwrap(), "round 1");
    // A round that finds a newer file keeps it in place of the old state.
    disk.write_private("/run/client-home/sessions/s2.jsonl", "round 2").unwrap();
    keep(&disk, RunClient::Codex, "/run/client-home", "/run/kept-home");
    assert!(disk.has("/run/kept-home/sessions/s1.jsonl") && disk.has("/run/kept-home/sessions/s2.jsonl"));
    assert_eq!(discard(&disk, "/run/kept-home"), None);
    assert!(disk.paths().iter().all(|path| !path.starts_with("/run/kept-home")));
}

/// A client that, in round one, writes a session and a credential into its home, and in later rounds records what
/// its home already held at launch.
struct Client {
    files: Tree,
    seen: Mutex<Vec<Vec<String>>>,
}

impl Process for Client {
    fn resolve(&self, _binary: &str) -> Option<String> {
        None
    }
    fn exec(&self, _command: &str, _args: &[&str], _timeout_ms: Option<u64>) -> Result<ProcessResult, String> {
        Err("no program".into())
    }
    fn run(&self, command: &ProcessCommand) -> Result<ProcessResult, String> {
        let home = command.env.get("CODEX_HOME").cloned().expect("codex runs in its own home");
        let held: Vec<String> = self.files.paths().into_iter().filter(|path| path.starts_with(&format!("{home}/sessions/"))).collect();
        let first = self.seen.lock().unwrap().is_empty();
        self.seen.lock().unwrap().push(held);
        if first {
            self.files.write_private(&format!("{home}/sessions/s1.jsonl"), "round 1").unwrap();
            self.files.write_private(&format!("{home}/sessions/auth.json"), "token").unwrap();
        }
        Ok(ProcessResult { stdout: String::new(), stderr: String::new(), exit_code: 0, timed_out: false })
    }
}

fn request(keep_home: Option<String>) -> ClientRunRequest {
    ClientRunRequest {
        launch: LaunchRequest { model: "m".into(), time_limit_s: 30.0, max_price_usd: None, mode: Some(RunMode::Write), provider: None, effort: None },
        binary: "codex".into(),
        client: RunClient::Codex,
        prompt: "go".into(),
        paths: LaunchPaths { export_dir: "/run/vibe".into(), prompt_path: "/run/prompt.md".into(), run_dir: Some("/run".into()), work_dir: "/run/work".into(), git_writable: None, git_view: GitView::default() },
        extras: RunExtras { keep_home, ..RunExtras::default() },
    }
}

#[test]
fn the_session_of_round_one_is_in_the_home_of_round_two_and_no_credential_is_kept() {
    let disk = Tree::default().with("/home/me/.codex/auth.json", "{}");
    let env = HashMap::from([("HOME".to_string(), "/home/me".to_string()), ("AGENT_KIT_SANDBOX".to_string(), "host".to_string())]);
    let client = Client { files: disk.clone(), seen: Mutex::new(Vec::new()) };
    let launch = |request: &ClientRunRequest| ClientRun { process: &client, files: &disk, clock: &crate::adapters::clock::SystemClock, env: &env }.launch(request).expect("a launch");
    let kept = Some(kept_dir("/run"));
    launch(&request(kept.clone()));
    // The home of round one is gone; its session is kept, its credential is not.
    assert!(!disk.paths().iter().any(|path| path.starts_with("/run/client-home")));
    assert_eq!(disk.paths().into_iter().filter(|path| path.starts_with("/run/kept-home")).collect::<Vec<_>>(), ["/run/kept-home/sessions/s1.jsonl"]);
    launch(&request(kept.clone()));
    let seen = client.seen.lock().unwrap().clone();
    assert!(seen[0].is_empty(), "round one starts with no session: {seen:?}");
    assert_eq!(seen[1], ["/run/client-home/sessions/s1.jsonl"], "round two finds the session of round one, and no credential of it");
    // The run ends: the kept state goes.
    assert_eq!(discard(&disk, kept.as_deref().unwrap_or_default()), None);
    assert!(!disk.paths().iter().any(|path| path.starts_with("/run/kept-home")));
    // A launch that is not asked to keep anything keeps nothing.
    launch(&request(None));
    assert!(!disk.paths().iter().any(|path| path.starts_with("/run/kept-home")));
}

/// An OpenCode that writes a session and its sign-in under its data directory in round one, and records what that
/// directory holds at the start of every launch.
struct OpenCode {
    files: Tree,
    seen: Mutex<Vec<Vec<String>>>,
}

impl Process for OpenCode {
    fn resolve(&self, _binary: &str) -> Option<String> {
        None
    }
    fn exec(&self, _command: &str, _args: &[&str], _timeout_ms: Option<u64>) -> Result<ProcessResult, String> {
        Err("no program".into())
    }
    fn run(&self, command: &ProcessCommand) -> Result<ProcessResult, String> {
        let data = format!("{}/opencode", command.env.get("XDG_DATA_HOME").cloned().expect("opencode keeps its data in its home"));
        let held: Vec<String> = self.files.paths().into_iter().filter(|path| path.starts_with(&data)).collect();
        let first = self.seen.lock().unwrap().is_empty();
        self.seen.lock().unwrap().push(held);
        if first {
            self.files.write_private(&format!("{data}/storage/session/ses_1.json"), "round 1").unwrap();
            self.files.write_private(&format!("{data}/auth.json"), "token").unwrap();
        }
        Ok(ProcessResult { stdout: String::new(), stderr: String::new(), exit_code: 0, timed_out: false })
    }
}

#[test]
fn an_opencode_session_in_its_run_home_is_in_the_next_rounds_home_and_its_sign_in_is_not() {
    let disk = Tree::default();
    let env = HashMap::from([("HOME".to_string(), "/home/me".to_string()), ("AGENT_KIT_SANDBOX".to_string(), "host".to_string())]);
    let client = OpenCode { files: disk.clone(), seen: Mutex::new(Vec::new()) };
    let launch = || {
        let mut asked = request(Some(kept_dir("/run")));
        asked.client = RunClient::Opencode;
        asked.launch.model = "opencode-go/kimi".into();
        ClientRun { process: &client, files: &disk, clock: &crate::adapters::clock::SystemClock, env: &env }.launch(&asked).expect("a launch")
    };
    launch();
    assert_eq!(disk.paths().into_iter().filter(|path| path.starts_with("/run/kept-home")).collect::<Vec<_>>(), ["/run/kept-home/.local/share/opencode/storage/session/ses_1.json"]);
    launch();
    let seen = client.seen.lock().unwrap().clone();
    assert!(seen[0].is_empty(), "{seen:?}");
    assert_eq!(seen[1], ["/run/client-home/.local/share/opencode/storage/session/ses_1.json"]);
}

// Symlinks in a client's session directory are never followed, in either direction.

mod links {
    use crate::adapters::fs::SystemFiles;
    use crate::kept_home::{keep, restore};
    use crate::run::RunClient;
    use std::path::Path;

    fn scratch(name: &str) -> String {
        let dir = std::env::temp_dir().join(format!("kept-links-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch");
        dir.to_string_lossy().into_owned()
    }

    #[test]
    fn a_planted_symlink_is_not_followed_when_keeping() {
        let root = scratch("keep");
        let files = SystemFiles { cwd: root.clone() };
        let (home, kept) = (format!("{root}/home"), format!("{root}/kept"));
        std::fs::create_dir_all(format!("{home}/sessions/2026")).expect("sessions");
        std::fs::write(format!("{home}/sessions/2026/s1.jsonl"), "round 1").expect("a session");
        std::fs::write(format!("{root}/secret.txt"), "outside").expect("a file outside");
        std::fs::create_dir_all(format!("{root}/outside-dir")).expect("a folder outside");
        std::fs::write(format!("{root}/outside-dir/key"), "k").expect("a file in it");
        std::os::unix::fs::symlink(format!("{root}/secret.txt"), format!("{home}/sessions/planted.txt")).expect("a planted link");
        std::os::unix::fs::symlink(format!("{root}/outside-dir"), format!("{home}/sessions/planted-dir")).expect("a planted folder link");

        assert!(keep(&files, RunClient::Codex, &home, &kept).is_empty());

        assert_eq!(std::fs::read_to_string(format!("{kept}/sessions/2026/s1.jsonl")).as_deref().ok(), Some("round 1"));
        assert!(std::fs::symlink_metadata(format!("{kept}/sessions/planted.txt")).is_err(), "the link was copied");
        assert!(std::fs::symlink_metadata(format!("{kept}/sessions/planted-dir")).is_err(), "the folder link was copied");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_planted_symlink_is_not_followed_when_restoring_and_nothing_is_written_through_one() {
        let root = scratch("restore");
        let files = SystemFiles { cwd: root.clone() };
        let (home, kept) = (format!("{root}/home"), format!("{root}/kept"));
        std::fs::create_dir_all(format!("{kept}/sessions")).expect("kept sessions");
        std::fs::write(format!("{kept}/sessions/s1.jsonl"), "round 1").expect("a session");
        std::fs::write(format!("{root}/secret.txt"), "outside").expect("a file outside");
        std::os::unix::fs::symlink(format!("{root}/secret.txt"), format!("{kept}/sessions/planted.txt")).expect("a planted link");
        // The home holds a link where the sessions go: restoring replaces it and writes nothing through it.
        std::fs::create_dir_all(&home).expect("home");
        std::fs::create_dir_all(format!("{root}/elsewhere")).expect("elsewhere");
        std::os::unix::fs::symlink(format!("{root}/elsewhere"), format!("{home}/sessions")).expect("a link at the destination");

        assert!(restore(&files, RunClient::Codex, &kept, &home).is_empty());

        assert_eq!(std::fs::read_to_string(format!("{home}/sessions/s1.jsonl")).as_deref().ok(), Some("round 1"));
        assert!(std::fs::symlink_metadata(format!("{home}/sessions/planted.txt")).is_err());
        assert!(!Path::new(&format!("{root}/elsewhere/s1.jsonl")).exists(), "written through the link");
        assert_eq!(std::fs::read_to_string(format!("{root}/secret.txt")).as_deref().ok(), Some("outside"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_kept_directory_that_leads_out_of_it_is_refused() {
        let root = scratch("escape");
        let files = SystemFiles { cwd: root.clone() };
        let (home, kept) = (format!("{root}/home"), format!("{root}/kept"));
        std::fs::create_dir_all(format!("{root}/outside/sessions")).expect("outside");
        std::fs::write(format!("{root}/outside/sessions/s9.jsonl"), "not ours").expect("a file outside");
        // A directory inside the kept state is a link to another place: nothing of it is restored.
        std::fs::create_dir_all(&kept).expect("kept");
        std::os::unix::fs::symlink(format!("{root}/outside/sessions"), format!("{kept}/sessions")).expect("a kept dir that is a link");
        std::fs::create_dir_all(&home).expect("home");

        let warnings = restore(&files, RunClient::Codex, &kept, &home);

        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("could not be restored"), "{warnings:?}");
        assert!(!Path::new(&format!("{home}/sessions")).exists());
        let _ = std::fs::remove_dir_all(&root);
    }
}
