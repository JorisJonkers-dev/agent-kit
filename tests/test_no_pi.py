"""Pi is deleted (ADR-0021): nothing tracked may name a Pi client, provider or launcher again.

The guard looks for the three spellings the code and data used: a `pi-` name (`pi-vibe`, `pi-acp`, `pi-free`),
`provider: pi` in a workflow, and `RunClient::Pi`. The match is word-bound, so `api-key` and `multi-pi-x` do not
count. A file may name them only where the name is history or the retirement itself.
"""

from __future__ import annotations

import re
import subprocess
from pathlib import Path

KIT_ROOT = Path(__file__).resolve().parent.parent

PI = re.compile(r"(?i)(?<![a-z0-9])pi-[a-z]|provider: pi\b|RunClient::Pi\b")

# Paths (or directory prefixes ending in /) that may still say it, and why.
ALLOWED = {
    # Release notes are generated from commit history.
    "CHANGELOG.md": "release-please history",
    # Decisions are append-only; ADR text records what was decided when Pi existed.
    "docs/adr/": "historical decision records",
    # The Gold Band spec and its ticket graph record what was specified and built then.
    "docs/specs/": "historical spec and tickets",
    # A development log of what shipped, each Pi entry marked superseded.
    "docs/critique-pipeline/integration.md": "historical log, entries marked superseded",
    # The retired record: the packages and the providers file setup removes (CONTEXT.md, "Retired record").
    "registry/estate-tooling.yaml": "declares Pi retired",
    "installer/setup-workstation.sh": "generated from the retired record",
    "docs/REGISTRY.md": "documents the retired record, with Pi as its example",
    # The commit hook refuses an author named for a coding agent, Pi among them.
    "installer/git-hooks/allowed-identities": "refuses agent names in commit authorship",
    # The tests that assert the retirement and this guard.
    "tests/test_retired_clis.py": "asserts the retirement",
    "tests/test_no_pi.py": "this guard",
}


def _tracked() -> list[str]:
    out = subprocess.run(["git", "ls-files", "-z"], cwd=KIT_ROOT, capture_output=True, check=True).stdout
    return [name for name in out.decode().split("\0") if name and not name.endswith(".profraw")]


def _allowed(path: str) -> bool:
    return any(path == entry or (entry.endswith("/") and path.startswith(entry)) for entry in ALLOWED)


def _hits(path: str) -> list[str]:
    try:
        text = (KIT_ROOT / path).read_text(errors="ignore")
    except (OSError, IsADirectoryError):
        return []
    return [f"{path}:{number}: {line.strip()[:120]}" for number, line in enumerate(text.splitlines(), 1) if PI.search(line)]


def test_nothing_tracked_names_a_pi_client_provider_or_launcher() -> None:
    found = [hit for path in _tracked() if not _allowed(path) for hit in _hits(path)]
    assert not found, "Pi is deleted (ADR-0021); remove these:\n" + "\n".join(found[:40])


def test_the_pattern_catches_the_spellings_and_spares_look_alikes() -> None:
    for text in ("pi-vibe", "client pi-free", "provider: pi", "RunClient::Pi", "PI-ACP"):
        assert PI.search(text), text
    for text in ("api-key", "rapi-d", "spi-x", "pipe", "a pi value", "Pi was deleted", "provider: pickle"):
        assert not PI.search(text), text


def test_every_allowance_still_names_a_tracked_path() -> None:
    tracked = _tracked()
    for entry in ALLOWED:
        assert any(path == entry or (entry.endswith("/") and path.startswith(entry)) for path in tracked), entry
