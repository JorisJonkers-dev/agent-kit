#!/usr/bin/env python3
"""The live LiteLLM model catalogue: fetch it, read it, and say what a route reaches.

The litellm repository's sync probes every provider route's models hourly and
publishes the result as ``model-catalog.json`` in the private repository
JorisJonkers-dev/litellm-model-catalog: per provider route, each model's status
(``usable``, ``blocked`` with the provider's own reason, ``unknown``,
``budget-exhausted``, ``error``, ``not-chat``, ``unprobed``, ``pending``) and
whether it is free, plus the canonical groups the proxy serves.

Setup fetches it (``fetch``) into the live copy,
``$XDG_CACHE_HOME/agent-kit/litellm-catalogue.json`` (else
``~/.cache/agent-kit/litellm-catalogue.json``): the published file verbatim, so
its mtime is when it was fetched and its own ``updated_at`` is when it was
probed. The repository is private, so the fetch goes through ``gh api`` with
the owner's GitHub login. ``registry/litellm-catalogue.json`` is a trimmed
snapshot in the same shape, the fallback when there is no live copy.

``load_catalogue`` never fails: a missing, unreadable or stale live copy is a
warning, and the snapshot stands in. The model gateway (node and Rust) reads
the same live copy itself; this module is the reader for setup's own writers
(the Pi providers per route).

Usage::

    python3 scripts/litellm_catalogue.py fetch [--dest PATH]
    python3 scripts/litellm_catalogue.py show [--provider vibe]

Exit status: ``fetch`` exits 0 when the live copy was written and 1 when it
was not (setup reports that as a warning and goes on); ``show`` exits 0. Stdlib only.
"""

from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
import tempfile
from collections.abc import Callable, Iterable, Mapping, Sequence
from dataclasses import dataclass, field
from datetime import UTC, datetime, timedelta
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parent.parent
SNAPSHOT = ROOT / "registry" / "litellm-catalogue.json"
ROUTES = ROOT / "registry" / "generated" / "litellm" / "routes.json"
CATALOGUE_REPO = "JorisJonkers-dev/litellm-model-catalog"
CATALOGUE_FILE = "model-catalog.json"
# The sync runs hourly; a catalogue two days old means the sync or the fetch has stopped.
STALE_AFTER = timedelta(hours=48)
# The access group every key holds; a group that is not public is in it.
CANONICAL = "canonical"
# Provider routes no workstation key may reach through `canonical`. A group with a deployment on
# one of these is reached only by a key holding the access group of the same name, and no
# workstation route holds it: Claude is never used through LiteLLM from a workstation.
WITHHELD_ROUTES = frozenset({"anthropic"})
# A `paid/<model>` group is held through the access group `paid` alone. The published catalogue
# records such a group with no access group and `public: true` (it is not in `canonical`), so a
# reader that took that at face value would reach it only through a public gate: no key holds
# one for it, and the paid provider came out empty. A paid group is never public-only.
PAID_PREFIX = "paid/"
PAID_ACCESS_GROUP = "paid"

Runner = Callable[[Sequence[str]], "subprocess.CompletedProcess[str]"]


@dataclass(frozen=True)
class CatalogueModel:
    """One model a provider route lists, by its id without the route prefix."""

    id: str
    status: str
    reason: str
    free: bool
    modality: str
    context_length: int | None = None

    @property
    def usable(self) -> bool:
        return self.status == "usable"


@dataclass(frozen=True)
class CanonicalGroup:
    """One canonical model name the proxy serves, and the provider routes behind it."""

    name: str
    modality: str
    free: bool
    public: bool
    routes: tuple[str, ...]
    # The smallest context window among the deployments tried first; None when none is known.
    context_length: int | None = None
    # The access groups the group names itself in the catalogue (a gated or free group); empty otherwise.
    access_groups: tuple[str, ...] = ()


@dataclass(frozen=True)
class Catalogue:
    """The catalogue read, where it came from, and what was wrong on the way."""

    data: Mapping[str, Any]
    source: str
    warnings: tuple[str, ...] = field(default_factory=tuple)


def live_catalogue_path(env: Mapping[str, str] | None = None) -> Path:
    """``$XDG_CACHE_HOME/agent-kit/litellm-catalogue.json``, else under ``~/.cache``; a relative XDG is ignored."""
    env = os.environ if env is None else env
    xdg = env.get("XDG_CACHE_HOME", "")
    root = Path(xdg) if xdg.startswith("/") else Path(env.get("HOME", str(Path.home()))) / ".cache"
    return root / "agent-kit" / "litellm-catalogue.json"


def validate(data: object) -> str | None:
    """Why ``data`` is not a catalogue, or None when it is one: an object with ``updated_at`` and ``providers``."""
    if not isinstance(data, dict):
        return "not a JSON object"
    if not isinstance(data.get("updated_at"), str):
        return "no updated_at"
    providers = data.get("providers")
    if not isinstance(providers, dict):
        return "no providers object"
    for name, provider in providers.items():
        if not isinstance(provider, dict) or not isinstance(provider.get("models"), list):
            return f"provider {name} has no models list"
    return None


def _read(path: Path) -> tuple[dict[str, Any] | None, str | None]:
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except FileNotFoundError:
        return None, f"no live LiteLLM catalogue at {path}: run setup to fetch it"
    except (OSError, ValueError) as error:
        return None, f"the LiteLLM catalogue at {path} cannot be read: {error}"
    problem = validate(data)
    if problem is not None:
        return None, f"the LiteLLM catalogue at {path} is not a catalogue: {problem}"
    return data, None


def updated_at(data: Mapping[str, Any]) -> datetime | None:
    """When the catalogue was probed, or None when its ``updated_at`` is not an instant."""
    try:
        moment = datetime.fromisoformat(str(data.get("updated_at", "")).replace("Z", "+00:00"))
    except ValueError:
        return None
    return moment if moment.tzinfo is not None else moment.replace(tzinfo=UTC)


def staleness(data: Mapping[str, Any], now: datetime, where: str) -> str | None:
    """A warning when the catalogue is older than STALE_AFTER or names no instant; None when it is fresh."""
    moment = updated_at(data)
    if moment is None:
        return f"the LiteLLM catalogue {where} names no updated_at instant, so its age is unknown"
    if now - moment > STALE_AFTER:
        hours = int((now - moment).total_seconds() // 3600)
        return f"the LiteLLM catalogue {where} is stale: updated {data['updated_at']}, {hours} hours ago"
    return None


def load_catalogue(
    live_path: Path | None = None,
    snapshot_path: Path | None = None,
    now: datetime | None = None,
) -> Catalogue:
    """The live copy, else the snapshot, with every problem as a warning; it never raises.

    A stale live copy is still used (it is the newest there is) and warned about. With
    neither file readable the catalogue is empty (``source`` ``none``), so a caller lists
    nothing from it rather than failing.
    """
    live_path = live_catalogue_path() if live_path is None else live_path
    snapshot_path = SNAPSHOT if snapshot_path is None else snapshot_path
    now = datetime.now(UTC) if now is None else now
    data, problem = _read(live_path)
    if data is not None:
        stale = staleness(data, now, f"at {live_path}")
        return Catalogue(data, "live", () if stale is None else (stale,))
    warnings = [problem] if problem is not None else []
    snapshot, snapshot_problem = _read(snapshot_path)
    if snapshot is None:
        warnings.append(snapshot_problem or f"no LiteLLM catalogue snapshot at {snapshot_path}")
        return Catalogue({"updated_at": "", "providers": {}, "groups": {}}, "none", tuple(warnings))
    warnings.append(f"using the snapshot {snapshot_path} (updated {snapshot['updated_at']}) instead")
    return Catalogue(snapshot, "snapshot", tuple(warnings))


def _positive_int(value: object) -> int | None:
    return value if isinstance(value, int) and not isinstance(value, bool) and value > 0 else None


def provider_models(catalogue: Catalogue, provider: str) -> list[CatalogueModel]:
    """Every model one provider route lists, in the catalogue's order; an unknown provider lists none."""
    entry = catalogue.data.get("providers", {}).get(provider)
    if not isinstance(entry, dict):
        return []
    models = []
    for model in entry.get("models", []):
        if not isinstance(model, dict) or not isinstance(model.get("id"), str):
            continue
        raw = model.get("metadata")
        meta: dict[str, Any] = raw if isinstance(raw, dict) else {}
        bare = model["id"].removeprefix(f"{provider}/")
        models.append(
            CatalogueModel(
                id=bare,
                status=str(meta.get("status", "unknown")),
                reason=str(meta.get("reason", "")),
                free=meta.get("free") is True,
                modality=str(meta.get("modality", "")),
                context_length=_positive_int(meta.get("context_length")),
            )
        )
    return models


def usable_ids(catalogue: Catalogue, provider: str) -> list[str]:
    """The ids one provider route lists as usable, without the route prefix."""
    return [model.id for model in provider_models(catalogue, provider) if model.usable]


def public_access_groups(routes_path: Path = ROUTES) -> frozenset[str]:
    """The access groups only ``data_scope: public`` routes hold, from routes.json: the ones that gate public groups."""
    try:
        routes = json.loads(routes_path.read_text(encoding="utf-8"))["routes"]
    except (OSError, ValueError, KeyError, TypeError):
        return frozenset()
    return public_groups_of(routes)


def public_groups_of(routes: Sequence[Mapping[str, Any]]) -> frozenset[str]:
    """The access groups only ``data_scope: public`` routes hold, from a list of routes."""
    public: set[str] = set()
    other: set[str] = set()
    for route in routes:
        groups = set(route.get("models", []))
        (public if route.get("data_scope") == "public" else other).update(groups)
    return frozenset(public - other - {CANONICAL})


# The access group of the proxy's `free/<model>` groups (litellm#106): the litellm sync puts a group in it
# alone only when every deployment is priced at zero with no budget, so such a group is free whatever a
# provider's probe says of its free tier.
FREE_ACCESS_GROUP = "free"


def _group_free(catalogue: Catalogue, deployments: Sequence[Mapping[str, Any]], own: object = None) -> bool:
    """Whether every deployment of a group, fallbacks included, is a model its provider marks free.

    A fallback is where a run lands when the free deployment refuses (a quota, a cooldown, a 404),
    so a group with one paid deployment anywhere can bill and is not free. A group whose access
    groups are exactly ``free`` is free by the proxy's own rule.
    """
    if own == [FREE_ACCESS_GROUP]:
        return True
    if not deployments:
        return False
    for deployment in deployments:
        route = str(deployment.get("route", ""))
        upstream = str(deployment.get("upstream_id", ""))
        known = {model.id: model for model in provider_models(catalogue, route)}
        model = known.get(upstream) or known.get(upstream.removeprefix(f"{route}/"))
        if model is None or not model.free:
            return False
    return True


def _group_context_length(catalogue: Catalogue, deployments: Sequence[Mapping[str, Any]]) -> int | None:
    """The smallest context window among a group's first-tried deployments, None when any is unknown."""
    first = [d for d in deployments if d.get("order") == min((x.get("order", 0) for x in deployments), default=0)]
    lengths = []
    for deployment in first:
        route = str(deployment.get("route", ""))
        upstream = str(deployment.get("upstream_id", ""))
        known = {model.id: model for model in provider_models(catalogue, route)}
        model = known.get(upstream) or known.get(upstream.removeprefix(f"{route}/"))
        if model is None or model.context_length is None:
            return None
        lengths.append(model.context_length)
    return min(lengths) if lengths else None


def usable_group_names(catalogue: Catalogue) -> frozenset[str]:
    """The groups with at least one deployment the catalogue probed ``usable``.

    A deployment's probe is the provider entry ``<route>/<upstream_id>``; a group is usable
    when any of its deployments is, so a group every probe of which is blocked, failed,
    unknown or not a chat model is not.
    """
    status = {
        str(model.get("id")): (model.get("metadata") or {}).get("status")
        for provider in catalogue.data.get("providers", {}).values()
        if isinstance(provider, dict)
        for model in provider.get("models", [])
        if isinstance(model, dict)
    }
    return frozenset(
        name
        for name, group in catalogue.data.get("groups", {}).items()
        if isinstance(group, dict)
        and any(
            status.get(f"{d.get('route')}/{d.get('upstream_id')}") == "usable"
            for d in group.get("deployments", [])
            if isinstance(d, dict)
        )
    )


def canonical_groups(
    catalogue: Catalogue,
    access_groups: Iterable[str],
    public_groups: Iterable[str] | None = None,
) -> list[CanonicalGroup]:
    """The canonical model names a key holding ``access_groups`` reaches, sorted by name.

    A group that names its own ``access_groups`` in the catalogue is reached when the key
    holds one of them. Otherwise a group that is not public is in ``canonical``, and a
    public group is reached only when the key holds one of the public-only access groups
    (``public_groups``; by default the ones only ``data_scope: public`` routes hold in
    routes.json), so no group name is fixed here. A group with a deployment on a withheld
    route (``WITHHELD_ROUTES``) is reached only when the key holds that route's own access
    group, whatever else the group or the key names. A group is free only when every
    deployment, fallbacks included, is a model its provider marks free; public says who may send
    the prompt, never the price (a free tier still bills once its quota is gone).
    """
    held = set(access_groups)
    gates = public_access_groups() if public_groups is None else frozenset(public_groups)
    reached = []
    for name, group in sorted(catalogue.data.get("groups", {}).items()):
        if not isinstance(group, dict):
            continue
        public = group.get("public") is True
        own = group.get("access_groups")
        if name.startswith(PAID_PREFIX):
            public = False
            own = [PAID_ACCESS_GROUP]
        deployments = [d for d in group.get("deployments", []) if isinstance(d, dict)]
        withheld = {str(d.get("route", "")) for d in deployments} & WITHHELD_ROUTES
        if withheld:
            ok = withheld <= held
        elif isinstance(own, list):
            ok = bool(held & set(own))
        elif public:
            ok = bool(held & gates)
        else:
            ok = CANONICAL in held
        if not ok:
            continue
        reached.append(
            CanonicalGroup(
                name=name,
                modality=str(group.get("modality", "")),
                free=_group_free(catalogue, deployments, own),
                public=public,
                routes=tuple(dict.fromkeys(str(d.get("route", "")) for d in deployments)),
                context_length=_group_context_length(catalogue, deployments),
                access_groups=tuple(str(g) for g in own) if isinstance(own, list) else (),
            )
        )
    return reached


def _gh(argv: Sequence[str]) -> subprocess.CompletedProcess[str]:
    return subprocess.run(list(argv), capture_output=True, text=True, timeout=60, check=False)


def fetch(dest: Path | None = None, runner: Runner = _gh) -> str | None:
    """Writes the published catalogue to the live copy; returns why it did not, or None when it did.

    The file is checked before it replaces the old copy, and is written whole (a
    temporary file renamed over it), so a failed fetch leaves the old copy in place.
    """
    dest = live_catalogue_path() if dest is None else dest
    argv = [
        "gh",
        "api",
        "-H",
        "Accept: application/vnd.github.raw",
        f"repos/{CATALOGUE_REPO}/contents/{CATALOGUE_FILE}",
    ]
    try:
        result = runner(argv)
    except (OSError, subprocess.SubprocessError) as error:
        return f"cannot run gh to fetch the LiteLLM catalogue: {error}"
    if result.returncode != 0:
        detail = (result.stderr or "").strip().splitlines()[-1:] or ["no output"]
        return f"gh could not fetch {CATALOGUE_REPO}/{CATALOGUE_FILE}: {detail[0]}"
    try:
        data = json.loads(result.stdout)
    except ValueError as error:
        return f"{CATALOGUE_REPO}/{CATALOGUE_FILE} is not JSON: {error}"
    problem = validate(data)
    if problem is not None:
        return f"{CATALOGUE_REPO}/{CATALOGUE_FILE} is not a catalogue: {problem}"
    dest.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile("w", dir=dest.parent, prefix=".litellm-catalogue.", delete=False) as out:
        out.write(result.stdout)
    os.replace(out.name, dest)
    return None


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n", 1)[0])
    sub = parser.add_subparsers(dest="command", required=True)
    fetch_parser = sub.add_parser("fetch", help="fetch the published catalogue into the live copy")
    fetch_parser.add_argument("--dest", type=Path)
    show = sub.add_parser("show", help="print what the catalogue says, live copy else snapshot")
    show.add_argument("--provider")
    args = parser.parse_args(argv)
    if args.command == "fetch":
        problem = fetch(args.dest)
        if problem is not None:
            print(problem, file=sys.stderr)
            return 1
        print(f"LiteLLM catalogue written to {args.dest or live_catalogue_path()}")
        return 0
    catalogue = load_catalogue()
    for warning in catalogue.warnings:
        print(f"warning: {warning}", file=sys.stderr)
    providers = [args.provider] if args.provider else sorted(catalogue.data.get("providers", {}))
    for provider in providers:
        for model in provider_models(catalogue, provider):
            mark = " (free)" if model.free else ""
            reason = f": {model.reason}" if model.reason else ""
            print(f"{provider}/{model.id}\t{model.status}{mark}{reason}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
