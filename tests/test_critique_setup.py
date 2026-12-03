"""The critique pipeline's install: its skills in every agent home, and the
read-only `critic-<model>` Vibe agents in the shared Vibe home only.

The setup assertions run the checked-in setup script against a temp HOME with
every external command stubbed (tests/setup_harness.py), so they check the tree
a run leaves behind. The words are CONTEXT.md's: a critic client is one CLI
pinned to one model, and the Vibe ones are pinned through these agent files.
"""

from __future__ import annotations

import copy
import hashlib
import importlib.util
import json
import re
import subprocess
import sys
import tomllib
from pathlib import Path

import pytest
import yaml

KIT_ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(KIT_ROOT / "scripts"))

import render_registry  # noqa: E402
from setup_harness import Run, setup_run, skill_text  # noqa: E402

ROUTING = KIT_ROOT / "skills" / "workstation" / "critique" / "routing.json"
AGENTS_DIR = render_registry.VIBE_CRITIC_AGENTS_DIR
EVERY_AGENT = {"claude", "codex", "vibe", "antigravity", "opencode"}
CRITIC_AGENT_NAMES = ["critic-mistral-small", "critic-glm-flash", "critic-deepseek-flash"]

# Every key a rendered agent file may hold. Each is a Vibe setting: the
# top-level ones are fields of Vibe's config schema (vibe/core/config/
# vibe_schema.py) or the agent profile's own keys, and #168 loaded agent files
# holding them under VIBE_STRICT_CONFIG=1, which refuses any setting Vibe does
# not use. A key outside these sets is a typo the strict loader would refuse.
# `safety`, `session_logging` and a per-tool `permission` are absent: Vibe 3.1
# refuses each of those in an agent file and names it on every launch (#1117).
PROFILE_KEYS = {"display_name", "description"}
SETTING_KEYS = {
    "active_model",
    "enabled_tools",
    "enabled_skills",
    "outside_workdir",
    "enable_mcp",
    "enable_subagents",
    "include_project_context",
    "tools",
    "models",
}
MODEL_KEYS = {"name", "provider", "alias", "input_price", "output_price", "cached_input_price", "thinking"}


def _registry() -> dict:
    return yaml.safe_load((KIT_ROOT / "registry" / "estate-tooling.yaml").read_text())


def _skill(data: dict, name: str) -> dict:
    return next(s for s in data["local_skills"] if s["name"] == name)


def _critics(data: dict) -> list[dict]:
    return [a for a in data["vibe_critic_agents"] if a["surfaces"]]


def _agent_file(name: str) -> dict:
    return tomllib.loads((KIT_ROOT / AGENTS_DIR / f"{name}.toml").read_text())


@pytest.fixture(scope="module")
def macos_run(tmp_path_factory: pytest.TempPathFactory) -> Run:
    return setup_run(tmp_path_factory.mktemp("critique-macos"), "Darwin")


@pytest.fixture(scope="module")
def check_run(tmp_path_factory: pytest.TempPathFactory) -> Run:
    return setup_run(tmp_path_factory.mktemp("critique-check"), "Darwin", args=("--check",))


# ---------------------------------------------------------------------------
# The skills
# ---------------------------------------------------------------------------


def test_the_shared_critique_skill_is_declared_for_every_agent() -> None:
    skill = _skill(_registry(), "critique")
    assert skill["path"] == "skills/workstation/critique"
    assert set(skill["agents"]) == EVERY_AGENT
    assert skill["surfaces"] == ["workstation"]
    assert "pending" not in skill


def test_critique_spec_is_declared_for_every_agent() -> None:
    skill = _skill(_registry(), "review-spec")
    assert skill["path"] == "skills/workstation/review-spec"
    assert set(skill["agents"]) == EVERY_AGENT
    assert skill["surfaces"] == ["workstation"]


def test_critique_stats_is_declared_for_every_agent_and_built() -> None:
    skill = _skill(_registry(), "critique-stats")
    assert skill["path"] == "skills/workstation/critique-stats"
    assert set(skill["agents"]) == EVERY_AGENT
    assert skill["surfaces"] == ["workstation"]
    assert "pending" not in skill
    assert (KIT_ROOT / skill["path"] / "SKILL.md").is_file()


def test_setup_installs_critique_stats_beside_the_shared_skill_in_every_agent_home(macos_run: Run) -> None:
    """The skill finds the runner at ../critique/critique, so both land side by side."""
    source = KIT_ROOT / "skills" / "workstation" / "critique-stats" / "SKILL.md"
    homes = (".claude", ".codex", ".vibe", ".vibe-private", ".gemini/config", ".gemini/antigravity-cli")
    for home in homes:
        skills = macos_run.home / home / "skills"
        assert (skills / "critique-stats" / "SKILL.md").read_bytes() == source.read_bytes(), home
        assert (skills / "critique-stats" / ".." / "critique" / "critique").is_file(), home


def test_routing_carries_the_stats_thresholds() -> None:
    """/critique-stats reads its thresholds from routing and never writes them."""
    assert json.loads(ROUTING.read_text())["stats"] == {"min_adjudicated_findings": 20, "removal_features": 3}


def test_the_shared_skill_carries_the_runner_prompts_lenses_schema_and_routing() -> None:
    root = KIT_ROOT / "skills" / "workstation" / "critique"
    for path in (
        "SKILL.md",
        "critique",
        "routing.json",
        "prompts/preamble.md",
        "prompts/triage.md",
        "roles/spec-redteam.md",
        "lenses/fidelity.md",
        "schemas/finding.schema.json",
    ):
        assert (root / path).is_file(), path


def test_setup_copies_the_whole_critique_skill_into_every_agent_home(macos_run: Run) -> None:
    source = KIT_ROOT / "skills" / "workstation" / "critique"
    want = sorted(p.relative_to(source).as_posix() for p in source.rglob("*") if p.is_file())
    homes = (".claude", ".codex", ".vibe", ".vibe-private", ".gemini/config", ".gemini/antigravity-cli")
    for home in homes:
        dest = macos_run.home / home / "skills" / "critique"
        got = sorted(p.relative_to(dest).as_posix() for p in dest.rglob("*") if p.is_file())
        assert got == want, home
        assert (dest / "critique").read_bytes() == (source / "critique").read_bytes(), home


def test_critique_spec_is_built_so_it_is_no_longer_pending() -> None:
    skill = _skill(_registry(), "review-spec")
    assert "pending" not in skill
    assert (KIT_ROOT / skill["path"] / "SKILL.md").is_file()


def test_setup_installs_critique_spec_beside_the_shared_skill_in_every_agent_home(macos_run: Run) -> None:
    """The skill finds the runner at ../critique/critique, so both land side by side."""
    source = KIT_ROOT / "skills" / "workstation" / "review-spec" / "SKILL.md"
    homes = (".claude", ".codex", ".vibe", ".vibe-private", ".gemini/config", ".gemini/antigravity-cli")
    for home in homes:
        skills = macos_run.home / home / "skills"
        assert (skills / "review-spec" / "SKILL.md").read_bytes() == source.read_bytes(), home
        assert (skills / "review-spec" / ".." / "critique" / "critique").is_file(), home
    assert "review-spec: not built yet" not in macos_run.stdout


def test_check_tickets_is_declared_for_every_agent_and_built() -> None:
    skill = _skill(_registry(), "review-tickets")
    assert skill["path"] == "skills/workstation/review-tickets"
    assert set(skill["agents"]) == EVERY_AGENT
    assert skill["surfaces"] == ["workstation"]
    assert "pending" not in skill
    assert (KIT_ROOT / skill["path"] / "SKILL.md").is_file()


def test_check_tickets_says_it_applies_after_to_tickets_and_before_the_first_implement() -> None:
    text = skill_text(KIT_ROOT / "skills" / "workstation" / "review-tickets" / "SKILL.md")
    front = yaml.safe_load(text.split("---")[1])
    assert front["name"] == "review-tickets"
    assert front["description"].startswith("Use after /to-tickets and before the first /implement.")


def test_setup_installs_check_tickets_beside_the_shared_skill_in_every_agent_home(macos_run: Run) -> None:
    """The skill finds the runner at ../critique/critique, so both land side by side."""
    source = KIT_ROOT / "skills" / "workstation" / "review-tickets" / "SKILL.md"
    homes = (".claude", ".codex", ".vibe", ".vibe-private", ".gemini/config", ".gemini/antigravity-cli")
    for home in homes:
        skills = macos_run.home / home / "skills"
        assert (skills / "review-tickets" / "SKILL.md").read_bytes() == source.read_bytes(), home
        assert (skills / "review-tickets" / ".." / "critique" / "critique").is_file(), home


def test_shipped_routing_defines_the_tickets_stage() -> None:
    tickets = json.loads(ROUTING.read_text())["stages"]["tickets"]
    assert [(s["client"], s["role"], s["lenses"], s["max_price_usd"], s["time_limit_s"]) for s in tickets["base"]] == [
        ("opencode-paid-deepseek-flash", "ticket-linter", ["testability"], 3, 900)
    ]
    assert [(s["client"], s["role"], s["lenses"], s["max_price_usd"], s["time_limit_s"]) for s in tickets["deep"]] == [
        ("opencode-paid-glm-flash", "ticket-linter", ["simplicity"], 3, 900)
    ]
    assert tickets["ticket_size"] == {"max_modules": 5, "max_criteria": 8}
    assert (KIT_ROOT / "skills" / "workstation" / "critique" / "roles" / "ticket-linter.md").is_file()


def _slots(stage: dict) -> list[str]:
    return [slot["client"] for roster in ("base", "deep") for slot in stage.get(roster, [])]


def test_shipped_routing_puts_opencode_critics_in_every_base_and_deep_slot() -> None:
    """Every stage's base and deep critics are OpenCode clients (or agy), spread over at least three model
    families, and no fallback reaches a Vibe login: the Vibe CLI runs only when routing names it."""
    routing = json.loads(ROUTING.read_text())
    clients = routing["clients"]
    for name, stage in routing["stages"].items():
        slots = _slots(stage)
        assert slots, name
        assert {clients[c]["kind"] for c in slots} <= {"opencode", "agy"}, f"{name} routes a Vibe login first: {slots}"
        families = [clients[c]["family"] for c in slots]
        assert len(set(families)) == len(families), f"{name} repeats a family: {families}"
        assert stage["distinct_families"] is True, name
    opencode = {name: c for name, c in clients.items() if c["kind"] == "opencode"}
    assert len({c["family"] for c in opencode.values()}) >= 3
    assert not [name for name, c in clients.items() if c["kind"] == "pi"], "a Pi critic is shipped"
    # Only the routes an OpenCode critic may use: never a Vibe plan account (litellm-vibe, litellm-vibe-study).
    providers = {"litellm-opencode-go", "litellm-vibe-api", "litellm-free", "opencode"}
    assert all(c["model"].split("/")[0] in providers for c in opencode.values())
    # A paid Flash critic falls back to Mistral Large, another OpenCode client, when its family is barred or its
    # route is limited.
    for name in ("opencode-paid-mistral-small", "opencode-paid-glm-flash", "opencode-paid-deepseek-flash"):
        behind = routing["fallbacks"].get(name, [])
        assert all(clients[c]["kind"] == "opencode" for c in behind), f"{name} falls back off OpenCode: {behind}"
    assert not [c for names in routing["fallbacks"].values() for c in names if clients[c]["kind"] == "vibe"]
    assert any(clients[c]["kind"] == "agy" for stage in routing["stages"].values() for c in _slots(stage))


def test_every_opencode_client_names_its_data_scope_and_no_public_one_leads_a_slot() -> None:
    """A free model is for public material alone, so a client on one never reviews a private repository, and a
    public client only ever sits behind another client as a fallback or in a free roster."""
    routing = json.loads(ROUTING.read_text())
    leading = {c for stage in routing["stages"].values() for c in _slots(stage)}
    public = []
    for name, client in routing["clients"].items():
        if client["kind"] != "opencode":
            continue
        free = client["model"].startswith(("litellm-free/free/", "opencode/"))
        assert client["data_scope"] == ("public" if free else "any"), name
        assert client.get("free", False) is free, name
        if client["data_scope"] == "public":
            public.append(name)
            assert name not in leading, f"{name} is public-only and leads a slot"
    assert public, "no public-scope client is routed, so the data-scope bar has nothing to hold back"


def test_review_feature_is_declared_for_every_agent() -> None:
    skill = _skill(_registry(), "review-pr")
    assert skill["path"] == "skills/workstation/review-pr"
    assert set(skill["agents"]) == EVERY_AGENT
    assert skill["surfaces"] == ["workstation"]
    assert "pending" not in skill


def test_review_feature_says_it_applies_after_all_tickets_landed_and_before_the_pr() -> None:
    text = skill_text(KIT_ROOT / "skills" / "workstation" / "review-pr" / "SKILL.md")
    front = yaml.safe_load(text.split("---")[1])
    assert front["name"] == "review-pr"
    assert front["description"].startswith("Reviews the whole feature diff before the pull request;")


def test_setup_installs_review_feature_beside_the_shared_skill_in_every_agent_home(macos_run: Run) -> None:
    """The skill finds the runner at ../critique/critique, so both land side by side."""
    source = KIT_ROOT / "skills" / "workstation" / "review-pr" / "SKILL.md"
    homes = (".claude", ".codex", ".vibe", ".vibe-private", ".gemini/config", ".gemini/antigravity-cli")
    for home in homes:
        skills = macos_run.home / home / "skills"
        assert (skills / "review-pr" / "SKILL.md").read_bytes() == source.read_bytes(), home
        assert (skills / "review-pr" / ".." / "critique" / "critique").is_file(), home


def test_shipped_routing_defines_the_adr_review_stage_outside_the_antigravity_reserve() -> None:
    routing = json.loads(ROUTING.read_text())
    review = routing["stages"]["adr-review"]
    assert [(s["client"], s["max_price_usd"]) for s in review["base"]] == [
        ("opencode-paid-deepseek-flash", 1.5),
        ("agy-gemini-flash-high", 1.5),
    ]
    assert [s["client"] for s in review["deep"]] == ["opencode-paid-glm-flash"]
    assert review["depth_signals"]["thresholds"] == {"adrs": 10}
    assert review["depth_signals"]["risk_terms"] == routing["stages"]["spec"]["depth_signals"]["risk_terms"]
    assert "adr-review" not in routing["antigravity_quota"]["reserved_stages"]


# ---------------------------------------------------------------------------
# /critique-adrs (#249)
# ---------------------------------------------------------------------------


def _critique_adrs() -> str:
    return " ".join(skill_text(KIT_ROOT / "skills" / "workstation" / "critique-adrs" / "SKILL.md").split())


def _ruling_rows() -> dict[str, str]:
    """The ruling table's rows of /critique-adrs, finding cell to verdict cell."""
    text = skill_text(KIT_ROOT / "skills" / "workstation" / "critique-adrs" / "SKILL.md")
    table = text[text.index("| Finding | Verdict |") :].split("\n\n", 1)[0]
    rows = [line.strip("|").split(" | ") for line in table.splitlines()[2:]]
    return {cells[0].strip(): cells[1].strip() for cells in rows}


def test_critique_adrs_is_declared_for_every_agent_and_built() -> None:
    skill = _skill(_registry(), "critique-adrs")
    assert skill["path"] == "skills/workstation/critique-adrs"
    assert set(skill["agents"]) == EVERY_AGENT
    assert skill["surfaces"] == ["workstation"]
    assert "pending" not in skill
    assert (KIT_ROOT / skill["path"] / "SKILL.md").is_file()


def test_critique_adrs_loads_when_the_owner_asks_for_a_review_of_the_decision_log() -> None:
    text = skill_text(KIT_ROOT / "skills" / "workstation" / "critique-adrs" / "SKILL.md")
    front = yaml.safe_load(text.split("---")[1])
    assert front["name"] == "critique-adrs"
    assert front["description"].startswith("Use when the owner asks to review a repository's ADRs or decision log.")


def test_setup_installs_critique_adrs_beside_the_shared_skill_in_every_agent_home(macos_run: Run) -> None:
    """The skill finds the runner at ../critique/critique, so both land side by side."""
    source = KIT_ROOT / "skills" / "workstation" / "critique-adrs" / "SKILL.md"
    homes = (".claude", ".codex", ".vibe", ".vibe-private", ".gemini/config", ".gemini/antigravity-cli")
    for home in homes:
        skills = macos_run.home / home / "skills"
        assert (skills / "critique-adrs" / "SKILL.md").read_bytes() == source.read_bytes(), home
        assert (skills / "critique-adrs" / ".." / "critique" / "critique").is_file(), home


def test_critique_adrs_runs_the_adr_review_stage_on_every_record_or_the_named_ones() -> None:
    text = _critique_adrs()
    assert 'stage: "adr-review"' in text
    assert '`"adrs": [...]` when the owner named records' in text
    assert "With none, every record in `docs/adr/` is reviewed" in text
    assert "Never pass `flow`: a review run is its own flow." in text


def test_critique_adrs_accepts_the_supersede_links_the_packet_proves() -> None:
    row = next(verdict for finding, verdict in _ruling_rows().items() if "`replacement-unlinked`" in finding)
    assert row == "`accepted`: add the status and the links the packet proves"


def test_critique_adrs_asks_for_a_missing_alternative_cost_or_rationale_unless_the_packet_quotes_it() -> None:
    finding, verdict = next((f, v) for f, v in _ruling_rows().items() if "`no-rejected-alternative`" in f)
    for check in ("`no-rejected-alternative`", "`no-cost`", "`no-because`"):
        assert check in finding, check
    assert verdict.startswith("`needs-human`")
    assert "`accepted` only when another packet file quotes it" in verdict
    assert "Never write rationale yourself." in verdict


def test_critique_adrs_asks_about_two_readings_and_contradicting_records() -> None:
    rows = _ruling_rows()
    assert next(v for f, v in rows.items() if "`two-readings`" in f).startswith("`needs-human`")
    assert next(v for f, v in rows.items() if "`records-contradict`" in f).startswith("`needs-human`")


def test_critique_adrs_documents_the_severity_override_fields() -> None:
    """#217's format: a check written `- `id` (critical): ...` fixes its severity; a verdict may override it."""
    text = _critique_adrs()
    assert "A check written `` - `id` (critical): ... `` in its lens fixes its findings' severity" in text
    assert (
        "give the verdict `severity` (`critical`, `major` or `minor`) and `severity_reason`, "
        "a short slug like a `reason_code`"
    ) in text
    assert "`reason`, `reason_code`, `answered`, `severity` and `severity_reason` where they apply" in text


def test_critique_adrs_names_the_documents_only_hints_and_keeps_the_skipped_line() -> None:
    text = _critique_adrs()
    for code in ("`no-record-quote`", "`one-file-contradiction`", "`needs-tree`"):
        assert code in text, code
    assert "the run is **documents only**" in text
    assert "A documents-only run's summary names the checks it skipped" in text


def test_critique_adrs_drafts_a_superseding_record_only_from_the_owners_answer() -> None:
    text = _critique_adrs()
    assert "draft a new record that supersedes the old one, or an amending record" in text
    assert "write it only once they approve it" in text
    assert "stay byte for byte as they are" in text


def test_critique_adrs_runs_a_second_round_when_record_says_one_is_due() -> None:
    text = _critique_adrs()
    assert "When record says `second_round_due`" in text
    assert '`"previous_run_dir": <this run_dir>`' in text


def test_the_pipeline_readme_names_critique_adrs_for_the_adr_review_stage() -> None:
    readme = (KIT_ROOT / "skills" / "workstation" / "critique" / "README.md").read_text()
    row = next(line for line in readme.splitlines() if line.startswith("| `adr-review` |"))
    assert row.startswith("| `adr-review` | `/critique-adrs` |"), row
    assert "none yet" not in row


# /critique-adrs rewrites (#228)
# ---------------------------------------------------------------------------


def test_critique_adrs_runs_check_rewrite_after_the_editorial_edits() -> None:
    text = _critique_adrs()
    assert "check-rewrite" in text
    assert "byte-identical in exactly one rewritten file" in text
    assert "no rewritten file labels a decision sentence that is not an original one" in text
    assert "a split marks the original superseded by the split files" in text


def test_critique_adrs_labels_every_in_place_edit_with_a_kind_from_the_allowed_list() -> None:
    text = _critique_adrs()
    assert "the allowed list" in text
    kinds = ("`status-and-links`", "`broken-reference`", "`glossary-alignment`", "`reorder`", "`cited-fact`", "`split`")
    for kind in kinds:
        assert kind in text, kind
    assert "one line per edit" in text
    assert "its kind from the allowed list" in text


def test_critique_adrs_makes_a_change_outside_the_allowed_list_a_draft_never_an_in_place_edit() -> None:
    text = _critique_adrs()
    assert "A change outside the allowed list is never an in-place edit" in text
    assert "a draft superseding or amending ADR" in text
    assert "written from the owner's answer" in text


def test_critique_adrs_restores_the_original_text_of_a_failing_adr_and_asks_the_new_decision_question() -> None:
    text = _critique_adrs()
    assert "restore the original text of the record it names from the frozen packet" in text
    assert "the new-decision question" in text
    assert "a new decision or a mistake" in text


def test_critique_adrs_runs_adr_record_again_on_every_rewritten_adr() -> None:
    text = _critique_adrs()
    assert "`adr-record` runs again on every rewritten ADR" in text


# /critique-adrs cold read (#229)
# ---------------------------------------------------------------------------


def test_critique_adrs_runs_the_cold_read_after_check_rewrite_passes() -> None:
    text = _critique_adrs()
    assert "When check-rewrite passes, the cold read is the independent check on the rewrite" in text
    assert "sh <critique dir>/critique cold-read --input <file.json>" in text
    assert (
        "Its input is `run_dir` (this run's directory) and `files` (the rewritten ADRs, as repository paths)."
    ) in text
    assert (
        "compare each answer with the ADR's own decision sentence, its rejected alternatives and its revisit condition"
    ) in text


def test_critique_adrs_treats_a_wrong_or_missing_answer_as_an_omission() -> None:
    text = _critique_adrs()
    assert "The command does not judge the answers." in text
    assert "An answer that is wrong, and a missing one (listed in `missing`), is an omission" in text
    assert "A file reported `unavailable` is reported, never treated as a pass" in text


def test_critique_adrs_restores_the_adr_and_lists_it_in_the_report_on_an_omission() -> None:
    text = _critique_adrs()
    assert "restore that ADR's original text from the frozen packet" in text
    assert "a split also deletes the records the split created" in text
    assert "list the ADR in the report `record` writes in step 9" in text


def test_critique_adrs_says_the_cold_read_packet_holds_only_the_rewritten_adr_and_caps_it_at_three_cents() -> None:
    text = _critique_adrs()
    assert "holding only that rewritten ADR: no glossary, no other records, no tree, no spec" in text
    assert "capped at 0.03 USD per check" in text
    assert "its spend counts in the run's flow spend" in text


def test_shipped_routing_defines_the_cold_read_address_and_its_cap() -> None:
    """#881: the cold reader asks by gateway address, never through Vibe, capped at three cents a check."""
    cold_read = json.loads(ROUTING.read_text())["cold_read"]
    assert "client" not in cold_read
    assert (cold_read["address"], cold_read["public_address"]) == ("paid/qwen3.8-flash", "auto/deepseek-flash")
    assert cold_read["max_price_usd"] == 0.03
    assert isinstance(cold_read["time_limit_s"], int) and cold_read["time_limit_s"] > 0


def test_the_cold_reader_role_ships_beside_the_other_roles() -> None:
    assert (KIT_ROOT / "skills" / "workstation" / "critique" / "roles" / "cold-reader.md").is_file()


def test_shipped_routing_caps_the_repository_packet_at_adr_0004s_starting_limits() -> None:
    """#221: the phase-0 live check retunes these in routing, so the runner reads them from there."""
    packet = json.loads(ROUTING.read_text())["packet"]
    assert (packet["cap_bytes"], packet["facts_cap_bytes"], packet["window_lines"]) == (150 * 1024, 30 * 1024, 400)
    assert set(packet["exclude"]) == {"vendored", "generated", "lock"}
    assert "**/node_modules/**" in packet["exclude"]["vendored"]
    assert "**/package-lock.json" in packet["exclude"]["lock"]


def test_shipped_routing_caps_a_code_packets_repo_map_inside_the_packet_cap() -> None:
    """#254: tree/REPO-MAP.md has its own cap, counted inside the packet's."""
    packet = json.loads(ROUTING.read_text())["packet"]
    assert packet["repo_map_cap_bytes"] == 20 * 1024
    assert packet["repo_map_cap_bytes"] < packet["cap_bytes"]


def test_shipped_routing_caps_a_repository_packets_manifest_inside_the_packet_cap() -> None:
    """#256: past its own cap, tree/MANIFEST.tsv counts its least-ranked paths per directory."""
    packet = json.loads(ROUTING.read_text())["packet"]
    assert packet["manifest_cap_bytes"] == 30 * 1024
    assert packet["manifest_cap_bytes"] < packet["cap_bytes"]


def test_flow_reaches_the_review_stages_through_a_separate_entry_that_never_calls_one_due() -> None:
    flow = skill_text(KIT_ROOT / "skills" / "workstation" / "flow" / "SKILL.md")
    assert "| `/flow reviews` |" in flow
    entry = flow[flow.index("## /flow reviews") :]
    end = entry.find("\n## ", 1)
    entry = " ".join((entry if end < 0 else entry[:end]).split())
    assert "critique reviews" in entry
    assert "never due" in entry
    for field in ("stage", "run_id", "verdicts", "spent_usd"):
        assert f"`{field}`" in entry, field


def test_shipped_routing_defines_the_ticket_review_stage() -> None:
    review = json.loads(ROUTING.read_text())["stages"]["ticket-review"]
    # Two axes of the code review, each its own critic from its own family (#797): Spec and Standards.
    assert [(s["client"], s["role"], s["lenses"], s["max_price_usd"], s["time_limit_s"]) for s in review["base"]] == [
        ("agy-gemini-flash-high", "diff-reviewer", ["spec-conformance", "failure-modes", "security"], 1.5, 720),
        ("opencode-paid-glm-flash", "diff-reviewer", ["standards"], 1.5, 720),
    ]
    for lens in ("spec-conformance", "standards"):
        assert (KIT_ROOT / "skills" / "workstation" / "critique" / "lenses" / f"{lens}.md").is_file()
    assert [(s["client"], s["role"]) for s in review["deep"]] == [("opencode-paid-deepseek-flash", "diff-reviewer")]
    assert review["depth_signals"]["thresholds"] == {"changed_lines": 600, "risk_path_hits": 3}
    assert (KIT_ROOT / "skills" / "workstation" / "critique" / "roles" / "diff-reviewer.md").is_file()


def test_review_ticket_is_declared_for_every_agent() -> None:
    skill = _skill(_registry(), "review-implementation")
    assert skill["path"] == "skills/workstation/review-implementation"
    assert set(skill["agents"]) == EVERY_AGENT
    assert skill["surfaces"] == ["workstation"]
    assert "pending" not in skill


def test_review_ticket_says_it_applies_after_code_review_and_before_the_commit() -> None:
    text = skill_text(KIT_ROOT / "skills" / "workstation" / "review-implementation" / "SKILL.md")
    front = yaml.safe_load(text.split("---")[1])
    assert front["name"] == "review-implementation"
    assert front["description"].startswith("Reviews one ticket's staged change before its commit;")


def test_review_ticket_says_a_degraded_run_leaves_the_commit_blocked() -> None:
    """#259: a run in which no critic reported vouches for nothing, so its summary must not read as a pass."""
    text = skill_text(KIT_ROOT / "skills" / "workstation" / "review-implementation" / "SKILL.md")
    step = text.split("### 9. Return")[1]
    assert "**No critic reported, so the review is degraded**" in step
    assert "the commit gate stays shut" in step
    assert "another `/review-implementation` run in which a critic reports" in step


def test_setup_installs_review_ticket_beside_the_shared_skill_in_every_agent_home(macos_run: Run) -> None:
    """The skill finds the runner at ../critique/critique, so both land side by side."""
    source = KIT_ROOT / "skills" / "workstation" / "review-implementation" / "SKILL.md"
    homes = (".claude", ".codex", ".vibe", ".vibe-private", ".gemini/config", ".gemini/antigravity-cli")
    for home in homes:
        skills = macos_run.home / home / "skills"
        assert (skills / "review-implementation" / "SKILL.md").read_bytes() == source.read_bytes(), home
        assert (skills / "review-implementation" / ".." / "critique" / "critique").is_file(), home


def test_flow_is_declared_for_every_agent() -> None:
    skill = _skill(_registry(), "flow")
    assert skill["path"] == "skills/workstation/flow"
    assert set(skill["agents"]) == EVERY_AGENT
    assert skill["surfaces"] == ["workstation"]
    assert "pending" not in skill


def test_flow_loads_only_when_the_owner_asks_about_the_critique_pipeline() -> None:
    text = skill_text(KIT_ROOT / "skills" / "workstation" / "flow" / "SKILL.md")
    front = yaml.safe_load(text.split("---")[1])
    assert front["name"] == "flow"
    assert front["description"].startswith(
        "Use when the owner asks how the critique pipeline works, what to do next in it,"
        " or to set it up or check its budget."
    )


def test_flow_explain_reads_every_section_it_names_from_the_pipeline_readme() -> None:
    """/flow explain answers from skills/workstation/critique/README.md, so each section it names must be there."""
    flow = skill_text(KIT_ROOT / "skills" / "workstation" / "flow" / "SKILL.md")
    explain = flow[flow.index("## /flow explain") :]
    end = explain.find("\n## ", 1)
    explain = explain if end < 0 else explain[:end]
    assert "../critique/README.md" in explain
    named = set(re.findall(r"`(## [^`]+)`", explain))
    assert len(named) == 6, named
    readme = (KIT_ROOT / "skills" / "workstation" / "critique" / "README.md").read_text()
    headings = {line for line in readme.splitlines() if line.startswith("## ")}
    assert named <= headings, named - headings


@pytest.mark.parametrize("skill", ["flow", "review-spec", "review-grill"])
def test_the_opt_in_names_the_history_permission_and_says_it_is_off_by_default(skill: str) -> None:
    """The allowlist entry's history permission (commit messages, issue text) is off until the owner turns it on."""
    text = " ".join(skill_text(KIT_ROOT / "skills" / "workstation" / skill / "SKILL.md").split())
    assert "history permission" in text, skill
    assert "off by default" in text, skill
    assert '"history": true' in text, skill


REFUTING_SKILLS = [
    "review-grill",
    "review-spec",
    "review-tickets",
    "review-implementation",
    "review-pr",
    "critique-adrs",
]


@pytest.mark.parametrize("skill", REFUTING_SKILLS)
def test_the_stage_skill_runs_the_refute_round_right_after_its_verdicts(skill: str) -> None:
    """#224: refute comes after the ruling and before any fix, follow-up or owner question."""
    text = skill_text(KIT_ROOT / "skills" / "workstation" / skill / "SKILL.md")
    headings = [line for line in text.splitlines() if line.startswith("### ")]
    numbers = [int(re.match(r"### (\d+)\. ", h).group(1)) for h in headings]
    assert numbers == list(range(1, len(headings) + 1)), headings
    refute = next(i for i, h in enumerate(headings) if h.endswith(". Refute"))
    assert "Rule on every finding" in headings[refute - 1], headings
    assert "|refute|" in text, "the command line names refute"
    assert "run refute with `--input <run_dir>/verdicts.json`" in " ".join(text.split())


@pytest.mark.parametrize("skill", REFUTING_SKILLS)
def test_the_stage_skill_says_how_the_refute_round_changes_a_verdict(skill: str) -> None:
    text = " ".join(skill_text(KIT_ROOT / "skills" / "workstation" / skill / "SKILL.md").split())
    assert '`rejected` with `reason_code: "refuted"`' in text, skill
    assert "- `downgrade`:" in text, skill
    assert "A skipped refute is reported, not retried" in text, skill
    assert "`Refute skipped: <finding_id> (<reason_code>)`" in text, skill


def test_the_pipeline_readme_names_every_stage_and_lens_it_explains() -> None:
    readme = (KIT_ROOT / "skills" / "workstation" / "critique" / "README.md").read_text()
    for stage in json.loads(ROUTING.read_text())["stages"]:
        assert f"| `{stage}` |" in readme, stage
    for lens in (KIT_ROOT / "skills" / "workstation" / "critique" / "lenses").glob("*.md"):
        assert f"- `{lens.stem}`:" in readme, lens.stem


def test_setup_installs_flow_beside_the_shared_skill_in_every_agent_home(macos_run: Run) -> None:
    """The skill finds the runner at ../critique/critique, so both land side by side."""
    source = KIT_ROOT / "skills" / "workstation" / "flow" / "SKILL.md"
    homes = (".claude", ".codex", ".vibe", ".vibe-private", ".gemini/config", ".gemini/antigravity-cli")
    for home in homes:
        skills = macos_run.home / home / "skills"
        assert (skills / "flow" / "SKILL.md").read_bytes() == source.read_bytes(), home
        assert (skills / "flow" / ".." / "critique" / "critique").is_file(), home
        assert (skills / "flow" / ".." / "build-tracker" / "build-tracker").is_file(), home


# ---------------------------------------------------------------------------
# /flow and the build tracker (#273)
# ---------------------------------------------------------------------------


def _flow_text() -> str:
    return skill_text(KIT_ROOT / "skills" / "workstation" / "flow" / "SKILL.md")


def _flow_part(heading: str) -> str:
    """From `heading` to the next heading of the same or a higher level, on one line."""
    text = _flow_text()
    start = text.index(heading)
    level = len(heading) - len(heading.lstrip("#"))
    rest = text[start + len(heading) :]
    end = re.search(rf"\n#{{1,{level}}} ", rest)
    part = text[start:] if end is None else text[start : start + len(heading) + end.start()]
    return " ".join(part.split())


def test_flow_refreshes_the_build_tracker_before_it_reports() -> None:
    text = _flow_text()
    flow = text[text.index("## /flow\n") : text.index("## /flow finish")]
    headings = re.findall(r"^### (\d+)\. (.+)$", flow, re.M)
    assert headings == [
        ("1", "Find the feature"),
        ("2", "Read the state"),
        ("3", "Refresh the build tracker"),
        ("4", "Report"),
        ("5", "Act on the answer"),
    ], headings


def test_flow_refreshes_the_build_tracker_for_a_feature_in_implementation_or_finishing() -> None:
    step = _flow_part("### 3. Refresh the build tracker")
    assert "its `phase` is `implementation` or `finishing`" in step
    assert "`../build-tracker/build-tracker`" in step
    assert "build-tracker refresh --spec '<state.spec>' --landed '<id>' ..." in step
    assert "one `--landed` per ticket of `state.tickets` whose `landed` is true" in step
    assert "`refresh` runs `init` when the spec has no build tracker state yet, and `sync` when it has one" in step
    assert "it marks each landed ticket `merged`, renders the page" in step
    assert "the Artifact tool with `page` as its file path" in step
    assert "In planning, or for a draft, skip this step" in step
    assert re.search(r"Done when\b", step)


def test_flow_never_reads_the_build_trackers_state_to_rebuild_flow_state() -> None:
    step = _flow_part("### 3. Refresh the build tracker")
    assert "It never reads the build tracker's state file to rebuild flow state" in step
    assert "the flow state and the issue tracker stay its only sources" in step


def test_flow_reports_the_build_tracker_on_a_build_tracker_line() -> None:
    report = _flow_text().split("### 4. Report", 1)[1].split("### 5.", 1)[0]
    template = re.search(r"```\n(.*?)```", report, re.S)
    assert template, "the report is one fenced block"
    lines = template.group(1).splitlines()
    assert lines[lines.index(next(line for line in lines if line.startswith("Tickets:"))) + 1] == (
        "Build tracker: <page address or path>"
    ), lines
    assert len(lines) <= 8, "the report stays within about eight lines"
    assert "- **Build tracker**: during implementation and finishing only" in " ".join(report.split())
    step = _flow_part("### 3. Refresh the build tracker")
    assert "When `refresh` fails, the line gives its `code` and `message`" in step
    assert "when the republish fails, the page path and what failed" in step


def test_flow_never_calls_the_build_tracker_tracker_alone() -> None:
    """ "Tracker" alone means the issue tracker (CONTEXT.md)."""
    assert re.findall(r"(?<!Build )(?<!build )\bTracker\b", _flow_text()) == []


def test_flow_finish_renders_the_build_tracker_once_the_gate_passes() -> None:
    finish = _flow_part("## /flow finish")
    assert "refresh the build tracker as step 3 of `/flow` says" in finish
    assert "Once the gate passes, that is the build's last render" in finish
    assert "the Build tracker line" in finish


def test_a_no_critique_build_gets_the_build_tracker_too() -> None:
    plain = _flow_part("## /flow no-critique")
    assert "refresh the build tracker and report as `/flow` does (its steps 3 and 4)" in plain
    assert "a feature built without critique gets its build tracker too" in plain


def test_flow_refreshes_again_whenever_it_reports_again() -> None:
    act = _flow_part("### 5. Act on the answer")
    assert act.count("refresh and report again (steps 3 and 4)") == 2
    assert "refresh and report as `/flow` does (steps 3 and 4)" in _flow_part("## /flow finish")


def test_a_pending_skill_is_skipped_with_a_notice_not_a_failure(macos_run: Run) -> None:
    """Until a pending skill's directory exists, setup says so and carries on."""
    for skill in (s for s in _registry()["local_skills"] if s.get("pending")):
        name = skill["name"]
        assert f"{name}: not built yet" in macos_run.stdout, name
        assert name not in macos_run.stderr, name
        assert not (macos_run.home / ".claude" / "skills" / name).exists(), name


def test_a_pending_skill_installs_once_its_directory_exists() -> None:
    """The copy is rendered in full; only a missing SKILL.md turns it into a notice."""
    data = _registry()
    skill = _skill(data, "review-spec")
    skill["path"] = "skills/no-such-skill"
    skill["pending"] = "https://github.com/JorisJonkers-dev/agent-kit/issues/177"
    script = render_registry.render_setup_script(data)
    block = script[script.index('src="${KIT_ROOT}/skills/no-such-skill"') :]
    block = block[: block.index("\nfi\n")]
    assert (
        'log "review-spec: not built yet (https://github.com/JorisJonkers-dev/agent-kit/issues/177); skipped"'
    ) in block
    assert "fail " not in block.split("else", 1)[0]
    assert 'dest="${CLAUDE_HOME}/skills/review-spec"' in block


def test_a_pending_skill_that_now_exists_must_drop_pending() -> None:
    data = _registry()
    skill = _skill(data, "review-spec")
    skill["path"] = "skills/workstation/critique"
    skill["pending"] = "https://github.com/JorisJonkers-dev/agent-kit/issues/177"
    with pytest.raises(render_registry.RegistryError, match="drop pending"):
        render_registry.validate(data)


def test_a_missing_skill_that_is_not_pending_is_refused() -> None:
    data = _registry()
    skill = _skill(data, "review-spec")
    skill.pop("pending", None)
    skill["path"] = "skills/no-such-skill"
    with pytest.raises(render_registry.RegistryError, match=re.escape("has no SKILL.md")):
        render_registry.validate(data)


def test_pending_must_name_the_issue_that_builds_the_skill() -> None:
    data = _registry()
    skill = _skill(data, "review-spec")
    skill["path"] = "skills/no-such-skill"
    skill["pending"] = "soon"
    with pytest.raises(render_registry.RegistryError, match="pending must be"):
        render_registry.validate(data)


# ---------------------------------------------------------------------------
# The runner bundle's pin
# ---------------------------------------------------------------------------


def _validator():
    spec = importlib.util.spec_from_file_location("validate_manifest", KIT_ROOT / "scripts" / "validate_manifest.py")
    assert spec and spec.loader
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def _manifest() -> dict:
    return yaml.safe_load((KIT_ROOT / "manifest.yaml").read_text())


def test_the_critique_runner_is_pinned_in_the_manifest() -> None:
    files = {f["path"]: f for f in _manifest()["critique"]["files"]}
    runner = files["skills/workstation/critique/critique"]
    assert runner["mode"] == "0755"
    for path, entry in files.items():
        digest = hashlib.sha256((KIT_ROOT / path).read_bytes()).hexdigest()
        assert entry["sha256"] == digest, f"{path}: update manifest.yaml critique.files"


def test_the_manifest_pins_every_file_the_skill_ships_but_its_skill_md() -> None:
    _validator().validate_critique(_manifest())


def test_a_runner_file_missing_from_the_pin_fails_validation() -> None:
    manifest = copy.deepcopy(_manifest())
    manifest["critique"]["files"] = [
        f for f in manifest["critique"]["files"] if f["path"] != "skills/workstation/critique/routing.json"
    ]
    with pytest.raises(AssertionError, match=re.escape("critique.files mismatch")):
        _validator().validate_critique(manifest)


# ---------------------------------------------------------------------------
# The critic agents in the registry
# ---------------------------------------------------------------------------


def test_one_critic_agent_is_declared_per_vibe_critic_client() -> None:
    """The Vibe clients: Mistral Small, GLM Flash and DeepSeek Flash (reviews default to Flash-class)."""
    names = {a["name"] for a in _critics(_registry())}
    assert names == {"critic-mistral-small", "critic-glm-flash", "critic-deepseek-flash"}


def test_every_vibe_client_in_routing_names_a_declared_agent() -> None:
    routing = json.loads(ROUTING.read_text())
    declared = {a["name"] for a in _critics(_registry())}
    agents = {c["agent"] for c in routing["clients"].values() if c["kind"] == "vibe"}
    assert agents, "routing has no Vibe client, so this test proves nothing"
    assert agents <= declared


def test_every_vibe_client_in_routing_names_the_model_its_agent_pins() -> None:
    """#178: routing's `model` is informational, so it must say what the agent really calls."""
    routing = json.loads(ROUTING.read_text())
    clients = {name: c for name, c in routing["clients"].items() if c["kind"] == "vibe"}
    assert clients, "routing has no Vibe client, so this test proves nothing"
    for name, client in clients.items():
        (model,) = _agent_file(client["agent"])["models"]
        assert client["model"] == model["name"], name


def test_the_triage_model_is_asked_by_gateway_address_not_through_vibe() -> None:
    """#881: triage asks Qwen on Go for a private repository and DeepSeek flash for a public one, under a $0.03 cap."""
    model = json.loads(ROUTING.read_text())["triage"]["model"]
    assert "client" not in model
    assert (model["address"], model["public_address"]) == ("paid/qwen3.8-flash", "auto/deepseek-flash")
    assert model["max_price_usd"] == 0.03
    assert model["time_limit_s"] == 60


def test_every_critic_agent_is_a_generated_artifact() -> None:
    data = _registry()
    rendered = render_registry.artifacts(data)
    for agent in _critics(data):
        assert AGENTS_DIR / f"{agent['name']}.toml" in rendered, agent["name"]


@pytest.mark.parametrize("field", ["input_price", "output_price"])
def test_a_critic_agent_without_a_real_price_is_refused(field: str) -> None:
    """Vibe computes cost from these prices, so 0 would make every price cap a no-op."""
    data = _registry()
    data["vibe_critic_agents"][0][field] = 0
    with pytest.raises(render_registry.RegistryError, match=field):
        render_registry.validate(data)


def test_a_critic_agent_must_be_named_critic_something() -> None:
    data = _registry()
    data["vibe_critic_agents"][0]["name"] = "mistral-large"
    with pytest.raises(render_registry.RegistryError, match="critic-"):
        render_registry.validate(data)


def test_a_critic_agent_with_an_unknown_key_is_refused() -> None:
    """The isolation settings are the renderer's, not each entry's to change."""
    data = _registry()
    data["vibe_critic_agents"][0]["enable_mcp"] = True
    with pytest.raises(render_registry.RegistryError, match="enable_mcp"):
        render_registry.validate(data)


def test_a_critic_agent_is_only_for_the_workstation() -> None:
    data = _registry()
    data["vibe_critic_agents"][0]["surfaces"] = ["workstation", "hermes"]
    with pytest.raises(render_registry.RegistryError, match="surfaces"):
        render_registry.validate(data)


# ---------------------------------------------------------------------------
# The agent files
# ---------------------------------------------------------------------------


@pytest.mark.parametrize("name", CRITIC_AGENT_NAMES)
def test_each_agent_file_can_only_read_and_search_inside_its_working_directory(name: str) -> None:
    """``read_file`` and the runner's search server's tools (ADR-0006), nothing else.

    MCP is the runner's to switch per launch, so the file leaves ``enable_mcp``
    unset: off for a critic that reads alone, on with the runner's server as the
    one live server for a critic that searches. It sets no tool permission:
    Vibe 3.1 refuses one an agent sets, and the launch's approval policy is what
    lets a search call run.
    """
    doc = _agent_file(name)
    assert doc["enabled_tools"] == ["read_file", "packet_grep", "packet_list", "packet_symbol"]
    assert "tools" not in doc
    assert doc["outside_workdir"] == "deny"
    assert "enable_mcp" not in doc
    assert "mcp_servers" not in doc
    assert doc["enable_subagents"] is False
    assert doc["include_project_context"] is False


@pytest.mark.parametrize("name", CRITIC_AGENT_NAMES)
def test_each_agent_file_pins_its_own_priced_model(name: str) -> None:
    entry = next(a for a in _registry()["vibe_critic_agents"] if a["name"] == name)
    doc = _agent_file(name)
    (model,) = doc["models"]
    assert doc["active_model"] == model["alias"] == name
    assert model["name"] == entry["model"]
    assert model["provider"] == "mistral"
    assert model["input_price"] == entry["input_price"] > 0
    assert model["output_price"] == entry["output_price"] > 0


def test_the_prices_are_mistrals_published_ones() -> None:
    """docs.mistral.ai/inference/pricing, read 2026-11-01, in USD per million tokens.

    The model is the id the API takes, never the personal home's alias: the
    live check of #178 saw `mistral-large-4-0-3` (an alias) rejected with
    `Status 400 ... Invalid model`, and the alias resolve to `mistral-large-4-0`.
    """
    prices = {a["name"]: (a["model"], a["input_price"], a["output_price"]) for a in _critics(_registry())}
    assert prices == {
        "critic-mistral-small": ("mistral-small-latest", 0.15, 0.6),
        "critic-glm-flash": ("zai-glm-5-3-flash", 0.15, 0.5),
        "critic-deepseek-flash": ("deepseek-v4-1-flash-1017", 0.3, 1.2),
    }


@pytest.mark.parametrize("name", CRITIC_AGENT_NAMES)
def test_every_key_in_an_agent_file_is_a_vibe_setting(name: str) -> None:
    doc = _agent_file(name)
    assert set(doc) <= PROFILE_KEYS | SETTING_KEYS, set(doc) - PROFILE_KEYS - SETTING_KEYS
    for model in doc["models"]:
        assert set(model) <= MODEL_KEYS, set(model) - MODEL_KEYS


@pytest.mark.parametrize("name", CRITIC_AGENT_NAMES)
def test_an_agent_file_sets_nothing_vibe_31_refuses_the_agent(name: str) -> None:
    """Vibe 3.1 keeps neither `safety`, `session_logging` nor a tool permission in an agent file.

    It refuses each of them, names the agent and the key on every launch, and
    runs the approval policy instead, which the gateway passes as
    `auto-approve`.
    """
    text = (KIT_ROOT / AGENTS_DIR / f"{name}.toml").read_text()
    doc = tomllib.loads(text)
    assert not {"safety", "session_logging"} & set(doc)
    assert all("permission" not in settings for settings in doc.get("tools", {}).values())


def test_no_agent_file_makes_itself_vibes_default_agent() -> None:
    for agent in _critics(_registry()):
        assert "default_agent" not in _agent_file(agent["name"])
    assert "default_agent" not in render_registry.render_setup_script(_registry())


def test_a_file_left_over_from_a_retired_agent_is_a_stale_artifact(tmp_path: Path) -> None:
    data = _registry()
    for relative, (content, _mode) in render_registry.artifacts(data).items():
        (tmp_path / relative).parent.mkdir(parents=True, exist_ok=True)
        (tmp_path / relative).write_text(content)
    assert render_registry.stale_artifacts(data, tmp_path) == []
    (tmp_path / AGENTS_DIR / "critic-gone.toml").write_text("active_model = 'x'\n")
    assert render_registry.stale_artifacts(data, tmp_path) == [str(AGENTS_DIR / "critic-gone.toml")]


# ---------------------------------------------------------------------------
# What a setup run installs
# ---------------------------------------------------------------------------


def test_setup_installs_every_critic_agent_into_the_shared_vibe_home(macos_run: Run) -> None:
    for agent in _critics(_registry()):
        name = agent["name"]
        installed = macos_run.home / ".vibe" / "agents" / f"{name}.toml"
        assert installed.read_text() == (KIT_ROOT / AGENTS_DIR / f"{name}.toml").read_text(), name
        assert f"Vibe critic agent {name} -> " in macos_run.stdout


# Mistral bills cached prompt tokens at 10% of the input price
# (docs.mistral.ai/studio/conversations/advanced/prompt-caching, read 2026-11-02).
CACHED_INPUT_PRICES = {
    "critic-mistral-small": 0.015,
    "critic-glm-flash": 0.015,
    "critic-deepseek-flash": 0.03,
}


@pytest.mark.parametrize("name", CRITIC_AGENT_NAMES)
def test_setup_installs_each_critic_model_with_its_cached_price(macos_run: Run, name: str) -> None:
    """#261: without a cached price Vibe bills every cached token at the full rate, so its estimate and its
    --max-price stop ran about three times what Mistral charged."""
    installed = tomllib.loads((macos_run.home / ".vibe" / "agents" / f"{name}.toml").read_text())
    (model,) = installed["models"]
    assert model["cached_input_price"] == CACHED_INPUT_PRICES[name]
    assert model["cached_input_price"] == pytest.approx(model["input_price"] / 10)


def test_every_vibe_client_in_routing_has_its_agents_prices() -> None:
    """The runner prices a launch from routing, Vibe from the agent file; the two must agree."""
    routing = json.loads(ROUTING.read_text())
    clients = {name: c for name, c in routing["clients"].items() if c["kind"] == "vibe"}
    assert clients, "routing has no Vibe client, so this test proves nothing"
    for name, client in clients.items():
        (model,) = _agent_file(client["agent"])["models"]
        assert client["prices"] == {
            "input": model["input_price"],
            "cached_input": model["cached_input_price"],
            "output": model["output_price"],
        }, name


def test_setup_never_puts_a_critic_agent_into_vibe_privates_home(macos_run: Run) -> None:
    private = macos_run.home / ".vibe-private"
    assert private.is_dir(), "the run never built vibe-private's home, so this test proves nothing"
    assert not list(private.rglob("critic-*"))


def test_setup_adds_nothing_for_critics_to_antigravity(macos_run: Run) -> None:
    gemini = macos_run.home / ".gemini"
    assert (gemini / "config" / "mcp_config.json").is_file(), "the run never built Antigravity's surface"
    assert not list(gemini.rglob("critic-*"))
    for path in gemini.rglob("*"):
        if path.is_file() and "skills" not in path.relative_to(gemini).parts:
            assert "critic-" not in path.read_text(errors="ignore"), path


def test_a_check_run_installs_no_critic_agent(check_run: Run) -> None:
    assert not (check_run.home / ".vibe" / "agents").exists()
    assert "would write" in check_run.stdout and "critic-glm-flash.toml" in check_run.stdout


def _critic_step(data: dict) -> str:
    script = render_registry.render_setup_script(data)
    start = script.index("_vibe_critic_agents() {")
    return script[start : script.index("\n}\n", start) + 3]


def _run_critic_step(tmp_path: Path, data: dict, *, check: bool = False) -> subprocess.CompletedProcess[str]:
    kit = tmp_path / "kit"
    for relative, (content, _mode) in render_registry.artifacts(data).items():
        if relative.parent == AGENTS_DIR:
            (kit / relative).parent.mkdir(parents=True, exist_ok=True)
            (kit / relative).write_text(content)
    stubs = 'ok() { echo "ok $*"; }\nlog() { echo "log $*"; }\nfail() { echo "fail $*"; }\n'
    body = (
        f'CHECK_ONLY={1 if check else 0}\nKIT_ROOT="{kit}"\n{stubs}{_critic_step(data)}\n'
        f'_vibe_critic_agents "{tmp_path}/vibe"\n'
    )
    return subprocess.run(["bash", "-c", body], capture_output=True, text=True, check=False)


def test_a_retired_critic_agent_is_removed_from_the_shared_home(tmp_path: Path) -> None:
    data = _registry()
    data["vibe_critic_agents"][0]["surfaces"] = []
    retired = data["vibe_critic_agents"][0]["name"]
    agents = tmp_path / "vibe" / "agents"
    agents.mkdir(parents=True)
    (agents / f"{retired}.toml").write_text("stale\n")
    result = _run_critic_step(tmp_path, data)
    assert result.returncode == 0, result.stderr
    assert not (agents / f"{retired}.toml").exists()
    assert f"removed retired Vibe critic agent {retired}" in result.stdout


def test_the_owners_own_vibe_agents_are_left_alone(tmp_path: Path) -> None:
    agents = tmp_path / "vibe" / "agents"
    agents.mkdir(parents=True)
    (agents / "mine.toml").write_text('display_name = "Mine"\n')
    result = _run_critic_step(tmp_path, _registry())
    assert result.returncode == 0, result.stderr
    assert (agents / "mine.toml").read_text() == 'display_name = "Mine"\n'


def test_a_rerun_replaces_an_edited_critic_agent(tmp_path: Path) -> None:
    """The agent file is declared: a hand edit that, say, adds bash is undone."""
    agents = tmp_path / "vibe" / "agents"
    agents.mkdir(parents=True)
    (agents / "critic-glm-flash.toml").write_text('enabled_tools = ["read_file", "bash"]\n')
    assert _run_critic_step(tmp_path, _registry()).returncode == 0
    expected = (KIT_ROOT / AGENTS_DIR / "critic-glm-flash.toml").read_text()
    assert (agents / "critic-glm-flash.toml").read_text() == expected


def test_setup_installs_the_critic_agents_only_into_the_shared_home() -> None:
    script = render_registry.render_setup_script(_registry())
    calls = [line.strip() for line in script.splitlines() if line.strip().startswith("_vibe_critic_agents ")]
    assert calls == ['_vibe_critic_agents "${VIBE_HOME}"']


# ---------------------------------------------------------------------------
# Model sync leaves the agents' own model entries alone
# ---------------------------------------------------------------------------


def _sync_module():
    spec = importlib.util.spec_from_file_location("vibe_sync_models", KIT_ROOT / "scripts" / "vibe-sync-models.py")
    assert spec and spec.loader
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def test_model_sync_never_rewrites_a_critic_agents_model_entry(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """Sync writes config.toml alone, under aliases Mistral's API names, never critic-*."""
    monkeypatch.setenv("HOME", str(tmp_path))
    home = tmp_path / ".vibe"
    agents = home / "agents"
    agents.mkdir(parents=True)
    installed = agents / "critic-mistral-small.toml"
    installed.write_text((KIT_ROOT / AGENTS_DIR / "critic-mistral-small.toml").read_text())
    before = installed.read_bytes()
    sync = _sync_module()
    entries = sync.wanted(
        [
            {
                "id": "mistral-large-4-0-3",
                "name": "mistral-large-4-0-3",
                "aliases": [],
                "deprecation": None,
                "capabilities": {"completion_chat": True, "function_calling": True},
            }
        ]
    )
    assert sync.sync(home / "config.toml", entries) == 0
    assert installed.read_bytes() == before
    aliases = {m["alias"] for m in tomllib.loads((home / "config.toml").read_text())["models"]}
    assert not {a for a in aliases if a.startswith("critic-")}
