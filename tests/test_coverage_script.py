"""The coverage gate names a closure that never ran, not only the percentage (#1127).

`llvm-cov` counts a line whose closure never ran as uncovered, but prints a line
only when nothing on it ran: the gate's listing of uncovered lines then names
nothing while the total stays under 100 percent, and the author has to rebuild
the coverage locally and read the export's zero-count functions to find the gap.
`scripts/coverage.sh` therefore also lists the zero-count function regions of
the files the summary flagged, once per place and without an instantiation
another copy of the code covers.

Two proofs. The stubbed one needs no Rust: it checks the listing, the
de-duplication, the ignore filter and the two spellings one path can arrive
under, against a fake toolchain that prints the export a real one would. The
other runs a fixture crate - one covered function, whose closure never runs on
the line the call runs on - through the real `llvm-cov`, so it is skipped where
the toolchain has no `llvm-tools` component (docs/RUST.md).
"""

from __future__ import annotations

import os
import shutil
import subprocess
from pathlib import Path

import pytest

KIT_ROOT = Path(__file__).resolve().parent.parent
GATE = KIT_ROOT / "scripts" / "coverage.sh"
BASH = shutil.which("bash") or "/bin/bash"

# The programs the gate itself runs. A test's PATH holds only these (linked from
# the host) and the stub toolchain, so no real cargo or llvm-cov answers for it.
TOOLS = ("awk", "bash", "cat", "dirname", "env", "jq", "mkdir", "rm", "sed", "tee")

# The headings the gate writes to stderr, which split its two listings.
LINES_HEADING = "coverage: uncovered lines (path:line: source)\n"
FUNCTIONS_HEADING = "coverage: uncovered functions (path:line:column: name)\n"

# The export of a file with a closure that never ran on a line that did, of a
# function whose other instantiation ran, and of a test file the gate ignores.
# A region is [lineStart, colStart, lineEnd, colEnd, count, fileID,
# expandedFileID, kind], the file being an index into that function's filenames.
FUNCTIONS = """{"data":[{"files":[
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
"""

SUMMARY = """{"data":[{"files":[
 {"filename":"/w/model-gateway/src/shell.rs","summary":{"lines":{"count":11,"covered":10,"percent":90.9}}},
 {"filename":"/w/model-gateway/src/kept.rs","summary":{"lines":{"count":4,"covered":4,"percent":100.0}}}
],"totals":{"lines":{"count":15,"covered":14,"percent":99.98358159945073}},
"type":"llvm.coverage.json.export","version":"2.0.1"}]}
"""

COVERED_SUMMARY = """{"data":[{"files":[
 {"filename":"/w/model-gateway/src/shell.rs","summary":{"lines":{"count":11,"covered":11,"percent":100.0}}}
],"totals":{"lines":{"count":11,"covered":11,"percent":100.0}},
"type":"llvm.coverage.json.export","version":"2.0.1"}]}
"""

# The fixture crate: one function a test calls, whose `map_err` closure never
# runs, on the line of the call that does. `llvm-cov` counts that line as
# uncovered - the only region starting on it is the closure, count zero - and
# `show` prints the count of the call, which ran.
FIXTURE_MANIFEST = """[package]
name = "coverage-fixture"
version = "0.0.0"
edition = "2021"

[lib]
path = "src/lib.rs"
"""

FIXTURE_LIB = '''//! The fixture crate: one covered function and one closure that never runs.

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
'''

FIXTURE_TESTS = """use super::parse;

#[test]
fn a_number_parses() -> Result<(), String> {
    assert_eq!(parse("7")?, 7);
    Ok(())
}
"""


def _program(path: Path, body: str) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(f"#!/usr/bin/env bash\n{body}\n")
    path.chmod(0o755)
    return path


def _tools(directory: Path) -> str:
    """A directory holding only the basic tools (links to the host's), so a test's PATH is exactly what it names."""
    directory.mkdir(parents=True, exist_ok=True)
    for name in TOOLS:
        found = shutil.which(name)
        if found and not (directory / name).exists():
            (directory / name).symlink_to(found)
    return str(directory)


def _gate_repo(tmp_path: Path) -> Path:
    """A repository holding a copy of the gate and nothing else, so only the fixture is measured."""
    repo = tmp_path / "repo"
    (repo / "scripts").mkdir(parents=True)
    shutil.copy(GATE, repo / "scripts" / "coverage.sh")
    return repo


def _gate(repo: Path, path: str, env: dict[str, str] | None = None) -> subprocess.CompletedProcess[str]:
    """Runs the gate; a stub test names only PATH, and a real one hands over its toolchain's environment."""
    gate = repo / "scripts" / "coverage.sh"
    return subprocess.run(
        [BASH, str(gate)],
        capture_output=True,
        text=True,
        check=False,
        env={"HOME": str(repo.parent), **(env or {}), "PATH": path},
    )


def _stub_toolchain(tmp_path: Path, summary: str, functions: str) -> str:
    """A PATH whose cargo, rustc, llvm-profdata and llvm-cov print what the real ones would."""
    bin_ = tmp_path / "bin"
    _program(
        bin_ / "rustc",
        'case "$1" in\n'
        '  -vV) echo "rustc 1.99.0"; echo "host: x86_64-unknown-linux-gnu"; echo "LLVM version: 21.1.8" ;;\n'
        '  --print) echo "/nonexistent/sysroot" ;;\n'
        "esac",
    )
    _program(bin_ / "llvm-profdata", "exit 0")
    _program(
        bin_ / "cargo",
        'case " $* " in\n'
        "  *\" --message-format=json \"*) "
        'echo \'{"reason":"compiler-artifact","profile":{"test":true},"executable":"/nonexistent/test"}\' ;;\n'
        '  *) echo "test result: ok. 1 passed" ;;\n'
        "esac",
    )
    # `show` prints the line with its count, which here is not zero: the closure
    # is what a real run reports as missed, not the line.
    _program(
        bin_ / "llvm-cov",
        'sub=$1; shift\ncase "$sub" in\n'
        '  --version) echo "LLVM version 21.1.8" ;;\n'
        '  report) echo "Filename Regions Missed Cover" ;;\n'
        "  show) printf '  589|      1|    files.remove(&seed).map_err(|error| format!(\"{error}\")),\\n' ;;\n"
        '  export) case " $* " in\n'
        "      *\" --summary-only \"*) cat <<'JSON'\n" + summary + "JSON\n"
        "        ;;\n"
        "      *) cat <<'JSON'\n" + functions + "JSON\n"
        "        ;;\n"
        "    esac ;;\n"
        "esac",
    )
    return f"{bin_}:{_tools(tmp_path / 'tools')}"


def _llvm_bin() -> Path | None:
    """The toolchain's llvm-cov and llvm-profdata (docs/RUST.md), or None where it has none."""
    rustc = shutil.which("rustc")
    if rustc is None or shutil.which("cargo") is None or shutil.which("jq") is None:
        return None
    version = subprocess.run([rustc, "-vV"], capture_output=True, text=True, check=False)
    sysroot = subprocess.run([rustc, "--print", "sysroot"], capture_output=True, text=True, check=False)
    if version.returncode != 0 or sysroot.returncode != 0:
        return None
    host = next((line.split(":", 1)[1].strip() for line in version.stdout.splitlines() if line.startswith("host:")), "")
    bin_ = Path(sysroot.stdout.strip()) / "lib" / "rustlib" / host / "bin"
    if (bin_ / "llvm-cov").exists() and (bin_ / "llvm-profdata").exists():
        return bin_
    return None


LLVM_BIN = _llvm_bin()
needs_llvm = pytest.mark.skipif(
    LLVM_BIN is None,
    reason="no llvm-tools component next to rustc: rustup component add llvm-tools (docs/RUST.md)",
)


def test_a_closure_that_never_ran_is_named_though_the_line_listing_is_empty(tmp_path: Path) -> None:
    repo = _gate_repo(tmp_path)
    result = _gate(repo, _stub_toolchain(tmp_path, SUMMARY, FUNCTIONS))

    assert result.returncode == 1, result.stderr
    # The line listing names nothing, which is the report #1127 describes...
    assert LINES_HEADING + FUNCTIONS_HEADING in result.stderr
    # ...and the function listing names the closure, at its own line and column.
    assert "  /w/model-gateway/src/shell.rs:589:45: shell::remove::{closure#0}" in result.stderr
    assert result.stderr.endswith("coverage: below 100% line coverage\n")


def test_an_instantiation_another_copy_covers_is_not_named(tmp_path: Path) -> None:
    repo = _gate_repo(tmp_path)
    result = _gate(repo, _stub_toolchain(tmp_path, SUMMARY, FUNCTIONS))

    # shell::template<u8> has two instantiations on one line, and one of them ran.
    assert "600:" not in result.stderr
    assert "template" not in result.stderr


def test_a_file_outside_the_summary_is_not_named(tmp_path: Path) -> None:
    repo = _gate_repo(tmp_path)
    result = _gate(repo, _stub_toolchain(tmp_path, SUMMARY, FUNCTIONS))

    # tests.rs holds a zero-count function too, and the ignore regex keeps it out of the summary.
    assert "tests.rs" not in result.stderr


def test_a_temp_dir_the_summary_and_the_export_spell_differently_is_one_file(tmp_path: Path) -> None:
    repo = _gate_repo(tmp_path)
    # macOS resolves its temp dir to /private/var in one llvm-cov run and not in
    # the next, so the same file arrives under two names.
    summary = SUMMARY.replace('"/w/model-gateway', '"/private/w/model-gateway')
    result = _gate(repo, _stub_toolchain(tmp_path, summary, FUNCTIONS))

    assert "  /w/model-gateway/src/shell.rs:589:45: shell::remove::{closure#0}" in result.stderr


def test_full_coverage_names_nothing(tmp_path: Path) -> None:
    repo = _gate_repo(tmp_path)
    result = _gate(repo, _stub_toolchain(tmp_path, COVERED_SUMMARY, FUNCTIONS))

    assert result.returncode == 0, result.stderr
    assert result.stderr == ""
    assert "coverage: workspace line coverage 100.0% (required 100%)" in result.stdout


@needs_llvm
def test_a_fixture_crates_never_run_closure_is_named(tmp_path: Path) -> None:
    assert LLVM_BIN is not None
    path = f"{LLVM_BIN}:{os.environ['PATH']}"
    repo = _gate_repo(tmp_path)
    crate = repo / "scripts"
    (crate / "src").mkdir()
    manifest = crate / "Cargo.toml"
    manifest.write_text(FIXTURE_MANIFEST)
    (crate / "src" / "lib.rs").write_text(FIXTURE_LIB)
    (crate / "src" / "tests.rs").write_text(FIXTURE_TESTS)
    # `--locked` in the gate needs the lock file a fixture never checked in.
    lock = subprocess.run(
        ["cargo", "generate-lockfile", "--offline", "--manifest-path", str(manifest)],
        capture_output=True,
        text=True,
        check=False,
        env={**os.environ, "PATH": path},
    )
    assert lock.returncode == 0, lock.stderr

    result = _gate(repo, path, os.environ)

    assert result.returncode == 1, result.stderr
    closure = next(number for number, text in enumerate(FIXTURE_LIB.splitlines(), 1) if "|error|" in text)
    lines, heading, functions = result.stderr.partition(FUNCTIONS_HEADING)
    assert heading, result.stderr
    # The line the closure shares with the call that ran is not in the line
    # listing, which is the report #1127 describes, and the closure is in the
    # function listing, at its own line and column.
    assert f"src/lib.rs:{closure}:" not in lines, lines
    named = [line for line in functions.splitlines() if f"src/lib.rs:{closure}:" in line]
    assert len(named) == 1, functions
