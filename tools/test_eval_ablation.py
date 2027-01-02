import contextlib
import io
import json
import os
import tempfile
import unittest
import urllib.error
from pathlib import Path
from unittest.mock import patch

import eval_ablation as runner


class Response(io.BytesIO):
    status = 200


class ExaApiTest(unittest.TestCase):
    def test_search_contract_and_rank(self):
        urls = ["https://example.org/a", "https://example.org/b"]
        payload = {
            "results": [{"url": url} for url in urls],
            "costDollars": {"total": 0.007},
        }
        with patch.object(
            runner._EXA_OPENER,
            "open",
            return_value=Response(json.dumps(payload).encode()),
        ) as send:
            row = runner.query_exa_api("機械学習", "test-secret")
        request = send.call_args.args[0]
        self.assertEqual(request.full_url, "https://api.exa.ai/search")
        self.assertEqual(request.get_header("X-api-key"), "test-secret")
        self.assertEqual(
            json.loads(request.data),
            {"query": "機械学習", "type": "auto", "numResults": 10},
        )
        self.assertEqual(row["cost_usd"], 0.007)
        self.assertEqual(row["urls"], urls)
        self.assertEqual(runner.hit_rank(row["urls"], urls[1:]), 2)
        self.assertNotIn("test-secret", json.dumps(row))

    def test_malformed_and_oversized_responses(self):
        for raw in (
            b"{",
            b'{"results":[null]}',
            b'{"results":[],"error":"test-secret"}',
            b"x" * (runner.MAX_RESPONSE_BYTES + 1),
        ):
            with patch.object(runner._EXA_OPENER, "open", return_value=Response(raw)):
                row = runner.query_exa_api("rust", "test-secret")
            self.assertTrue(row["failure_reason"])
            self.assertEqual(row["urls"], [])
            self.assertNotIn("test-secret", json.dumps(row))

    def test_rustxng_invalid_json_shapes_are_recorded(self):
        for payload in (
            [],
            {"results": {"https://example.org": {"url": "https://example.org"}}},
            {"results": [None]},
            {"results": [{"url": "https://example.org", "score": "invalid"}]},
            {"results": [], "unresponsive_engines": {}},
        ):
            raw = json.dumps(payload).encode()
            with patch.object(runner._NO_REDIRECT_OPENER, "open", return_value=Response(raw)):
                row = runner.query_rustxng("https://rustxng.test", "rust")
            self.assertEqual(row["failure_reason"], "invalid_response_shape")
            self.assertEqual(row["urls"], [])

    def test_budget_and_stop_on_auth_failure(self):
        with tempfile.TemporaryDirectory() as folder:
            questions = Path(folder) / "queries.json"
            report = Path(folder) / "report.json"
            questions.write_text(
                json.dumps(
                    {
                        "queries": [
                            {
                                "id": str(i),
                                "query": "rust",
                                "gold": ["https://example.org"],
                            }
                            for i in range(2)
                        ]
                    }
                )
            )
            argv = [
                "eval_ablation.py",
                "--arms",
                "exa_api",
                "--out",
                str(report),
                "--questions",
                str(questions),
                "--exa-max-calls",
                "1",
            ]
            error = urllib.error.HTTPError(
                "https://api.exa.ai/search", 401, "test-secret", {}, None
            )
            with (
                patch.dict(os.environ, EXA_API_KEY="test-secret"),
                patch("sys.argv", argv),
                patch.object(runner._EXA_OPENER, "open", side_effect=error) as send,
                contextlib.redirect_stderr(io.StringIO()),
                contextlib.redirect_stdout(io.StringIO()),
            ):
                with self.assertRaises(SystemExit):
                    runner.main()
                send.assert_not_called()
                argv[-1] = "2"
                self.assertEqual(runner.main(), 1)
                send.assert_called_once()
                self.assertNotIn("test-secret", report.read_text())
                self.assertTrue(
                    json.loads(report.read_text())["provenance"]["stopped_on_api_error"]
                )

    def test_control_excludes_both_exa_engines_and_matches_identical_ranks(self):
        with tempfile.TemporaryDirectory() as folder:
            questions = Path(folder) / "queries.json"
            report = Path(folder) / "report.json"
            url = "https://example.org/page"
            questions.write_text(
                json.dumps({"queries": [{"id": "one", "query": "rust", "gold": [url]}]})
            )
            argv = [
                "eval_ablation.py",
                "--arms",
                "rx_no_exa,exa_api",
                "--out",
                str(report),
                "--questions",
                str(questions),
                "--exa-max-calls",
                "1",
                "--delay",
                "0",
                "--exa-delay",
                "0",
            ]
            row = {"millis": 2, "urls": [url], "failure_reason": None}
            with (
                patch.dict(os.environ, EXA_API_KEY="test-secret"),
                patch("sys.argv", argv),
                patch.object(runner, "query_exa_api", return_value=row),
                patch.object(runner, "query_rustxng", return_value=row) as rx,
                contextlib.redirect_stderr(io.StringIO()),
                contextlib.redirect_stdout(io.StringIO()),
            ):
                self.assertEqual(runner.main(), 0)
            self.assertEqual(
                rx.call_args.kwargs["extra"], {"disabled_engines": "exa mcp,exaapi"}
            )
            scores = json.loads(report.read_text())["summary"]
            self.assertEqual(scores["rx_no_exa"], scores["exa_api"])
            self.assertEqual(scores["exa_api"]["hit@1"], 1)
