#!/usr/bin/env python3
"""Flag delegation-profile models that left the LiteLLM catalogue (agent-kit#1079).

A profile (``profiles`` in skills/workstation/model-gateway/defaults.json, rendered from
registry/delegation-profiles.yaml) names models as ``<client>:<model>``. The OpenCode ones on the proxy's
routes (``opencode:litellm-free/free/<id>``, ``litellm-paid/paid/<id>``, ``litellm-auto/auto/<id>``) are
groups of the LiteLLM catalogue, and a group that leaves it makes the profile name a model nothing can run.
This lists every such model the catalogue no longer has, per profile, and exits 1 when there is one.

The catalogue is, in order of preference:

* ``--catalogue FILE``: either the snapshot shape of registry/litellm-catalogue.json (``groups``), or the
  output of ``model-gateway catalog --json`` (``models``);
* ``--live``: the machine's own ``model-gateway catalog --json``;
* the snapshot, registry/litellm-catalogue.json, which CI reads.

``--suggest-free`` prints the free chat groups of the hard tier, one per lineage (the one most providers serve now,
the newest on a tie), from a ``model-gateway catalog --free --json`` document: where the research profile's free
set comes from.
"""

from __future__ import annotations

import argparse
import json
import re
import subprocess
import sys
from pathlib import Path

KIT_ROOT = Path(__file__).resolve().parent.parent
DEFAULTS = KIT_ROOT / "skills" / "workstation" / "model-gateway" / "defaults.json"
SNAPSHOT = KIT_ROOT / "registry" / "litellm-catalogue.json"

# The pricing prefix of an OpenCode model on a LiteLLM route, and the route's own group prefix.
ROUTES = {"litellm-free": "free", "litellm-paid": "paid", "litellm-auto": "auto"}


def catalogue_groups(document: dict) -> set[str]:
    """The group names a catalogue document lists, whichever of the two shapes it has."""
    if isinstance(document.get("groups"), dict):
        return set(document["groups"])
    if isinstance(document.get("models"), list):
        return {str(row["model"]) for row in document["models"] if isinstance(row, dict) and "model" in row}
    raise ValueError("the catalogue holds neither `groups` nor `models`")


def group_of(key: str) -> str | None:
    """The catalogue group an OpenCode proxy model names (``free/glm-5.3``), or None for any other model."""
    client, _, model = key.partition(":")
    provider, _, group = model.partition("/")
    if client != "opencode" or ROUTES.get(provider) is None or not group.startswith(f"{ROUTES[provider]}/"):
        return None
    return group


def absent_models(defaults: dict, groups: set[str]) -> dict[str, list[str]]:
    """Per profile, the proxy models it names whose group the catalogue no longer lists."""
    absent: dict[str, list[str]] = {}
    for name, profile in sorted((defaults.get("profiles") or {}).items()):
        gone = []
        for key in profile.get("models", []):
            group = group_of(key)
            if group is None or group in groups:
                continue
            # `paid/<id>` is the proxy's chain over the canonical group `<id>`.
            if group.startswith("paid/") and group.removeprefix("paid/") in groups:
                continue
            gone.append(key)
        if gone:
            absent[name] = gone
    return absent


VARIANT = re.compile(r"preview|customtools|-exp|-\d{4,}")


def serving(row: dict) -> int:
    """How many deployments of a catalogue row are usable now: the providers that serve the model."""
    return sum(1 for deployment in row.get("deployments", []) if deployment.get("status") in (None, "usable"))


def suggest_free(document: dict) -> list[str]:
    """The free chat groups of the hard tier, one per lineage, as ``opencode:`` keys.

    Of a lineage's hard-tier free models, the one with the most providers serving it now, the newest id on a tie;
    previews, tool variants and dated copies are not candidates.
    """
    best: dict[str, tuple[int, str]] = {}
    for row in document.get("models", []):
        model = str(row.get("model", ""))
        if not model.startswith("free/") or row.get("tier") != "hard" or row.get("modality") != "chat":
            continue
        if row.get("status") not in (None, "usable") or VARIANT.search(model):
            continue
        # A lineage is the family and the letters its id opens with, so Gemini and Gemma (both Google) are two.
        lineage = f"{row.get('family')}/{re.match(r'[a-z]+', model.removeprefix('free/')).group(0)}"  # type: ignore[union-attr]
        rank = (serving(row), model)
        if lineage not in best or rank > best[lineage]:
            best[lineage] = rank
    return [f"opencode:litellm-free/{best[lineage][1]}" for lineage in sorted(best)]


def live_catalogue() -> dict:
    result = subprocess.run(["model-gateway", "catalog", "--json"], capture_output=True, text=True, check=False)
    if result.returncode != 0:
        raise RuntimeError(f"model-gateway catalog failed: {result.stdout or result.stderr}")
    return json.loads(result.stdout)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--defaults", type=Path, default=DEFAULTS)
    source = parser.add_mutually_exclusive_group()
    source.add_argument("--catalogue", type=Path, help="a catalogue document to check against")
    source.add_argument("--live", action="store_true", help="check against this machine's `model-gateway catalog --json`")
    parser.add_argument("--suggest-free", type=Path, metavar="CATALOG_JSON", help="print the free hard-tier set from a `catalog --free --json` document")
    args = parser.parse_args(argv)
    if args.suggest_free:
        print("\n".join(suggest_free(json.loads(args.suggest_free.read_text()))))
        return 0
    if args.live:
        document = live_catalogue()
    else:
        document = json.loads((args.catalogue or SNAPSHOT).read_text())
    absent = absent_models(json.loads(args.defaults.read_text()), catalogue_groups(document))
    for name, models in absent.items():
        for key in models:
            print(f"profile {name}: {key} is not in the catalogue", file=sys.stderr)
    return 1 if absent else 0


if __name__ == "__main__":
    raise SystemExit(main())
