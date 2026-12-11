"""The bundle still ships the Gold Band workflow templates, though setup no longer installs them.

Gold Band is retired, so setup does not run the convergence (`agent-kit-merge converge
gold-band-workflows`, scripts/crates/agent-kit-merge/src/gold_band_workflows.rs, #810); the
templates and that code stay, and its behaviour is tested there.
"""

from __future__ import annotations

from pathlib import Path

KIT_ROOT = Path(__file__).resolve().parent.parent


def test_the_bundle_still_ships_the_workflows() -> None:
    publish = (KIT_ROOT / "scripts" / "publish-installer-artifacts.sh").read_text()
    assert "installer/gold-band/workflows" in publish.split("KIT_PATHS=(")[1].split(")")[0].split()
