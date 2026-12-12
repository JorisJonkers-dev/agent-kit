"""zword and mbx: the registry entries, the Claude-and-Codex-only MCP registration, and the two installers.

The installers run against temp directories with stub programs: no real build, no
network, and nothing outside the temp directory changes.
"""

from __future__ import annotations

import os
import re
import shutil
import stat
import subprocess
import sys
from pathlib import Path

import pytest
import yaml

KIT_ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(KIT_ROOT / "scripts"))

import render_registry  # noqa: E402

REGISTRY = KIT_ROOT / "registry" / "estate-tooling.yaml"
ZWORD = KIT_ROOT / "scripts" / "install-zword.sh"
MBX = KIT_ROOT / "scripts" / "install-mbx.sh"
PIN_COMMIT = "f1623bdaf8a377e0be57e0c1f29943b287d13d5f"
TOOLS = (
    "bash", "sh", "env", "dirname", "basename", "mkdir", "mktemp", "cp", "chmod", "mv", "rm", "cat",
    "printf", "grep", "stat", "cmp", "git", "uname", "head",
)


def _registry() -> dict:
    return yaml.safe_load(REGISTRY.read_text())


def _server(data: dict, name: str) -> dict:
    return next(s for s in data["mcp_servers"] if s["name"] == name)


def _program(path: Path, body: str) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(f"#!/usr/bin/env bash\n{body}\n")
    path.chmod(0o755)
    return path


def _tools(tmp_path: Path) -> Path:
    tools = tmp_path / "tools"
    tools.mkdir()
    for name in TOOLS:
        found = shutil.which(name)
        if found:
            (tools / name).symlink_to(found)
    return tools


# ---- registry and rendering ----


def test_zword_is_pinned_by_tag_and_commit_and_built_locked() -> None:
    script = ZWORD.read_text()
    assert "ZWORD_TAG=v0.2.1" in script
    assert f"ZWORD_COMMIT={PIN_COMMIT}" in script
    assert "cargo build --quiet --release --locked --bin zword --bin zword-mcp" in script
    assert "CARGO_TARGET_DIR" not in script.split("set -eu", 1)[1], "a target-dir override turns mbx off"
    assert "latest" not in script.split("set -eu", 1)[1]


def test_zword_and_mbx_are_workstation_clis_kept_off_the_cloud() -> None:
    clis = {c["name"]: c for c in _registry()["clis"]}
    assert clis["zword"]["install"] == 'bash "${KIT_ROOT}/scripts/install-zword.sh"'
    assert clis["zword"]["provides_binaries"] == ["zword", "zword-mcp"]
    assert clis["mbx"]["install"] == 'bash "${KIT_ROOT}/scripts/install-mbx.sh"'
    for name in ("zword", "mbx"):
        assert clis[name]["surfaces"] == ["workstation"] and clis[name]["cloud"] is False


def test_the_zword_server_is_registered_for_claude_and_codex_with_its_private_folders() -> None:
    data = _registry()
    server = _server(data, "zword")
    assert server["clients"] == ["claude", "codex"]
    script = render_registry.render_setup_script(data)
    command = '"$(command -v zword-mcp || printf %s zword-mcp)"'
    args = "--store ~/.cache/zword-store --import-root ~/.local/share/zword-samples --jobs 4 --tools compact"
    assert f"claude mcp add --scope user zword -- {command} {args}" in script
    assert f"codex mcp add zword -- {command} {args}" in script
    for flag in ("--enable-debugger", "--patch-output-dir", "--debug-profile"):
        assert flag not in " ".join(server["args"])
    for agent in ("claude", "codex"):
        declared = next(line for line in script.splitlines() if f"--declared {agent}=" in line)
        assert ",zword," in declared
    for agent in ("opencode", "vibe", "antigravity"):
        declared = next((line for line in script.splitlines() if f"--declared {agent}=" in line), "")
        assert "zword" not in declared


def test_the_unquoted_args_expand_to_absolute_paths(tmp_path: Path) -> None:
    out = subprocess.run(
        ["bash", "-c", "printf '%s\\n' --store ~/.cache/zword-store --import-root ~/.local/share/zword-samples"],
        env={"HOME": str(tmp_path), "PATH": os.environ["PATH"]},
        capture_output=True, text=True, check=True,
    ).stdout.split()
    store, samples = f"{tmp_path}/.cache/zword-store", f"{tmp_path}/.local/share/zword-samples"
    assert out == ["--store", store, "--import-root", samples]


def test_no_generated_client_file_names_zword() -> None:
    data = _registry()
    for render in (
        render_registry.render_vibe_mcp,
        render_registry.render_opencode_mcp,
        render_registry.render_antigravity_mcp,
        render_registry.render_hermes_local_mcp,
    ):
        assert "zword" not in render(data), render.__name__


@pytest.mark.parametrize(
    "change",
    [
        {"clients": ["claude"]},
        {"clients": ["claude", "codex", "vibe"]},
        {"opt_in_env": "AGENT_KIT_ZWORD"},
        {"surfaces": ["workstation", "runner"]},
        {"instances": ["gold-band-personal"]},
    ],
)
def test_clients_takes_only_claude_and_codex_on_the_workstation(change: dict[str, object]) -> None:
    data = _registry()
    _server(data, "zword").update(change)
    with pytest.raises(render_registry.RegistryError, match="zword"):
        render_registry.validate(data)


def test_the_skills_are_registered() -> None:
    skills = {s["name"]: s for s in _registry()["local_skills"]}
    assert skills["zword"]["agents"] == ["claude", "codex"]
    assert (KIT_ROOT / skills["zword"]["path"] / "SKILL.md").is_file()
    assert (KIT_ROOT / skills["mbx"]["path"] / "SKILL.md").is_file()


def test_the_zword_skill_keeps_proprietary_output_local() -> None:
    text = (KIT_ROOT / "skills" / "workstation" / "zword" / "SKILL.md").read_text()
    for phrase in ("~/.local/share/zword-samples", "entitled to analyse", "the instructions win", "pull request"):
        assert phrase in text
    assert "zword decompile --store" in text, "the CLI must name the shared store"


# ---- install-zword.sh ----


class Zword:
    def __init__(self, tmp_path: Path) -> None:
        self.tmp = tmp_path
        self.bin = tmp_path / "bin"
        self.src = tmp_path / "src"
        self.store = tmp_path / "store"
        self.samples = tmp_path / "samples"
        self.tools = _tools(tmp_path)
        self.cargo_bin = tmp_path / "cargo-bin"
        _program(self.cargo_bin / "cargo", f"echo cargo >> {tmp_path}/cargo-ran; exit 0")

    def run(self, *args: str) -> subprocess.CompletedProcess[str]:
        env = {
            "HOME": str(self.tmp / "home"),
            "PATH": f"{self.cargo_bin}:{self.tools}",
            "ZWORD_BIN_DIR": str(self.bin),
            "ZWORD_SRC_DIR": str(self.src),
            "ZWORD_STORE": str(self.store),
            "ZWORD_IMPORT_ROOT": str(self.samples),
            "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_CONFIG_GLOBAL": "/dev/null",
        }
        return subprocess.run(["bash", str(ZWORD), *args], env=env, capture_output=True, text=True, check=False)

    def installed(self, commit: str = PIN_COMMIT[:12]) -> None:
        for name in ("zword", "zword-mcp"):
            _program(self.bin / name, f'echo "{name} 0.2.1 (commit {commit}, aarch64-apple-darwin)"')


def _mode(path: Path) -> int:
    return stat.S_IMODE(path.stat().st_mode)


def test_current_binaries_build_nothing_and_get_private_folders(tmp_path: Path) -> None:
    z = Zword(tmp_path)
    z.installed()
    result = z.run()
    assert result.returncode == 0, result.stdout + result.stderr
    assert "already current" in result.stdout
    assert _mode(z.store) == 0o700 and _mode(z.samples) == 0o700
    assert not (tmp_path / "cargo-ran").exists()


def test_an_existing_open_folder_is_reported_and_left_alone(tmp_path: Path) -> None:
    z = Zword(tmp_path)
    z.installed()
    z.samples.mkdir(mode=0o755)
    z.samples.chmod(0o755)
    result = z.run()
    assert result.returncode == 0
    assert "has mode 755" in result.stdout
    assert _mode(z.samples) == 0o755


def test_check_creates_nothing(tmp_path: Path) -> None:
    z = Zword(tmp_path)
    result = z.run("--check")
    assert result.returncode == 0, result.stdout + result.stderr
    assert "would create" in result.stdout and "would build v0.2.1" in result.stdout
    assert not z.store.exists() and not z.samples.exists() and not z.bin.exists()


def test_another_commit_is_rebuilt(tmp_path: Path) -> None:
    z = Zword(tmp_path)
    z.installed(commit="000000000000")
    result = z.run("--check")
    assert "would build" in result.stdout


def test_a_moved_tag_installs_nothing(tmp_path: Path) -> None:
    z = Zword(tmp_path)
    upstream = tmp_path / "upstream"
    git = ["git", "-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "commit.gpgsign=false"]
    subprocess.run([*git, "init", "-q", str(upstream)], check=True)
    (upstream / "README").write_text("not zword\n")
    subprocess.run([*git, "-C", str(upstream), "add", "README"], check=True)
    subprocess.run([*git, "-C", str(upstream), "commit", "-q", "--no-verify", "-m", "x"], check=True)
    subprocess.run([*git, "-C", str(upstream), "tag", "v0.2.1"], check=True)
    subprocess.run(["git", "clone", "-q", str(upstream), str(z.src)], check=True)
    result = z.run()
    assert result.returncode == 1
    assert "not the pinned" in result.stdout
    assert not (tmp_path / "cargo-ran").exists()
    assert not z.bin.exists()


def test_bad_usage(tmp_path: Path) -> None:
    assert Zword(tmp_path).run("--force").returncode == 2


# ---- install-mbx.sh ----


class Mbx:
    def __init__(self, tmp_path: Path) -> None:
        self.tmp = tmp_path
        self.home = tmp_path / "home"
        self.home.mkdir()
        self.env_file = tmp_path / "mbx-agents.env"
        self.tools = _tools(tmp_path)
        self.stubs = tmp_path / "stubs"
        self.install = tmp_path / "mise-installs" / "mr-boxington" / "2.0.1" / ".mise-bins"
        self.log = tmp_path / "log"
        _program(
            self.install / "mbx",
            f'echo "mbx $*" >> {self.log}\n'
            'case "$1" in --version) echo "mbx 2.0.1" ;; setup) [ "${2:-}" = --status ] && exit 0 ;; esac\n'
            "exit 0",
        )

    def mise(self) -> None:
        _program(
            self.stubs / "mise",
            f'echo "mise $*" >> {self.log}\n'
            'case "$1" in\n'
            "  where) exit 0 ;;\n"
            f'  which) echo "{self.install}/mbx" ;;\n'
            "esac\n"
            "exit 0",
        )

    def run(self, *args: str, **env: str) -> subprocess.CompletedProcess[str]:
        base = {"HOME": str(self.home), "PATH": f"{self.stubs}:{self.tools}", "MBX_AGENTS_ENV": str(self.env_file)}
        return subprocess.run(
            ["bash", str(MBX), *args], env={**base, **env}, capture_output=True, text=True, check=False,
        )

    def calls(self) -> str:
        return self.log.read_text() if self.log.exists() else ""


def test_mbx_without_mise_is_skipped(tmp_path: Path) -> None:
    m = Mbx(tmp_path)
    result = m.run()
    assert result.returncode == 0
    assert "skipped, mise is not on PATH" in result.stdout
    assert not m.env_file.exists()


def test_mbx_writes_the_agents_env_file_once(tmp_path: Path) -> None:
    m = Mbx(tmp_path)
    m.mise()
    result = m.run()
    assert result.returncode == 0, result.stdout + result.stderr
    text = m.env_file.read_text()
    assert text.startswith("# Written by agent-kit (scripts/install-mbx.sh)")
    assert f"{m.install}:$PATH" in text
    assert f'export MBX_CACHE_DIR="{m.home}/.cache/mbx"' in text
    assert "CARGO_TARGET_DIR" not in text
    assert "mbx settings" not in m.calls(), "no profile was asked for"
    assert "current" in m.run().stdout


def test_mbx_leaves_the_owners_env_file_alone(tmp_path: Path) -> None:
    m = Mbx(tmp_path)
    m.mise()
    m.env_file.write_text("export PATH=mine\n")
    result = m.run()
    assert result.returncode == 0
    assert "is not agent-kit's" in result.stdout
    assert m.env_file.read_text() == "export PATH=mine\n"


def test_the_many_worktrees_profile_sets_each_setting(tmp_path: Path) -> None:
    m = Mbx(tmp_path)
    m.mise()
    result = m.run(AGENT_KIT_MBX_PROFILE="many-worktrees", AGENT_KIT_MBX_KEEP="~/Projects/o/r")
    assert result.returncode == 0, result.stdout + result.stderr
    calls = m.calls()
    for pair in (
        "share_workspace_root true",
        "scheduler.tests true",
        "scheduler.reserve_cpus 2",
        "cc_store_path_specific false",
        "gc.max_total_size 80GiB",
        "target.evict_first worktrees",
        "target.keep ~/Projects/o/r",
    ):
        assert f"mbx settings set {pair}" in calls


def test_an_unknown_profile_fails(tmp_path: Path) -> None:
    m = Mbx(tmp_path)
    m.mise()
    result = m.run(AGENT_KIT_MBX_PROFILE="fast")
    assert result.returncode == 1
    assert "is not a profile" in result.stdout


def test_mbx_check_changes_nothing(tmp_path: Path) -> None:
    m = Mbx(tmp_path)
    m.mise()
    result = m.run("--check", AGENT_KIT_MBX_PROFILE="many-worktrees")
    assert result.returncode == 0
    assert "would write" in result.stdout
    assert not m.env_file.exists()
    assert not re.search(r"^mbx settings set", m.calls(), re.M)
