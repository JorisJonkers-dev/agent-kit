"""Setup installs mbx through mise and routes plain `cargo` through it.

Every test runs the checked-in setup script end to end against a scratch HOME
(tests/setup_harness.py) with a stub `mise` that records its calls, the
environment's MISE_SHELL, and answers `--version`, `where` and `exec`.
"""

from __future__ import annotations

from pathlib import Path

import pytest
from setup_harness import Run, setup_run

VERSION = "2.0.1"
# bash lives here on NixOS, where /usr/bin holds only env.
SYSTEM_BIN = "/run/current-system/sw/bin" if Path("/run/current-system/sw/bin/bash").exists() else "/usr/bin"


def _mise_stub(root: Path, version: str = "2026.12.3") -> str:
    calls = root / "calls.log"
    installed = root / "mbx-installed"
    return (
        f'echo "mise $* MISE_SHELL=${{MISE_SHELL-unset}}" >> "{calls}"\n'
        'case "$1" in\n'
        f'  --version) echo "{version} linux-x64 (2026-12-04)" ;;\n'
        f'  where) [ -f "{installed}" ] ;;\n'
        f'  use) : > "{installed}" ;;\n'
        "  exec) exit 0 ;;\n"
        "esac\n"
    )


def _run(root: Path, *, version: str = "2026.12.3", args: tuple[str, ...] = (), with_mise: bool = True) -> Run:
    stubs = {"mise": _mise_stub(root, version)} if with_mise else {}
    env = {"MISE_SHELL": "zsh", "PATH": f"{root}/bin:/usr/bin:/bin:{SYSTEM_BIN}"}
    return setup_run(root, "Linux", stubs=stubs, extra_env=env, args=args)


def _mise_calls(run: Run) -> list[str]:
    return [line for line in run.calls if line.startswith("mise ")]


def test_a_run_installs_mbx_and_adds_the_cargo_wrapper(tmp_path: Path) -> None:
    run = _run(tmp_path)
    calls = _mise_calls(run)
    assert any(f"mise use -g mr-boxington@{VERSION}" in line for line in calls)
    for wanted in (
        "-- mbx setup --global",
        "-- mbx settings set gc.max_total_size 60GiB",
        "-- mbx settings set scheduler.tests true",
        "-- mbx settings set share_workspace_root true",
    ):
        assert any(f"exec mr-boxington@{VERSION} {wanted}" in line for line in calls), wanted
    assert f"mbx: cargo builds through mbx {VERSION}" in run.stdout + run.stderr


def test_every_mise_call_runs_outside_an_activated_shell(tmp_path: Path) -> None:
    calls = _mise_calls(_run(tmp_path))
    assert calls
    assert all(line.endswith("MISE_SHELL=unset") for line in calls)


def test_check_installs_nothing(tmp_path: Path) -> None:
    run = _run(tmp_path, args=("--check",))
    calls = _mise_calls(run)
    assert not any(" use " in line or " exec " in line for line in calls)
    assert f"would run: mise use -g mr-boxington@{VERSION} && mbx setup --global" in run.stdout + run.stderr


@pytest.mark.skipif(Path(SYSTEM_BIN, "mise").exists(), reason="this machine's system PATH has a real mise")
def test_without_mise_setup_warns_and_goes_on(tmp_path: Path) -> None:
    run = _run(tmp_path, with_mise=False)
    assert "mbx: mise is not on PATH" in run.stderr
    assert not _mise_calls(run)


def test_an_old_mise_is_reported_and_left_alone(tmp_path: Path) -> None:
    run = _run(tmp_path, version="2026.1.1")
    assert "mise 2026.1.1 is too old for mbx's cargo wrapper" in run.stderr
    assert not any(" use " in line for line in _mise_calls(run))
