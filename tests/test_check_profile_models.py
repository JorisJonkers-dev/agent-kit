"""scripts/check_profile_models.py flags profile models that left the catalogue (agent-kit#1079)."""

from __future__ import annotations

import json
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "scripts"))

import check_profile_models as check  # noqa: E402

SNAPSHOT = json.loads(check.SNAPSHOT.read_text())
DEFAULTS = json.loads(check.DEFAULTS.read_text())


def defaults_with(*models: str) -> dict:
    return {"profiles": {"p": {"models": list(models)}}}


def test_a_free_or_paid_proxy_model_the_catalogue_lacks_is_flagged_with_its_profile() -> None:
    groups = {"free/glm-5.3", "paid/glm-5.3-flash", "glm-5.3-flash"}
    absent = check.absent_models(
        defaults_with(
            "opencode:litellm-free/free/glm-5.3",
            "opencode:litellm-free/free/glm-5.3-flash-gone",
            "opencode:litellm-paid/paid/glm-5.3-flash",
            "opencode:litellm-paid/paid/mimo-gone",
        ),
        groups,
    )
    assert absent == {"p": ["opencode:litellm-free/free/glm-5.3-flash-gone", "opencode:litellm-paid/paid/mimo-gone"]}


def test_a_paid_address_stands_for_the_canonical_group_beneath_it() -> None:
    assert check.absent_models(defaults_with("opencode:litellm-paid/paid/kimi"), {"kimi"}) == {}


def test_models_that_are_not_proxy_groups_are_not_judged() -> None:
    models = ("claude:claude-haiku-5-5", "agy:gemini-3.8-flash-low", "opencode:opencode-go/glm-5.3", "codex:gpt-5.5")
    assert check.absent_models(defaults_with(*models), set()) == {}


def test_both_catalogue_shapes_are_read() -> None:
    assert check.catalogue_groups({"groups": {"free/a": {}}}) == {"free/a"}
    assert check.catalogue_groups({"models": [{"model": "free/b"}, {"model": "auto/c"}]}) == {"free/b", "auto/c"}


def test_the_shipped_profiles_name_no_model_the_snapshot_lacks() -> None:
    absent = check.absent_models(DEFAULTS, check.catalogue_groups(SNAPSHOT))
    assert absent == {}, f"profiles name models the catalogue snapshot no longer lists: {absent}"


def test_the_command_exits_1_and_names_each_stale_model(tmp_path: Path, capsys) -> None:
    catalogue = tmp_path / "catalogue.json"
    catalogue.write_text(json.dumps({"groups": {"free/here": {}}}))
    defaults = tmp_path / "defaults.json"
    defaults.write_text(json.dumps(defaults_with("opencode:litellm-free/free/here", "opencode:litellm-free/free/gone")))
    assert check.main(["--defaults", str(defaults), "--catalogue", str(catalogue)]) == 1
    assert "profile p: opencode:litellm-free/free/gone is not in the catalogue" in capsys.readouterr().err
    defaults.write_text(json.dumps(defaults_with("opencode:litellm-free/free/here")))
    assert check.main(["--defaults", str(defaults), "--catalogue", str(catalogue)]) == 0


def row(model: str, family: str, tier: str, providers: int, status: str = "usable") -> dict:
    return {
        "model": model,
        "family": family,
        "tier": tier,
        "modality": "chat",
        "status": status,
        "deployments": [{"status": "usable"}] * providers,
    }


def test_the_free_suggestion_is_the_hard_tier_model_most_providers_serve_per_lineage() -> None:
    document = {
        "models": [
            row("free/gemini-3.1-pro", "google", "hard", 1),
            row("free/gemini-3.1-pro-preview", "google", "hard", 3),
            row("free/gemma-4-31b-it", "google", "hard", 1),
            row("free/glm-5.3", "zhipu", "hard", 2),
            row("free/glm-5.2", "zhipu", "hard", 2),
            row("free/glm-5.3-flash", "zhipu", "routine", 9),
            row("free/kimi-k3.1-pro", "moonshot", "hard", 1, status="unusable"),
            row("paid/glm-5.3", "zhipu", "hard", 5),
        ]
    }
    assert check.suggest_free(document) == [
        "opencode:litellm-free/free/gemini-3.1-pro",
        "opencode:litellm-free/free/gemma-4-31b-it",
        "opencode:litellm-free/free/glm-5.3",
    ]


def test_the_research_profile_names_the_hard_tier_free_models_its_registry_comment_describes() -> None:
    research = DEFAULTS["profiles"]["research"]["models"]
    free = [key for key in research if key.startswith("opencode:litellm-free/")]
    assert "opencode:litellm-free/free/beam-1.0-501b-a23b" not in free
    assert {"free/gemini-3.1-pro", "free/glm-5.3", "free/deepseek-v4-pro", "free/kimi-k3.1-pro"} <= {
        key.split("litellm-free/")[1] for key in free
    }
    defined = {f"{entry['client']}:{entry['model']}" for entry in DEFAULTS["models"]}
    assert set(research) <= defined
