"""The rustup default-toolchain step and the mbx step after it, each run on its own under bash.

On NixOS, Nix installs rustup system-wide, but rustup keeps its default
toolchain per user in ~/.rustup: a fresh machine has rustup and no toolchain,
so `cargo` fails. The function is cut out of the rendered setup script and run
with stub log, ok, warn and run functions and a PATH that holds only the
binaries a test puts there. A test reads what the function did from a log file
and from the arguments the rustup stub recorded.
"""

from __future__ import annotations

import shutil
import subprocess
import sys
from pathlib import Path

KIT_ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(KIT_ROOT / "scripts"))

import render_registry  # noqa: E402

BASH = shutil.which("bash") or "/bin/bash"
# The comment line the renderer puts directly above the function, so the
# function can be cut out of the script without matching its body.
MARKER = "# --- rustup default toolchain"

PRELUDE = """
run() { echo "run $*" >> "$LOG"; "$@"; }
ok() { echo "ok $*" >> "$LOG"; }
warn() { echo "warn $*" >> "$LOG"; }
log() { echo "log $*" >> "$LOG"; }
"""

# Records every call, and answers `rustup default` the way a fresh machine (no
# default toolchain) or a set-up one does.
RUSTUP_STUB = """#!/bin/sh
echo "$*" >> "${RUSTUP_CALLS}"
if [ "$1" = default ] && [ "$#" = 1 ]; then
  if [ "${RUSTUP_HAS_DEFAULT:-0}" = 1 ]; then
    echo "stable-x86_64-unknown-linux-gnu (default)"
    exit 0
  fi
  echo "error: no default toolchain configured" >&2
  exit 1
fi
exit 0
"""


def _function() -> str:
    """The rendered function, from its marker comment to the closing brace at column 0."""
    script = render_registry.render_setup_script(render_registry.load_registry())
    start = script.index(MARKER)
    return script[start : script.index("\n}\n", start) + 3]


def _run(
    tmp_path: Path,
    *,
    nixos: bool,
    rustup: bool = True,
    has_default: bool = False,
    check_only: int = 0,
) -> tuple[list[str], list[str]]:
    """Run the function once; return what it logged and the rustup calls it made."""
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    if rustup:
        stub = bin_dir / "rustup"
        stub.write_text(RUSTUP_STUB)
        stub.chmod(0o755)
    marker = tmp_path / "NIXOS"
    if nixos:
        marker.write_text("")
    log = tmp_path / "log"
    calls = tmp_path / "rustup-calls"
    calls.write_text("")
    body = PRELUDE + _function() + "\nrustup_default_toolchain\n"
    subprocess.run(
        [BASH, "-c", body],
        check=True,
        env={
            "PATH": f"{bin_dir}:/usr/bin:/bin",
            "LOG": str(log),
            "RUSTUP_CALLS": str(calls),
            "RUSTUP_HAS_DEFAULT": "1" if has_default else "0",
            "AK_NIXOS_MARKER": str(marker),
            "CHECK_ONLY": str(check_only),
        },
    )
    return (
        log.read_text().splitlines() if log.exists() else [],
        calls.read_text().splitlines(),
    )


def test_off_nixos_it_does_nothing(tmp_path: Path) -> None:
    """A missing default toolchain is a NixOS problem; elsewhere the toolchain is the user's own."""
    lines, calls = _run(tmp_path, nixos=False)
    assert calls == []
    assert lines == []


def test_on_nixos_without_rustup_it_reports_where_rustup_comes_from(tmp_path: Path) -> None:
    lines, calls = _run(tmp_path, nixos=True, rustup=False)
    assert calls == []
    assert lines == [
        "warn rustup: not on PATH; on NixOS it comes from nixos-modules' devWorkstation",
    ]


def test_an_existing_default_is_kept(tmp_path: Path) -> None:
    """A repository's rust-toolchain file or a mise pin overrides the default on its own."""
    lines, calls = _run(tmp_path, nixos=True, has_default=True)
    assert "default stable" not in calls
    assert "component add clippy rustfmt rust-src" not in calls
    assert lines == [
        "ok rustup: default toolchain stable-x86_64-unknown-linux-gnu (default) kept",
    ]


def test_without_a_default_it_sets_stable_and_its_components(tmp_path: Path) -> None:
    lines, calls = _run(tmp_path, nixos=True)
    assert "default stable" in calls
    assert "component add clippy rustfmt rust-src" in calls
    assert lines == [
        "run rustup default stable",
        "run rustup component add clippy rustfmt rust-src",
        "ok rustup: default toolchain stable with clippy, rustfmt and rust-src",
    ]


def test_check_mode_reports_and_changes_nothing(tmp_path: Path) -> None:
    lines, calls = _run(tmp_path, nixos=True, check_only=1)
    # Only the probe that asks whether a default exists: nothing is set.
    assert calls == ["default"]
    assert lines == [
        "log would run: rustup default stable && rustup component add clippy rustfmt rust-src",
    ]


# mbx: setup installs it through mise and adds mise's cargo wrapper. The mise
# stub records each call with the MISE_SHELL it saw, prints MISE_VERSION for
# --version, and answers `where` from whether `use` ran.
MBX_MARKER = "# --- mbx"
MBX_VERSION = render_registry.MBX_VERSION
MISE_STUB = """#!/bin/sh
echo "$* MISE_SHELL=${MISE_SHELL-unset}" >> "${MISE_CALLS}"
case "$1" in
  --version) echo "${MISE_VERSION} linux-x64 (2026-12-04)" ;;
  where) [ -f "${MISE_INSTALLED}" ]; exit $? ;;
  use) : > "${MISE_INSTALLED}" ;;
esac
exit 0
"""


def _mbx_function() -> str:
    script = render_registry.render_setup_script(render_registry.load_registry())
    start = script.index(MBX_MARKER)
    return script[start : script.index("\n}\n", start) + 3]


def _run_mbx(
    tmp_path: Path, *, mise: bool = True, version: str = "2026.12.3", check_only: int = 0, cloud: int = 0
) -> tuple[list[str], list[str]]:
    """Run mbx_setup once; return what it logged and the mise calls it made."""
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    if mise:
        stub = bin_dir / "mise"
        stub.write_text(MISE_STUB)
        stub.chmod(0o755)
    log = tmp_path / "log"
    calls = tmp_path / "mise-calls"
    calls.write_text("")
    body = PRELUDE + _mbx_function() + "\nmbx_setup\n"
    subprocess.run(
        [BASH, "-c", body],
        check=True,
        env={
            "PATH": f"{bin_dir}:/usr/bin:/bin",
            "LOG": str(log),
            "MISE_CALLS": str(calls),
            "MISE_VERSION": version,
            "MISE_INSTALLED": str(tmp_path / "installed"),
            "MISE_SHELL": "zsh",
            "CHECK_ONLY": str(check_only),
            "CLOUD": str(cloud),
        },
    )
    return (
        log.read_text().splitlines() if log.exists() else [],
        calls.read_text().splitlines(),
    )


def test_mbx_is_installed_with_mise_and_wraps_cargo(tmp_path: Path) -> None:
    lines, calls = _run_mbx(tmp_path)
    tool = f"mr-boxington@{MBX_VERSION}"
    assert f"use -g {tool} MISE_SHELL=unset" in calls
    for args in (
        "mbx setup --global",
        "mbx settings set gc.max_total_size 60GiB",
        "mbx settings set scheduler.tests true",
        "mbx settings set share_workspace_root true",
    ):
        assert f"exec {tool} -- {args} MISE_SHELL=unset" in calls, args
    assert lines[-1] == f"ok mbx: cargo builds through mbx {MBX_VERSION}, one cache in ~/.cache/mbx"


def test_every_mise_call_runs_outside_an_activated_mise_shell(tmp_path: Path) -> None:
    _, calls = _run_mbx(tmp_path)
    assert calls
    assert all(call.endswith("MISE_SHELL=unset") for call in calls)


def test_mbx_check_mode_installs_nothing(tmp_path: Path) -> None:
    lines, calls = _run_mbx(tmp_path, check_only=1)
    assert not any(call.startswith(("use ", "exec ")) for call in calls)
    assert lines == [f"log would run: mise use -g mr-boxington@{MBX_VERSION} && mbx setup --global"]


def test_without_mise_mbx_is_skipped_with_a_warning(tmp_path: Path) -> None:
    lines, calls = _run_mbx(tmp_path, mise=False)
    assert calls == []
    assert lines == ["warn mbx: mise is not on PATH; install mise to get the shared Rust build cache"]


def test_a_mise_too_old_for_the_cargo_wrapper_is_reported(tmp_path: Path) -> None:
    lines, calls = _run_mbx(tmp_path, version="2026.8.15")
    assert not any(call.startswith("use ") for call in calls)
    assert lines == ["warn mbx: mise 2026.8.15 is too old for mbx's cargo wrapper; run mise self-update"]


def test_a_cloud_session_skips_mbx(tmp_path: Path) -> None:
    lines, calls = _run_mbx(tmp_path, cloud=1)
    assert (lines, calls) == ([], [])
