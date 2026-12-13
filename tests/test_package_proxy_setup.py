"""Setup removes what earlier versions wrote for the packages proxy, which is gone.

Every test runs the checked-in setup script end to end against a scratch HOME
(tests/setup_harness.py) holding the files an earlier setup left behind, then
checks that the proxy's pieces are gone, everything else in those files is
kept, uv and Cargo keep a 7-day release age, and a second run changes nothing.
"""

from __future__ import annotations

import tomllib
from pathlib import Path

from setup_harness import Run, setup_run

HOST = "packages.jorisjonkers.dev"
BEGIN = "# agent-kit packages-proxy begin"
END = "# agent-kit packages-proxy end"
SYSTEM_BIN = "/run/current-system/sw/bin" if Path("/run/current-system/sw/bin/bash").exists() else "/usr/bin"


def _block(body: str) -> str:
    return f"{BEGIN}\n{body}{END}\n"


def _go_stub(root: Path) -> str:
    # GOPROXY still points at the proxy until `go env -u` runs; records argv.
    calls = root / "calls.log"
    state = root / "go-unset"
    return (
        f'echo "go $*" >> "{calls}"\n'
        'case "$*" in\n'
        f'  "env GOPROXY") [ -f "{state}" ] || echo "https://{HOST}/go" ;;\n'
        f'  "env -u GOPROXY GOPRIVATE") : > "{state}" ;;\n'
        "esac\n"
    )


def _seed(home: Path) -> None:
    (home / ".netrc").write_text(
        "machine github.com login me password keep\n"
        f"machine {HOST}\n  login packages\n  password old\n"
        "machine other login x password y\n"
    )
    (home / ".npmrc").write_text(
        "@jorisjonkers-dev:registry=https://npm.pkg.github.com\n\n" + _block("registry=https://p/\n//p/:_authToken=old\n")
    )
    uv = home / ".config" / "uv" / "uv.toml"
    uv.parent.mkdir(parents=True, exist_ok=True)
    index = f'[[index]]\nurl = "https://{HOST}/pypi/simple/"\ndefault = true\nexclude-newer = "7 days"\n'
    uv.write_text("native-tls = true\n\n" + _block(index))
    pip = home / ".config" / "pip" / "pip.conf"
    pip.parent.mkdir(parents=True)
    pip.write_text("[global]\ntimeout = 30\n\n" + _block(f"index-url = https://{HOST}/pypi/simple/\n"))
    cargo = home / ".cargo"
    cargo.mkdir()
    replace = '[source.crates-io]\nreplace-with = "jorisjonkers-packages"\n'
    (cargo / "config.toml").write_text("[net]\ngit-fetch-with-cli = true\n\n" + _block(replace))
    (cargo / "credentials.toml").write_text(_block('[registries.jorisjonkers-packages]\ntoken = "Bearer old"\n'))
    gradle = home / ".gradle"
    (gradle / "init.d").mkdir(parents=True)
    (gradle / "init.d" / "packages-proxy.init.gradle.kts").write_text("// proxy\n")
    (gradle / "init.d" / "mine.init.gradle.kts").write_text("// mine\n")
    (gradle / "gradle.properties").write_text("org.gradle.daemon=false\n" + _block("packagesProxyToken=old\n"))
    m2 = home / ".m2"
    m2.mkdir()
    (m2 / "settings.xml").write_text(
        "<settings>\n  <mirrors>\n    <mirror>\n      <id>packages-proxy</id>\n    </mirror>\n  </mirrors>\n"
        "  <servers>\n    <server>\n      <id>packages-proxy</id>\n    </server>\n  </servers>\n</settings>\n"
    )
    token = home / ".config" / "jorisjonkers" / "packages-token"
    token.parent.mkdir(parents=True)
    token.write_text("old")


def _run(root: Path, *, prepare=_seed, args: tuple[str, ...] = ()) -> tuple[Run, Path]:
    home = root / "home"
    env = {
        "XDG_CONFIG_HOME": str(home / ".config"),
        "XDG_CACHE_HOME": str(home / ".cache"),
        "CARGO_HOME": str(home / ".cargo"),
        "GRADLE_USER_HOME": str(home / ".gradle"),
        "GOENV": str(home / ".config" / "go" / "env"),
        "PATH": f"{root}/bin:/usr/bin:/bin:{SYSTEM_BIN}",
    }
    stubs = {"go": _go_stub(root)}
    run = setup_run(root, "Linux", prepare_home=prepare, stubs=stubs, extra_env=env, args=args)
    return run, home


def test_cleanup_removes_every_proxy_piece_and_keeps_the_rest(tmp_path: Path) -> None:
    run, home = _run(tmp_path)
    netrc = (home / ".netrc").read_text()
    assert HOST not in netrc and "password old" not in netrc
    assert "machine github.com login me password keep" in netrc and "machine other login x password y" in netrc
    assert (home / ".netrc").stat().st_mode & 0o777 == 0o600
    assert (home / ".npmrc").read_text() == "@jorisjonkers-dev:registry=https://npm.pkg.github.com\n\n"
    pip = (home / ".config" / "pip" / "pip.conf").read_text()
    assert HOST not in pip and "timeout = 30" in pip
    cargo = home / ".cargo"
    assert "packages-proxy" not in (cargo / "config.toml").read_text()
    assert tomllib.loads((cargo / "config.toml").read_text()) == {
        "net": {"git-fetch-with-cli": True},
        "registry": {"global-min-publish-age": "7 days"},
    }
    assert "jorisjonkers-packages" not in (cargo / "credentials.toml").read_text()
    gradle = home / ".gradle"
    assert not (gradle / "init.d" / "packages-proxy.init.gradle.kts").exists()
    assert (gradle / "init.d" / "mine.init.gradle.kts").exists()
    assert (gradle / "gradle.properties").read_text().strip() == "org.gradle.daemon=false"
    assert not (home / ".m2" / "settings.xml").exists()
    assert not (home / ".config" / "jorisjonkers" / "packages-token").exists()
    assert "go env -u GOPROXY GOPRIVATE" in run.calls
    assert not any("packages proxy cleanup" in line and "FAIL" in line for line in run.stderr.splitlines())


def test_uv_keeps_its_seven_day_release_age(tmp_path: Path) -> None:
    _, home = _run(tmp_path)
    text = (home / ".config" / "uv" / "uv.toml").read_text()
    assert HOST not in text
    assert tomllib.loads(text) == {"native-tls": True, "exclude-newer": "7 days"}


def test_a_second_run_changes_nothing(tmp_path: Path) -> None:
    _, home = _run(tmp_path)
    before = {p: p.read_bytes() for p in home.rglob("*") if p.is_file() and ".cache" not in p.parts}
    root2 = tmp_path / "again"
    root2.mkdir()
    # go env was unset by the first run: the stub answers from this marker.
    (root2 / "go-unset").touch()

    def keep(target: Path) -> None:
        for path, data in before.items():
            dest = target / path.relative_to(home)
            dest.parent.mkdir(parents=True, exist_ok=True)
            dest.write_bytes(data)

    run, home2 = _run(root2, prepare=keep)
    for path, data in before.items():
        if path.name == "model-gateway-node":
            continue
        rel = path.relative_to(home)
        owned = rel.parts[0] in {".netrc", ".npmrc", ".cargo", ".gradle"}
        if owned or rel.parts[:2] in {(".config", "uv"), (".config", "pip")}:
            assert (home2 / rel).read_bytes() == data, rel
    assert not any("go env -u" in line for line in run.calls)


def test_a_users_own_maven_settings_are_kept(tmp_path: Path) -> None:
    def seed(home: Path) -> None:
        _seed(home)
        settings = home / ".m2" / "settings.xml"
        mine = "  <server><id>mine</id></server>\n  </servers>"
        settings.write_text(settings.read_text().replace("</servers>", mine))

    run, home = _run(tmp_path, prepare=seed)
    assert (home / ".m2" / "settings.xml").exists()
    assert "remove them by hand" in run.stderr


def test_check_writes_nothing(tmp_path: Path) -> None:
    run, home = _run(tmp_path, args=("--check",))
    assert BEGIN in (home / ".npmrc").read_text()
    assert (home / ".config" / "jorisjonkers" / "packages-token").exists()
    assert "would remove what earlier setups wrote for the packages proxy" in run.stdout + run.stderr


def test_a_fresh_workstation_gets_the_seven_day_release_age(tmp_path: Path) -> None:
    _, home = _run(tmp_path, prepare=lambda home: None)
    text = (home / ".config" / "uv" / "uv.toml").read_text()
    assert "# agent-kit release-age begin" in text
    assert tomllib.loads(text) == {"exclude-newer": "7 days"}


def test_a_users_own_exclude_newer_is_kept(tmp_path: Path) -> None:
    def seed(home: Path) -> None:
        uv = home / ".config" / "uv" / "uv.toml"
        uv.parent.mkdir(parents=True)
        uv.write_text('exclude-newer = "14 days"\n')

    run, home = _run(tmp_path, prepare=seed)
    assert (home / ".config" / "uv" / "uv.toml").read_text() == 'exclude-newer = "14 days"\n'
    assert "has its own exclude-newer" in run.stderr


def test_a_fresh_workstation_keeps_cargo_to_crates_seven_days_old(tmp_path: Path) -> None:
    run, home = _run(tmp_path, prepare=lambda home: None)
    text = (home / ".cargo" / "config.toml").read_text()
    assert "# agent-kit release-age begin" in text
    assert tomllib.loads(text) == {"registry": {"global-min-publish-age": "7 days"}}
    assert "keeps crates at least 7 days old" in run.stdout + run.stderr


def test_the_cargo_release_age_follows_the_users_last_table(tmp_path: Path) -> None:
    def seed(home: Path) -> None:
        cargo = home / ".cargo"
        cargo.mkdir(parents=True)
        (cargo / "config.toml").write_text('[build]\njobs = 4\n\n[profile.dev]\ndebug = "line-tables-only"\n')

    _, home = _run(tmp_path, prepare=seed)
    assert tomllib.loads((home / ".cargo" / "config.toml").read_text()) == {
        "build": {"jobs": 4},
        "profile": {"dev": {"debug": "line-tables-only"}},
        "registry": {"global-min-publish-age": "7 days"},
    }


def test_a_users_own_registry_table_is_kept(tmp_path: Path) -> None:
    mine = '[registry]\ndefault = "crates-io"\n'

    def seed(home: Path) -> None:
        cargo = home / ".cargo"
        cargo.mkdir(parents=True)
        (cargo / "config.toml").write_text(mine)

    run, home = _run(tmp_path, prepare=seed)
    assert (home / ".cargo" / "config.toml").read_text() == mine
    assert "has its own [registry] settings" in run.stderr


def test_the_cargo_release_age_goes_to_cargo_home(tmp_path: Path) -> None:
    home = tmp_path / "home"
    cargo_home = home / ".local" / "share" / "cargo"
    env = {
        "XDG_CONFIG_HOME": str(home / ".config"),
        "CARGO_HOME": str(cargo_home),
        "PATH": f"{tmp_path}/bin:/usr/bin:/bin:{SYSTEM_BIN}",
    }
    setup_run(tmp_path, "Linux", stubs={"go": _go_stub(tmp_path)}, extra_env=env)
    assert tomllib.loads((cargo_home / "config.toml").read_text()) == {"registry": {"global-min-publish-age": "7 days"}}
    assert not (home / ".cargo" / "config.toml").exists()
