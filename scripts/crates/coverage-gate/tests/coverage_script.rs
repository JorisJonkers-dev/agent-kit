// SPDX-License-Identifier: GPL-3.0-only
//! The coverage gate names a closure that never ran, not only the percentage (#1127).
//!
//! `llvm-cov` counts a line whose closure never ran as uncovered, but prints a
//! line only when nothing on it ran: the gate's listing of uncovered lines then
//! names nothing while the total stays under 100 percent, and the author has to
//! rebuild the coverage locally and read the export's zero-count functions to
//! find the gap. `scripts/coverage.sh` therefore also lists the zero-count
//! function regions of the files the summary flagged, once per place and
//! without an instantiation another copy of the code covers.
//!
//! Two proofs. The stubbed one needs no Rust: it checks the listing, the
//! de-duplication, the ignore filter and the two spellings one path can arrive
//! under, against a fake toolchain that prints the export a real one would. The
//! other runs a fixture crate - one covered function, whose closure never runs
//! on the line the call runs on - through the real `llvm-cov`, so it is skipped
//! where the toolchain has no `llvm-tools` component (docs/RUST.md).
//!
//! Both stand down, with the reason on stderr, on a runner that cannot run the
//! gate at all: it reads the test binaries cargo lists through a process
//! substitution (line 49), and a sandboxed runner can refuse `/dev/fd` outright.

#![cfg(unix)]

use std::env;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// The programs the gate itself runs. A test's PATH holds only these (linked
/// from the host) and the stub toolchain, so no real cargo or llvm-cov answers
/// for it.
const TOOLS: [&str; 10] = [
    "awk", "bash", "cat", "dirname", "env", "jq", "mkdir", "rm", "sed", "tee",
];

/// The headings the gate writes to stderr, which split its two listings.
const LINES_HEADING: &str = "coverage: uncovered lines (path:line: source)\n";
const FUNCTIONS_HEADING: &str = "coverage: uncovered functions (path:line:column: name)\n";

/// The export of a file with a closure that never ran on a line that did, of a
/// function whose other instantiation ran, and of a test file the gate ignores.
/// A region is `[lineStart, colStart, lineEnd, colEnd, count, fileID,
/// expandedFileID, kind]`, the file being an index into that function's
/// filenames.
const FUNCTIONS: &str = r#"{"data":[{"files":[
 {"filename":"/w/model-gateway/src/shell.rs","segments":[],"summary":{"lines":{"count":11,"covered":10}}},
 {"filename":"/w/model-gateway/src/kept.rs","segments":[],"summary":{"lines":{"count":4,"covered":4}}},
 {"filename":"/w/model-gateway/src/tests.rs","segments":[],"summary":{"lines":{"count":9,"covered":1}}}
],"functions":[
 {"name":"shell::remove","count":1,"filenames":["/w/model-gateway/src/shell.rs"],
  "regions":[[588,1,591,2,1,0,0,0],[589,45,589,80,0,0,-1,0]]},
 {"name":"shell::remove::{closure#0}","count":0,"filenames":["/w/model-gateway/src/shell.rs"],
  "regions":[[589,45,589,80,0,0,-1,0]]},
 {"name":"shell::template<u8>","count":0,"filenames":["/w/model-gateway/src/shell.rs"],
  "regions":[[600,9,601,10,0,0,0,0]]},
 {"name":"shell::template<u8>","count":3,"filenames":["/w/model-gateway/src/shell.rs"],
  "regions":[[600,9,601,10,3,0,0,0]]},
 {"name":"kept::helper","count":4,"filenames":["/w/model-gateway/src/kept.rs"],
  "regions":[[3,1,9,2,4,0,0,0]]},
 {"name":"tests::a_test","count":0,"filenames":["/w/model-gateway/src/tests.rs"],
  "regions":[[5,1,7,2,0,0,0,0]]}
]}],"type":"llvm.coverage.json.export","version":"2.0.1"}
"#;

/// The summary-only export of the same run: one file short of 100 percent.
const SUMMARY: &str = r#"{"data":[{"files":[
 {"filename":"/w/model-gateway/src/shell.rs","summary":{"lines":{"count":11,"covered":10,"percent":90.9}}},
 {"filename":"/w/model-gateway/src/kept.rs","summary":{"lines":{"count":4,"covered":4,"percent":100.0}}}
],"totals":{"lines":{"count":15,"covered":14,"percent":99.98358159945073}},
"type":"llvm.coverage.json.export","version":"2.0.1"}]}
"#;

/// The summary-only export of a run at 100 percent.
const COVERED_SUMMARY: &str = r#"{"data":[{"files":[
 {"filename":"/w/model-gateway/src/shell.rs","summary":{"lines":{"count":11,"covered":11,"percent":100.0}}}
],"totals":{"lines":{"count":11,"covered":11,"percent":100.0}},
"type":"llvm.coverage.json.export","version":"2.0.1"}]}
"#;

/// The fixture crate: one function a test calls, whose `map_err` closure never
/// runs, on the line of the call that does. `llvm-cov` counts that line as
/// uncovered - the only region starting on it is the closure, count zero - and
/// `show` prints the count of the call, which ran.
///
/// The empty `[workspace]` makes the fixture its own workspace: it is built in a
/// scratch repository, which sits under the target directory and so under this
/// workspace's own `Cargo.toml`.
const FIXTURE_MANIFEST: &str = r#"[package]
name = "coverage-fixture"
version = "0.0.0"
edition = "2021"

[lib]
path = "src/lib.rs"

[workspace]
"#;

/// The fixture's library: one covered function and one closure that never runs.
const FIXTURE_LIB: &str = r#"//! The fixture crate: one covered function and one closure that never runs.

/// Parses `text`.
///
/// # Errors
///
/// `text` is not a number.
pub fn parse(text: &str) -> Result<i32, String> {
    let n = text.parse::<i32>().map_err(|error| format!("not a number: {error}"))?;
    Ok(n)
}

#[cfg(test)]
mod tests;
"#;

/// The fixture's one test, which calls the function and never fails it.
const FIXTURE_TESTS: &str = r#"use super::parse;

#[test]
fn a_number_parses() -> Result<(), String> {
    assert_eq!(parse("7")?, 7);
    Ok(())
}
"#;

// ---- the repository's gate ----------------------------------------------

/// The gate under test: `scripts/coverage.sh`, three directories above this
/// crate's manifest directory.
fn gate_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../coverage.sh")
        .canonicalize()
        .expect("scripts/coverage.sh beside the crate")
}

// ---- a temporary directory ----------------------------------------------

/// A scratch directory of its own for one test, removed when the test ends.
struct Temp {
    root: PathBuf,
}

impl Temp {
    /// A fresh directory named for the test that asks for it.
    ///
    /// Under cargo's directory for integration tests, not the operating system's
    /// temporary directory: these tests write programs and a nested cargo builds
    /// one, and a runner may refuse to execute what a test wrote in the system's
    /// temporary directory (the macOS sandbox returns `EPERM`), while the target
    /// directory is where it executes the test binary itself.
    fn new(label: &str) -> Temp {
        let root =
            PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("coverage-script-{label}"));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("a temporary directory");
        Temp { root }
    }

    fn path(&self) -> &Path {
        &self.root
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

// ---- helpers -----------------------------------------------------------

/// Whether `path` is a program the shell could run.
fn is_executable(path: &Path) -> bool {
    fs::metadata(path)
        .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// Where this process's PATH finds the host program `name`.
fn which(name: &str) -> Option<PathBuf> {
    let path = env::var_os("PATH")?;
    env::split_paths(&path).map(|dir| dir.join(name)).find(|candidate| is_executable(candidate))
}

/// The shell the gate runs under.
fn bash() -> PathBuf {
    which("bash").unwrap_or_else(|| PathBuf::from("/bin/bash"))
}

/// Whether the gate can run here at all, with the reason printed on stderr when
/// it cannot: the gate reads the test binaries cargo lists through a process
/// substitution (line 49), and a sandboxed runner can refuse `/dev/fd` outright
/// (macOS answers `EPERM`), so bash has no other way to make one.
fn the_gate_can_run_here() -> bool {
    let works = Command::new(bash())
        .arg("-c")
        .arg("while IFS= read -r line; do :; done < <(echo x)")
        .output()
        .map(|out| out.status.success())
        .unwrap_or(false);
    if !works {
        eprintln!(
            "skipped: this runner refuses /dev/fd, so bash cannot run the process \\
             substitution scripts/coverage.sh reads the test binaries through"
        );
    }
    works
}

/// Writes the executable bash program `body` at `path`.
fn program(path: &Path, body: &str) {
    fs::create_dir_all(path.parent().expect("a parent directory")).expect("a program directory");
    fs::write(path, format!("#!/usr/bin/env bash\n{body}\n")).expect("a program");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("an executable program");
}

/// A directory holding only the basic tools (links to the host's), so a test's
/// PATH is exactly what it names.
fn tools(directory: &Path) -> PathBuf {
    fs::create_dir_all(directory).expect("a tools directory");
    for name in TOOLS {
        if let Some(found) = which(name) {
            let link = directory.join(name);
            if !link.exists() {
                std::os::unix::fs::symlink(&found, &link).expect("a link to a host tool");
            }
        }
    }
    directory.to_path_buf()
}

/// A repository holding a copy of the gate and nothing else, so only the fixture
/// is measured.
fn gate_repo(temp: &Temp) -> PathBuf {
    let repo = temp.path().join("repo");
    fs::create_dir_all(repo.join("scripts")).expect("a repository");
    fs::copy(gate_path(), repo.join("scripts/coverage.sh")).expect("a copy of the gate");
    repo
}

/// Runs the gate as a stub test does: only PATH and HOME, so no host tool
/// answers for it.
fn gate_with_path(repo: &Path, path: &str) -> Output {
    Command::new(bash())
        .arg(repo.join("scripts/coverage.sh"))
        .env_clear()
        .env("HOME", repo.parent().expect("a parent directory"))
        .env("PATH", path)
        .output()
        .expect("the gate runs")
}

/// Runs the gate as the real toolchain needs it: this test's own environment,
/// with `path` for PATH.
fn gate_in_host_env(repo: &Path, path: &str) -> Output {
    Command::new(bash())
        .arg(repo.join("scripts/coverage.sh"))
        .env("PATH", path)
        // This test may itself run under `scripts/coverage.sh`, whose
        // LLVM_PROFILE_FILE would otherwise collect the fixture's profiles and
        // put the fixture's own source into that run's report.
        .env_remove("LLVM_PROFILE_FILE")
        .output()
        .expect("the gate runs")
}

/// A PATH whose cargo, rustc, llvm-profdata and llvm-cov print what the real
/// ones would.
fn stub_toolchain(temp: &Temp, summary: &str, functions: &str) -> String {
    let bin = temp.path().join("bin");
    program(
        &bin.join("rustc"),
        r#"case "$1" in
  -vV) echo "rustc 1.99.0"; echo "host: x86_64-unknown-linux-gnu"; echo "LLVM version: 21.1.8" ;;
  --print) echo "/nonexistent/sysroot" ;;
esac"#,
    );
    program(&bin.join("llvm-profdata"), "exit 0");
    program(
        &bin.join("cargo"),
        r#"case " $* " in
  *" --message-format=json "*) echo '{"reason":"compiler-artifact","profile":{"test":true},"executable":"/nonexistent/test"}' ;;
  *) echo "test result: ok. 1 passed" ;;
esac"#,
    );
    // `show` prints the line with its count, which here is not zero: the closure
    // is what a real run reports as missed, not the line.
    let mut llvm_cov = String::from(
        r#"sub=$1; shift
case "$sub" in
  --version) echo "LLVM version 21.1.8" ;;
  report) echo "Filename Regions Missed Cover" ;;
  show) printf '  589|      1|    files.remove(&seed).map_err(|error| format!("{error}")),\n' ;;
  export) case " $* " in
      *" --summary-only "*) cat <<'JSON'
"#,
    );
    llvm_cov.push_str(summary);
    llvm_cov.push_str(
        r#"JSON
        ;;
      *) cat <<'JSON'
"#,
    );
    llvm_cov.push_str(functions);
    llvm_cov.push_str(
        r#"JSON
        ;;
    esac ;;
esac"#,
    );
    program(&bin.join("llvm-cov"), &llvm_cov);
    format!("{}:{}", bin.display(), tools(&temp.path().join("tools")).display())
}

/// The toolchain's llvm-cov and llvm-profdata (docs/RUST.md), or None where it
/// has none.
fn llvm_bin() -> Option<PathBuf> {
    let rustc = which("rustc")?;
    which("cargo")?;
    which("jq")?;
    let version = Command::new(&rustc).arg("-vV").output().ok()?;
    let sysroot = Command::new(&rustc)
        .args(["--print", "sysroot"])
        .output()
        .ok()?;
    if !version.status.success() || !sysroot.status.success() {
        return None;
    }
    let version = String::from_utf8_lossy(&version.stdout).into_owned();
    let host = version
        .lines()
        .find_map(|line| line.strip_prefix("host:"))
        .map(|host| host.trim().to_string())
        .unwrap_or_default();
    let sysroot = String::from_utf8_lossy(&sysroot.stdout).trim().to_string();
    let bin = Path::new(&sysroot)
        .join("lib")
        .join("rustlib")
        .join(host)
        .join("bin");
    if bin.join("llvm-cov").exists() && bin.join("llvm-profdata").exists() {
        Some(bin)
    } else {
        None
    }
}

// ---- the function listing ----------------------------------------------

#[test]
fn a_closure_that_never_ran_is_named_though_the_line_listing_is_empty() {
    if !the_gate_can_run_here() {
        return;
    }
    let temp = Temp::new("a-closure-that-never-ran");
    let repo = gate_repo(&temp);
    let out = gate_with_path(&repo, &stub_toolchain(&temp, SUMMARY, FUNCTIONS));
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();

    assert_eq!(out.status.code(), Some(1), "{stderr}");
    // The line listing names nothing, which is the report #1127 describes...
    assert!(stderr.contains(&format!("{LINES_HEADING}{FUNCTIONS_HEADING}")), "{stderr}");
    // ...and the function listing names the closure, at its own line and column.
    assert!(
        stderr.contains("  /w/model-gateway/src/shell.rs:589:45: shell::remove::{closure#0}\n"),
        "{stderr}"
    );
    assert!(stderr.ends_with("coverage: below 100% line coverage\n"), "{stderr}");
}

#[test]
fn an_instantiation_another_copy_covers_is_not_named() {
    if !the_gate_can_run_here() {
        return;
    }
    let temp = Temp::new("an-instantiation-another-copy-covers");
    let repo = gate_repo(&temp);
    let out = gate_with_path(&repo, &stub_toolchain(&temp, SUMMARY, FUNCTIONS));
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();

    // shell::template<u8> has two instantiations on one line, and one of them ran.
    assert!(!stderr.contains("600:"), "{stderr}");
    assert!(!stderr.contains("template"), "{stderr}");
}

#[test]
fn a_file_outside_the_summary_is_not_named() {
    if !the_gate_can_run_here() {
        return;
    }
    let temp = Temp::new("a-file-outside-the-summary");
    let repo = gate_repo(&temp);
    let out = gate_with_path(&repo, &stub_toolchain(&temp, SUMMARY, FUNCTIONS));
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();

    // tests.rs holds a zero-count function too, and the ignore regex keeps it out
    // of the summary.
    assert!(!stderr.contains("tests.rs"), "{stderr}");
}

#[test]
fn a_temp_dir_the_summary_and_the_export_spell_differently_is_one_file() {
    if !the_gate_can_run_here() {
        return;
    }
    let temp = Temp::new("a-temp-dir-spelled-differently");
    let repo = gate_repo(&temp);
    // macOS resolves its temp dir to /private/var in one llvm-cov run and not in
    // the next, so the same file arrives under two names.
    let summary = SUMMARY.replace("\"/w/model-gateway", "\"/private/w/model-gateway");
    let out = gate_with_path(&repo, &stub_toolchain(&temp, &summary, FUNCTIONS));
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();

    assert!(
        stderr.contains("  /w/model-gateway/src/shell.rs:589:45: shell::remove::{closure#0}\n"),
        "{stderr}"
    );
}

#[test]
fn full_coverage_names_nothing() {
    if !the_gate_can_run_here() {
        return;
    }
    let temp = Temp::new("full-coverage-names-nothing");
    let repo = gate_repo(&temp);
    let out = gate_with_path(&repo, &stub_toolchain(&temp, COVERED_SUMMARY, FUNCTIONS));
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();

    assert_eq!(out.status.code(), Some(0), "{stderr}");
    assert_eq!(stderr, "");
    assert!(
        stdout.contains("coverage: workspace line coverage 100.0% (required 100%)"),
        "{stdout}"
    );
}

// ---- the real toolchain ------------------------------------------------

#[test]
fn a_fixture_crates_never_run_closure_is_named() {
    let Some(llvm) = llvm_bin() else {
        eprintln!(
            "skipped: no llvm-tools component next to rustc: \
             rustup component add llvm-tools (docs/RUST.md)"
        );
        return;
    };
    let path = format!("{}:{}", llvm.display(), env::var("PATH").unwrap_or_default());
    if !the_gate_can_run_here() {
        return;
    }
    let temp = Temp::new("a-fixture-crates-never-run-closure");
    let repo = gate_repo(&temp);
    let crate_dir = repo.join("scripts");
    fs::create_dir_all(crate_dir.join("src")).expect("the fixture crate");
    let manifest = crate_dir.join("Cargo.toml");
    fs::write(&manifest, FIXTURE_MANIFEST).expect("a fixture manifest");
    fs::write(crate_dir.join("src/lib.rs"), FIXTURE_LIB).expect("a fixture library");
    fs::write(crate_dir.join("src/tests.rs"), FIXTURE_TESTS).expect("a fixture test module");
    // `--locked` in the gate needs the lock file a fixture never checked in.
    let lock = Command::new("cargo")
        .args(["generate-lockfile", "--offline", "--manifest-path"])
        .arg(&manifest)
        .env("PATH", &path)
        .output()
        .expect("cargo generate-lockfile runs");
    assert!(lock.status.success(), "{}", String::from_utf8_lossy(&lock.stderr));

    let out = gate_in_host_env(&repo, &path);
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();

    assert_eq!(out.status.code(), Some(1), "{stderr}");
    let closure = FIXTURE_LIB
        .lines()
        .position(|text| text.contains("|error|"))
        .expect("the line holding the closure")
        + 1;
    let Some((lines, functions)) = stderr.split_once(FUNCTIONS_HEADING) else {
        panic!("no function listing: {stderr}");
    };
    // The line the closure shares with the call that ran is not in the line
    // listing, which is the report #1127 describes, and the closure is in the
    // function listing, at its own line and column.
    let at = format!("src/lib.rs:{closure}:");
    assert!(!lines.contains(&at), "{lines}");
    let named = functions.lines().filter(|line| line.contains(&at)).count();
    assert_eq!(named, 1, "{functions}");
}
