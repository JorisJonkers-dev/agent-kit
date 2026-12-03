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
struct Tree(Arc<Mutex<BTreeMap<String, String>>>, Arc<Mutex<Vec<String>>>);

impl Tree {
    fn with(self, path: &str, text: &str) -> Tree {
        self.0.lock().unwrap().insert(path.to_string(), text.to_string());
        self
    }
    /// A path that is a symlink: a copy that follows it would read what it points at.
    fn link(self, path: &str) -> Tree {
        self.1.lock().unwrap().push(path.to_string());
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
    /// Confines as the real file system does: a path outside its root is refused, a link is skipped.
    fn copy_tree_confined(&self, from: &str, from_root: &str, to: &str, to_root: &str) -> Result<(), FsError> {
        let inside = |path: &str, root: &str| !path.split('/').any(|part| part == "..") && (path == root || path.starts_with(&format!("{root}/")));
        if !inside(from, from_root) || !inside(to, to_root) {
            return Err(FsError { code: "EPERM".into(), message: format!("EPERM: {from} or {to} leaves its root") });
        }
        let links = self.1.lock().unwrap().clone();
        let mut files = self.0.lock().unwrap();
        let under = |key: &str, path: &str| key == path || key.starts_with(&format!("{path}/"));
        let copied: Vec<(String, String)> = files.iter().filter(|(key, _)| under(key, from) && !links.iter().any(|link| under(key, link))).map(|(key, text)| (format!("{to}{}", &key[from.len()..]), text.clone())).collect();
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

/// The same files, but a copy of anything under `copy_fails` is refused halfway, after one file is written.
struct Refusing {
    inner: Tree,
    copy_fails: &'static str,
    /// A removal of a path ending so is refused.
    remove_fails: &'static str,
}

impl Files for Refusing {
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
    fn stamp(&self, path: &str) -> Option<crate::ports::FileStamp> {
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
        if path.ends_with(self.remove_fails) {
            return Err(FsError { code: "EPERM".into(), message: "not permitted".into() });
        }
        self.inner.remove(path)
    }
    fn copy_tree_confined(&self, from: &str, from_root: &str, to: &str, to_root: &str) -> Result<(), FsError> {
        if from.starts_with(self.copy_fails) {
            self.inner.write_private(&format!("{to}/half.json"), "half")?;
            return Err(FsError { code: "EIO".into(), message: "disk full".into() });
        }
        self.inner.copy_tree_confined(from, from_root, to, to_root)
    }
    fn list_dir(&self, path: &str) -> Result<Vec<String>, FsError> {
        self.inner.list_dir(path)
    }
}

#[test]
fn a_copy_that_fails_is_a_warning_and_a_half_kept_state_is_not_left_behind() {
    let home = Refusing { inner: Tree::default().with("/h/sessions/s1.jsonl", "x"), copy_fails: "/h", remove_fails: "<none>" };
    let warnings = keep(&home, RunClient::Codex, "/h", "/k");
    assert_eq!(warnings, ["the codex state sessions could not be kept for the next round: disk full"]);
    assert!(!home.inner.paths().iter().any(|path| path.starts_with("/k")), "{:?}", home.inner.paths());
    let kept = Refusing { inner: Tree::default().with("/k/sessions/s1.jsonl", "x"), copy_fails: "/k", remove_fails: "<none>" };
    let warnings = restore(&kept, RunClient::Codex, "/k", "/h");
    assert_eq!(warnings, ["the kept codex state sessions could not be restored: disk full"]);
}

#[test]
fn a_kept_state_the_client_removed_that_cannot_be_removed_is_a_warning() {
    // The client removed its sessions during the round, and what was kept of them cannot be removed either.
    let home = Refusing { inner: Tree::default().with("/k/sessions/s1.jsonl", "old"), copy_fails: "<none>", remove_fails: "/k/sessions" };
    let warnings = keep(&home, RunClient::Codex, "/h", "/k");
    assert_eq!(warnings, ["the codex state sessions kept before could not be removed: not permitted"]);
}

#[test]
fn a_credential_that_cannot_be_removed_is_a_warning_and_nothing_of_the_copy_stays() {
    let home = Refusing { inner: Tree::default().with("/h/sessions/s1.jsonl", "x").with("/h/sessions/auth.json", "token"), copy_fails: "<none>", remove_fails: "auth.json" };
    let warnings = keep(&home, RunClient::Codex, "/h", "/k");
    assert_eq!(warnings, ["the codex state sessions could not be kept for the next round: not permitted"]);
    assert!(!home.inner.paths().iter().any(|path| path.starts_with("/k")), "{:?}", home.inner.paths());
}

#[test]
fn only_sessions_are_kept_and_a_credential_under_them_is_not() {
    let home = Tree::default().with("/run/client-home/sessions/2026/s1.jsonl", "round 1").with("/run/client-home/sessions/2026/auth.json", "token").with("/run/client-home/auth.json", "tokens").with("/run/client-home/.credentials.json", "secret");
    let kept = kept_dir("/run");
    assert_eq!(kept, "/run/kept-home");
    assert_eq!(keep(&home, RunClient::Codex, "/run/client-home", &kept), ["1 credential file(s) in the codex state sessions were not kept"]);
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

#[test]
fn a_link_in_the_state_is_never_kept_or_restored_and_a_path_outside_its_root_is_refused() {
    let home = Tree::default().with("/run/home/sessions/s1.jsonl", "round 1").with("/run/home/sessions/planted/key", "stolen").link("/run/home/sessions/planted");
    assert!(keep(&home, RunClient::Codex, "/run/home", "/run/kept-home").is_empty());
    assert!(home.has("/run/kept-home/sessions/s1.jsonl") && !home.has("/run/kept-home/sessions/planted/key"));
    let kept = Tree::default().with("/run/kept-home/sessions/s1.jsonl", "round 1").with("/run/kept-home/sessions/planted/key", "stolen").link("/run/kept-home/sessions/planted");
    assert!(restore(&kept, RunClient::Codex, "/run/kept-home", "/run/next").is_empty());
    assert!(kept.has("/run/next/sessions/s1.jsonl") && !kept.has("/run/next/sessions/planted/key"));
    // A source or target outside its root, or climbing out with `..`, is refused with a warning and nothing is copied.
    let outside = Tree::default().with("/elsewhere/sessions/s1.jsonl", "x");
    assert_eq!(keep(&outside, RunClient::Codex, "/elsewhere/../run/home", "/run/kept-home").len(), 0);
    assert!(outside.copy_tree_confined("/elsewhere/sessions", "/run/home", "/run/kept-home/sessions", "/run/kept-home").is_err());
    assert!(outside.copy_tree_confined("/run/home/sessions", "/run/home", "/run/kept-home/../x", "/run/kept-home").is_err());
    assert!(!outside.has("/run/kept-home/sessions/s1.jsonl"));
    // A file system that cannot confine a copy does not fall back to one that follows links.
    struct NoLinks;
    impl Files for NoLinks {
        fn read_text(&self, _: &str) -> Result<String, FsError> {
            Err(missing("x"))
        }
        fn write_atomic(&self, _: &str, _: &str) -> Result<(), FsError> {
            Ok(())
        }
        fn mkdir_all(&self, _: &str) -> Result<(), FsError> {
            Ok(())
        }
        fn create_exclusive(&self, _: &str) -> Result<bool, FsError> {
            Ok(true)
        }
        fn remove_file(&self, _: &str) -> Result<(), FsError> {
            Ok(())
        }
        fn modified_ms(&self, _: &str) -> Option<i64> {
            None
        }
        fn exists(&self, _: &str) -> Result<bool, FsError> {
            Ok(true)
        }
        fn append(&self, _: &str, _: &str) -> Result<(), FsError> {
            Ok(())
        }
        fn stamp(&self, _: &str) -> Option<crate::ports::FileStamp> {
            None
        }
        fn write_private(&self, _: &str, _: &str) -> Result<(), FsError> {
            Ok(())
        }
        fn write_text(&self, _: &str, _: &str) -> Result<(), FsError> {
            Ok(())
        }
        fn temp_dir(&self, parent: &str, _: &str) -> Result<String, FsError> {
            Ok(parent.to_string())
        }
        fn remove(&self, _: &str) -> Result<(), FsError> {
            Ok(())
        }
        fn copy_tree(&self, _: &str, _: &str) -> Result<(), FsError> {
            panic!("kept state is never copied by the link-following copy")
        }
    }
    let warnings = keep(&NoLinks, RunClient::Codex, "/h", "/k");
    assert!(warnings.len() == 1 && warnings[0].contains("ENOSYS"), "{warnings:?}");
}

#[test]
fn a_directory_named_like_a_credential_is_searched_and_not_removed() {
    let home = Tree::default().with("/h/sessions/-Users-x-auth-service/s1.jsonl", "round 1").with("/h/sessions/-Users-x-auth-service/auth.json", "token");
    assert_eq!(keep(&home, RunClient::Codex, "/h", "/k").len(), 1);
    assert!(home.has("/k/sessions/-Users-x-auth-service/s1.jsonl") && !home.has("/k/sessions/-Users-x-auth-service/auth.json"));
}

#[test]
fn a_state_the_client_removed_during_the_round_is_not_kept_from_the_round_before() {
    let disk = Tree::default().with("/run/kept-home/sessions/old.jsonl", "round 1").with("/run/home/other", "x");
    assert!(keep(&disk, RunClient::Codex, "/run/home", "/run/kept-home").is_empty());
    assert!(!disk.has("/run/kept-home/sessions/old.jsonl"));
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
    use crate::ports::Files;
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

    #[test]
    fn a_link_as_the_source_is_not_copied_a_destination_that_leads_out_is_refused_and_a_tree_that_is_too_deep_fails() {
        let root = scratch("edges");
        let files = SystemFiles { cwd: root.clone() };
        let (home, kept) = (format!("{root}/home"), format!("{root}/kept"));
        std::fs::create_dir_all(&home).expect("home");
        std::fs::write(format!("{home}/real.txt"), "x").expect("a file");
        std::os::unix::fs::symlink(format!("{home}/real.txt"), format!("{home}/link.txt")).expect("a link inside the home");
        // A link as the source itself, even one that points inside its root, is not followed: nothing is copied.
        assert!(files.copy_tree_confined(&format!("{home}/link.txt"), &home, &format!("{kept}/link.txt"), &kept).is_ok());
        assert!(!Path::new(&format!("{kept}/link.txt")).exists());
        // A directory of the kept state that is a link out of it: the destination leads out and is refused.
        std::fs::create_dir_all(format!("{root}/outside")).expect("outside");
        std::fs::create_dir_all(&kept).expect("kept");
        std::os::unix::fs::symlink(format!("{root}/outside"), format!("{kept}/out")).expect("a link out of the kept directory");
        assert!(files.copy_tree_confined(&format!("{home}/real.txt"), &home, &format!("{kept}/out/real.txt"), &kept).is_err());
        assert!(!Path::new(&format!("{root}/outside/real.txt")).exists());
        // A tree nested deeper than a session ever is fails the copy.
        std::fs::create_dir_all(format!("{home}/deep{}", "/d".repeat(20))).expect("a deep tree");
        assert!(files.copy_tree_confined(&format!("{home}/deep"), &home, &format!("{kept}/deep"), &kept).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_link_to_a_device_a_fifo_and_a_tree_that_is_too_large_are_not_copied() {
        let root = scratch("devices");
        let files = SystemFiles { cwd: root.clone() };
        let (home, kept) = (format!("{root}/home"), format!("{root}/kept"));
        std::fs::create_dir_all(format!("{home}/sessions")).expect("sessions");
        std::fs::write(format!("{home}/sessions/s1.jsonl"), "round 1").expect("a session");
        // A link to /dev/zero would fill the disk if it were followed; a fifo would hang the copy that opened it.
        std::os::unix::fs::symlink("/dev/zero", format!("{home}/sessions/zero")).expect("a link to a device");
        assert!(std::process::Command::new("mkfifo").arg(format!("{home}/sessions/pipe")).status().expect("mkfifo").success());

        assert!(keep(&files, RunClient::Codex, &home, &kept).is_empty());

        assert!(Path::new(&format!("{kept}/sessions/s1.jsonl")).is_file());
        assert!(std::fs::symlink_metadata(format!("{kept}/sessions/zero")).is_err() && std::fs::symlink_metadata(format!("{kept}/sessions/pipe")).is_err());
        // More files than a copy may take is refused, and nothing of it stays.
        for at in 0..60 {
            std::fs::write(format!("{home}/sessions/f{at}"), "x").expect("a file");
        }
        let warnings = keep(&files, RunClient::Codex, &home, &kept);
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(!Path::new(&format!("{kept}/sessions")).exists());
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[test]
fn only_the_runs_own_kept_directory_may_be_kept_into() {
    use crate::kept_home::require_own;
    assert!(require_own("/runs/r1/kept-home", Some("/runs/r1")).is_ok());
    for (kept, run) in [("/home/me/.ssh", Some("/runs/r1")), ("/runs/r1/kept-home/../../x", Some("/runs/r1")), ("/runs/r1/kept-home", None), ("/runs/r2/kept-home", Some("/runs/r1")), ("/runs/r1/../r1/kept-home", Some("/runs/r1/../r1"))] {
        assert_eq!(require_own(kept, run).expect_err(kept).code, "invalid-input", "{kept}");
    }
}

#[test]
fn more_sign_in_files_are_credentials_and_scrubbing_one_is_a_warning() {
    for name in [".netrc", "id_rsa", "id_rsa.pub", "id_ed25519", "id_ecdsa", ".env.local", "cert.p12", "bundle.pfx"] {
        assert!(is_credential(name), "{name}");
    }
    assert!(!is_credential("environment.json") && !is_credential("session-1.jsonl"));
    let home = Tree::default().with("/run/client-home/sessions/s1.jsonl", "x").with("/run/client-home/sessions/id_rsa", "key").with("/run/client-home/sessions/sub/.netrc", "n");
    let warnings = keep(&home, RunClient::Codex, "/run/client-home", "/run/kept-home");
    assert_eq!(warnings, ["2 credential file(s) in the codex state sessions were not kept"]);
    assert!(home.has("/run/kept-home/sessions/s1.jsonl") && !home.has("/run/kept-home/sessions/id_rsa"));
}

#[test]
fn the_sandbox_copies_never_follow_a_link_and_drop_what_is_not_a_file_or_a_directory() {
    for into in [true, false] {
        let sbx = crate::sbx_launch::SbxLaunch { name: "n".into(), program: "claude", image: String::new(), env_file: String::new(), plan: Default::default(), args: Vec::new(), env: Default::default(), allow: Vec::new(), deny: Vec::new(), credential: None, reach: String::new(), state: Some("/run/claude-state".to_string()) };
        let args = sbx.state_args("/run/claude-state", into);
        let script = &args[4];
        assert!(script.contains("cp -RP") && !script.contains("cp -R ") && script.contains("find") && script.contains("! -type f ! -type d -delete"), "{script}");
    }
}

/// Runs the copy-out script with `sh`, as `sbx exec` would in the sandbox, against a real `~/.claude/projects`.
fn copy_out(sandbox: &super::scenarios::Sandbox, max_entries: u64, max_kib: u64) -> (i32, String, String) {
    let root = sandbox.text();
    let script = crate::sbx_launch::state_script(false, max_entries, max_kib);
    let out = std::process::Command::new("sh").args(["-c", &script, "sh", &format!("{root}/run/claude-state")]).env("HOME", format!("{root}/home")).output().expect("sh runs");
    (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stderr).into_owned(), root)
}

fn plant_sessions(root: &str, files: usize, bytes: usize) {
    let dir = format!("{root}/home/.claude/projects/-work-repo");
    std::fs::create_dir_all(&dir).expect("sessions");
    for index in 0..files {
        std::fs::write(format!("{dir}/s{index}.jsonl"), vec![b'x'; bytes]).expect("a session");
    }
}

#[test]
fn the_sandbox_copy_out_copies_a_tree_inside_the_bounds_and_drops_links() {
    let sandbox = super::scenarios::Sandbox::new();
    plant_sessions(&sandbox.text(), 3, 10);
    std::os::unix::fs::symlink("/etc/passwd", format!("{}/home/.claude/projects/-work-repo/planted", sandbox.text())).expect("link");
    let (code, stderr, root) = copy_out(&sandbox, 20, 1024);
    assert_eq!(code, 0, "{stderr}");
    assert!(std::path::Path::new(&format!("{root}/run/claude-state/-work-repo/s2.jsonl")).exists());
    assert!(std::fs::symlink_metadata(format!("{root}/run/claude-state/-work-repo/planted")).is_err(), "the link is deleted after the copy");
}

#[test]
fn the_sandbox_copy_out_writes_nothing_when_the_tree_has_too_many_entries_or_is_too_big() {
    // More entries than the bound.
    let sandbox = super::scenarios::Sandbox::new();
    plant_sessions(&sandbox.text(), 30, 1);
    let (code, stderr, root) = copy_out(&sandbox, 20, 1024);
    assert_eq!(code, 3, "{stderr}");
    assert!(stderr.contains("more than 20 entries"), "{stderr}");
    assert!(!std::path::Path::new(&format!("{root}/run/claude-state/-work-repo")).exists(), "nothing was copied");
    // Exactly at the bound (the directories count too: projects, -work-repo and 18 files) is copied.
    let sandbox = super::scenarios::Sandbox::new();
    plant_sessions(&sandbox.text(), 18, 1);
    assert_eq!(copy_out(&sandbox, 20, 1024).0, 0);
    let sandbox = super::scenarios::Sandbox::new();
    plant_sessions(&sandbox.text(), 19, 1);
    assert_eq!(copy_out(&sandbox, 20, 1024).0, 3);
    // More bytes than the bound, in many files and in one.
    let sandbox = super::scenarios::Sandbox::new();
    plant_sessions(&sandbox.text(), 4, 100 * 1024);
    let (code, stderr, root) = copy_out(&sandbox, 1000, 64);
    assert_eq!(code, 3, "{stderr}");
    assert!(stderr.contains("larger than 64 KiB"), "{stderr}");
    assert!(!std::path::Path::new(&format!("{root}/run/claude-state/-work-repo")).exists());
    // The shipped bounds are the host's own.
    assert_eq!((crate::sbx_launch::STATE_MAX_ENTRIES, crate::sbx_launch::STATE_MAX_KIB), (20_000, 512 * 1024));
}
