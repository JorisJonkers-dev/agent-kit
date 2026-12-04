from __future__ import annotations

import importlib.util
import os
import sys
import tempfile
import unittest
import unittest.mock
from importlib.machinery import ModuleSpec
from pathlib import Path
from types import ModuleType
from typing import ClassVar

ROOT = Path(__file__).resolve().parents[1]
VALIDATOR_PATH = ROOT / "scripts" / "validate_manifest.py"
RENDERER_PATH = ROOT / "scripts" / "render_agent_kit.py"


def load_validator() -> ModuleType:
    spec = importlib.util.spec_from_file_location("validate_manifest", VALIDATOR_PATH)
    if spec is None or spec.loader is None:
        raise AssertionError("cannot load validate_manifest.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def load_renderer() -> ModuleType:
    spec = importlib.util.spec_from_file_location("render_agent_kit", RENDERER_PATH)
    if spec is None or spec.loader is None:
        raise AssertionError("cannot load scripts/render_agent_kit.py")
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


def valid_attachment_runtime() -> dict[str, object]:
    return {
        "attachmentProfiles": {
            "active": {
                "profiles": ["default"],
                "skillCards": ["routing-card"],
                "fullSkills": ["full-skill"],
            },
            "profiles": [
                {
                    "name": "default",
                    "mcpProfile": "minimal",
                    "skillCards": [
                        {
                            "name": "routing-card",
                            "purpose": "Route simple work",
                            "positiveTriggers": ["simple", "small"],
                            "negativeTriggers": ["cluster", "frontend"],
                            "requiredMcpProfile": "minimal",
                            "risk": "low",
                            "expectedOutputs": ["plan", "summary"],
                        },
                    ],
                    "fullSkills": ["full-skill"],
                },
            ],
        },
    }


class ValidateManifestRuntimeSelfTest(unittest.TestCase):
    validator: ClassVar[ModuleType]

    @classmethod
    def setUpClass(cls) -> None:
        cls.validator = load_validator()

    def test_runtime_selftest_is_off_by_default(self) -> None:
        args = self.validator.parse_args([])
        with unittest.mock.patch.dict(os.environ, {self.validator.RUNTIME_SELFTEST_ENV: ""}, clear=False):
            self.assertFalse(self.validator.runtime_selftest_enabled(args))

    def test_runtime_selftest_flag_or_env_enable_probe(self) -> None:
        self.assertTrue(self.validator.runtime_selftest_enabled(self.validator.parse_args(["--runtime-selftest"])))
        args = self.validator.parse_args([])
        with unittest.mock.patch.dict(os.environ, {self.validator.RUNTIME_SELFTEST_ENV: "1"}, clear=False):
            self.assertTrue(self.validator.runtime_selftest_enabled(args))

    def test_credential_probe_accepts_preseeded_mock_helper(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            runtime_dir = Path(tmp) / "runtime"
            bin_dir = runtime_dir / "bin"
            bin_dir.mkdir(parents=True)

            credential = bin_dir / "git-credential-agent-gh-app"
            credential.write_text((ROOT / "runner/manifests/runtime/bin/git-credential-agent-gh-app").read_text())
            credential.chmod(0o755)

            token_helper = bin_dir / "mock-token-helper"
            token_helper.write_text(
                "#!/usr/bin/env bash\n"
                "set -eu\n"
                'if [ "${AGENT_GITHUB_REPO_URL:-}" = "https://git-host/owner/repo" ]; then\n'
                "  printf 'preseeded-token'\n"
                "  exit 0\n"
                "fi\n"
                "exit 1\n",
            )
            token_helper.chmod(0o755)

            env = {
                "PATH": os.environ.get("PATH", ""),
                "AGENT_GIT_HOST": "git-host",
                "AGENT_GITHUB_TOKEN_HELPER": str(token_helper),
            }
            self.validator.validate_git_credential_preseeded_token(runtime_dir, env)


class ValidateEntrypointHomeIsolation(unittest.TestCase):
    """The runner entrypoint writes HOME and CODEX_HOME only inside the runner container."""

    validator: ClassVar[ModuleType]

    @classmethod
    def setUpClass(cls) -> None:
        cls.validator = load_validator()

    def _assert_refused(self, script: str, pattern: str) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            entrypoint = Path(tmp) / "entrypoint.sh"
            entrypoint.write_text("#!/bin/sh\n" + script + 'exec "$@"\n')
            with self.assertRaisesRegex(AssertionError, pattern):
                self.validator.validate_entrypoint_home_isolation(entrypoint)

    def test_the_checked_in_entrypoint_leaves_a_workstation_home_alone(self) -> None:
        # Outside the container a full run must neither create nor change any
        # file under HOME (.gitconfig, .claude.json, .codex/config.toml); inside
        # it (AGENT_RUNNER_CONTAINER=1) the same run still writes all of them.
        self.validator.validate_entrypoint_home_isolation(ROOT / "runner/manifests" / "runtime" / "entrypoint.sh")

    def test_the_template_entrypoint_leaves_a_workstation_home_alone(self) -> None:
        self.validator.validate_entrypoint_home_isolation(ROOT / "runner" / "template" / "entrypoint.sh")

    def test_an_entrypoint_that_writes_the_global_git_config_anywhere_fails(self) -> None:
        self._assert_refused(
            "git config --global credential.helper agent-gh-app\n",
            r"outside the runner container changed HOME \(outside-empty\): \['\.gitconfig'\]",
        )

    def test_an_entrypoint_that_creates_claude_json_anywhere_fails(self) -> None:
        self._assert_refused(
            "[ -f \"$HOME/.claude.json\" ] || echo '{}' > \"$HOME/.claude.json\"\n",
            r"outside the runner container changed HOME \(outside-empty\): \['\.claude\.json'\]",
        )

    def test_an_entrypoint_that_edits_an_existing_codex_config_anywhere_fails(self) -> None:
        self._assert_refused(
            "if [ -f \"$CODEX_HOME/config.toml\" ]; then echo 'x = 1' >> \"$CODEX_HOME/config.toml\"; fi\n",
            r"outside the runner container changed HOME \(outside-seeded\): \['\.codex/config\.toml'\]",
        )

    def test_an_entrypoint_that_never_writes_the_git_config_fails_inside_the_container(self) -> None:
        self._assert_refused("", r"inside the runner container did not set credential.helper")


class ValidateManifestAttachmentProfiles(unittest.TestCase):
    validator: ClassVar[ModuleType]

    @classmethod
    def setUpClass(cls) -> None:
        cls.validator = load_validator()

    def test_attachment_profiles_reject_unknown_profile_mcp_profile(self) -> None:
        runtime = valid_attachment_runtime()
        runtime["attachmentProfiles"]["profiles"][0]["mcpProfile"] = "missing"

        with self.assertRaisesRegex(AssertionError, "mcpProfile references unknown MCP profile 'missing'"):
            self.validator._validate_runtime_attachment_profiles(runtime, {"minimal"})

    def test_attachment_profiles_reject_unknown_routing_card_mcp_profile(self) -> None:
        runtime = valid_attachment_runtime()
        card = runtime["attachmentProfiles"]["profiles"][0]["skillCards"][0]
        card["requiredMcpProfile"] = "missing"

        with self.assertRaisesRegex(AssertionError, "requiredMcpProfile references unknown MCP profile 'missing'"):
            self.validator._validate_runtime_attachment_profiles(runtime, {"minimal"})

    def test_attachment_profiles_reject_duplicate_routing_card_references(self) -> None:
        runtime = valid_attachment_runtime()
        runtime["attachmentProfiles"]["active"]["skillCards"] = ["routing-card", "routing-card"]

        with self.assertRaisesRegex(AssertionError, "active.skillCards contains duplicate active references"):
            self.validator._validate_runtime_attachment_profiles(runtime, {"minimal"})

    def test_attachment_profiles_reject_active_set_over_cap(self) -> None:
        runtime = valid_attachment_runtime()
        full_skills = [f"skill-{index}" for index in range(self.validator.ATTACHMENT_ACTIVE_LIMIT + 1)]
        runtime["attachmentProfiles"]["profiles"][0]["fullSkills"] = full_skills
        runtime["attachmentProfiles"]["active"]["fullSkills"] = full_skills

        with self.assertRaisesRegex(AssertionError, "active.fullSkills must contain at most 12 item"):
            self.validator._validate_runtime_attachment_profiles(runtime, {"minimal"})


class ValidateManifestHooks(unittest.TestCase):
    """ADR-0002 allows exactly three critique hooks; ADR-0009 and ADR-0023 one each; anything else fails CI."""

    validator: ClassVar[ModuleType]

    @classmethod
    def setUpClass(cls) -> None:
        cls.validator = load_validator()

    def test_checked_in_manifest_declares_exactly_the_hooks_an_adr_allows(self) -> None:
        manifest = self.validator.load_manifest()

        self.validator.validate_hooks(manifest)

        self.assertEqual(
            set(manifest["hooks"]),
            {
                "critique-commit-gate",
                "critique-pr-gate",
                "critique-session-start",
                "projects-layout-guard",
                "delegate-gate",
            },
        )

    def test_the_layout_guard_must_cite_its_own_adr(self) -> None:
        hook = dict(self.validator.load_manifest()["hooks"]["projects-layout-guard"])
        hook["adr"] = "docs/adr/0002-exactly-three-critique-hooks.md"
        with self.assertRaisesRegex(AssertionError, "must cite docs/adr/0009-projects-layout-guard.md"):
            self.validator.validate_hooks({"hooks": {"projects-layout-guard": hook}})

    def test_the_delegate_gate_must_cite_its_own_adr(self) -> None:
        hook = dict(self.validator.load_manifest()["hooks"]["delegate-gate"])
        hook["adr"] = "docs/adr/0009-projects-layout-guard.md"
        with self.assertRaisesRegex(AssertionError, "must cite docs/adr/0023-delegate-gate-hook.md"):
            self.validator.validate_hooks({"hooks": {"delegate-gate": hook}})

    def test_the_delegate_gate_runs_before_the_tool_call_and_names_the_delegate_skill(self) -> None:
        hook = self.validator.load_manifest()["hooks"]["delegate-gate"]

        self.assertEqual(hook["event"], "PreToolUse")
        self.assertEqual(hook["skill"], "delegate")
        self.assertEqual(hook["agents"], ["claude", "codex"])
        self.assertEqual(
            hook["matcher"],
            {
                "claude": "Bash|Monitor|mcp__model-gateway__run|mcp__model-gateway__batch",
                "codex": "Bash|mcp__model_gateway__run|mcp__model_gateway__batch",
            },
        )
        self.assertTrue((self.validator.ROOT / hook["adr"]).is_file())

    def test_the_delegate_gate_on_another_event_fails(self) -> None:
        hook = dict(self.validator.load_manifest()["hooks"]["delegate-gate"])
        hook["event"] = "PostToolUse"
        with self.assertRaisesRegex(AssertionError, "hook delegate-gate must run on PreToolUse"):
            self.validator.validate_hooks({"hooks": {"delegate-gate": hook}})

    def test_a_per_agent_matcher_must_name_every_agent_of_the_hook(self) -> None:
        hook = dict(self.validator.load_manifest()["hooks"]["projects-layout-guard"])
        hook["matcher"] = {"claude": "Bash"}
        with self.assertRaisesRegex(AssertionError, "matcher must be a string, or one string for each"):
            self.validator.validate_hooks({"hooks": {"projects-layout-guard": hook}})

    @staticmethod
    def hook(event: str = "PreToolUse") -> dict[str, object]:
        return {
            "adr": "docs/adr/0002-exactly-three-critique-hooks.md",
            "event": event,
            "agents": ["claude", "codex"],
            "purpose": "test",
        }

    def test_a_manifest_without_hooks_passes(self) -> None:
        self.validator.validate_hooks({})

    def test_a_hook_the_adr_does_not_name_fails(self) -> None:
        manifest = {"hooks": {"critique-commit-gate": self.hook(), "after-skill": self.hook("PostToolUse")}}

        with self.assertRaisesRegex(AssertionError, "hook after-skill is not allowed"):
            self.validator.validate_hooks(manifest)

    def test_a_retired_knowledge_hook_fails(self) -> None:
        manifest = {"hooks": {"pre-tool-use-edit-recall": self.hook()}}

        with self.assertRaisesRegex(AssertionError, "hook pre-tool-use-edit-recall is not allowed"):
            self.validator.validate_hooks(manifest)

    def test_an_allowed_hook_on_another_event_fails(self) -> None:
        manifest = {"hooks": {"critique-session-start": self.hook("UserPromptSubmit")}}

        with self.assertRaisesRegex(AssertionError, "hook critique-session-start must run on SessionStart"):
            self.validator.validate_hooks(manifest)

    def test_an_allowed_hook_citing_another_adr_fails(self) -> None:
        hook = self.hook() | {"adr": "docs/adr/0001-critics-run-as-direct-cli-calls.md"}

        with self.assertRaisesRegex(AssertionError, "hook critique-pr-gate must cite docs/adr/0002"):
            self.validator.validate_hooks({"hooks": {"critique-pr-gate": hook}})

    def test_an_allowed_hook_for_vibe_or_antigravity_fails(self) -> None:
        hook = self.hook() | {"agents": ["claude", "vibe"]}

        with self.assertRaisesRegex(AssertionError, r"hook critique-commit-gate agents must be claude and/or codex"):
            self.validator.validate_hooks({"hooks": {"critique-commit-gate": hook}})

    def test_a_hooks_section_that_is_not_a_mapping_fails(self) -> None:
        with self.assertRaisesRegex(AssertionError, "hooks must be a mapping"):
            self.validator.validate_hooks({"hooks": ["critique-commit-gate"]})

    def test_a_settings_section_still_fails(self) -> None:
        manifest = self.validator.load_manifest() | {"settings": {}}

        with self.assertRaisesRegex(AssertionError, "must not declare a `settings` section"):
            self.validator.validate_surface_parity(manifest)

    def test_a_commands_section_fails(self) -> None:
        manifest = self.validator.load_manifest() | {"commands": []}

        with self.assertRaisesRegex(AssertionError, "must not declare a `commands` section"):
            self.validator.validate_surface_parity(manifest)


class RenderAgentKitDoctor(unittest.TestCase):
    renderer: ClassVar[ModuleType]

    @classmethod
    def setUpClass(cls) -> None:
        cls.renderer = load_renderer()

    def test_manifest_check_reports_a_valid_manifest(self) -> None:
        result = self.renderer.manifest_check()

        self.assertEqual(result.name, "manifest")
        self.assertEqual(result.status, "ok")

    def test_manifest_check_reports_missing_manifest(self) -> None:
        with unittest.mock.patch.object(self.renderer, "MANIFEST_PATH", ROOT / "missing-manifest.yaml"):
            result = self.renderer.manifest_check()

        self.assertEqual(result, self.renderer.DoctorCheck("manifest", "fail", "manifest.yaml is missing"))

    def test_manifest_check_reports_unloadable_validator(self) -> None:
        with unittest.mock.patch.object(self.renderer.importlib.util, "spec_from_file_location", return_value=None):
            result = self.renderer.manifest_check()

        self.assertEqual(
            result,
            self.renderer.DoctorCheck("manifest", "fail", "cannot load scripts/validate_manifest.py"),
        )

    def test_manifest_check_reports_validator_load_failure(self) -> None:
        spec = ModuleSpec("validate_manifest", SystemExitLoader())

        with unittest.mock.patch.object(self.renderer.importlib.util, "spec_from_file_location", return_value=spec):
            result = self.renderer.manifest_check()

        self.assertEqual(result, self.renderer.DoctorCheck("manifest", "fail", "missing dependency"))


class SystemExitLoader:
    def create_module(self, _spec: ModuleSpec) -> None:
        return None

    def exec_module(self, _module: ModuleType) -> None:
        raise SystemExit("missing dependency")


if __name__ == "__main__":
    unittest.main()
