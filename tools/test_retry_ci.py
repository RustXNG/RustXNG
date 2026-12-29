import json
from pathlib import Path
import re
import shutil
import subprocess
import unittest

import yaml


ROOT = Path(__file__).resolve().parent.parent
WORKFLOWS = ROOT / ".github" / "workflows"
RETRY_WORKFLOW = WORKFLOWS / "retry-ci.yml"
CI_WORKFLOW = WORKFLOWS / "ci.yml"
BROWSER_WORKFLOW = WORKFLOWS / "browser-tests.yml"
RELEASE_PLEASE_WORKFLOW = WORKFLOWS / "release-please.yml"
RELEASE_WORKFLOW = WORKFLOWS / "release.yml"
DEPENDABOT_FIX_WORKFLOW = WORKFLOWS / "dependabot-lint-fix.yml"
DEPENDABOT_APPLY_WORKFLOW = WORKFLOWS / "dependabot-lint-apply.yml"
MERGIFY_CONFIG = ROOT / ".mergify.yml"
MAIN_PROTECTION = ROOT / ".github" / "repository-settings" / "main-protection.json"


def extract_jq_filter(script: str) -> str:
    match = re.search(r"if jq -e '(.*?)' <<< \"\$jobs\"", script, re.DOTALL)
    if not match:
        raise AssertionError("retry-ci jq filter not found")
    return match.group(1)


def workflow_on(doc: dict) -> dict:
    # PyYAML 1.1 parses unquoted `on:` as boolean True.
    return doc.get("on", doc.get(True, {}))


class CiWorkflowTests(unittest.TestCase):
    def setUp(self):
        self.retry = yaml.safe_load(RETRY_WORKFLOW.read_text(encoding="utf-8"))
        self.ci = yaml.safe_load(CI_WORKFLOW.read_text(encoding="utf-8"))
        self.browser = yaml.safe_load(BROWSER_WORKFLOW.read_text(encoding="utf-8"))
        self.release_please = yaml.safe_load(RELEASE_PLEASE_WORKFLOW.read_text(encoding="utf-8"))
        self.release = yaml.safe_load(RELEASE_WORKFLOW.read_text(encoding="utf-8"))
        self.dep_fix = yaml.safe_load(DEPENDABOT_FIX_WORKFLOW.read_text(encoding="utf-8"))
        self.dep_apply = yaml.safe_load(DEPENDABOT_APPLY_WORKFLOW.read_text(encoding="utf-8"))
        self.mergify = yaml.safe_load(MERGIFY_CONFIG.read_text(encoding="utf-8"))

    def test_retry_ci_permissions_trigger_and_env_safety(self):
        permissions = self.retry["permissions"]
        self.assertEqual(permissions, {"actions": "write"})
        triggers = workflow_on(self.retry)["workflow_run"]["workflows"]
        self.assertEqual(triggers, [self.ci["name"], self.release_please["name"]])
        retry_if = self.retry["jobs"]["retry"]["if"]
        self.assertIn("startup_failure", retry_if)
        self.assertNotIn("'cancelled'", retry_if)
        step = self.retry["jobs"]["retry"]["steps"][0]
        self.assertNotIn("${{", step["run"])
        for key in ("RUN_ID", "ATTEMPT", "CONCLUSION"):
            self.assertIn(key, step["env"])

    def test_ci_gate_covers_every_ci_job_and_matches_protection_and_mergify(self):
        jobs = self.ci["jobs"]
        gate = jobs["ci-gate"]
        self.assertEqual(gate["name"], "CI Gate")
        self.assertEqual(gate["if"], "always()")
        expected_needs = set(jobs.keys()) - {"ci-gate"}
        self.assertEqual(set(gate["needs"]), expected_needs)

        protection = json.loads(MAIN_PROTECTION.read_text(encoding="utf-8"))
        contexts = [c["context"] for c in protection["required_status_checks"]["checks"]]
        self.assertEqual(contexts, ["CI Gate"])

        mergify_checks = self.mergify["merge_protections"][0]["success_conditions"]
        self.assertEqual(mergify_checks, ["check-success = CI Gate"])

    def test_browser_tests_are_isolated_from_blocking_ci(self):
        self.assertNotIn("javascript-pages", self.ci["jobs"])
        self.assertNotIn("javascript-pages-macos", self.ci["jobs"])
        macos_job = self.browser["jobs"]["rendered-pages-macos"]
        self.assertEqual(macos_job["runs-on"], "macos-latest")
        self.assertIn("pull_request", macos_job["if"])

    def test_workflow_run_names_and_release_wiring_agree(self):
        self.assertEqual(workflow_on(self.release_please)["workflow_run"]["workflows"], [self.ci["name"]])
        self.assertEqual(workflow_on(self.dep_apply)["workflow_run"]["workflows"], [self.dep_fix["name"]])

        # Draft release creation uses default github.token; PR creation supports RELEASE_PLEASE_TOKEN.
        prep_steps = self.release_please["jobs"]["prepare"]["steps"]
        rp_steps = [s for s in prep_steps if str(s.get("uses", "")).startswith("googleapis/release-please-action@")]
        self.assertEqual(len(rp_steps), 2)
        self.assertNotIn("token", rp_steps[0].get("with", {}))
        self.assertIn("RELEASE_PLEASE_TOKEN", rp_steps[1]["with"]["token"])

        # Release builds containers in parallel with binaries, but gates manifest publication on stage.
        self.assertEqual(self.release["jobs"]["container-build"]["needs"], ["plan"])
        self.assertEqual(self.release["jobs"]["container-build"]["with"]["phase"], "build")
        self.assertEqual(set(self.release["jobs"]["container"]["needs"]), {"plan", "stage", "container-build"})
        self.assertEqual(self.release["jobs"]["container"]["with"]["phase"], "manifest")
        self.assertEqual(set(self.release["jobs"]["publish"]["needs"]), {"plan", "stage", "container"})

    def test_mergify_supports_all_maintainers_and_safe_release_automerge(self):
        for section in (
            self.mergify["merge_protections_settings"]["auto_merge_conditions"],
            self.mergify["queue_rules"][0]["queue_conditions"],
        ):
            or_block = next(item["or"] for item in section if isinstance(item, dict) and "or" in item)
            for maintainer in ("sahenjp", "RNA4219", "eightman999"):
                self.assertIn(f"author = {maintainer}", or_block)
                self.assertIn(f"approved-reviews-by = {maintainer}", or_block)
            release_rule = next(
                item["and"] for item in or_block if isinstance(item, dict) and "and" in item
            )
            self.assertIn("-from-fork", release_rule)
            self.assertIn("author = github-actions[bot]", release_rule)
            self.assertIn("head ~= ^release-please--branches--main(?:--components--rustxng)?$", release_rule)
            self.assertIn("label = autorelease: pending", release_rule)

    @unittest.skipUnless(shutil.which("jq"), "jq not installed")
    def test_retry_ci_jq_filter(self):
        script = self.retry["jobs"]["retry"]["steps"][0]["run"]
        jq_filter = extract_jq_filter(script)

        def should_retry(jobs: list[dict]) -> bool:
            proc = subprocess.run(
                ["jq", "-e", jq_filter],
                input=json.dumps({"jobs": jobs}),
                text=True,
                capture_output=True,
                check=False,
            )
            self.assertIn(proc.returncode, (0, 1), proc.stderr)
            return proc.returncode == 0

        ok_job = {"name": "Test (ubuntu-latest)", "conclusion": "success", "steps": [{"name": "Run", "conclusion": "success"}]}
        unstarted = {"name": "Test (macos-latest)", "conclusion": "cancelled", "steps": []}
        startup_fail = {"name": "Test (macos-latest)", "conclusion": "startup_failure", "steps": []}
        null_steps = {"name": "Test (macos-latest)", "conclusion": "cancelled", "steps": None}
        setup_fail = {
            "name": "Test (macos-latest)",
            "conclusion": "failure",
            "steps": [{"name": "Set up job", "conclusion": "failure"}],
        }
        setup_cancel = {
            "name": "Test (macos-latest)",
            "conclusion": "cancelled",
            "steps": [{"name": "Set up job", "conclusion": "cancelled"}],
        }
        real_fail = {
            "name": "Test (ubuntu-latest)",
            "conclusion": "failure",
            "steps": [
                {"name": "Set up job", "conclusion": "success"},
                {"name": "Build and test", "conclusion": "failure"},
            ],
        }

        gate_fail = {
            "name": "CI Gate",
            "conclusion": "failure",
            "steps": [
                {"name": "Set up job", "conclusion": "success"},
                {"name": "Verify all required jobs passed or were cleanly skipped", "conclusion": "failure"},
            ],
        }
        self.assertTrue(should_retry([ok_job, unstarted]))
        self.assertTrue(should_retry([ok_job, startup_fail]))
        self.assertTrue(should_retry([ok_job, null_steps]))
        self.assertTrue(should_retry([ok_job, setup_fail]))
        self.assertTrue(should_retry([ok_job, setup_cancel]))
        self.assertTrue(should_retry([setup_fail, gate_fail]))
        self.assertFalse(should_retry([ok_job, gate_fail]))
        self.assertFalse(should_retry([ok_job, real_fail, gate_fail]))
        self.assertFalse(should_retry([ok_job, real_fail]))
        self.assertFalse(should_retry([ok_job, unstarted, real_fail]))
        self.assertFalse(should_retry([ok_job]))


if __name__ == "__main__":
    unittest.main()
