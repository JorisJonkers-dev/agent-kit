//! Replays every scenario under tests/fixtures through the library and compares
//! stdout, stderr, the exit code and every file under the sandbox with the
//! goldens the node runner produced.

use crate::adapters::fs::SystemFiles;
use crate::adapters::git::{SystemGit, TIMEOUT_MS};
use crate::adapters::process::SystemProcess;
use crate::cli::run_cli;
use crate::json::{parse, Value};
use crate::ports::{Clock, LockTimings, Runtime};
use crate::timestamps;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

/// Held across writing a fake client program and running anything, so no thread forks while a script is still open for writing (ETXTBSY).
pub static EXEC_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The random suffix of a grant id is @RAND@, as in the goldens: `grant-20261103T120000Z-ab12cd`.
pub fn mask_grant_ids(text: &str) -> String {
    let bytes = text.as_bytes();
    let shape = b"grant-00000000T000000Z-";
    let mut out = String::new();
    let mut at = 0;
    while at < text.len() {
        let tail = &bytes[at..];
        let matches_shape = tail.len() >= shape.len() + 6
            && shape.iter().zip(tail).all(|(want, got)| if *want == b'0' { got.is_ascii_digit() } else { want == got })
            && tail[shape.len()..shape.len() + 6].iter().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        if matches_shape {
            out.push_str(&text[at..at + shape.len()]);
            out.push_str("@RAND@");
            at += shape.len() + 6;
        } else {
            let width = text[at..].chars().next().map_or(1, char::len_utf8);
            out.push_str(&text[at..at + width]);
            at += width;
        }
    }
    out
}

/// The change time and inode of the client program in a Vibe probe's cache entry are @N@, as in the goldens, and so
/// are the process ids a run's event log names (the gateway's and the client's), escaped or not.
pub fn mask_stamp(text: &str) -> String {
    let mut out = text.to_string();
    for key in ["\"binary_ctime_ms\":", "\"binary_ino\":", "\"gateway_pid\":", "\"pid\":", "\\\"gateway_pid\\\":", "\\\"pid\\\":"] {
        let mut from = 0;
        while let Some(found) = out[from..].find(key) {
            let start = from + found + key.len();
            let width = out[start..].find(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | 'e' | 'E' | '+' | '-'))).unwrap_or(out.len() - start);
            out.replace_range(start..start + width, "@N@");
            from = start + 3;
        }
    }
    out
}

/// Git's "not a git repository" message names a filesystem boundary when the sandbox sits on another filesystem than
/// its parents (a separate /tmp, a btrfs subvolume), and the node runner's goldens were recorded without one. Both
/// spellings mean the same, so the boundary form is read as the plain one, escaped or not.
pub fn mask_git_boundary(text: &str) -> String {
    const START: &str = "(or any parent up to mount point ";
    const END: &str = "Stopping at filesystem boundary (GIT_DISCOVERY_ACROSS_FILESYSTEM not set).";
    let mut out = text.to_string();
    while let Some(start) = out.find(START) {
        let Some(end) = out[start..].find(END) else { break };
        out.replace_range(start..start + end + END.len(), "(or any of the parent directories): .git");
    }
    out
}

/// The matrix's escape probe makes one directory per harness, named `model-gateway-escape-Ab12Cd`, and writes its path
/// into the prompt it sends. Which of two such directories is first in a snapshot is as random as their names, so they
/// are not numbered like the run's own: every suffix reads `@ESC@`.
pub fn mask_escape_dirs(text: &str) -> String {
    const PREFIX: &str = "model-gateway-escape-";
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find(PREFIX) {
        let after = at + PREFIX.len();
        let width = rest[after..].bytes().take(6).take_while(u8::is_ascii_alphanumeric).count();
        out.push_str(&rest[..after]);
        out.push_str(if width == 6 { "@ESC@" } else { &rest[after..after + width] });
        rest = &rest[after + width..];
    }
    out.push_str(rest);
    out
}

/// Where the random parts of what a run makes sit, in text: a run id (`20261103T120000Z-ab12cd`) and a temporary directory
/// (`model-gateway-run-Ab12Cd`, `model-gateway-worktree-Ab12Cd`). Each is the byte range of the random suffix.
fn random_parts(text: &str, run_ids: bool) -> Vec<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut found = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let length = if run_ids { run_id_at(&bytes[at..]) } else { temp_dir_at(&bytes[at..]) };
        match length {
            Some((prefix, suffix)) => {
                found.push((at + prefix, at + prefix + suffix));
                at += prefix + suffix;
            }
            None => at += 1,
        }
    }
    found
}

/// `\d{8}T\d{6}Z-` then six lowercase hex digits: the prefix length and the suffix length.
fn run_id_at(tail: &[u8]) -> Option<(usize, usize)> {
    let shape = b"00000000T000000Z-";
    let fits = tail.len() >= shape.len() + 6
        && shape.iter().zip(tail).all(|(want, got)| if *want == b'0' { got.is_ascii_digit() } else { want == got })
        && tail[shape.len()..shape.len() + 6].iter().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    fits.then_some((shape.len(), 6))
}

/// `model-gateway-run-` or `model-gateway-worktree-` then six letters or digits.
fn temp_dir_at(tail: &[u8]) -> Option<(usize, usize)> {
    for prefix in [&b"model-gateway-run-"[..], &b"model-gateway-worktree-"[..]] {
        if tail.starts_with(prefix) && tail.len() >= prefix.len() + 6 && tail[prefix.len()..prefix.len() + 6].iter().all(u8::is_ascii_alphanumeric) {
            return Some((prefix.len(), 6));
        }
    }
    None
}

/// The suffixes of one kind in first-appearance order, numbered from 1.
#[derive(Default)]
struct Numbered(Vec<String>);

impl Numbered {
    fn number(&mut self, suffix: &str) -> usize {
        match self.0.iter().position(|seen| seen == suffix) {
            Some(index) => index + 1,
            None => {
                self.0.push(suffix.to_string());
                self.0.len()
            }
        }
    }

    fn scan(&mut self, text: &str, run_ids: bool) {
        for (from, to) in random_parts(text, run_ids) {
            self.number(&text[from..to]);
        }
    }

    fn mask(&mut self, text: &str, run_ids: bool, label: &str) -> String {
        let mut out = String::new();
        let mut at = 0;
        for (from, to) in random_parts(text, run_ids) {
            out.push_str(&text[at..from]);
            out.push_str(&format!("@{label}{}@", self.number(&text[from..to])));
            at = to;
        }
        out.push_str(&text[at..]);
        out
    }
}

/// The ledger the scan visits before the other files, as the goldens were made.
const LEDGER_FILE: &str = "state/agent-kit/model-gateway/ledger.jsonl";

/// Numbers the random parts of run ids (`@RAND1@`, ...) and temporary directories (`@TMP1@`, ...) by first appearance, as
/// the goldens were made: stdout, stderr, the ledger, every file in name order, then the names. The output, the file names
/// and the file texts are rewritten, so two runs of one second keep their own names.
pub fn mask_randoms(outcome: Outcome) -> Outcome {
    let mut runs = Numbered::default();
    let mut temps = Numbered::default();
    let mut scan = |text: &str| {
        runs.scan(text, true);
        temps.scan(text, false);
    };
    // The kinds are separate maps, but the scan order is one: a text is scanned for both before the next.
    scan(&outcome.stdout);
    scan(&outcome.stderr);
    if let Some(Some(ledger)) = outcome.files.get(LEDGER_FILE) {
        scan(ledger);
    }
    for content in outcome.files.values().flatten() {
        scan(content);
    }
    for name in outcome.files.keys() {
        scan(name);
    }
    let mut mask = |text: &str| mask_proxy(&temps.mask(&runs.mask(text, true, "RAND"), false, "TMP"));
    Outcome {
        exit: outcome.exit,
        stdout: mask(&outcome.stdout),
        stderr: mask(&outcome.stderr),
        files: outcome.files.iter().map(|(name, content)| (mask(name), content.as_ref().map(|content| mask(content)))).collect(),
    }
}

/// Masks what a run through the gateway's own routing proxy picks at random: the loopback port (`@PORT@`) and the
/// 32-hex key the Pi provider holds (`@KEY@`). The proxy's own port 443 grant is not random and stays.
fn mask_proxy(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        let hit = ["127.0.0.1:", "--net-connect "].iter().find(|prefix| rest.starts_with(**prefix));
        if let Some(prefix) = hit {
            let digits = rest[prefix.len()..].chars().take_while(char::is_ascii_digit).count();
            if digits > 0 && &rest[prefix.len()..prefix.len() + digits] != "443" {
                out.push_str(prefix);
                out.push_str("@PORT@");
                rest = &rest[prefix.len() + digits..];
                continue;
            }
        }
        if rest.starts_with("apiKey") {
            let tail = &rest[6..];
            let skip = tail.chars().take(8).take_while(|c| matches!(c, '\\' | '"' | ':' | ' ')).count();
            let key = tail[skip..].chars().take_while(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()).count();
            if skip > 0 && key == 32 {
                out.push_str(&rest[..6 + skip]);
                out.push_str("@KEY@");
                rest = &rest[6 + skip + key..];
                continue;
            }
        }
        let next = rest.chars().next().map_or(1, char::len_utf8);
        out.push_str(&rest[..next]);
        rest = &rest[next..];
    }
    out
}

/// The first program of that name on the host's PATH.
fn host_program(name: &str) -> PathBuf {
    let path = std::env::var("PATH").unwrap_or_default();
    path.split(':').map(|dir| Path::new(dir).join(name)).find(|candidate| candidate.exists()).unwrap_or_else(|| panic!("no {name} on PATH"))
}

/// 2026-11-03T12:00:00Z, the instant the frozen goldens were made at.
pub const FIXED_NOW: i64 = 1_793_707_200_000;

pub struct FixedClock(pub i64);

impl Clock for FixedClock {
    fn now_ms(&self) -> i64 {
        self.0
    }

    /// Frozen at 0, as the node runner's clock fake freezes `performance.now`.
    fn monotonic_ms(&self) -> f64 {
        0.0
    }
}

pub fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures")
}

pub fn read_json(path: &Path) -> Value {
    parse(&std::fs::read_to_string(path).expect("fixture file")).expect("fixture JSON")
}

fn field<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    value.as_object().and_then(|object| object.get(key))
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    field(value, key).and_then(Value::as_str).unwrap_or_default()
}

fn list<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    match field(value, key) {
        Some(Value::Arr(items)) => items,
        _ => &[],
    }
}

fn copy_tree(from: &Path, to: &Path) {
    if !from.exists() {
        return;
    }
    std::fs::create_dir_all(to).expect("create dir");
    for entry in std::fs::read_dir(from).expect("read dir").flatten() {
        let target = to.join(entry.file_name());
        if entry.file_type().expect("file type").is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).expect("copy file");
        }
    }
}

/// A scratch directory that goes away with it.
pub struct Sandbox {
    pub path: PathBuf,
}

impl Sandbox {
    pub fn new() -> Sandbox {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let name = format!("model-gateway-test-{}-{}", std::process::id(), COUNTER.fetch_add(1, Ordering::SeqCst));
        let path = std::env::temp_dir().join(name);
        std::fs::create_dir_all(&path).expect("create sandbox");
        Sandbox { path: std::fs::canonicalize(path).expect("canonical sandbox") }
    }

    pub fn text(&self) -> String {
        self.path.to_string_lossy().into_owned()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Every file and directory under the roots, as `path -> Some(text)` (a directory is `path/ -> None`).
fn snapshot(sandbox: &Sandbox, roots: &[&str]) -> BTreeMap<String, Option<String>> {
    fn walk(sandbox: &Path, path: &Path, files: &mut BTreeMap<String, Option<String>>) {
        let Ok(kind) = std::fs::metadata(path) else {
            return;
        };
        // The gateway's private copies of worktrees' git directories (binary indexes with the host's timestamps)
        // are no part of what a scenario gives.
        if path.file_name().is_some_and(|name| name == "git-seals") {
            return;
        }
        let relative = path.strip_prefix(sandbox).expect("under sandbox").to_string_lossy().into_owned();
        if kind.is_dir() {
            files.insert(format!("{relative}/"), None);
            for entry in std::fs::read_dir(path).expect("read dir").flatten() {
                walk(sandbox, &entry.path(), files);
            }
        } else {
            files.insert(relative, Some(String::from_utf8_lossy(&std::fs::read(path).expect("read file")).into_owned()));
        }
    }
    let mut files = BTreeMap::new();
    for root in roots {
        walk(&sandbox.path, &sandbox.path.join(root), &mut files);
    }
    files
}

/// The identity the repositories a step makes are given, so no setting of the host's is read.
const GIT_IDENTITY: [&str; 8] = ["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "-c", "commit.gpgsign=false", "-c", "init.defaultBranch=main"];

/// Runs one git command line of a step in the sandbox, with the host's git, a fixed identity and fixed instants.
fn run_git(sandbox: &Path, args: &[String]) {
    let output = std::process::Command::new(host_program("git"))
        .args(GIT_IDENTITY)
        .args(args)
        .current_dir(sandbox)
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("HOME", sandbox.join("home"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_DATE", "2026-11-03T12:00:00Z")
        .env("GIT_COMMITTER_DATE", "2026-11-03T12:00:00Z")
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .expect("run git");
    assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
}

/// What one step printed, and the files it left behind.
pub struct Outcome {
    pub exit: i64,
    pub stdout: String,
    pub stderr: String,
    pub files: BTreeMap<String, Option<String>>,
}

/// One scenario's sandbox, with the steps replayed in it.
pub struct Replay {
    pub dir: PathBuf,
    pub scenario: Value,
    pub sandbox: Sandbox,
}

impl Replay {
    pub fn new(name: &str) -> Replay {
        let dir = fixtures().join(name);
        let scenario = read_json(&dir.join("scenario.json"));
        let sandbox = Sandbox::new();
        std::fs::create_dir_all(sandbox.path.join("home")).expect("create home");
        std::fs::create_dir_all(sandbox.path.join("work")).expect("create work");
        copy_tree(&dir.join("state"), &sandbox.path.join("state"));
        Replay { dir, scenario, sandbox }
    }

    fn substitute(&self, text: &str) -> String {
        text.replace("@SANDBOX@", &self.sandbox.text())
    }

    /// Applies a step's file changes, runs its command line and reports what happened.
    pub fn step(&self, step: &Value) -> Outcome {
        let _held = EXEC_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let sandbox = &self.sandbox.path;
        for path in list(step, "remove") {
            let target = sandbox.join(path.as_str().unwrap_or_default());
            let _ = std::fs::remove_dir_all(&target);
            let _ = std::fs::remove_file(&target);
        }
        for path in list(step, "mkdir") {
            std::fs::create_dir_all(sandbox.join(path.as_str().unwrap_or_default())).expect("mkdir");
        }
        if let Some(Value::Obj(writes)) = field(step, "write") {
            for (path, content) in writes.entries() {
                let target = sandbox.join(path);
                std::fs::create_dir_all(target.parent().expect("parent")).expect("create parent");
                std::fs::write(target, self.substitute(content.as_str().unwrap_or_default())).expect("write file");
            }
        }
        // Every launch under the host backend hands the process port a plan command (`sbx-plan grants ... -- client`).
        // A step that makes a fake of a client gets a plan program that starts what follows its `--` as it is, so
        // the fake answers as before; a fixture that writes its own (Pi's) or none keeps it.
        let fakes_a_client = ["claude", "codex", "agy", "vibe", "hermes", "opencode"].iter().any(|client| matches!(field(step, "write"), Some(Value::Obj(writes)) if writes.get(&format!("bin/{client}")).is_some()));
        if fakes_a_client && !sandbox.join("bin/sbx-plan").exists() {
            std::fs::create_dir_all(sandbox.join("bin")).expect("bin");
            std::fs::write(sandbox.join("bin/sbx-plan"), "#!/bin/sh\nwhile [ \"$1\" != \"--\" ]; do shift; done\nshift\ncommand -v \"$1\" >/dev/null || { echo \"$0: exec: $1: not found\" >&2; exit 127; }\nexec \"$@\"\n").expect("launcher shim");
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(sandbox.join("bin/sbx-plan"), std::fs::Permissions::from_mode(0o755)).expect("chmod launcher");
        }
        // A confined Codex links its home to the owner's login, which the sandbox's owner has, outside the directories the goldens hold.
        let fakes_codex = matches!(field(step, "write"), Some(Value::Obj(writes)) if writes.get("bin/codex").is_some());
        if fakes_codex && !sandbox.join("owner/codex/auth.json").exists() {
            std::fs::create_dir_all(sandbox.join("owner/codex")).expect("codex home");
            std::fs::write(sandbox.join("owner/codex/auth.json"), "{}").expect("codex login");
        }
        for path in list(step, "exec") {
            use std::os::unix::fs::PermissionsExt;
            let target = sandbox.join(path.as_str().unwrap_or_default());
            std::fs::set_permissions(target, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        }
        for name in list(step, "shims") {
            let name = name.as_str().unwrap_or_default();
            std::fs::create_dir_all(sandbox.join("bin")).expect("bin");
            let link = sandbox.join("bin").join(name);
            let _ = std::fs::remove_file(&link);
            std::os::unix::fs::symlink(host_program(name), link).expect("symlink");
        }
        for argv in list(step, "git") {
            let args: Vec<String> = match argv {
                Value::Arr(items) => items.iter().map(|arg| self.substitute(arg.as_str().unwrap_or_default())).collect(),
                _ => Vec::new(),
            };
            run_git(sandbox, &args);
        }
        let mut env: HashMap<String, String> = HashMap::new();
        let path = match field(step, "path") {
            Some(Value::Arr(dirs)) => dirs.iter().map(|dir| sandbox.join(dir.as_str().unwrap_or_default()).to_string_lossy().into_owned()).collect::<Vec<_>>().join(":"),
            _ => std::env::var("PATH").unwrap_or_default(),
        };
        env.insert("PATH".into(), path);
        if sandbox.join("owner/codex/auth.json").exists() {
            env.insert("CODEX_HOME".into(), sandbox.join("owner/codex").to_string_lossy().into_owned());
        }
        env.insert("HOME".into(), sandbox.join("home").to_string_lossy().into_owned());
        env.insert("AGENT_KIT_SANDBOX".into(), "host".into());
        // The fake OpenCode and Hermes run in a home of their own (#903), so they log and read their scripted answers by this.
        env.insert("STUB_HOME".into(), sandbox.join("home").to_string_lossy().into_owned());
        env.insert("XDG_STATE_HOME".into(), sandbox.join("state").to_string_lossy().into_owned());
        if let Some(Value::Obj(overrides)) = field(step, "env") {
            for (key, value) in overrides.entries() {
                match value {
                    Value::Str(value) => {
                        env.insert(key.to_string(), self.substitute(value));
                    }
                    _ => {
                        env.remove(key);
                    }
                }
            }
        }
        let now = match field(step, "now").and_then(Value::as_str) {
            Some(now) => timestamps::parse(now).expect("a step's now is an ISO instant"),
            None => FIXED_NOW,
        };
        let runtime = Runtime {
            clock: Box::new(FixedClock(now)),
            files: Box::new(SystemFiles { cwd: sandbox.join("work").to_string_lossy().into_owned() }),
            lock: LockTimings::default(),
            process: Box::new(SystemProcess { env: env.clone() }),
            git: Box::new(SystemGit { env: env.clone(), timeout_ms: TIMEOUT_MS }),
            env,
            defaults: crate::SHIPPED_DEFAULTS.to_string(),
            defaults_path: "defaults.json".to_string(),
            routing: crate::SHIPPED_ROUTING.to_string(),
        };
        let argv: Vec<String> = list(step, "argv").iter().map(|arg| self.substitute(arg.as_str().unwrap_or_default())).collect();
        let result = run_cli(&argv, &runtime);
        let normalise = |text: &str| mask_escape_dirs(&mask_git_boundary(&mask_stamp(&mask_grant_ids(&text.replace(&self.sandbox.text(), "@SANDBOX@")))));
        let extra: Vec<&str> = list(step, "roots").iter().filter_map(Value::as_str).collect();
        let roots: Vec<&str> = ["state", "home", "work"].into_iter().chain(extra).collect();
        let files = snapshot(&self.sandbox, &roots)
            .into_iter()
            .map(|(path, content)| (normalise(&path), content.map(|content| normalise(&content))))
            .collect();
        mask_randoms(Outcome { exit: i64::from(result.exit_code), files, stderr: normalise(&result.stderr), stdout: normalise(&result.stdout) })
    }
}

/// One step as a golden holds it: its exit code, output and files, the files in the order the old golden had them
/// (a new file goes last), so a rewrite changes only what changed. A step whose golden is the help text keeps
/// saying so, rather than carrying the text itself.
fn golden_step(got: &Outcome, golden: &Value, index: usize) -> Value {
    let old_step = match field(golden, "steps") {
        Some(Value::Arr(steps)) => steps.get(index),
        _ => None,
    };
    let old: Vec<&str> = match old_step.and_then(|step| field(step, "files")) {
        Some(Value::Obj(files)) => files.entries().into_iter().map(|(path, _)| path).collect(),
        _ => Vec::new(),
    };
    let mut paths: Vec<&str> = old.into_iter().filter(|path| got.files.contains_key(*path)).collect();
    paths.extend(got.files.keys().map(String::as_str).filter(|path| !paths.contains(path)).collect::<Vec<_>>());
    let files = paths.into_iter().map(|path| (path, got.files[path].as_deref().map_or(Value::Null, Value::str))).collect();
    let mut members = vec![("exit", Value::Num(got.exit as f64))];
    if is_usage_step(old_step) {
        members.push(("usage", Value::Bool(true)));
    } else {
        members.push(("stdout", Value::str(&got.stdout)));
    }
    members.push(("stderr", Value::str(&got.stderr)));
    members.push(("files", crate::json::object(files)));
    crate::json::object(members)
}

/// Whether a golden step's stdout is the help text under `usage/`, which the fixture holds as one file per command
/// line and per note, so a change to one command never touches another's file.
fn is_usage_step(step: Option<&Value>) -> bool {
    matches!(step.and_then(|step| field(step, "usage")), Some(Value::Bool(true)))
}

/// The golden of one step: its exit code, output and files. A help step's output is the text under `usage/`,
/// assembled from its parts.
pub fn expected(golden: &Value, index: usize, dir: &Path) -> Outcome {
    let step = match field(golden, "steps") {
        Some(Value::Arr(steps)) => &steps[index],
        _ => panic!("golden without steps"),
    };
    let files = match field(step, "files") {
        Some(Value::Obj(files)) => files.entries().into_iter().map(|(path, content)| (path.to_string(), content.as_str().map(str::to_string))).collect(),
        _ => BTreeMap::new(),
    };
    let exit = match field(step, "exit") {
        Some(Value::Num(code)) => *code as i64,
        _ => -1,
    };
    let stdout = if is_usage_step(Some(step)) { usage_text(dir) } else { text(step, "stdout").to_string() };
    Outcome { exit, files, stderr: text(step, "stderr").to_string(), stdout }
}

/// The help text, as the CLI prints it, from the parts a scenario's fixture holds for it: one file per command line
/// under `usage/lines/`, in the order they are printed, then one file per note under `usage/notes/`, each separated
/// by a blank line. The names count in tens so they sort into that order, and a command added or reworded touches only
/// its own file: two such pull requests never conflict (#1147).
pub fn usage_text(dir: &Path) -> String {
    fn parts(dir: &Path) -> Vec<String> {
        let mut paths: Vec<PathBuf> = std::fs::read_dir(dir).unwrap_or_else(|error| panic!("{}: {error}", dir.display())).flatten().map(|entry| entry.path()).collect();
        paths.sort();
        paths.iter().map(|path| std::fs::read_to_string(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))).collect()
    }
    let usage = dir.join("usage");
    let mut text: String = parts(&usage.join("lines")).concat();
    text.push('\n');
    text.push_str(&parts(&usage.join("notes")).join("\n"));
    text
}

pub fn scenario_names() -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(fixtures())
        .expect("fixtures")
        .flatten()
        .filter(|entry| entry.path().join("scenario.json").exists())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// Whether `SCENARIO` (an exact name, or a prefix ending in `-`) asks for this scenario; without it every scenario is replayed.
fn is_wanted(name: &str, only: Option<&str>) -> bool {
    match only {
        Some(only) => only == name || (only.ends_with('-') && name.starts_with(only)),
        None => true,
    }
}

#[test]
fn which_scenarios_are_replayed() {
    assert!(is_wanted("cli-input", None) && is_wanted("run-vibe", None));
    assert!(is_wanted("run-vibe", Some("run-vibe")) && !is_wanted("run-agy", Some("run-vibe")));
    assert!(is_wanted("run-agy", Some("run-")) && !is_wanted("cli-input", Some("run-")));
}

#[test]
fn the_random_parts_of_a_run_are_numbered_by_first_appearance() {
    let ledger = "{\"run_id\":\"20261103T120000Z-abcdef\"}\n{\"run_id\":\"20261103T120000Z-012345\"}\n";
    let files: BTreeMap<String, Option<String>> = [
        (LEDGER_FILE.to_string(), Some(ledger.to_string())),
        ("state/runs/20261103T120000Z-012345/".to_string(), None),
        ("state/runs/20261103T120000Z-abcdef/result.json".to_string(), Some("cwd /tmp/model-gateway-worktree-Ab12Cd and model-gateway-run-Zz99Yy and model-gateway-run-Ab12Cd".to_string())),
        ("short".to_string(), Some("20261103T120000Z-abcde model-gateway-run-Ab1 20261103T120000Z-ABCDEF".to_string())),
    ]
    .into_iter()
    .collect();
    let masked = mask_randoms(Outcome { exit: 0, stdout: "id 20261103T120000Z-012345\n".into(), stderr: String::new(), files });
    assert_eq!(masked.stdout, "id 20261103T120000Z-@RAND1@\n");
    assert_eq!(masked.files[LEDGER_FILE].as_deref(), Some("{\"run_id\":\"20261103T120000Z-@RAND2@\"}\n{\"run_id\":\"20261103T120000Z-@RAND1@\"}\n"));
    assert_eq!(masked.files.get("state/runs/20261103T120000Z-@RAND1@/"), Some(&None));
    assert_eq!(
        masked.files["state/runs/20261103T120000Z-@RAND2@/result.json"].as_deref(),
        Some("cwd /tmp/model-gateway-worktree-@TMP1@ and model-gateway-run-@TMP2@ and model-gateway-run-@TMP1@")
    );
    assert_eq!(masked.files["short"].as_deref(), Some("20261103T120000Z-abcde model-gateway-run-Ab1 20261103T120000Z-ABCDEF"));
}

/// One test that the full help text is what the CLI prints: the parts under the `cli-usage` fixture are the whole of
/// it, byte for byte, so a command or a flag that is not in its own part shows up here before any scenario replays. A
/// part that changes is the only file a change to that command touches (#1147).
#[test]
fn the_full_help_text_is_what_the_cli_prints() {
    let runtime = crate::default_runtime();
    let help = run_cli(&["--help".to_string()], &runtime);
    assert_eq!((help.exit_code, help.stderr.as_str()), (0, ""), "the CLI did not answer --help");
    let parts = usage_text(&fixtures().join("cli-usage"));
    let differing = help.stdout.bytes().zip(parts.bytes()).position(|(printed, part)| printed != part);
    assert!(help.stdout == parts, "the help text ({} bytes) and the parts under tests/fixtures/cli-usage/usage/ ({} bytes) differ, first at byte {differing:?}", help.stdout.len(), parts.len());
}

#[test]
fn every_scenario_gives_the_bytes_the_node_runner_gave() {
    let names = scenario_names();
    assert!(names.len() >= 14, "the fixture scenarios are missing: {names:?}");
    // Every mismatch is collected, so one run shows all of them; SCENARIO=<name> replays one scenario.
    let only = std::env::var("SCENARIO").ok();
    // BLESS=1 rewrites the goldens of the replayed scenarios from what they give now; review the diff before committing it.
    let bless = std::env::var("BLESS").is_ok();
    let mut mismatches: Vec<String> = Vec::new();
    for name in names.iter().filter(|name| is_wanted(name, only.as_deref())) {
        let replay = Replay::new(name);
        let golden = read_json(&replay.dir.join("expected.json"));
        let steps = list(&replay.scenario, "steps");
        assert!(!steps.is_empty(), "{name} has no steps");
        let mut blessed: Vec<Value> = Vec::new();
        for (index, step) in steps.iter().enumerate() {
            let want = expected(&golden, index, &replay.dir);
            let got = replay.step(step);
            if bless {
                blessed.push(golden_step(&got, &golden, index));
            }
            let label = format!("{name} step {index} {:?}", list(step, "argv"));
            if got.stdout != want.stdout {
                mismatches.push(format!("{label}: stdout\n--- want\n{}\n--- got\n{}", want.stdout, got.stdout));
            }
            if got.stderr != want.stderr {
                mismatches.push(format!("{label}: stderr\n--- want\n{}\n--- got\n{}", want.stderr, got.stderr));
            }
            if got.exit != want.exit {
                mismatches.push(format!("{label}: exit code want {} got {}", want.exit, got.exit));
            }
            if got.files != want.files {
                let mut changed: Vec<&String> = want.files.keys().chain(got.files.keys()).filter(|path| want.files.get(*path) != got.files.get(*path)).collect();
                changed.dedup();
                let detail: Vec<String> = changed.iter().map(|path| format!("{path}\n--- want {:?}\n--- got {:?}", want.files.get(*path), got.files.get(*path))).collect();
                mismatches.push(format!("{label}: files differ\n{}", detail.join("\n")));
            }
        }
        if bless {
            let text = format!("{}\n", crate::json::pretty(&crate::json::object(vec![("steps", Value::Arr(blessed))])));
            std::fs::write(replay.dir.join("expected.json"), text).expect("write the golden");
        }
    }
    let shown: Vec<&String> = mismatches.iter().take(6).collect();
    assert!(mismatches.is_empty(), "{} mismatches, first {}:\n{}", mismatches.len(), shown.len(), shown.iter().map(|m| m.as_str()).collect::<Vec<_>>().join("\n====\n"));
}

#[test]
fn the_escape_probes_directories_read_as_one_name() {
    assert_eq!(mask_escape_dirs("at /t/model-gateway-escape-Ab12Cd/CANARY and model-gateway-escape-Zz99Yy"), "at /t/model-gateway-escape-@ESC@/CANARY and model-gateway-escape-@ESC@");
    // A prefix with fewer than six characters after it is left as it is.
    assert_eq!(mask_escape_dirs("model-gateway-escape-Ab1"), "model-gateway-escape-Ab1");
    assert_eq!(mask_escape_dirs("nothing"), "nothing");
}

#[test]
fn the_filesystem_boundary_message_reads_as_the_plain_one() {
    let escaped = r#"worktree /t: fatal: not a git repository (or any parent up to mount point /)\nStopping at filesystem boundary (GIT_DISCOVERY_ACROSS_FILESYSTEM not set)."#;
    assert_eq!(mask_git_boundary(escaped), "worktree /t: fatal: not a git repository (or any of the parent directories): .git");
    let twice = format!("{escaped} and {escaped}");
    assert_eq!(mask_git_boundary(&twice).matches("(or any of the parent directories): .git").count(), 2);
    // A start without its end is left as it is.
    let partial = "fatal: (or any parent up to mount point /home) and nothing more";
    assert_eq!(mask_git_boundary(partial), partial);
}
