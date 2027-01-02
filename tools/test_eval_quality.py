import contextlib
import io
import json
import shutil
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import eval_quality


class FailureLatencyTest(unittest.TestCase):
    def test_timeouts_and_instant_failures_remain_in_latency_and_quality(self):
        with tempfile.TemporaryDirectory() as directory:
            questions = Path(directory) / "questions.json"
            report_path = Path(directory) / "report.json"
            questions.write_text(json.dumps({"queries": [
                {"id": str(i), "query": "test", "gold": ["https://example.com/answer"]}
                for i in range(3)
            ]}), encoding="utf-8")
            response = io.BytesIO(json.dumps({"results": [
                {"url": "https://example.com/answer"}
            ]}).encode())
            argv = [
                "eval_quality.py", "--questions", str(questions),
                "--json", str(report_path), "--delay", "0",
            ]
            with (
                patch("sys.argv", argv),
                patch("eval_quality.urllib.request.urlopen", side_effect=[
                    TimeoutError("request timed out"), response, OSError("connection refused"),
                ]),
                patch("eval_quality.time.perf_counter", side_effect=[
                    100.0, 102.0, 200.0, 200.1, 300.0, 300.0,
                ]),
                contextlib.redirect_stdout(io.StringIO()),
            ):
                self.assertEqual(eval_quality.main(), 1)
            report = json.loads(report_path.read_text(encoding="utf-8"))

        self.assertEqual(report["questions"], 3)
        self.assertEqual(report["errors"], 2)
        self.assertEqual(report["hit@1"], 1)
        self.assertEqual(report["hit@5"], 1)
        self.assertEqual(report["mrr@10"], 0.333)
        self.assertEqual(report["median_ms"], 100.0)
        self.assertEqual([row["rank"] for row in report["rows"]], [None, 1, None])
        self.assertEqual(report["rows"][0]["millis"], 2000.0)
        self.assertEqual(report["rows"][2]["millis"], 0.0)
        self.assertIn("TimeoutError", report["rows"][0]["error"])
        self.assertIn("OSError", report["rows"][2]["error"])


class CategoryReportTest(unittest.TestCase):
    def run_report(self, questions, urls, *flags):
        with tempfile.TemporaryDirectory() as directory:
            questions_path = Path(directory) / "questions.json"
            report_path = Path(directory) / "report.json"
            questions_path.write_text(json.dumps({"queries": questions}), encoding="utf-8")
            argv = [
                "eval_quality.py", "--questions", str(questions_path),
                "--json", str(report_path), "--delay", "0", *flags,
            ]
            stdout = io.StringIO()
            with (
                patch("sys.argv", argv),
                patch("eval_quality.search", side_effect=[
                    {"urls": items, "millis": 0} for items in urls
                ]),
                contextlib.redirect_stdout(stdout),
            ):
                self.assertEqual(eval_quality.main(), 0)
            return json.loads(report_path.read_text(encoding="utf-8")), stdout.getvalue()

    def test_domain_rank_counts_host_matches_independently_from_path_matches(self):
        questions = [
            {"id": str(i), "query": "test", "gold": ["https://example.com/answer"]}
            for i in range(5)
        ]
        unrelated = "https://example.com.other.test/answer"
        report, stdout = self.run_report(questions, [
            [unrelated] * 4 + ["https://example.com/other"],
            [unrelated],
            ["https://WWW.Example.COM:8443/elsewhere"],
            [unrelated] * 8 + ["https://example.com/answer"],
            [unrelated] * 10 + ["https://example.com/answer"],
        ])
        self.assertEqual([row["domain_rank"] for row in report["rows"]], [5, None, 1, 9, None])
        self.assertEqual([row["rank"] for row in report["rows"]], [None, None, None, 9, None])
        self.assertEqual(report["domain_hit@5"], 2)
        self.assertEqual(report["hit@5"], 0)
        self.assertEqual(report["hit@10"], 1)
        self.assertIn("hit@10=1/5  dom@5=2/5", stdout)
        self.assertNotIn("by_category", report)
        self.assertNotIn("by_lang_category", report)

    def test_category_groups_include_unknown_category(self):
        questions = [
            {"id": "1", "query": "test", "gold": ["https://example.com"], "category": "docs"},
            {"id": "2", "query": "test", "gold": ["https://example.com"]},
        ]
        report, stdout = self.run_report(questions, [["https://example.com"], []], "--by-category")
        self.assertEqual(set(report["by_category"]), {"docs", "unknown"})
        self.assertEqual(report["by_category"]["docs"]["hit@10"], 1)
        self.assertEqual(report["by_category"]["unknown"]["questions"], 1)
        self.assertNotIn("by_lang_category", report)
        self.assertIn("by category:", stdout)

    def test_language_category_groups_split_shared_categories(self):
        questions = [
            {"id": lang, "query": "test", "gold": ["https://example.com"], "category": "docs", "lang": lang}
            for lang in ("en", "ja")
        ]
        urls = [["https://example.com"], []]
        report, stdout = self.run_report(questions, urls, "--by-lang", "--by-category")
        self.assertEqual(set(report["by_lang_category"]), {"en/docs", "ja/docs"})
        self.assertEqual(report["by_lang_category"]["en/docs"]["domain_hit@5"], 1)
        self.assertEqual(report["by_lang_category"]["ja/docs"]["domain_hit@5"], 0)
        self.assertEqual(report["by_category"]["docs"]["questions"], 2)
        self.assertIn("by language/category:", stdout)
        lang_report, _ = self.run_report(questions, urls, "--by-lang")
        self.assertEqual(lang_report["by_language"], report["by_language"])
        self.assertNotIn("by_category", lang_report)
        self.assertNotIn("by_lang_category", lang_report)

    def test_empty_report(self):
        report, stdout = self.run_report([], [], "--by-lang", "--by-category")
        self.assertEqual(report["questions"], 0)
        self.assertEqual(report["mrr@10"], 0)
        self.assertEqual(report["zero_results"], 0)
        self.assertEqual(report["p90_ms"], 0.0)
        self.assertIn("provenance", report)
        self.assertEqual(report["by_category"], {})
        self.assertEqual(report["by_lang_category"], {})
        self.assertIn("dom@5=0/0", stdout)

    def test_zero_results_and_percentiles_are_reported(self):
        questions = [
            {"id": str(i), "query": "test", "gold": ["https://example.com/ok"]}
            for i in range(4)
        ]
        with tempfile.TemporaryDirectory() as directory:
            questions_path = Path(directory) / "questions.json"
            report_path = Path(directory) / "report.json"
            questions_path.write_text(json.dumps({"queries": questions}), encoding="utf-8")
            argv = [
                "eval_quality.py", "--questions", str(questions_path),
                "--json", str(report_path), "--delay", "0",
            ]
            with (
                patch("sys.argv", argv),
                patch("eval_quality.search", side_effect=[
                    {"urls": ["https://example.com/ok"], "millis": 100.0},
                    {"urls": [], "millis": 500.0},
                    {"urls": ["https://example.com/ok"], "millis": 200.0},
                    {"urls": [], "millis": 1200.0},
                ]),
                contextlib.redirect_stdout(io.StringIO()),
            ):
                self.assertEqual(eval_quality.main(), 0)
            report = json.loads(report_path.read_text(encoding="utf-8"))
        self.assertEqual(report["zero_results"], 2)
        self.assertEqual(report["p90_ms"], 1200.0)
        self.assertEqual(report["p95_ms"], 1200.0)
        self.assertIn("settings_sha256", report["provenance"])


# /bin/true exists on Linux but not on macOS or Windows; resolve it once.
TRUE_BINARY = shutil.which("true")
FALSE_BINARY = shutil.which("false")


class RestartInstanceTests(unittest.TestCase):
    def test_a_missing_binary_is_rejected_before_anything_starts(self):
        with self.assertRaises(ValueError) as caught:
            eval_quality.restart_instance(
                "/nonexistent/rustxng", 8905, "http://127.0.0.1:8905"
            )
        self.assertIn("not found", str(caught.exception))

    @unittest.skipUnless(TRUE_BINARY, "no true binary on this platform")
    def test_a_missing_fuser_is_reported_not_ignored(self):
        with patch("eval_quality.shutil.which", return_value=None):
            with self.assertRaises(RuntimeError) as caught:
                eval_quality.restart_instance(
                    TRUE_BINARY, 8905, "http://127.0.0.1:8905"
                )
        self.assertIn("fuser", str(caught.exception))

    @unittest.skipUnless(FALSE_BINARY, "no false binary on this platform")
    def test_a_binary_that_exits_is_reported(self):
        # /bin/false exists and exits immediately; fuser is stubbed out so the
        # test never kills a real process.
        with (
            patch("eval_quality.shutil.which", return_value="/usr/bin/fuser"),
            patch("eval_quality.subprocess.run"),
        ):
            with self.assertRaises(RuntimeError) as caught:
                eval_quality.restart_instance(
                    FALSE_BINARY, 8905, "http://127.0.0.1:8905", attempts=2
                )
        self.assertIn("exited", str(caught.exception))


if __name__ == "__main__":
    unittest.main()
