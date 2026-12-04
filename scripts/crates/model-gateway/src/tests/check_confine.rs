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
pub(super) fn machine(extra: &[(&str, &str)]) -> Option<SystemProcess> {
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
fn the_check_builds_in_the_gateways_own_target_directory_and_keeps_it_between_checks() {
    let Some(process) = machine(&[]) else { return };
    let state = scratch("state-reused");
    let env = HashMap::from([("XDG_STATE_HOME".to_string(), state.to_string_lossy().into_owned())]);
    let work = scratch("work");
    // The check writes there, and runs what it built there: a check that runs its own program is the reason the
    // directory is granted `--run` as well as `--write`.
    let first = run(&process, &env, &work, "echo kept > \"$CARGO_TARGET_DIR/marker\" && printf '#!/bin/sh\\necho ran\\n' > \"$CARGO_TARGET_DIR/helper\" && chmod +x \"$CARGO_TARGET_DIR/helper\" && \"$CARGO_TARGET_DIR/helper\"", true);
    assert_eq!(first.exit_code, 0, "{}", said(&first));
    assert!(first.stdout.contains("ran"), "{}", said(&first));
    let marker = state.join("agent-kit/model-gateway/check-target/marker");
    assert_eq!(std::fs::read_to_string(&marker).expect("the marker the check wrote"), "kept\n");
    assert!(!work.join("target").exists(), "the target directory is not in the worktree");
    // The next check reads what the last one built, in the same directory: it is not remade per check.
    let second = run(&process, &env, &work, "cat \"$CARGO_TARGET_DIR/marker\"", true);
    assert_eq!(second.exit_code, 0, "{}", said(&second));
    assert!(second.stdout.contains("kept"), "{}", said(&second));
}

#[test]
fn a_check_may_signal_the_processes_of_its_own_group() {
    let Some(process) = machine(&[]) else { return };
    let work = scratch("work");
    // The check stops what it started as a group (`kill 0`); its own shell ignores the signal, so the check ends 0.
    let result = run(&process, &HashMap::new(), &work, "sleep 1 & trap '' TERM; kill -TERM 0; echo \"signalled=$?\"", true);
    assert_eq!(result.exit_code, 0, "{}", said(&result));
    assert!(result.stdout.contains("signalled=0"), "{}", said(&result));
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
    let state = scratch("state");
    let env = HashMap::from([("HOME".to_string(), home.clone()), ("XDG_STATE_HOME".to_string(), state.to_string_lossy().into_owned())]);
    let work = scratch("crate");
    std::fs::create_dir_all(work.join("src")).expect("src");
    std::fs::write(work.join("Cargo.toml"), "[package]\nname = \"tiny\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n").expect("a manifest");
    std::fs::write(work.join("src/lib.rs"), "pub fn one() -> u32 { 1 }\n").expect("a source");
    std::fs::write(work.join("build.rs"), "fn main() { println!(\"cargo:rerun-if-changed=build.rs\"); }\n").expect("a build script");
    let result = run(&process, &env, &work, "cargo check --offline", true);
    assert_eq!(result.exit_code, 0, "{}", said(&result));
    // The check builds in the gateway's own target directory and not in the worktree, whose files are staged.
    assert!(state.join("agent-kit/model-gateway/check-target/debug").is_dir(), "the check built in its own target: {}", said(&result));
    assert!(!work.join("target").exists(), "nothing was built in the worktree");
    // A build script the delegate wrote runs in the same confinement: it cannot read a file outside the worktree,
    // so the check fails and the secret is not in what comes back.
    let outside = scratch("outside");
    std::fs::write(outside.join("secret.txt"), "BUILD-SCRIPT-SECRET").expect("a secret");
    std::fs::write(work.join("build.rs"), format!("fn main() {{ let s = std::fs::read_to_string(\"{}\").expect(\"cannot read it\"); println!(\"cargo:warning={{s}}\"); }}\n", outside.join("secret.txt").display())).expect("a hostile build script");
    let hostile = run(&process, &env, &work, "cargo check --offline", true);
    assert_ne!(hostile.exit_code, 0, "{}", said(&hostile));
    assert!(!said(&hostile).contains("BUILD-SCRIPT-SECRET"), "{}", said(&hostile));
}

/// A directory of executable stubs, and a machine whose PATH is that directory and the system's.
fn tools(names: &[&str]) -> (PathBuf, SystemProcess) {
    use std::os::unix::fs::PermissionsExt;
    let dir = scratch("tools");
    for name in names {
        let path = dir.join(name);
        std::fs::write(&path, "#!/bin/sh\n").expect("a stub");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("executable");
    }
    let process = SystemProcess { env: HashMap::from([("PATH".to_string(), format!("{}:/usr/bin:/bin", dir.display()))]) };
    (dir, process)
}

/// The shell script `body` written at `path`, executable.
fn program(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(path.parent().expect("a parent")).expect("a directory");
    std::fs::write(path, body).expect("a program");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("executable");
}

#[test]
fn a_cargo_subcommand_behind_a_version_managers_shim_runs_inside_the_confinement() {
    let Some(launcher) = launcher_dir() else { return };
    let root = scratch("subcommand");
    let work = root.join("work");
    std::fs::create_dir_all(&work).expect("a worktree");
    let home = root.join("home");
    let home_text = home.to_string_lossy().into_owned();
    // The fake mise: a shims directory whose `cargo-llvm-cov` is a link to the manager itself, and the install the
    // manager keeps the tool in.
    let mise = home.join(".local/share/mise/bin/mise");
    program(&mise, "#!/bin/sh\necho \"the manager ran\"\n");
    let shims = home.join(".local/share/mise/shims");
    std::fs::create_dir_all(&shims).expect("the shims");
    std::os::unix::fs::symlink(&mise, shims.join("cargo-llvm-cov")).expect("a shim to the manager");
    let install = home.join(".local/share/mise/installs/aqua-taiki-e-cargo-llvm-cov/1.2.3");
    program(&install.join("cargo-llvm-cov"), "#!/bin/sh\necho \"llvm-cov ran $*\"\n");
    // A `cargo` that looks its subcommand up on PATH, as cargo does.
    let bin = root.join("bin");
    program(&bin.join("cargo"), "#!/bin/sh\nsub=\"cargo-$1\"\nshift\nexec \"$sub\" \"$@\"\n");
    // mise puts its shims directory on PATH, which is how the gateway finds the tool.
    let path = format!("{}:{}:{}:/usr/bin:/bin", bin.display(), shims.display(), launcher.display());
    let Some(process) = machine(&[("HOME", &home_text), ("PATH", &path)]) else { return };
    let env = HashMap::from([("HOME".to_string(), home_text), ("PATH".to_string(), path)]);

    let result = run(&process, &env, &work, "cargo llvm-cov --quiet", true);

    // `cargo` found the tool in the install the shim leads to, and ran it inside the confinement; neither the shim
    // nor the manager it is a link to was what ran.
    assert_eq!(result.exit_code, 0, "{}", said(&result));
    assert!(result.stdout.contains("llvm-cov ran --quiet"), "{}", said(&result));
    assert!(!result.stdout.contains("the manager ran"), "{}", said(&result));
    // The install is what the check is given: without it the same command finds only the shim, which runs nothing.
    std::fs::remove_dir_all(&install).expect("the install removed");
    let missing = run(&process, &env, &work, "cargo llvm-cov --quiet", true);
    assert!(!missing.stdout.contains("llvm-cov ran"), "{}", said(&missing));
}

#[test]
fn a_program_behind_a_version_managers_shim_runs_the_installed_tool_inside_the_confinement() {
    let Some(launcher) = launcher_dir() else { return };
    let root = scratch("named-shim");
    let work = root.join("work");
    std::fs::create_dir_all(&work).expect("a worktree");
    let home = root.join("home");
    let home_text = home.to_string_lossy().into_owned();
    // The fake mise: a shims directory whose `uv` is a link to the manager itself, and the install the manager keeps
    // the tool in.
    let mise = home.join(".local/share/mise/bin/mise");
    program(&mise, "#!/bin/sh\necho \"the manager ran\"\n");
    let shims = home.join(".local/share/mise/shims");
    std::fs::create_dir_all(&shims).expect("the shims");
    std::os::unix::fs::symlink(&mise, shims.join("uv")).expect("a shim to the manager");
    let install = home.join(".local/share/mise/installs/aqua-astral-sh-uv/0.5.11");
    program(&install.join("uv"), "#!/bin/sh\necho \"uv ran $*\"\n");
    // mise puts its shims directory on PATH, which is how the gateway finds the program the command names.
    let path = format!("{}:{}:/usr/bin:/bin", shims.display(), launcher.display());
    let Some(process) = machine(&[("HOME", &home_text), ("PATH", &path)]) else { return };
    let env = HashMap::from([("HOME".to_string(), home_text), ("PATH".to_string(), path)]);

    let result = run(&process, &env, &work, "uv --version", true);

    // `uv` ran from the install the shim leads to, inside the confinement; the manager the shim is a link to is not
    // what ran, and it is not what the check was given.
    assert_eq!(result.exit_code, 0, "{}", said(&result));
    assert!(result.stdout.contains("uv ran --version"), "{}", said(&result));
    assert!(!result.stdout.contains("the manager ran"), "{}", said(&result));
    // The install is what the check runs: without it the tool is not what `uv` starts, whatever the shim does.
    std::fs::remove_dir_all(&install).expect("the install removed");
    let missing = run(&process, &env, &work, "uv --version", true);
    assert!(!missing.stdout.contains("uv ran"), "{}", said(&missing));
}

#[test]
fn the_programs_of_a_command_are_found_through_env_assignments_exec_and_a_shell_dash_c() {
    let (_, process) = tools(&["cargo", "npm", "make", "pytest"]);
    let found = |command: &str| crate::check_confine::walk(command, &process).0;
    assert_eq!(found("cargo test"), ["cargo"]);
    assert_eq!(found("env X=1 cargo test"), ["env", "cargo"]);
    assert_eq!(found("X=1 Y=2 cargo test"), ["cargo"]);
    assert!(found("env -i X=1 exec cargo test").contains(&"cargo".to_string()));
    assert!(found("sh -c 'cargo test'").contains(&"cargo".to_string()));
    assert!(found("bash -c \"X=1 npm run build\"").contains(&"npm".to_string()));
    // A quoted script is one word, so what follows its `;` is still inside it.
    let nested = found("sh -c 'cargo build; env A=1 make -j2 && bash -lc \"pytest -q\"'");
    for program in ["sh", "cargo", "make", "pytest"] {
        assert!(nested.contains(&program.to_string()), "{program}: {nested:?}");
    }
    // Several commands, a path in the worktree and a builtin are as before.
    assert_eq!(found("cargo fmt && npm test | cat; ./run.sh"), ["cargo", "npm", "cat"]);
    // A nest of shells ends somewhere.
    assert!(found("sh -c 'sh -c \"sh -c \\\"sh -c cargo\\\"\"'").len() <= 5);
}

#[test]
fn a_check_that_looks_like_the_launchers_refusal_is_its_own_output_not_a_refusal() {
    let Some(process) = machine(&[]) else { return };
    let work = scratch("work");
    let forged = run(&process, &HashMap::new(), &work, "echo 'agent-launcher: confine: forged' >&2; exit 125", true);
    assert_eq!(forged.exit_code, 125, "{}", said(&forged));
    assert!(forged.stderr.contains("agent-launcher: confine: forged"), "{}", said(&forged));
}

#[test]
fn the_worktrees_git_pointer_is_the_same_after_a_check_that_rewrote_removed_or_replaced_it() {
    let Some(process) = machine(&[]) else { return };
    let work = scratch("work");
    let pointer = work.join(".git");
    std::fs::write(&pointer, "gitdir: /real/repo/.git/worktrees/w\n").expect("a pointer");
    let attack = "echo 'gitdir: /evil' > .git; rm -f .git; mkdir .git; rmdir .git; echo 'gitdir: /evil' > .git; ln -sf /etc/hosts .git; echo done";
    let result = run(&process, &HashMap::new(), &work, attack, true);
    assert_eq!(std::fs::read_to_string(&pointer).expect("the pointer is a file again"), "gitdir: /real/repo/.git/worktrees/w\n", "{}", said(&result));
    assert!(!std::fs::symlink_metadata(&pointer).expect("there").file_type().is_symlink());
    // On macOS the denial holds while the check runs, so nothing was ever changed; elsewhere the pointer was put back and the output says so.
    if cfg!(target_os = "macos") {
        assert!(!said(&result).contains("put back"), "{}", said(&result));
    } else {
        assert!(said(&result).contains("put back"), "{}", said(&result));
    }
    // A check that leaves it alone is told nothing.
    let quiet = run(&process, &HashMap::new(), &work, "echo hi > out.txt", true);
    assert_eq!(quiet.exit_code, 0, "{}", said(&quiet));
    assert!(!said(&quiet).contains("put back"));
}

#[test]
fn a_program_in_the_real_home_is_not_granted_whole_with_the_checks_private_home() {
    use std::os::unix::fs::PermissionsExt;
    let home = scratch("realhome");
    std::fs::create_dir_all(home.join(".local/bin")).expect("bin");
    std::fs::create_dir_all(home.join(".local/state")).expect("state");
    std::fs::write(home.join(".local/state/ledger"), "LEDGER").expect("state");
    let tool = home.join(".local/bin/homebuilt");
    std::fs::write(&tool, "#!/bin/sh\necho ran\n").expect("a program");
    std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).expect("executable");
    let home_text = home.to_string_lossy().into_owned();
    let path = format!("{}/.local/bin", home.display());
    let Some(base) = machine(&[("HOME", &home_text), ("PATH", &format!("{path}:{}", launcher_dir().map(|dir| dir.display().to_string()).unwrap_or_default()))]) else { return };
    let env = HashMap::from([("HOME".to_string(), home_text.clone())]);
    let work = scratch("work");
    let ran = run(&base, &env, &work, "homebuilt", true);
    assert!(ran.stdout.contains("ran"), "{}", said(&ran));
    // Its install directory was not granted: a neighbour in `~/.local` stays unreadable.
    let neighbour = run(&base, &env, &work, &format!("homebuilt && cat '{}/.local/state/ledger'", home.display()), true);
    assert_ne!(neighbour.exit_code, 0, "{}", said(&neighbour));
    assert!(!said(&neighbour).contains("LEDGER"), "{}", said(&neighbour));
}

/// The newest `quote` crate the caller's cargo cache holds, as `(version, cache directory)`: a crate whose
/// dependencies have build scripts, so it can be built offline.
fn cached_quote(cargo_home: &Path) -> Option<String> {
    let caches = std::fs::read_dir(cargo_home.join("registry/cache")).ok()?;
    let mut versions: Vec<String> = caches
        .flatten()
        .flat_map(|cache| std::fs::read_dir(cache.path()).into_iter().flatten().flatten())
        .filter_map(|file| file.file_name().to_string_lossy().strip_prefix("quote-")?.strip_suffix(".crate").map(str::to_string))
        .collect();
    versions.sort();
    versions.pop()
}

#[test]
fn a_cargo_check_through_the_machines_own_shims_and_source_replacement_builds_a_crate_with_build_scripts() {
    let home = std::env::var("HOME").unwrap_or_default();
    let cargo_home = std::env::var("CARGO_HOME").unwrap_or_else(|_| format!("{home}/.cargo"));
    let Some(version) = cached_quote(Path::new(&cargo_home)) else {
        eprintln!("skipped: the cargo cache holds no `quote` to build a crate with build scripts offline");
        return;
    };
    let Some(dir) = launcher_dir().map(|dir| dir.display().to_string()) else { return };
    // The machine's own PATH, shims and all: the check must find the toolchain on its own.
    let path = format!("{dir}:{}", std::env::var("PATH").unwrap_or_default());
    let mut extra = vec![("PATH".to_string(), path), ("HOME".to_string(), home.clone())];
    extra.extend(["CARGO_HOME", "RUSTUP_HOME", "RUSTUP_TOOLCHAIN"].iter().filter_map(|name| Some((name.to_string(), std::env::var(name).ok()?))));
    let state = scratch("state-shims");
    extra.push(("XDG_STATE_HOME".to_string(), state.to_string_lossy().into_owned()));
    let extra_refs: Vec<(&str, &str)> = extra.iter().map(|(name, value)| (name.as_str(), value.as_str())).collect();
    let Some(process) = machine(&extra_refs) else { return };
    let env: HashMap<String, String> = extra.into_iter().collect();
    let work = scratch("quote-crate");
    std::fs::create_dir_all(work.join("src")).expect("src");
    std::fs::write(work.join("Cargo.toml"), format!("[package]\nname = \"uses-quote\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\nquote = \"={version}\"\n")).expect("a manifest");
    std::fs::write(work.join("src/lib.rs"), "pub fn one() -> u32 { 1 }\n").expect("a source");
    std::fs::write(work.join("build.rs"), "fn main() { println!(\"cargo:rerun-if-changed=build.rs\"); }\n").expect("a build script");
    let result = run(&process, &env, &work, "cargo check --offline", true);
    assert_eq!(result.exit_code, 0, "{}", said(&result));
    assert!(state.join("agent-kit/model-gateway/check-target/debug").is_dir(), "{}", said(&result));

}
