//! Tests of the confined check against the real launcher: what a check can read, write and reach. Each test builds
//! `agent-launcher` from this workspace and says so, and is skipped with a message on a machine that cannot confine
//! (no Seatbelt or Landlock, or already inside a sandbox).

use crate::adapters::fs::SystemFiles;
use crate::adapters::process::SystemProcess;
use crate::check_confine::{confined_check, probe, CheckRun, UNCONFINED};
use crate::ports::{ProcessResult, Process};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// The directory holding the `agent-launcher` this workspace builds, or why there is none.
fn launcher_dir() -> Option<&'static PathBuf> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| {
        let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
        let built = std::process::Command::new(cargo)
            .args(["build", "-q", "-p", "agent-launcher", "--message-format=json"])
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .output()
            .ok()?;
        let text = String::from_utf8_lossy(&built.stdout).into_owned();
        let line = text.lines().rev().find(|line| line.contains("\"executable\":\"") && line.contains("agent-launcher"))?;
        let path = line.split("\"executable\":\"").nth(1)?.split('"').next()?;
        Path::new(path).parent().map(Path::to_path_buf)
    })
    .as_ref()
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("check-confine-{name}-{}-{}", std::process::id(), crate::commands::random_suffix()));
    std::fs::create_dir_all(&dir).expect("a scratch directory");
    std::fs::canonicalize(dir).expect("its real path")
}

/// A machine with the launcher on PATH (and the system's), whose environment is `extra` over that.
fn machine(extra: &[(&str, &str)]) -> Option<SystemProcess> {
    let dir = launcher_dir()?;
    let mut env: HashMap<String, String> = HashMap::from([("PATH".to_string(), format!("{}:/usr/bin:/bin", dir.display()))]);
    env.extend(extra.iter().map(|(name, value)| ((*name).to_string(), (*value).to_string())));
    let process = SystemProcess { env };
    match probe(&process, &std::env::temp_dir().to_string_lossy()) {
        Ok(()) => Some(process),
        Err(error) => {
            eprintln!("skipped: this machine cannot confine a check here: {}", error.message);
            None
        }
    }
}

fn run(process: &SystemProcess, env: &HashMap<String, String>, work: &Path, command: &str, confine: bool) -> ProcessResult {
    let files = SystemFiles { cwd: "/".to_string() };
    let temp = std::env::temp_dir().to_string_lossy().into_owned();
    let check = CheckRun { files: &files, process, env, temp: &temp, command, work_dir: &work.to_string_lossy(), timeout_ms: 60_000, confine };
    confined_check(&check).expect("the check ran")
}

fn said(result: &ProcessResult) -> String {
    format!("{}{} (exit {})", result.stdout, result.stderr, result.exit_code)
}

#[test]
fn a_check_that_reads_a_file_outside_the_worktree_fails_and_the_same_check_unconfined_reads_it() {
    let Some(process) = machine(&[]) else { return };
    let work = scratch("work");
    let outside = scratch("outside");
    std::fs::write(outside.join("secret.txt"), "TOP-SECRET").expect("a file");
    let command = format!("cat '{}'", outside.join("secret.txt").display());
    let confined = run(&process, &HashMap::new(), &work, &command, true);
    assert_ne!(confined.exit_code, 0, "{}", said(&confined));
    assert!(!said(&confined).contains("TOP-SECRET"), "{}", said(&confined));
    // The control: the plain check reads it, so the refusal above is the confinement's.
    let plain = run(&process, &HashMap::new(), &work, &command, false);
    assert!(plain.stdout.contains("TOP-SECRET"), "{}", said(&plain));
}

#[test]
fn a_check_cannot_read_a_secret_under_home_or_the_cargo_credentials_but_reads_the_worktree() {
    let home = scratch("home");
    std::fs::create_dir_all(home.join(".ssh")).expect(".ssh");
    std::fs::create_dir_all(home.join(".cargo/registry")).expect("a registry");
    std::fs::write(home.join(".ssh/id_rsa"), "PRIVATE-KEY").expect("a key");
    std::fs::write(home.join(".cargo/credentials.toml"), "token = \"CRATES-TOKEN\"").expect("credentials");
    std::fs::write(home.join(".cargo/registry/crate.txt"), "a cached crate").expect("a cached file");
    let home_text = home.to_string_lossy().into_owned();
    let Some(process) = machine(&[("HOME", &home_text)]) else { return };
    let env = HashMap::from([("HOME".to_string(), home_text.clone())]);
    let work = scratch("work");
    std::fs::write(work.join("input.txt"), "from the worktree").expect("a file");
    for secret in [".ssh/id_rsa", ".cargo/credentials.toml"] {
        let result = run(&process, &env, &work, &format!("cat '{}/{secret}'", home.display()), true);
        assert_ne!(result.exit_code, 0, "{secret}: {}", said(&result));
        assert!(!said(&result).contains("PRIVATE-KEY") && !said(&result).contains("CRATES-TOKEN"), "{secret}: {}", said(&result));
        // Listing the directory that holds them is refused as well.
        let listed = run(&process, &env, &work, &format!("ls '{}'", home.join(".ssh").display()), true);
        assert_ne!(listed.exit_code, 0, "{}", said(&listed));
    }
    // The check's own HOME is not the caller's, and the worktree and the cargo cache are readable.
    let result = run(&process, &env, &work, &format!("test \"$HOME\" != '{home_text}' && cat input.txt && cat \"$CARGO_HOME/registry/crate.txt\""), true);
    assert_eq!(result.exit_code, 0, "{}", said(&result));
    assert!(result.stdout.contains("from the worktree") && result.stdout.contains("a cached crate"), "{}", said(&result));
}

#[test]
fn a_check_has_no_network_and_the_gateways_variables_are_not_passed_on() {
    let Some(process) = machine(&[("SECRET_TOKEN", "TOKEN-VALUE")]) else { return };
    if process.resolve("curl").is_none() {
        eprintln!("skipped: no curl to try the network with");
        return;
    }
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a listener");
    listener.set_nonblocking(true).expect("non-blocking");
    let port = listener.local_addr().expect("an address").port();
    let work = scratch("work");
    let command = format!("curl -s --max-time 5 http://127.0.0.1:{port}/");
    let confined = run(&process, &HashMap::new(), &work, &command, true);
    assert_ne!(confined.exit_code, 0, "{}", said(&confined));
    std::thread::sleep(std::time::Duration::from_millis(200));
    assert!(listener.accept().is_err(), "the confined check connected");
    // The control: the plain check reaches the listener.
    let _ = run(&process, &HashMap::new(), &work, &command, false);
    std::thread::sleep(std::time::Duration::from_millis(200));
    assert!(listener.accept().is_ok(), "the plain check did not connect, so the refusal proves nothing");
    // The gateway's environment stays behind.
    let shown = run(&process, &HashMap::new(), &work, "echo \"token=${SECRET_TOKEN:-none}\"", true);
    assert!(shown.stdout.contains("token=none"), "{}", said(&shown));
}

#[test]
fn a_check_cannot_write_outside_the_worktree_but_writes_it_and_its_private_directory() {
    let Some(process) = machine(&[]) else { return };
    let work = scratch("work");
    let outside = scratch("outside");
    let target = outside.join("planted.txt");
    let result = run(&process, &HashMap::new(), &work, &format!("echo planted > '{}'", target.display()), true);
    assert_ne!(result.exit_code, 0, "{}", said(&result));
    assert!(!target.exists());
    // A link made in the worktree to a place outside does not lead there either.
    let link = run(&process, &HashMap::new(), &work, &format!("ln -s '{}' escape && echo planted > escape/via-link.txt", outside.display()), true);
    assert_ne!(link.exit_code, 0, "{}", said(&link));
    assert!(!outside.join("via-link.txt").exists());
    let inside = run(&process, &HashMap::new(), &work, "echo built > out.txt && echo tmp > \"$TMPDIR/t\" && echo home > \"$HOME/h\"", true);
    assert_eq!(inside.exit_code, 0, "{}", said(&inside));
    assert_eq!(std::fs::read_to_string(work.join("out.txt")).expect("the worktree file").trim(), "built");
}

#[test]
fn the_private_directory_is_removed_after_each_check() {
    let Some(process) = machine(&[]) else { return };
    let work = scratch("work");
    let result = run(&process, &HashMap::new(), &work, "echo \"$HOME\"", true);
    let home = result.stdout.trim().to_string();
    assert!(home.contains("model-gateway-check-"), "{home}");
    assert!(!Path::new(&home).exists(), "{home} is still there");
}

#[test]
fn a_machine_without_the_launcher_refuses_the_check_and_runs_nothing() {
    let process = SystemProcess { env: HashMap::from([("PATH".to_string(), "/nonexistent".to_string())]) };
    let work = scratch("work");
    let marker = work.join("ran");
    let files = SystemFiles { cwd: "/".to_string() };
    let env = HashMap::new();
    let command = format!("touch '{}'", marker.display());
    let check = CheckRun { files: &files, process: &process, env: &env, temp: "/tmp", command: &command, work_dir: &work.to_string_lossy(), timeout_ms: 5_000, confine: true };
    let refused = confined_check(&check).expect_err("refused");
    assert_eq!(refused.code, UNCONFINED);
    assert!(refused.message.contains("agent-launcher"), "{}", refused.message);
    assert!(!marker.exists());
    assert_eq!(probe(&process, "/tmp").expect_err("refused").code, UNCONFINED);
}

#[test]
fn a_normal_cargo_check_of_a_tiny_crate_in_the_worktree_still_works() {
    let sysroot = std::process::Command::new("rustc").args(["--print", "sysroot"]).output().ok().filter(|out| out.status.success()).map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string());
    let Some(sysroot) = sysroot else {
        eprintln!("skipped: no Rust toolchain to check a crate with");
        return;
    };
    let dir = launcher_dir().map(|dir| dir.display().to_string());
    let Some(dir) = dir else { return };
    // The toolchain's own cargo first on PATH, so no version manager's shim (which keeps its state in HOME) is in the way.
    let path = format!("{sysroot}/bin:{dir}:/usr/bin:/bin");
    let home = std::env::var("HOME").unwrap_or_default();
    let Some(process) = machine(&[("PATH", &path), ("HOME", &home)]) else { return };
    let env = HashMap::from([("HOME".to_string(), home.clone())]);
    let work = scratch("crate");
    std::fs::create_dir_all(work.join("src")).expect("src");
    std::fs::write(work.join("Cargo.toml"), "[package]\nname = \"tiny\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n").expect("a manifest");
    std::fs::write(work.join("src/lib.rs"), "pub fn one() -> u32 { 1 }\n").expect("a source");
    std::fs::write(work.join("build.rs"), "fn main() { println!(\"cargo:rerun-if-changed=build.rs\"); }\n").expect("a build script");
    let result = run(&process, &env, &work, "cargo check --offline", true);
    assert_eq!(result.exit_code, 0, "{}", said(&result));
    assert!(work.join("target").is_dir(), "the target directory is in the worktree");
    // A build script the delegate wrote runs in the same confinement: it cannot read a file outside the worktree,
    // so the check fails and the secret is not in what comes back.
    let outside = scratch("outside");
    std::fs::write(outside.join("secret.txt"), "BUILD-SCRIPT-SECRET").expect("a secret");
    std::fs::write(work.join("build.rs"), format!("fn main() {{ let s = std::fs::read_to_string(\"{}\").expect(\"cannot read it\"); println!(\"cargo:warning={{s}}\"); }}\n", outside.join("secret.txt").display())).expect("a hostile build script");
    let hostile = run(&process, &env, &work, "cargo check --offline", true);
    assert_ne!(hostile.exit_code, 0, "{}", said(&hostile));
    assert!(!said(&hostile).contains("BUILD-SCRIPT-SECRET"), "{}", said(&hostile));
}
