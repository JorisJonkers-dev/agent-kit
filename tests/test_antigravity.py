"""Antigravity: installed and configured from the registry, on macOS and Linux.

The setup assertions run the rendered script against a stubbed PATH, so they
check the tree a run leaves behind rather than the script's text. The proxy's
own behaviour is tests/test_antigravity_proxy.py; the merge's is
tests/test_antigravity_merge.py.
"""

from __future__ import annotations

import json
import subprocess
import sys
from pathlib import Path

import pytest
import yaml

KIT_ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(KIT_ROOT / "scripts"))

import render_registry  # noqa: E402
from setup_harness import Run, setup_run, stub  # noqa: E402

SIGN_IN = "antigravity: needs sign-in: run agy and sign in with your Google account"
AGY_INSTALLER = "curl -fsSL https://antigravity.google/cli/install.sh | bash"


def _registry() -> dict:
    return yaml.safe_load((KIT_ROOT / "registry" / "estate-tooling.yaml").read_text())


def _script() -> str:
    return render_registry.render_setup_script(_registry())


def _antigravity_skills() -> list[str]:
    """The skills a run installs for Antigravity: a pending one has nothing to install yet."""
    return [
        s["name"] for s in _registry()["local_skills"]
        if "antigravity" in (s.get("agents") or []) and not s.get("pending")
    ]


# ---------------------------------------------------------------------------
# A whole setup run, with every external command stubbed
# ---------------------------------------------------------------------------


@pytest.fixture(scope="module")
def macos_run(tmp_path_factory: pytest.TempPathFactory) -> Run:
    return setup_run(tmp_path_factory.mktemp("macos"), "Darwin")


@pytest.fixture(scope="module")
def linux_run(tmp_path_factory: pytest.TempPathFactory) -> Run:
    return setup_run(tmp_path_factory.mktemp("linux"), "Linux")


@pytest.fixture(scope="module")
def macos_run_over_an_existing_config(tmp_path_factory: pytest.TempPathFactory) -> Run:
    """A machine whose mcp_config.json holds a retired server, Private Memory added by hand, and one of its own."""
    return setup_run(
        tmp_path_factory.mktemp("macos-existing"),
        "Darwin",
        seed={
            "mcpServers": {
                "memory-mcp": {"command": "npx", "args": ["-y", "memory-mcp"]},
                "memory-private": {"command": "memory-private-mcp", "args": []},
                "my-own-server": {"command": "node", "args": ["/opt/mine.js"]},
            },
            "somethingElse": {"kept": True},
        },
    )


# ---------------------------------------------------------------------------
# The casks
# ---------------------------------------------------------------------------


def test_setup_installs_both_casks_on_macos(macos_run: Run) -> None:
    assert "brew install --cask antigravity-cli" in macos_run.calls
    assert "brew install --cask antigravity" in macos_run.calls
    assert "antigravity-cli installed" in macos_run.stdout
    assert "antigravity installed" in macos_run.stdout


def test_setup_installs_agy_with_the_vendor_installer_on_linux(linux_run: Run) -> None:
    """No cask and no "macOS only" skip: the CLI comes from the official Linux installer."""
    output = linux_run.stdout + linux_run.stderr
    assert not [line for line in output.splitlines() if "antigravity" in line.lower() and "macOS only" in line]
    assert not [call for call in linux_run.calls if "--cask" in call and "antigravity" in call]
    # agy is on the stubbed PATH, so this is the update step: the vendor installer ran.
    assert "curl -fsSL https://antigravity.google/cli/install.sh" in linux_run.calls
    assert "antigravity: the desktop app is not installed on Linux; agy carries the configuration" in output


def test_setup_writes_the_antigravity_surface_on_linux(linux_run: Run) -> None:
    config = linux_run.home / ".gemini" / "config"
    assert (linux_run.home / ".local" / "bin" / "antigravity-mcp-proxy").is_file()
    assert (config / "AGENTS.md").is_file()
    merged = json.loads((config / "mcp_config.json").read_text())["mcpServers"]
    assert merged == json.loads(render_registry.render_antigravity_mcp(_registry()))["mcpServers"]
    for skill in _antigravity_skills():
        assert (config / "skills" / skill / "SKILL.md").is_file(), skill
        assert (linux_run.home / ".gemini" / "antigravity-cli" / "skills" / skill / "SKILL.md").is_file(), skill


def test_the_linux_step_uses_the_vendors_installer_and_the_mac_step_the_cask() -> None:
    script = _script()
    assert AGY_INSTALLER in script
    assert "run brew install --cask antigravity-cli" in script
    assert "antigravity-cli: macOS only" not in script


# ---------------------------------------------------------------------------
# The configuration a macOS run converges
# ---------------------------------------------------------------------------


def test_setup_writes_the_antigravity_surface_on_macos(macos_run: Run) -> None:
    config = macos_run.home / ".gemini" / "config"
    assert (macos_run.home / ".local" / "bin" / "antigravity-mcp-proxy").is_file()
    assert (config / "AGENTS.md").is_file()
    merged = json.loads((config / "mcp_config.json").read_text())["mcpServers"]
    assert merged == json.loads(render_registry.render_antigravity_mcp(_registry()))["mcpServers"]
    for skill in _antigravity_skills():
        assert (config / "skills" / skill / "SKILL.md").is_file(), skill
        assert (macos_run.home / ".gemini" / "antigravity-cli" / "skills" / skill / "SKILL.md").is_file(), skill


def test_the_pointer_and_skills_stay_out_of_the_shared_gemini_root(macos_run: Run) -> None:
    """~/.gemini/AGENTS.md and GEMINI.md belong to Gemini CLI, which reads them too."""
    gemini = macos_run.home / ".gemini"
    assert not (gemini / "AGENTS.md").exists()
    assert not (gemini / "GEMINI.md").exists()
    script = _script()
    assert "${HOME}/.gemini/AGENTS.md" not in script
    assert "${HOME}/.gemini/GEMINI.md" not in script
    assert '_agents_pointer "${ANTIGRAVITY_HOME}/AGENTS.md" shared' in script


def test_the_pointer_names_only_shared_memory(macos_run: Run) -> None:
    text = (macos_run.home / ".gemini" / "config" / "AGENTS.md").read_text()
    assert "<!-- managed by agent-kit setup-workstation.sh -->" in text
    assert "memory-api" in text
    assert "memory-private" not in text


def test_a_retired_server_is_removed_and_the_rest_of_the_file_kept(
    macos_run_over_an_existing_config: Run,
) -> None:
    """The merge only adds and replaces, so a retired server needs --remove to leave."""
    config = macos_run_over_an_existing_config.home / ".gemini" / "config" / "mcp_config.json"
    doc = json.loads(config.read_text())
    retired = render_registry.retired_servers(_registry())
    assert retired, "the registry retires nothing, so this test proves nothing"
    for name in retired:
        assert name not in doc["mcpServers"], name
    assert doc["mcpServers"]["my-own-server"] == {"command": "node", "args": ["/opt/mine.js"]}
    assert doc["somethingElse"] == {"kept": True}


def test_private_memory_added_by_hand_is_removed(macos_run_over_an_existing_config: Run) -> None:
    """The merge keeps what it does not name, but no keep file keeps Private Memory here."""
    config = macos_run_over_an_existing_config.home / ".gemini" / "config" / "mcp_config.json"
    assert "memory-private" not in json.loads(config.read_text())["mcpServers"]


# ---------------------------------------------------------------------------
# The MCP fragment
# ---------------------------------------------------------------------------


def test_the_fragment_covers_every_workstation_server_except_private_memory() -> None:
    data = _registry()
    servers = json.loads(render_registry.render_antigravity_mcp(data))["mcpServers"]
    workstation = {
        s["name"]
        for s in data["mcp_servers"]
        if "workstation" in (s.get("surfaces") or []) and s.get("enabled") is not False
        and not s.get("opt_in_env") and "clients" not in s
    }
    assert set(servers) == workstation - {"memory-private"}
    assert render_registry.ANTIGRAVITY_MCP in render_registry.artifacts(data)


def test_no_fragment_entry_carries_a_secret(monkeypatch: pytest.MonkeyPatch) -> None:
    """Antigravity expands no environment variables, so a header would be a token on disk."""
    data = _registry()
    for server in data["mcp_servers"]:
        if server.get("credential"):
            monkeypatch.setenv(server["credential"], "sentinel-token-value")
    fragment = render_registry.render_antigravity_mcp(data)
    assert "sentinel-token-value" not in fragment
    servers = json.loads(fragment)["mcpServers"]
    for name, entry in servers.items():
        assert "headers" not in entry, f"{name} would put a literal token on disk"
        assert "Authorization" not in json.dumps(entry), name
    for server in data["mcp_servers"]:
        credential = server.get("credential")
        if not credential or server["name"] not in servers:
            continue
        entry = servers[server["name"]]
        if server["transport"] == "http":
            # The stdio proxy reads the token from the secret store at start-up.
            assert entry["command"] == "/bin/sh"
            assert "$HOME/.local/bin/antigravity-mcp-proxy" in entry["args"][1]
            assert f"--secret {credential}" in entry["args"][1]
        else:
            assert credential not in (entry.get("env") or {})


def test_every_fragment_entry_carries_the_registry_timeout() -> None:
    """The credential branch renders memory-api, and must not skip its timeout on the way."""
    data = _registry()
    servers = json.loads(render_registry.render_antigravity_mcp(data))["mcpServers"]
    timed = [s for s in render_registry.antigravity_servers(data) if s.get("timeout")]
    assert timed, "no server sets a timeout, so this test proves nothing"
    for server in timed:
        assert servers[server["name"]]["timeoutSeconds"] == server["timeout"], server["name"]


def test_validation_rejects_private_memory_for_antigravity() -> None:
    data = _registry()
    private = next(s for s in data["mcp_servers"] if s["name"] == "memory-private")
    private["enabled_for"] = ["vibe-private", "antigravity"]
    with pytest.raises(render_registry.RegistryError, match="never gets Private Memory"):
        render_registry.validate(data)


def test_validation_rejects_an_unknown_skill_agent() -> None:
    """A typo in `agents:` is a registry error, not a KeyError from the homes table."""
    data = _registry()
    skill = next(s for s in data["local_skills"] if "antigravity" in (s.get("agents") or []))
    skill["agents"] = ["claude", "antigravty"]
    with pytest.raises(render_registry.RegistryError, match="unknown agents"):
        render_registry.validate(data)


# ---------------------------------------------------------------------------
# Surfaces Antigravity is not on
# ---------------------------------------------------------------------------


def test_the_runner_hermes_and_container_outputs_have_no_antigravity() -> None:
    data = _registry()
    for rendered in (
        render_registry.render_hermes_local_mcp(data),
        render_registry.render_container_setup_script(data),
    ):
        assert "antigravity" not in rendered.lower()
    for path in (KIT_ROOT / "runner/manifests").rglob("*"):
        if path.is_file():
            assert "antigravity" not in path.read_text(errors="ignore").lower(), path


# ---------------------------------------------------------------------------
# The doctor
# ---------------------------------------------------------------------------


# What agy 1.4.12 prints for `agy models`: a progress line on stderr, then one
# model per line on stdout; signed out, an error line and exit 1.
FETCHING = "Fetching available models..."
SIGNED_IN = (
    f'echo "{FETCHING}" >&2\n'
    "printf 'gemini-3.8-flash-high\\tGemini 3.8 Flash (High)\\n'\n"
    "exit 0"
)
SIGNED_OUT = (
    f'echo "{FETCHING}" >&2\n'
    'echo "Error: Please sign in to view available models. Launch the CLI without arguments to sign in." >&2\n'
    "exit 1"
)


def _signin(tmp_path: Path, agy: str | None, *, cask: bool = False) -> subprocess.CompletedProcess[str]:
    """Runs the rendered doctor alone; `agy` is the body of a stub `agy`, None for no CLI."""
    script = _script()
    start = script.index("report_antigravity_signin() {")
    fn = script[start : script.index("\n}\n", start) + 3]
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    calls = tmp_path / "calls"
    if agy is not None:
        stub(bin_dir, "agy", f'echo "agy $* stdin=$(cat)" >> "{calls}"\n{agy}')
    stub(bin_dir, "security", f'echo "security $*" >> "{calls}"\nexit 1')
    if cask:
        stub(bin_dir, "brew", 'case "$1 $2 $3" in\n  "list --cask antigravity") exit 0 ;;\nesac\nexit 1')
    body = "set -uo pipefail\n" + 'warn() { echo "warn $*"; }\n' + fn + "\nreport_antigravity_signin\n"
    return subprocess.run(
        ["/bin/bash", "-c", body],
        capture_output=True,
        text=True,
        check=False,
        timeout=60,
        env={"HOME": str(tmp_path), "PATH": f"{bin_dir}:/usr/bin:/bin"},
    )


def _calls(tmp_path: Path) -> list[str]:
    calls = tmp_path / "calls"
    return calls.read_text().splitlines() if calls.exists() else []


def test_the_doctor_is_quiet_when_agy_lists_its_models(tmp_path: Path) -> None:
    result = _signin(tmp_path, SIGNED_IN)
    assert result.returncode == 0, result.stderr
    assert result.stdout == ""


def test_the_doctor_asks_agy_models_with_stdin_closed_and_never_the_keychain(tmp_path: Path) -> None:
    _signin(tmp_path, SIGNED_IN)
    assert _calls(tmp_path) == ["agy models stdin="]


def test_the_doctor_names_a_missing_sign_in(tmp_path: Path) -> None:
    result = _signin(tmp_path, SIGNED_OUT)
    assert result.returncode == 0, result.stderr
    assert result.stdout == f"warn {SIGN_IN}\n"


def test_the_doctor_reads_a_sign_in_request_in_any_case(tmp_path: Path) -> None:
    result = _signin(tmp_path, 'echo "ERROR: SIGN IN FIRST"\nexit 1')
    assert result.stdout == f"warn {SIGN_IN}\n"


def test_the_doctor_names_agys_own_line_for_any_other_failure(tmp_path: Path) -> None:
    agy = f'echo "{FETCHING}" >&2\necho "" >&2\necho "Error: connect ECONNREFUSED" >&2\necho "more" >&2\nexit 2'
    result = _signin(tmp_path, agy)
    assert result.returncode == 0, result.stderr
    assert result.stdout == "warn antigravity: agy models failed: Error: connect ECONNREFUSED\n"


def test_the_doctor_names_the_exit_code_of_a_silent_failure(tmp_path: Path) -> None:
    result = _signin(tmp_path, f'echo "{FETCHING}" >&2\nexit 3')
    assert result.stdout == "warn antigravity: agy models failed: exit 3\n"


def test_the_doctor_says_so_when_agy_models_does_not_answer(tmp_path: Path) -> None:
    """The alarm that bounds the call ends it with SIGALRM; the stub sends that signal to itself."""
    result = _signin(tmp_path, f'echo "{FETCHING}" >&2\nkill -ALRM $$')
    assert result.stdout == "warn antigravity: agy models failed: no answer within 20s\n"


def test_the_doctor_says_nothing_for_the_desktop_app_alone(tmp_path: Path) -> None:
    """Only the CLI can be asked; the app's cask on its own is not checked."""
    result = _signin(tmp_path, None, cask=True)
    assert result.returncode == 0, result.stderr
    assert result.stdout == ""
    assert _calls(tmp_path) == []


def test_the_doctor_says_nothing_without_antigravity(tmp_path: Path) -> None:
    result = _signin(tmp_path, None)
    assert result.returncode == 0, result.stderr
    assert result.stdout == ""


def test_the_doctor_runs_under_check_too() -> None:
    """A --check run reports the missing sign-in; the call is not inside a CHECK_ONLY guard."""
    assert "\nreport_antigravity_signin\n" in _script()
