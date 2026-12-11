"""Setup removes Gold Band: it is retired, and the Omnigent fleet replaced it.

A whole run of the checked-in setup script against a temp HOME with every
external command stubbed, so nothing real is touched. Setup builds, installs
and converges nothing of Gold Band; it removes what an earlier setup installed
and moves the app's data aside.
"""

from __future__ import annotations

import sys
from datetime import date
from pathlib import Path

KIT_ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(Path(__file__).resolve().parent))

from setup_harness import setup_run  # noqa: E402

NOT_RUNNING = {"pgrep": "exit 1"}

LINUX_FILES = (
    ".local/bin/gold-band",
    ".local/bin/gold-band-desktop",
    ".local/bin/gold-band-launch",
    ".local/share/gold-band/runtime.nix",
    ".local/share/applications/gold-band.desktop",
    ".local/share/icons/hicolor/128x128/apps/gold-band.png",
    ".local/share/icons/hicolor/scalable/apps/gold-band.svg",
    ".local/state/agent-kit/gold-band/build.json",
    ".cache/agent-kit/gold-band/target/release/gold-band",
)
LINUX_GONE = (
    ".local/bin/gold-band",
    ".local/bin/gold-band-desktop",
    ".local/bin/gold-band-launch",
    ".local/share/gold-band",
    ".local/share/applications/gold-band.desktop",
    ".local/share/icons/hicolor/128x128/apps/gold-band.png",
    ".local/share/icons/hicolor/scalable/apps/gold-band.svg",
    ".local/state/agent-kit/gold-band",
    ".cache/agent-kit/gold-band",
)


def _installed(home: Path) -> None:
    for name in LINUX_FILES:
        path = home / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("x\n")
    settings = home / ".gold-band" / "settings.json"
    settings.parent.mkdir(parents=True)
    settings.write_text('{"agents": {}}\n')


def _aside(home: Path) -> Path:
    return home / f".gold-band.removed-{date.today():%Y%m%d}"


def test_nothing_of_gold_band_is_built_installed_or_converged() -> None:
    setup = (KIT_ROOT / "installer" / "setup-workstation.sh").read_text()
    assert "\ngold_band_remove\n" in setup
    assert "build-linux.sh" not in setup
    for step in (
        "gold_band_setup",
        "gold_band_converge",
        "gold_band_work_converge",
        "gold_band_read_limit",
        "gold_band_roles",
        "gold_band_workflows",
    ):
        assert f"\n{step}\n" not in setup and f"{step}() {{" not in setup
    assert 'converge.py" gold-band' not in setup
    assert "converge gold-band-" not in setup


def test_a_machine_without_gold_band_is_left_alone(tmp_path: Path) -> None:
    run = setup_run(tmp_path, "Linux", stubs=NOT_RUNNING)
    assert "gold band: not installed" in run.stdout
    assert not (run.home / ".gold-band").exists()
    assert not list(run.home.glob(".gold-band.removed-*"))


def test_an_installed_gold_band_is_removed_and_its_data_moved_aside(tmp_path: Path) -> None:
    run = setup_run(tmp_path, "Linux", prepare_home=_installed, stubs=NOT_RUNNING)
    for name in LINUX_GONE:
        assert not (run.home / name).exists(), name
    assert not (run.home / ".gold-band").exists()
    assert (_aside(run.home) / "settings.json").read_text() == '{"agents": {}}\n'
    assert "gold band: removed" in run.stdout
    assert not [
        call
        for call in run.calls
        if "build-linux.sh" in call or "converge.py gold-band" in call or "converge gold-band-" in call
    ]


def test_check_mode_removes_nothing_and_warns(tmp_path: Path) -> None:
    run = setup_run(tmp_path, "Linux", prepare_home=_installed, stubs=NOT_RUNNING, args=("--check",))
    for name in LINUX_FILES:
        assert (run.home / name).exists(), name
    assert (run.home / ".gold-band" / "settings.json").exists()
    assert f"gold band: would remove {run.home}/.local/bin/gold-band-desktop" in run.stdout
    assert f"gold band: would move its data {run.home}/.gold-band to {_aside(run.home)}" in run.stdout
    assert "gold band: still installed; setup-workstation.sh removes it" in run.stderr


def test_a_running_gold_band_fails_the_run_and_is_left_in_place(tmp_path: Path) -> None:
    run = setup_run(tmp_path, "Linux", prepare_home=_installed, stubs={"pgrep": "exit 0"})
    assert "gold band: it is running; quit it and re-run setup, which then removes it" in run.stderr
    assert run.returncode != 0
    for name in LINUX_FILES:
        assert (run.home / name).exists(), name
    assert (run.home / ".gold-band").exists()


def test_the_mac_app_bundle_is_removed(tmp_path: Path) -> None:
    def prepare(home: Path) -> None:
        (home / "Applications" / "Gold Band.app" / "Contents" / "MacOS").mkdir(parents=True)
        (home / ".gold-band").mkdir()

    run = setup_run(tmp_path, "Darwin", prepare_home=prepare, stubs=NOT_RUNNING)
    assert not (run.home / "Applications" / "Gold Band.app").exists()
    assert _aside(run.home).is_dir()


def test_a_moved_data_directory_is_the_one_moved_aside(tmp_path: Path) -> None:
    data = tmp_path / "instance"
    (data / ".gold-band").mkdir(parents=True)
    setup_run(tmp_path, "Linux", stubs=NOT_RUNNING, extra_env={"GOLD_BAND_HOME": str(data)})
    assert not (data / ".gold-band").exists()
    assert _aside(data).is_dir()


def test_an_earlier_aside_of_the_same_day_is_kept(tmp_path: Path) -> None:
    def prepare(home: Path) -> None:
        _installed(home)
        earlier = _aside(home)
        earlier.mkdir()
        (earlier / "kept").write_text("earlier\n")

    run = setup_run(tmp_path, "Linux", prepare_home=prepare, stubs=NOT_RUNNING)
    assert (_aside(run.home) / "kept").read_text() == "earlier\n"
    (second,) = [p for p in run.home.glob(".gold-band.removed-*-*")]
    assert (second / "settings.json").exists()


def test_a_cloud_session_touches_nothing(tmp_path: Path) -> None:
    run = setup_run(tmp_path, "Linux", prepare_home=_installed, stubs=NOT_RUNNING, args=("--cloud",))
    assert (run.home / ".local" / "bin" / "gold-band").exists()
    assert (run.home / ".gold-band").exists()
