"""Check that documentation counts agree with the shipped configuration and data.

This does not contact search providers or assert legal permissions.
"""
from __future__ import annotations

import csv
import json
import re
import tomllib
import unittest
from collections import Counter
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parent.parent


class DocumentationConsistencyTests(unittest.TestCase):
    def test_provider_inventory_counts(self) -> None:
        settings = tomllib.loads((ROOT / "settings.toml").read_text(encoding="utf-8"))
        with (ROOT / "docs/providers.csv").open(encoding="utf-8", newline="") as stream:
            inventory = list(csv.DictReader(stream))

        entries = settings["engines"]
        self.assertEqual([item["name"] for item in inventory], [item["name"] for item in entries])
        enabled = sum(
            not item.get("disabled", False) and not item.get("inactive", False)
            for item in entries
        )
        unreviewed = sum(item["review_status"] == "unreviewed" for item in inventory)
        text = (ROOT / "docs/PROVIDERS.md").read_text(encoding="utf-8")

        counts = re.search(
            r"全(\d+)エントリ（設定上有効(\d+)、無効(\d+)）", text
        )
        self.assertIsNotNone(counts, "Document the current inventory counts in docs/PROVIDERS.md")
        self.assertEqual(tuple(map(int, counts.groups())), (len(entries), enabled, len(entries) - enabled))
        statuses = re.search(r"(\d+)件中(\d+)件は `unreviewed`", text)
        self.assertIsNotNone(statuses, "Document how many entries remain unreviewed")
        self.assertEqual(tuple(map(int, statuses.groups())), (len(entries), unreviewed))

    def test_comparison_language_counts(self) -> None:
        questions = json.loads((ROOT / "bench/quality-questions-100.json").read_text(encoding="utf-8"))["queries"]
        observed = json.loads((ROOT / "bench/results/profiles-2026-11-04/standard/docs100.json").read_text(encoding="utf-8"))["rows"]
        expected = Counter(question["lang"] for question in questions)
        self.assertEqual(expected, Counter(row["lang"] for row in observed))
        comparison = (ROOT / "docs/COMPARISON-2026-11-04.md").read_text(encoding="utf-8")
        documented = re.search(r"英語(\d+)問・日本語(\d+)問", comparison)
        self.assertIsNotNone(documented)
        self.assertEqual(tuple(map(int, documented.groups())), (expected["en"], expected["ja"]))

    def test_clean_profile_runs_no_engine(self) -> None:
        clean = tomllib.loads((ROOT / "settings.clean.toml").read_text(encoding="utf-8"))
        self.assertIs(clean.get("use_default_settings"), False)
        self.assertNotIn("engines", clean)
        docs = (ROOT / "docs/CLEAN-PROFILE.md").read_text(encoding="utf-8")
        self.assertIn("外部エンジン 0", docs)
    def test_readmes_track_current_profiles_and_mcp_budgets(self) -> None:
        for filename in ("README.md", "README.ja.md", "README.ko.md", "README.id.md"):
            with self.subTest(filename=filename):
                readme = (ROOT / filename).read_text(encoding="utf-8")
                self.assertIn("strict_engines=1", readme)
                self.assertIn("max_payload_tokens", readme)
                self.assertIn("structuredContent", readme)
                self.assertIn("docs/ISSUE-RESOLUTION-2026-11-05.md", readme)
                self.assertNotIn("`--profile api`", readme)
                self.assertIn("docs/CLEAN-PROFILE.md", readme)

        clean = (ROOT / "docs/CLEAN-PROFILE.md").read_text(encoding="utf-8")
        self.assertIn("rustxng-wikidump", clean)
        self.assertNotIn("rustxng-index wiki", clean)
        self.assertIn("外部エンジン 0", clean)

    def test_compatibility_does_not_advertise_old_default_engine_count(self) -> None:
        compatibility = (ROOT / "docs/COMPATIBILITY.md").read_text(encoding="utf-8")
        self.assertNotIn("既定で有効なのは約 170", compatibility)
        self.assertIn("192エントリ中164件", compatibility)
        self.assertIn("現在の構成ではない", compatibility)

    def test_latest_sealqa_reference_is_not_old_run(self) -> None:
        summary = json.loads(
            (ROOT / "bench/results/profiles-2026-11-05/clean/sealqa/summary.json").read_text(encoding="utf-8")
        )["splits"]["seal_hard"]
        docs = (ROOT / "docs/CLEAN-PROFILE.md").read_text(encoding="utf-8")
        self.assertIn(f'{summary["reference_hit@10"]}/{summary["questions"]}', docs)
        self.assertIn("hit@10 | 85", docs)
        self.assertIn("結果ゼロの質問 | 0", docs)
        self.assertNotIn("結果ゼロが 33 問あります", docs)

    def test_evaluator_does_not_claim_to_detect_index_state(self) -> None:
        source = (ROOT / "tools/eval_sealqa.py").read_text(encoding="utf-8")
        self.assertIn('"index_state": "not determined by this evaluator', source)
        self.assertNotIn("; no local index;", source)

    def test_branding_assets_exist_and_are_linked(self) -> None:
        for name in (
            "static/logo.png",
            "static/logo-wordmark.png",
            "static/logo-wordmark-light.png",
            "static/favicon.ico",
        ):
            self.assertTrue((ROOT / name).is_file(), name)
        for filename in ("README.md", "README.ja.md", "README.ko.md", "README.id.md"):
            readme = (ROOT / filename).read_text(encoding="utf-8")
            self.assertIn("static/logo-wordmark.png", readme, filename)
            self.assertIn("static/logo-wordmark-light.png", readme, filename)
            self.assertIn('alt="RustXNG"', readme, filename)

    def test_release_please_blocks_exclude_ip_addresses_and_versions_agree(self) -> None:
        # Generic x-release-please blocks rewrite any X.Y.Z substring inside them,
        # which previously corrupted 127.0.0.1 and 0.0.0.0 in Docker examples.
        block_re = re.compile(
            r"<!--\s*x-release-please-start-version\s*-->(.*?)<!--\s*x-release-please-end\s*-->",
            re.S,
        )
        ipv4_re = re.compile(r"\b\d+\.\d+\.\d+\.\d+\b")
        expected = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))["package"]["version"]
        for filename in ("README.md", "README.ja.md", "README.ko.md", "README.id.md"):
            text = (ROOT / filename).read_text(encoding="utf-8")
            blocks = block_re.findall(text)
            self.assertTrue(blocks, f"missing release-please version block in {filename}")
            for block in blocks:
                self.assertIn(expected, block, filename)
                self.assertIsNone(ipv4_re.search(block), f"IPv4 address inside release-please block in {filename}")

        manifest = json.loads((ROOT / ".release-please-manifest.json").read_text(encoding="utf-8"))["."]
        openapi = yaml.safe_load((ROOT / "docs/openapi.yaml").read_text(encoding="utf-8"))["info"]["version"]
        pyproject = tomllib.loads((ROOT / "sdk/python/pyproject.toml").read_text(encoding="utf-8"))["project"]["version"]
        py_init = re.search(
            r'^__version__\s*=\s*"([^"]+)"',
            (ROOT / "sdk/python/rustxng/__init__.py").read_text(encoding="utf-8"),
            re.M,
        )
        ts_pkg = json.loads((ROOT / "sdk/typescript/package.json").read_text(encoding="utf-8"))["version"]
        ts_lock = json.loads((ROOT / "sdk/typescript/package-lock.json").read_text(encoding="utf-8"))
        self.assertIsNotNone(py_init)
        self.assertEqual(manifest, expected)
        self.assertEqual(openapi, expected)
        self.assertEqual(pyproject, expected)
        self.assertEqual(py_init.group(1), expected)
        self.assertEqual(ts_pkg, expected)
        self.assertEqual(ts_lock["version"], expected)
        self.assertEqual(ts_lock["packages"][""]["version"], expected)


if __name__ == "__main__":
    unittest.main()
