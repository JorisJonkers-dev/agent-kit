"""Every model the gateway defaults name resolves through LiteLLM (agent-kit#684).

The gateway's vibe and opencode clients reach their models through the LiteLLM proxy, so a
default must be an id the catalogue lists as usable on its route (a Vibe default also by one of
its `names`). A default the catalogue does not list fails here, so a stale id is found before
a delegation is refused. The catalogue is private, so `registry/litellm-catalogue.json` is a
trimmed snapshot of it in its own shape, read through `scripts/litellm_catalogue.py`; its
`comment` says how to refresh it.
"""

from __future__ import annotations

import importlib.util
import json
import re
import sys
from pathlib import Path

KIT_ROOT = Path(__file__).resolve().parent.parent
DEFAULTS = KIT_ROOT / "skills" / "workstation" / "model-gateway" / "defaults.json"
CATALOGUE = KIT_ROOT / "registry" / "litellm-catalogue.json"
ROUTING = KIT_ROOT / "skills" / "workstation" / "critique" / "routing.json"

# Clients whose models are not served through the LiteLLM routes: Claude (anthropic key only,
# not probed by the catalogue yet), Codex (employer account) and agy (Google's own CLI).
# Free-only routes the litellm repository adds in its wave 1 (litellm#66) whose groups the snapshot does not
# list until the catalogue sync has run and the snapshot is refreshed. Their defaults are declared ahead of
# the refresh; once the snapshot lists a route as a provider, its defaults must resolve like any other.
AWAITING_SYNC: set[str] = set()
NOT_VIA_LITELLM = {"claude", "claude-personal", "codex", "agy", "hermes"}


_spec = importlib.util.spec_from_file_location("litellm_catalogue", KIT_ROOT / "scripts" / "litellm_catalogue.py")
assert _spec and _spec.loader
litellm_catalogue = importlib.util.module_from_spec(_spec)
sys.modules["litellm_catalogue"] = litellm_catalogue
_spec.loader.exec_module(litellm_catalogue)


sys.path.insert(0, str(KIT_ROOT / "scripts"))

GROUPS = set(json.loads(CATALOGUE.read_text())["groups"])


def _routes() -> dict[str, set[str]]:
    """The usable ids per provider route the snapshot lists (never the machine's live copy: tests stay fixed)."""
    snapshot = litellm_catalogue.Catalogue(json.loads(CATALOGUE.read_text()), "snapshot")
    return {provider: set(litellm_catalogue.usable_ids(snapshot, provider)) for provider in snapshot.data["providers"]}


def unresolved(models: list[dict], routes: dict[str, set[str]]) -> list[str]:
    """The defaults no usable catalogue id matches, as `client:model`."""
    missing = []
    providers = set(json.loads(CATALOGUE.read_text())["providers"])
    for entry in models:
        client, model = entry["client"], entry["model"]
        if client == "vibe":
            candidates = {model, *entry.get("names", [])}
            ok = bool(candidates & routes["vibe"])
        elif client == "opencode":
            route, _, bare = model.partition("/")
            if route in ("litellm-free", "litellm-paid"):
                # The proxy's canonical groups, which the catalogue lists by name: `free/<model>` and `paid/<model>`.
                pricing, _, name = bare.partition("/")
                ok = pricing == route.removeprefix("litellm-") and (
                    bare in GROUPS or (pricing in AWAITING_SYNC and pricing not in providers)
                )
                if pricing == "paid":
                    # paid/<model> is the proxy's chain over the canonical group <model> of the paid routes.
                    ok = name in GROUPS
            else:
                # OpenCode's own free models are served by OpenCode itself, never through LiteLLM.
                ok = (route == "opencode-go" and bare in routes["opencode-go"]) or (
                    route == "opencode" and bare.endswith("-free")
                )
        else:
            assert client in NOT_VIA_LITELLM, f"{client} has no LiteLLM route check"
            continue
        if not ok:
            missing.append(f"{client}:{model}")
    return missing


def test_every_gateway_default_resolves_in_the_catalogue() -> None:
    models = json.loads(DEFAULTS.read_text())["models"]
    assert unresolved(models, _routes()) == []


def test_an_id_the_catalogue_does_not_list_is_reported() -> None:
    models = [
        {"client": "vibe", "model": "mistral-large-4-0-3"},
        {"client": "vibe", "model": "glm-5-3", "names": ["zai-glm-5-3"]},
        {"client": "opencode", "model": "opencode-go/kimi-k3.1-pro"},
        {"client": "opencode", "model": "opencode-go/qwen3.8-flash"},
        {"client": "claude", "model": "claude-opus-5-5"},
    ]
    assert unresolved(models, _routes()) == ["vibe:mistral-large-4-0-3", "opencode:opencode-go/kimi-k3.1-pro"]


def test_the_critique_gateway_models_resolve_too() -> None:
    routing = json.loads(ROUTING.read_text())
    shipped = {(m["client"], m["model"]): m for m in json.loads(DEFAULTS.read_text())["models"]}
    entries = [
        shipped[(c["gateway"]["client"], c["gateway"]["model"])] for c in routing["clients"].values() if "gateway" in c
    ]
    assert entries and unresolved(entries, _routes()) == []


def _norm(model: str) -> str:
    """One spelling for the same model on either route: `zai-glm-5.3-flash` and `glm-5-3-flash` agree."""
    bare = re.sub(r"^zai-", "", model.split("/")[-1].replace(".", "-"))
    return re.sub(r"-\d{4}$", "", bare)


def test_no_opencode_default_is_a_model_vibe_serves() -> None:
    """As long as Vibe serves a model, OpenCode Go is not used for it."""
    models = json.loads(DEFAULTS.read_text())["models"]
    vibe = {_norm(m) for m in _routes()["vibe"]}
    clash = [
        m["model"]
        for m in models
        if m["client"] == "opencode" and m["model"].startswith("opencode-go/") and _norm(m["model"]) in vibe
    ]
    assert clash == []


def test_the_deprecated_mistral_medium_default_is_gone() -> None:
    models = json.loads(DEFAULTS.read_text())["models"]
    assert "mistral-medium-3.5" not in {m["model"] for m in models}
    assert not any(m["model"] == "mistral-large-4-0-3" for m in models)


def test_no_critique_gateway_entry_sends_a_vibe_served_model_to_opencode() -> None:
    vibe = {_norm(m) for m in _routes()["vibe"]}
    clients = json.loads(ROUTING.read_text())["clients"].values()
    assert [
        c["gateway"]["model"]
        for c in clients
        if c.get("gateway", {}).get("client") == "opencode" and _norm(c["gateway"]["model"]) in vibe
    ] == []


def test_a_default_on_a_route_the_snapshot_lists_must_resolve_and_one_awaiting_sync_may_not() -> None:
    models = [
        {"client": "opencode", "model": "litellm-free/free/gpt-oss-120b"},
        {"client": "opencode", "model": "litellm-free/free/no-such-model"},
        {"client": "opencode", "model": "litellm-paid/paid/no-such-model"},
    ]
    assert unresolved(models, _routes()) == [
        "opencode:litellm-free/free/no-such-model",
        "opencode:litellm-paid/paid/no-such-model",
    ]


def test_a_free_model_is_named_only_as_free_model() -> None:
    """Every proxy free default is OpenCode's `litellm-free/free/<model>`: no provider path, no free suffix."""
    models = json.loads(DEFAULTS.read_text())["models"]
    clients = json.loads(DEFAULTS.read_text())["clients"]
    free = [m for m in models if m["model"].startswith("litellm-free/")]
    assert free and all(m["client"] == "opencode" and m["model"].startswith("litellm-free/free/") for m in free)
    # OpenCode's own `-free` models (`opencode/<id>-free`, client `opencode`) are the one other free path.
    zen = [
        m
        for m in models
        if m["client"] == "opencode" and m["model"].startswith("opencode/") and m["model"].endswith("-free")
    ]
    others = [m for m in models if m not in zen]
    assert not [m for m in others if m["model"].endswith(("-free", ":free"))]
    old = ("openrouter/", "public/", "google-free/", "opencode-go-free/", "opencode/")
    assert not [m for m in others if m["model"].startswith(old)]
    assert not [m for m in models if m["model"].startswith("free/")]
    assert {"opencode-free"}.isdisjoint(clients) and not [name for name in clients if name.startswith("pi")]


def test_the_awaiting_routes_are_not_in_the_snapshot_yet() -> None:
    """When the snapshot lists one, drop it from AWAITING_SYNC so its defaults are checked."""
    providers = set(json.loads(CATALOGUE.read_text())["providers"])
    assert not AWAITING_SYNC & providers
