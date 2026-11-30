"""Setup writes one Pi provider per LiteLLM route into Pi's models.json (agent-kit#737).

Each route becomes the provider ``litellm-<agent>``: the proxy URL, ``openai-completions``,
the models the route's access groups serve, and an ``apiKey`` that runs agent-kit-secret
at request time. ``scripts/render_registry.py`` renders the table and the setup step;
``scripts/pi-merge-providers.py`` merges it, keeping what the owner wrote, and removes a
provider whose route is gone.
"""

from __future__ import annotations

import importlib.util
import json
import re
import sys
from pathlib import Path
from typing import Any

import pytest

KIT_ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(KIT_ROOT / "scripts"))

import delegation_profiles  # noqa: E402
import litellm_catalogue  # noqa: E402
import render_registry  # noqa: E402

SCRIPT = KIT_ROOT / "scripts" / "pi-merge-providers.py"
HELPER = "/home/owner/.local/bin/agent-kit-secret"


def _helper():
    spec = importlib.util.spec_from_file_location("pi_merge_providers", SCRIPT)
    assert spec and spec.loader
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


merge = _helper()


def _table(*routes: tuple[str, str, list[str]]) -> dict[str, Any]:
    return {
        "base_url": "https://litellm.example/v1",
        "api": "openai-completions",
        "providers": [{"name": n, "key_env": k, "models": m} for n, k, m in routes],
    }


def _run(tmp_path: Path, table: dict[str, Any], *extra: str) -> tuple[int, str]:
    providers = tmp_path / "providers.json"
    providers.write_text(json.dumps(table))
    import contextlib
    import io

    out = io.StringIO()
    with contextlib.redirect_stdout(out):
        code = merge.main([
            "--providers", str(providers),
            "--models-json", str(tmp_path / "agent" / "models.json"),
            "--state", str(tmp_path / "state.json"),
            "--secret-helper", HELPER,
            *extra,
        ])
    return code, out.getvalue().strip()


def _models_json(tmp_path: Path) -> dict[str, Any]:
    return json.loads((tmp_path / "agent" / "models.json").read_text())


# --- rendering --------------------------------------------------------------


def _ids(models: list[dict[str, Any]]) -> list[str]:
    return [model["id"] for model in models]


def test_every_route_renders_one_provider_with_its_models() -> None:
    data = render_registry.load_registry()
    table = json.loads(render_registry.render_pi_providers(data))
    # A per-harness key (one that names its providers) is for OpenCode, Vibe and Hermes: Pi gets no provider for it.
    routes = [r for r in data["litellm"]["routes"] if "providers" not in r]
    assert table["base_url"] == data["litellm"]["base_url"]
    assert table["api"] == "openai-completions"
    # A route with no usable model has no provider: local has none until a local/* model is probed. The
    # paid, auto and free routes must always have models; a stale catalogue snapshot once left paid and
    # auto without any, and no machine got the provider. The routes that do have models keep the
    # registry's order and key.
    names = [p["name"] for p in table["providers"]]
    expected = [f"litellm-{r['agent']}" for r in routes]
    assert [name for name in expected if name in names] == names
    empty_ok = {"litellm-local"}
    assert {name for name in expected if name not in names} <= empty_ok
    keys = {f"litellm-{r['agent']}": r["key_env"] for r in routes}
    assert [p["key_env"] for p in table["providers"]] == [keys[name] for name in names]
    for provider in table["providers"]:
        assert provider["models"], provider["name"]
        assert _ids(provider["models"]) == sorted(set(_ids(provider["models"])))


def _snapshot() -> Any:
    return litellm_catalogue.load_catalogue(live_path=KIT_ROOT / "no-such-live-copy.json")


def _usable_names(catalogue: Any) -> set[str]:
    return set(litellm_catalogue.usable_group_names(catalogue))


def test_route_models_are_the_canonical_chat_groups_with_their_context_window() -> None:
    catalogue = _snapshot()
    groups = catalogue.data["groups"]
    models = render_registry.litellm_route_models(["canonical"])
    withheld = litellm_catalogue.WITHHELD_ROUTES
    assert _ids(models) == sorted(
        n
        for n, g in groups.items()
        if g["modality"] == "chat"
        and n in _usable_names(catalogue)
        and not g["public"]
        and not {d["route"] for d in g["deployments"]} & withheld
    )
    by_id = {model["id"]: model for model in models}
    reached = litellm_catalogue.canonical_groups(catalogue, ["canonical"], [])
    usable = _usable_names(catalogue)
    expected = {g.name: g.context_length for g in reached if g.modality == "chat" and g.name in usable}
    for name, length in expected.items():
        assert by_id[name].get("contextWindow") == length
    assert any("contextWindow" in model for model in models)
    free = {n for n, g in groups.items() if all(d["route"] == "local" for d in g["deployments"])}
    assert all("cost" not in model for model in models if model["id"] not in free), "a paid model carries no price"


def test_no_workstation_route_lists_a_claude_model() -> None:
    table = json.loads(render_registry.render_pi_providers(render_registry.load_registry()))
    listed = [m["id"] for p in table["providers"] for m in p["models"]]
    assert listed and not [i for i in listed if i.startswith("claude-")]


def _free_catalogue() -> Any:
    def _usable(route: str, upstream: str, free: bool = True) -> dict[str, Any]:
        return {"id": f"{route}/{upstream}", "metadata": {"status": "usable", "free": free}}

    def _group(route: str, upstream: str, own: list[str] | None) -> dict[str, Any]:
        group: dict[str, Any] = {
            "modality": "chat",
            "public": True,
            "deployments": [{"route": route, "upstream_id": upstream, "order": 1}],
        }
        if own:
            group["access_groups"] = own
        return group

    return litellm_catalogue.Catalogue(
        {
            "updated_at": "2026-11-26T12:00:00Z",
            "providers": {
                "openrouter": {"models": [_usable("openrouter", "glm:free")]},
                "opencode-go": {"models": [_usable("opencode-go", "beam-free")]},
                "google": {"models": [_usable("google", "gemini-2.5-flash")]},
                "vibe": {"models": [_usable("vibe", "gemini-2.5-flash", free=False)]},
            },
            "groups": {
                # One free model across the free providers: the only name a free model is reached by.
                "free/glm": {
                    **_group("openrouter", "glm:free", ["free"]),
                    "deployments": [
                        {"route": "openrouter", "upstream_id": "glm:free", "order": 1},
                        {"route": "opencode-go", "upstream_id": "beam-free", "order": 2},
                    ],
                },
                "free/gemini-2.5-flash": _group("google", "gemini-2.5-flash", ["free"]),
                # The old names of free models: a provider's own group, even one that still carries `free`.
                "openrouter/glm": _group("openrouter", "glm:free", ["openrouter-free-public", "free"]),
                "opencode-go-free/beam-1.0": _group("opencode-go", "beam-free", ["opencode-go-free-public"]),
                # Google's free tier with the paid deployment behind it: never reached.
                "public/gemini-2.5-flash": {
                    **_group("google", "gemini-2.5-flash", None),
                    "deployments": [
                        {"route": "google", "upstream_id": "gemini-2.5-flash", "order": 1},
                        {"route": "vibe", "upstream_id": "gemini-2.5-flash", "order": 2},
                    ],
                },
            },
        },
        "live",
    )


def test_the_free_route_reaches_free_models_only_by_their_free_name() -> None:
    registry = render_registry.load_registry()
    route = next(r for r in registry["litellm"]["routes"] if r["agent"] == "free")
    assert route["models"] == ["free", "tier-free"] and route["data_scope"] == "public" and route["budget_eur"] is None
    reached = render_registry.litellm_route_models(route["models"], _free_catalogue(), route)
    zero = {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0}
    # The tier the key holds is a model of its own, beside the free groups; every one of them costs nothing.
    assert [(m["id"], m.get("cost")) for m in reached] == [
        ("free/gemini-2.5-flash", zero), ("free/glm", zero), ("tier-free", zero)
    ]


def test_no_other_access_group_reaches_a_free_model() -> None:
    catalogue = _free_catalogue()
    for groups in (["canonical"], ["openrouter-free-public"], ["opencode-go-free-public"]):
        assert render_registry.litellm_route_models(groups, catalogue) == [], groups


def test_free_models_are_listed_only_by_free_keys_and_only_as_free_names() -> None:
    table = json.loads(render_registry.render_pi_providers(render_registry.load_registry()))
    providers = {p["name"]: p["models"] for p in table["providers"]}
    zero = {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0}
    assert set(providers) & {"litellm-openrouter", "litellm-public"} == set()
    free = [m for m in providers["litellm-free"] if m["id"] != "tier-free"]
    assert free and all(m["id"].startswith("free/") and m["cost"] == zero for m in free)
    assert not [m for m in free if m["id"].endswith(("-free", ":free"))]
    for name, models in providers.items():
        listed = [m["id"] for m in models if m["id"].startswith("free/")]
        assert not listed or name in {"litellm-free", "litellm-tier-review"}, name
        old = {"openrouter", "public", "google-free", "opencode-go-free"}
        assert not [i for i in _ids(models) if i.split("/")[0] in old]
    assert not [m for m in providers["litellm-vibe"] if "/" in m["id"]]


def test_rendering_ignores_the_live_cache_and_never_fetches(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    before = render_registry.render_pi_providers(render_registry.load_registry())
    live = tmp_path / "agent-kit" / "litellm-catalogue.json"
    live.parent.mkdir()
    live.write_text(json.dumps({"updated_at": "2099-01-01T00:00:00Z", "providers": {}, "groups": {}}))
    monkeypatch.setenv("XDG_CACHE_HOME", str(tmp_path))

    def refuse(*_args: Any, **_kwargs: Any) -> None:
        raise AssertionError("rendering must not run a process")

    monkeypatch.setattr(render_registry.litellm_catalogue.subprocess, "run", refuse)
    assert render_registry.render_pi_providers(render_registry.load_registry()) == before


def test_a_catalogue_that_cannot_be_read_stops_the_render(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(render_registry.litellm_catalogue, "SNAPSHOT", tmp_path / "missing.json")
    with pytest.raises(render_registry.RegistryError, match="snapshot cannot be read"):
        render_registry.litellm_route_models(["canonical"])


def test_an_unknown_access_group_is_refused() -> None:
    with pytest.raises(render_registry.RegistryError, match="not-a-group"):
        render_registry.litellm_route_models(["not-a-group"])


def test_setup_runs_the_merge_after_installing_pi() -> None:
    script = (KIT_ROOT / render_registry.SETUP_SCRIPT).read_text()
    install = script.index('ok "pi: installed at its pins"')
    step = script.index("scripts/pi-merge-providers.py")
    assert install < step < script.index("# Google Antigravity CLI")
    assert '--secret-helper "${HOME}/.local/bin/agent-kit-secret"' in script
    assert "pi_providers_args+=(--check)" in script


def test_the_rendered_table_is_checked_in() -> None:
    data = render_registry.load_registry()
    assert (KIT_ROOT / render_registry.PI_PROVIDERS).read_text() == render_registry.render_pi_providers(data)


# --- merging ------------------------------------------------------------------


def test_a_model_entry_keeps_its_context_window_and_cost(tmp_path: Path) -> None:
    zero = {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0}
    entry = {"id": "free-one", "contextWindow": 128000, "cost": zero}
    desired = merge.desired_providers(
        {"base_url": "https://x/v1", "api": "openai-completions", "providers": [
            {"name": "litellm-a", "key_env": "K", "models": [entry, "plain"]}]},
        HELPER,
    )
    assert desired["litellm-a"]["models"] == [entry, {"id": "plain"}]


def test_a_fresh_models_json_gets_every_route(tmp_path: Path) -> None:
    code, said = _run(tmp_path, _table(("litellm-vibe", "LITELLM_VIBE_KEY", ["glm-5.3", "mistral-small"])))
    assert code == 0 and said == "added litellm-vibe"
    assert _models_json(tmp_path)["providers"]["litellm-vibe"] == {
        "baseUrl": "https://litellm.example/v1",
        "api": "openai-completions",
        "apiKey": f"!{HELPER} get LITELLM_VIBE_KEY",
        "models": [{"id": "glm-5.3"}, {"id": "mistral-small"}],
    }


def test_the_owners_own_entries_are_kept(tmp_path: Path) -> None:
    path = tmp_path / "agent" / "models.json"
    path.parent.mkdir(parents=True)
    own = {"baseUrl": "http://localhost:11434/v1", "api": "openai-completions", "apiKey": "x", "models": [{"id": "q"}]}
    path.write_text(json.dumps({"providers": {"ollama": own}, "modelOverrides": {"a": {"name": "b"}}}))
    _run(tmp_path, _table(("litellm-vibe", "LITELLM_VIBE_KEY", ["glm-5.3"])))
    data = _models_json(tmp_path)
    assert data["providers"]["ollama"] == own
    assert data["modelOverrides"] == {"a": {"name": "b"}}
    assert "litellm-vibe" in data["providers"]


def test_a_second_run_converges(tmp_path: Path) -> None:
    table = _table(("litellm-vibe", "LITELLM_VIBE_KEY", ["glm-5.3"]))
    _run(tmp_path, table)
    before = (tmp_path / "agent" / "models.json").read_text()
    code, said = _run(tmp_path, table)
    assert code == 0 and said == "in place"
    assert (tmp_path / "agent" / "models.json").read_text() == before


def test_a_gone_route_is_removed_but_an_unrecorded_provider_is_not(tmp_path: Path) -> None:
    _run(tmp_path, _table(("litellm-vibe", "K1", ["a"]), ("litellm-old", "K2", ["b"])))
    path = tmp_path / "agent" / "models.json"
    data = json.loads(path.read_text())
    data["providers"]["litellm-mine"] = {"baseUrl": "https://x/v1", "api": "openai-completions", "models": []}
    path.write_text(json.dumps(data))
    code, said = _run(tmp_path, _table(("litellm-vibe", "K1", ["a", "c"])))
    assert code == 0 and said == "updated litellm-vibe; removed litellm-old"
    providers = _models_json(tmp_path)["providers"]
    assert set(providers) == {"litellm-vibe", "litellm-mine"}
    assert providers["litellm-vibe"]["models"] == [{"id": "a"}, {"id": "c"}]


def test_a_hand_edit_to_a_setup_provider_is_put_back(tmp_path: Path) -> None:
    table = _table(("litellm-vibe", "LITELLM_VIBE_KEY", ["glm-5.3"]))
    _run(tmp_path, table)
    path = tmp_path / "agent" / "models.json"
    data = json.loads(path.read_text())
    data["providers"]["litellm-vibe"]["baseUrl"] = "https://elsewhere/v1"
    path.write_text(json.dumps(data))
    _, said = _run(tmp_path, table)
    assert said == "updated litellm-vibe"
    assert _models_json(tmp_path)["providers"]["litellm-vibe"]["baseUrl"] == "https://litellm.example/v1"


def test_check_reports_and_writes_nothing(tmp_path: Path) -> None:
    code, said = _run(tmp_path, _table(("litellm-vibe", "K", ["a"])), "--check")
    assert code == 0 and said == "would be added litellm-vibe"
    assert not (tmp_path / "agent" / "models.json").exists()
    assert not (tmp_path / "state.json").exists()


def test_a_models_json_that_does_not_parse_is_left_alone(tmp_path: Path) -> None:
    path = tmp_path / "agent" / "models.json"
    path.parent.mkdir(parents=True)
    path.write_text("{ not json")
    code, _ = _run(tmp_path, _table(("litellm-vibe", "K", ["a"])))
    assert code == 2
    assert path.read_text() == "{ not json"


def test_a_models_json_with_odd_providers_is_left_alone(tmp_path: Path) -> None:
    path = tmp_path / "agent" / "models.json"
    path.parent.mkdir(parents=True)
    path.write_text('{"providers": []}')
    code, _ = _run(tmp_path, _table(("litellm-vibe", "K", ["a"])))
    assert code == 2
    assert path.read_text() == '{"providers": []}'


def test_the_helper_path_is_quoted_in_the_key_command() -> None:
    entry = merge.desired_providers(_table(("litellm-vibe", "K", ["a"])), "/home/a b/agent-kit-secret")
    assert entry["litellm-vibe"]["apiKey"] == "!'/home/a b/agent-kit-secret' get K"


def _probe(route: str, upstream: str, status: str) -> dict[str, Any]:
    return {"id": f"{route}/{upstream}", "metadata": {"status": status, "modality": "chat"}}


def _deployed(name: str, route: str, upstream: str, public: bool = False) -> dict[str, Any]:
    deployment = {"route": route, "upstream_id": upstream, "order": 1}
    return {"modality": "chat", "public": public, "deployments": [deployment]}


def test_a_group_is_listed_only_when_a_deployment_is_probed_usable() -> None:
    catalogue = litellm_catalogue.Catalogue(
        {
            "providers": {
                "vibe": {"models": [_probe("vibe", "ok", "usable"), _probe("vibe", "bad", "blocked"),
                                    _probe("vibe", "err", "error"), _probe("vibe", "what", "unknown")]},
                "opencode-go": {"models": [_probe("opencode-go", "fallback", "usable")]},
            },
            "groups": {
                "ok": _deployed("ok", "vibe", "ok"),
                "bad": _deployed("bad", "vibe", "bad"),
                "err": _deployed("err", "vibe", "err"),
                "what": _deployed("what", "vibe", "what"),
                "unprobed": _deployed("unprobed", "vibe", "nothing"),
                "second": {"modality": "chat", "public": False, "deployments": [
                    {"route": "vibe", "upstream_id": "bad", "order": 1},
                    {"route": "opencode-go", "upstream_id": "fallback", "order": 2}]},
            },
        },
        "live",
    )
    assert _ids(render_registry.litellm_route_models(["canonical"], catalogue)) == ["ok", "second"]


def _scoped_catalogue() -> Any:
    return litellm_catalogue.Catalogue(
        {
            "providers": {
                "vibe": {"models": [_probe("vibe", "paid", "usable")]},
                "local": {"models": [_probe("local", "qwen", "usable")]},
                "google": {"models": [_probe("google", "free", "usable")]},
            },
            "groups": {
                "paid": _deployed("paid", "vibe", "paid"),
                "qwen": _deployed("qwen", "local", "qwen"),
                "free/x": {**_deployed("free/x", "google", "free", public=True), "access_groups": ["free"]},
                "public/x": _deployed("public/x", "google", "free", public=True),
            },
        },
        "live",
    )


def test_the_local_route_lists_only_its_own_models_and_the_free_route_only_free_groups() -> None:
    catalogue = _scoped_catalogue()
    routes = {r["agent"]: r for r in render_registry.load_registry()["litellm"]["routes"]}
    local = render_registry.litellm_route_models(["canonical", "local/*"], catalogue, routes["local"])
    assert _ids(local) == ["qwen"]
    free = render_registry.litellm_route_models(["free", "tier-free"], catalogue, routes["free"])
    assert _ids(free) == ["free/x", "tier-free"]
    assert _ids(render_registry.litellm_route_models(["canonical"], catalogue, routes["vibe"])) == ["paid", "qwen"]


def test_a_route_with_nothing_usable_has_no_pi_provider(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(render_registry, "litellm_route_models", lambda *_a, **_k: [])
    table = json.loads(render_registry.render_pi_providers(render_registry.load_registry()))
    assert table["providers"] == []


def test_the_rendered_table_lists_nothing_unusable_or_cloud_on_local_and_public() -> None:
    catalogue = _snapshot()
    usable = _usable_names(catalogue)
    tiers = set(delegation_profiles.tier_groups())  # a tier is a name the proxy serves, not a catalogue group
    table = json.loads(render_registry.render_pi_providers(render_registry.load_registry()))
    providers = {p["name"]: p["models"] for p in table["providers"]}
    # The local route may have no models (none probed usable): when it has, they are local deployments only.
    for name in _ids(providers.get("litellm-local", [])):
        assert {d["route"] for d in catalogue.data["groups"][name]["deployments"]} == {"local"}, name
    for name, models in providers.items():
        assert set(_ids(models)) <= usable | tiers, name
    assert all(catalogue.data["groups"][i]["public"] for i in _ids(providers["litellm-free"]) if i not in tiers)


# --- every provider and model the estate names must be rendered --------------

_PI_REF = re.compile(
    r"\bpi-(?P<route>paid|auto|free)(?::(?P<model>(?:paid|auto|free)/[A-Za-z0-9._-]+))?(?![A-Za-z0-9-])"
)


def _rendered_providers() -> dict[str, dict[str, Any]]:
    table = json.loads((KIT_ROOT / "registry" / "generated" / "pi" / "providers.json").read_text())
    return {p["name"]: {m["id"]: m for m in p["models"]} for p in table["providers"]}


def _named_by_the_estate() -> list[tuple[str, str, str | None]]:
    """(where, provider, model or None) for every Pi route the profiles, defaults and critique clients name."""
    found: list[tuple[str, str, str | None]] = []
    for rel in ("registry/delegation-profiles.yaml", "skills/workstation/model-gateway/defaults.json"):
        for match in _PI_REF.finditer((KIT_ROOT / rel).read_text()):
            found.append((rel, f"litellm-{match['route']}", match["model"]))
    routing = json.loads((KIT_ROOT / "skills" / "workstation" / "critique" / "routing.json").read_text())
    for name, client in routing["clients"].items():
        if client.get("kind") == "pi":
            found.append((f"critique client {name}", client["provider"], client["model"]))
    return found


def test_the_estate_names_pi_routes_at_all() -> None:
    named = _named_by_the_estate()
    providers = {provider for _, provider, _ in named}
    assert {"litellm-paid", "litellm-auto", "litellm-free"} <= providers
    assert any(provider == "litellm-paid" and model for _, provider, model in named)


def test_every_pi_provider_the_estate_names_is_rendered_with_models() -> None:
    rendered = _rendered_providers()
    for where, provider, _ in _named_by_the_estate():
        assert rendered.get(provider), f"{where} names {provider}, which has no models in generated/pi/providers.json"


def test_every_model_the_estate_names_is_in_its_providers_list() -> None:
    rendered = _rendered_providers()
    for where, provider, model in _named_by_the_estate():
        if model:
            assert model in rendered.get(provider, {}), f"{where} names {model} on {provider}, which does not list it"


def test_the_paid_auto_and_free_providers_keep_to_their_prefix_and_the_data_policy() -> None:
    rendered = _rendered_providers()
    assert rendered["litellm-paid"] and rendered["litellm-auto"] and rendered["litellm-free"]
    # litellm-paid lists paid/ groups only: no public-only (free/ or auto/) group, no price of zero.
    assert all(m.startswith("paid/") for m in rendered["litellm-paid"])
    assert all("cost" not in model for model in rendered["litellm-paid"].values())
    # litellm-auto is the public-only route: auto/ groups alone, and the route says so.
    assert all(m.startswith("auto/") for m in rendered["litellm-auto"])
    routes = {f"litellm-{r['agent']}": r for r in render_registry.load_registry()["litellm"]["routes"]}
    assert routes["litellm-auto"]["data_scope"] == "public"
    assert routes["litellm-paid"]["data_scope"] == "any"
    # free/ models stay public-only: the free route, which is public, lists free/ groups and tiers only.
    assert routes["litellm-free"]["data_scope"] == "public"
    assert all(m.startswith("free/") or m == "tier-free" for m in rendered["litellm-free"])
    catalogue = _snapshot().data["groups"]
    for name in rendered["litellm-paid"]:
        assert not catalogue[name].get("access_groups") or catalogue[name]["access_groups"] == ["paid"]
    # No paid/ id appears on a route that holds the public-only gate, and no public-only route lists one.
    for provider, models in rendered.items():
        if routes[provider]["data_scope"] == "public":
            assert not any(m.startswith("paid/") for m in models), provider
