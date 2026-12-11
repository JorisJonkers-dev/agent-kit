"""The setup guide's Gold Band section and the lost-guarantee list (B1-22).

The guide says setup removes the retired Gold Band, and the lost-guarantee list
may only cite sources and tests that exist.
"""

from __future__ import annotations

import re
from pathlib import Path

KIT_ROOT = Path(__file__).resolve().parent.parent
GUIDE = (KIT_ROOT / "docs" / "SETUP.md").read_text()
BAND = (KIT_ROOT / "docs" / "GOLD-BAND.md").read_text()
INSTALLER = (KIT_ROOT / "installer" / "setup-workstation.sh").read_text()


def _section(text: str, heading: str) -> str:
    start = text.index(heading)
    level = heading.split(" ")[0]
    rest = text[start + len(heading):]
    ends = [m.start() for m in re.finditer(rf"^#{{1,{len(level)}}} ", rest, re.MULTILINE)]
    return rest[: ends[0]] if ends else rest


def test_the_guide_says_setup_removes_gold_band() -> None:
    block = _section(GUIDE, "## Gold Band (retired)")
    assert "removes what an earlier setup" in block and ".gold-band.removed-<date>" in block
    assert "\ngold_band_remove\n" in INSTALLER


def test_the_lost_guarantee_list_cites_sources_that_exist() -> None:
    block = _section(BAND, "## What a bare Gold Band node does not guarantee")
    rows = [line for line in block.splitlines() if line.startswith("| **")]
    assert len(rows) >= 10
    sources = {Path(p).name for p in re.findall(r"`([\w./-]+\.(?:rs|md))`", block)}
    assert sources
    present = {path.name for path in (KIT_ROOT / "docs").rglob("*.md")}
    present |= {path.name for path in (KIT_ROOT / "scripts" / "crates").rglob("*.rs")}
    assert sources <= present, sorted(sources - present)
