"""Pi is deleted (ADR-0021): the registry retires it and setup removes what setup installed.

A retired record is data the registry keeps as history: setup removes what it names and nothing else
(CONTEXT.md, "Retired record", "Undeclared entry"). The Pi agent entry goes through
`gold_band.retired_agents`; its npm packages and the providers file setup wrote go through `retired_clis`.
"""

from __future__ import annotations

import copy
import json
import os
import re
import stat
import subprocess
import sys
from pathlib import Path
from typing import Any

import pytest

KIT_ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(KIT_ROOT / "scripts"))

import render_registry  # noqa: E402

SETUP = KIT_ROOT / "installer" / "setup-workstation.sh"


def _registry() -> dict[str, Any]:
    return render_registry.load_registry()


def _retired_pi() -> dict[str, Any]:
    return next(entry for entry in _registry()["retired_clis"] if entry["name"] == "pi")


def test_the_pi_agent_is_retired_and_no_longer_declared() -> None:
    data = _registry()
    assert "pi" in data["gold_band"]["retired_agents"]
    assert "pi" not in {agent["id"] for agent in data["gold_band"]["agents"]}
    assert "pi" not in data["gold_band_instances"]["gold-band-personal"]["agents"]
    assert "pi" not in {cli["name"] for cli in data["clis"]}


def test_pi_names_its_packages_and_the_providers_file_setup_wrote() -> None:
    pi = _retired_pi()
    assert pi["npm_packages"] == ["@earendil-works/pi-coding-agent", "pi-acp"]
    assert [files["state"] for files in pi["provider_files"]] == ["${HOME}/.config/agent-kit/pi-providers.json"]


@pytest.mark.parametrize(
    ("mutate", "message"),
    [
        (lambda e: e.update(name="bad name"), "plain `name`"),
        (lambda e: e.update(extra=1), "unknown fields"),
        (lambda e: e.update(npm_packages=["rm -rf /"]), "bad package"),
        (lambda e: e.update(provider_files=[{"models_json": "/a"}]), "exactly models_json and state"),
        (lambda e: e.update(provider_files=[{"models_json": "/a;b", "state": "/c"}]), "must be a plain path"),
    ],
)
def test_a_retired_cli_is_refused_when_it_is_not_plain_data(mutate: Any, message: str) -> None:
    data = copy.deepcopy(_registry())
    mutate(next(entry for entry in data["retired_clis"] if entry["name"] == "pi"))
    with pytest.raises(render_registry.RegistryError, match=message):
        render_registry.validate(data)


def test_setup_installs_no_pi() -> None:
    text = SETUP.read_text()
    assert "pi-coding-agent@" not in text and "pi-acp@" not in text
    assert "pi-merge-providers" not in text and "new_binaries+=(\"pi-acp\")" not in text
    assert re.search(r"^\s+retire_clis$", text, re.M)


def _function() -> str:
    text = SETUP.read_text()
    start = text.index("retire_clis() {")
    return text[start : text.index("\n}\n", start) + 3]


class Machine:
    """A throwaway home and a stub npm that knows which global packages are installed."""

    def __init__(self, tmp_path: Path, installed: tuple[str, ...]) -> None:
        self.home = tmp_path / "home"
        self.bin = tmp_path / "bin"
        self.log = tmp_path / "npm.log"
        self.home.mkdir()
        self.bin.mkdir()
        npm = self.bin / "npm"
        npm.write_text(
            "#!/usr/bin/env bash\n"
            f'echo "$*" >> "{self.log}"\n'
            'if [ "$1" = ls ]; then\n'
            f'  case " {" ".join(installed)} " in *" ${{@: -1}} "*) exit 0;; esac\n'
            "  exit 1\n"
            "fi\n"
            "exit 0\n"
        )
        npm.chmod(npm.stat().st_mode | stat.S_IXUSR)
        self.models = self.home / ".pi" / "agent" / "models.json"
        self.state = self.home / ".config" / "agent-kit" / "pi-providers.json"

    def write(self, models: dict[str, Any], recorded: list[str]) -> None:
        self.models.parent.mkdir(parents=True)
        self.models.write_text(json.dumps(models))
        self.state.parent.mkdir(parents=True)
        self.state.write_text(json.dumps({"providers": recorded}))

    def run(self, check_only: bool = False) -> str:
        script = (
            'log() { echo "log: $*"; }; ok() { echo "ok: $*"; }; warn() { echo "warn: $*"; }\n'
            f"CHECK_ONLY={1 if check_only else 0}\n{_function()}\nretire_clis\n"
        )
        env = {"HOME": str(self.home), "PATH": f"{self.bin}:{os.environ['PATH']}"}
        result = subprocess.run(["bash", "-c", script], env=env, capture_output=True, text=True, check=True)
        return result.stdout

    def npm_calls(self) -> list[str]:
        return self.log.read_text().splitlines() if self.log.exists() else []


def test_converge_uninstalls_the_declared_packages_and_only_those(tmp_path: Path) -> None:
    machine = Machine(tmp_path, installed=("@earendil-works/pi-coding-agent", "pi-acp", "left-pad"))
    out = machine.run()
    calls = machine.npm_calls()
    assert "uninstall -g @earendil-works/pi-coding-agent" in calls and "uninstall -g pi-acp" in calls
    assert not [call for call in calls if "left-pad" in call]
    assert "pi: retired, uninstalled pi-acp" in out


def test_converge_removes_the_recorded_providers_and_leaves_the_owners_own(tmp_path: Path) -> None:
    machine = Machine(tmp_path, installed=())
    machine.write(
        {"$schema": "s", "theme": "dark", "providers": {"litellm-vibe": {"baseUrl": "x"}, "mine": {"baseUrl": "y"}}},
        recorded=["litellm-vibe", "litellm-gone"],
    )
    out = machine.run()
    kept = json.loads(machine.models.read_text())
    assert kept["providers"] == {"mine": {"baseUrl": "y"}} and kept["theme"] == "dark"
    assert not machine.state.exists()
    assert "providers removed (litellm-vibe)" in out
    assert machine.npm_calls() and not [call for call in machine.npm_calls() if call.startswith("uninstall")]


def test_an_undeclared_models_file_without_a_state_record_is_left_alone(tmp_path: Path) -> None:
    machine = Machine(tmp_path, installed=())
    machine.models.parent.mkdir(parents=True)
    original = json.dumps({"providers": {"litellm-vibe": {"baseUrl": "x"}}})
    machine.models.write_text(original)
    machine.run()
    assert machine.models.read_text() == original


def test_a_check_run_changes_nothing(tmp_path: Path) -> None:
    machine = Machine(tmp_path, installed=("pi-acp",))
    machine.write({"providers": {"litellm-vibe": {}}}, recorded=["litellm-vibe"])
    before = machine.models.read_text()
    out = machine.run(check_only=True)
    assert machine.models.read_text() == before and machine.state.exists()
    assert not [call for call in machine.npm_calls() if call.startswith("uninstall")]
    assert "would uninstall retired pi package pi-acp" in out and "would remove the providers" in out


def test_a_models_file_that_is_not_json_is_left_as_it_is_and_the_state_goes(tmp_path: Path) -> None:
    machine = Machine(tmp_path, installed=())
    machine.write({}, recorded=["litellm-vibe"])
    machine.models.write_text("not json")
    out = machine.run()
    assert machine.models.read_text() == "not json" and not machine.state.exists()
    assert "providers removed (none)" in out
