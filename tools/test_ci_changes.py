import unittest

from ci_changes import ALL_AREAS, MAX_API_FILES, classify


class CiChangesTests(unittest.TestCase):
    def test_non_pr_events_always_run_full_ci(self):
        for event in ("push", "workflow_dispatch", "merge_group", "schedule"):
            with self.subTest(event=event):
                self.assertEqual(classify(event, ["README.md"]), {k: True for k in ALL_AREAS})

    def test_docs_only_pr_skips_heavy_builds(self):
        flags = classify("pull_request", ["docs/MAINTAINING.md", "README.md"])
        self.assertTrue(flags["docs"])
        self.assertTrue(flags["tools"])
        for heavy in ("rust", "docker", "sdk", "site", "workflows"):
            self.assertFalse(flags[heavy], heavy)

    def test_site_only_pr(self):
        flags = classify("pull_request", ["site/src/main.tsx"])
        self.assertTrue(flags["site"])
        for other in ("rust", "docker", "tools", "docs", "sdk", "workflows"):
            self.assertFalse(flags[other], other)

    def test_sdk_only_pr(self):
        flags = classify("pull_request", ["sdk/typescript/src/index.ts"])
        self.assertTrue(flags["sdk"])
        self.assertTrue(flags["tools"])
        for other in ("rust", "docker", "docs", "site", "workflows"):
            self.assertFalse(flags[other], other)

    def test_dockerfile_only_pr(self):
        flags = classify("pull_request", ["Dockerfile"])
        self.assertTrue(flags["docker"])
        self.assertFalse(flags["rust"])
        self.assertFalse(flags["site"])

    def test_rust_change_runs_rust_docker_and_tools(self):
        flags = classify("pull_request", ["src/main.rs"])
        self.assertTrue(flags["rust"])
        self.assertTrue(flags["docker"])
        self.assertTrue(flags["tools"])
        self.assertFalse(flags["site"])
        self.assertFalse(flags["sdk"])

    def test_ci_workflow_change_runs_everything_except_docs_only(self):
        flags = classify("pull_request", [".github/workflows/ci.yml"])
        for area in ("rust", "docker", "tools", "sdk", "site", "workflows"):
            self.assertTrue(flags[area], area)

    def test_release_please_pr_skips_site_and_runs_core_checks(self):
        files = [
            "Cargo.toml",
            "Cargo.lock",
            "CHANGELOG.md",
            ".release-please-manifest.json",
            "README.md",
            "README.ja.md",
            "README.ko.md",
            "README.id.md",
            "docs/openapi.yaml",
            "sdk/python/pyproject.toml",
            "sdk/python/rustxng/__init__.py",
            "sdk/typescript/package.json",
            "sdk/typescript/package-lock.json",
        ]
        flags = classify("pull_request", files)
        for area in ("rust", "docker", "tools", "docs", "sdk"):
            self.assertTrue(flags[area], area)
        self.assertFalse(flags["site"])

    def test_fail_closed_on_empty_truncated_or_unsafe_paths(self):
        all_true = {k: True for k in ALL_AREAS}
        self.assertEqual(classify("pull_request", []), all_true)
        self.assertEqual(classify("pull_request", None), all_true)
        self.assertEqual(classify("pull_request", ["README.md"], fail_closed=True), all_true)
        self.assertEqual(classify("pull_request", [f"docs/f{i}.md" for i in range(MAX_API_FILES)]), all_true)
        for bad in ("../Cargo.toml", "/etc/passwd", "docs/../../src/main.rs"):
            with self.subTest(bad=bad):
                self.assertEqual(classify("pull_request", [bad]), all_true)

    def test_unknown_root_config_fails_closed_to_rust_and_docker(self):
        flags = classify("pull_request", [".cargo/config.toml"])
        self.assertTrue(flags["rust"])
        self.assertTrue(flags["docker"])
        self.assertTrue(flags["tools"])

    def test_renamed_rust_file_to_docs_still_triggers_rust_and_docker(self):
        # ci.yml emits both .filename and .previous_filename for renamed PR entries.
        flags = classify("pull_request", ["docs/old.md", "src/network.rs"])
        self.assertTrue(flags["rust"])
        self.assertTrue(flags["docker"])
        self.assertTrue(flags["docs"])
        self.assertTrue(flags["tools"])

    def test_repo_config_and_fuzz_never_produce_empty_gate(self):
        for path, expected_area in (
            (".github/repository-settings/main-protection.json", "workflows"),
            (".github/dependabot.yml", "workflows"),
            ("release-please-config.json", "workflows"),
            ("deploy/docker-compose.yml", "docs"),
            ("fuzz/fuzz_targets/xml_tree.rs", "rust"),
            (".gitignore", "tools"),
        ):
            with self.subTest(path=path):
                flags = classify("pull_request", [path])
                self.assertTrue(any(flags.values()), f"zero jobs for {path}")
                self.assertTrue(flags[expected_area], f"{expected_area} not set for {path}")


if __name__ == "__main__":
    unittest.main()
