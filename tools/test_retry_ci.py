import json
from pathlib import Path
import re
import shutil
import subprocess
import unittest

import yaml


ROOT = Path(__file__).resolve().parent.parent
RETRY_WORKFLOW = ROOT / ".github" / "workflows" / "retry-ci.yml"
CI_WORKFLOW = ROOT / ".github" / "workflows" / "ci.yml"


def extract_jq_filter(script: str) -> str:
    match = re.search(r"if jq -e '(.*?)' <<< \"\$jobs\"", script, re.DOTALL)
    if not match:
        raise AssertionError("retry-ci jq filter not found")
    return match.group(1)


class CiWorkflowTests(unittest.TestCase):
    def setUp(self):
        self.retry = yaml.safe_load(RETRY_WORKFLOW.read_text(encoding="utf-8"))
        self.ci = yaml.safe_load(CI_WORKFLOW.read_text(encoding="utf-8"))

    def test_retry_ci_permissions_trigger_and_env_safety(self):
        permissions = self.retry["permissions"]
        self.assertEqual(permissions, {"actions": "write"})
        retry_if = self.retry["jobs"]["retry"]["if"]
        self.assertIn("startup_failure", retry_if)
        self.assertNotIn("'cancelled'", retry_if)
        step = self.retry["jobs"]["retry"]["steps"][0]
        self.assertNotIn("${{", step["run"])
        for key in ("RUN_ID", "ATTEMPT", "CONCLUSION"):
            self.assertIn(key, step["env"])

    def test_ci_serializes_macos_javascript_pages_after_test(self):
        jobs = self.ci["jobs"]
        self.assertNotIn("macos-latest", jobs["javascript-pages"]["strategy"]["matrix"]["os"])
        macos_job = jobs["javascript-pages-macos"]
        self.assertEqual(macos_job["name"], "javascript-pages (macos-latest)")
        self.assertEqual(macos_job["needs"], "test")
        self.assertEqual(macos_job["runs-on"], "macos-latest")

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

        ok_job = {"name": "test (ubuntu-latest)", "conclusion": "success", "steps": [{"name": "Run", "conclusion": "success"}]}
        unstarted = {"name": "test (macos-latest)", "conclusion": "cancelled", "steps": []}
        startup_fail = {"name": "test (macos-latest)", "conclusion": "startup_failure", "steps": []}
        null_steps = {"name": "test (macos-latest)", "conclusion": "cancelled", "steps": None}
        setup_fail = {
            "name": "test (macos-latest)",
            "conclusion": "failure",
            "steps": [{"name": "Set up job", "conclusion": "failure"}],
        }
        setup_cancel = {
            "name": "test (macos-latest)",
            "conclusion": "cancelled",
            "steps": [{"name": "Set up job", "conclusion": "cancelled"}],
        }
        real_fail = {
            "name": "test (ubuntu-latest)",
            "conclusion": "failure",
            "steps": [
                {"name": "Set up job", "conclusion": "success"},
                {"name": "Build and test", "conclusion": "failure"},
            ],
        }

        self.assertTrue(should_retry([ok_job, unstarted]))
        self.assertTrue(should_retry([ok_job, startup_fail]))
        self.assertTrue(should_retry([ok_job, null_steps]))
        self.assertTrue(should_retry([ok_job, setup_fail]))
        self.assertTrue(should_retry([ok_job, setup_cancel]))
        self.assertFalse(should_retry([ok_job, real_fail]))
        self.assertFalse(should_retry([ok_job, unstarted, real_fail]))
        self.assertFalse(should_retry([ok_job]))


if __name__ == "__main__":
    unittest.main()
