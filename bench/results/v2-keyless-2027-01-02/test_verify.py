"""Adversarial regression tests for the self-contained v2 keyless benchmark verifier."""

import copy
import gzip
import json
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import verify as verifier


class V2KeylessArchiveTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.data = json.loads(gzip.decompress(verifier.ARCHIVE.read_bytes()))

    def reject(self, data, **kwargs):
        with self.assertRaises(ValueError):
            verifier.verify(data, **kwargs)

    def test_valid_archive_passes(self):
        verifier.verify_archive()

    def test_archive_digest_tamper_rejected(self):
        with tempfile.TemporaryDirectory() as tmp:
            tampered = Path(tmp) / "observations.json.gz"
            tampered.write_bytes(verifier.ARCHIVE.read_bytes() + b"\x00")
            with self.assertRaises(ValueError):
                verifier.verify_archive(tampered)

    def test_baseline_digest_tamper_rejected(self):
        with tempfile.TemporaryDirectory() as tmp:
            tampered = Path(tmp) / "exa-baseline.json.gz"
            tampered.write_bytes(verifier.BASELINE_ARCHIVE.read_bytes() + b"\x00")
            self.reject(copy.deepcopy(self.data), baseline_path=tampered)

    def test_binary_catalog_config_and_unknown_top_field_rejected(self):
        for field in ("binary", "catalog", "config", "baseline_archive_sha256"):
            bad = copy.deepcopy(self.data)
            bad[field] = "0" * 64
            self.reject(bad)
        bad_extra = copy.deepcopy(self.data)
        bad_extra["extra_field"] = "unexpected"
        self.reject(bad_extra)

    def test_url_query_fragment_credentials_scheme_and_length_rejected(self):
        for bad_url in (
            "https://example.com/doc?token=abc",
            "https://example.com/doc#frag",
            "https://example.com/doc;token=abc",
            "https://example.com/doc%3Ftoken=abc",
            "https://user:pass@example.com/doc",
            "file:///etc/passwd",
            "http://127.0.0.1/doc",
            "http://127.0.0.2/doc",
            "http://127.1/doc",
            "http://10.0.0.1/doc",
            "http://169.254.169.254/latest",
            "http://localhost./doc",
            "http://[0:0:0:0:0:0:0:1]/doc",
            "https://example.com:8443/doc",
            "https://example.com:/doc",
            "https://example.com/a b",
            "https://example.com/a\x00b",
            "https://example.com/a\x1fb",
        ):
            bad = copy.deepcopy(self.data)
            bad["suites"]["q20"]["rx"]["rows"][0]["urls"][0] = bad_url
            self.reject(bad)
        bad_len = copy.deepcopy(self.data)
        row = bad_len["suites"]["q20"]["rx"]["rows"][0]
        row["urls"] = ["https://example.com/doc"] * 11
        row["engines"] = [["keenable"]] * 11
        self.reject(bad_len)

    def test_rx_exa_leakage_http500_unresponsive_and_missing_engine_rejected(self):
        bad_exa = copy.deepcopy(self.data)
        bad_exa["rx_runs"]["17"]["rows"][0]["engines"][0] = ["exaapi"]
        self.reject(bad_exa)
        bad_http = copy.deepcopy(self.data)
        bad_http["rx_runs"]["17"]["rows"][0]["http_status"] = 500
        self.reject(bad_http)
        bad_unresp = copy.deepcopy(self.data)
        bad_unresp["rx_runs"]["17"]["rows"][0]["unresponsive"] = [
            ["keenable", "arbitrary"]
        ]
        self.reject(bad_unresp)
        for malformed in ({}, ""):
            bad_type = copy.deepcopy(self.data)
            bad_type["suites"]["q20"]["rx"]["rows"][0]["unresponsive"] = malformed
            self.reject(bad_type)
        bad_eng = copy.deepcopy(self.data)
        bad_eng["suites"]["q20"]["rx"]["rows"][0]["engines"] = []
        self.reject(bad_eng)
        bad_empty = copy.deepcopy(self.data)
        bad_empty["suites"]["q20"]["rx"]["rows"][0]["urls"] = []
        bad_empty["suites"]["q20"]["rx"]["rows"][0]["engines"] = []
        bad_empty["suites"]["q20"]["rx"]["rows"][0]["rank"] = None
        bad_empty["suites"]["q20"]["rx"]["rows"][0]["failure_reason"] = None
        self.reject(bad_empty)

    def test_stale_future_or_invalid_timestamp_rejected(self):
        for bad_ts in ("2020-01-01T00:00:00+00:00", "2099-01-01T00:00:00+00:00", "zzz"):
            bad = copy.deepcopy(self.data)
            bad["rx_runs"]["17"]["completed"] = bad_ts
            self.reject(bad)
        bad_order = copy.deepcopy(self.data)
        bad_order["suites"]["q20"]["rx"]["completed"] = "2027-01-02T15:50:00+00:00"
        self.reject(bad_order)

    def test_rank_mismatch_bool_rank_and_invalid_timing_rejected(self):
        bad = copy.deepcopy(self.data)
        bad["suites"]["heldout60"]["rx"]["rows"][0]["rank"] = 9
        self.reject(bad)
        bad_bool = copy.deepcopy(self.data)
        bad_bool["suites"]["heldout60"]["rx"]["rows"][0]["rank"] = True
        self.reject(bad_bool)
        bad_float = copy.deepcopy(self.data)
        bad_float["suites"]["heldout60"]["rx"]["rows"][0]["rank"] = 1.0
        self.reject(bad_float)
        for bad_ms in (float("nan"), 0.0, -1.0, 1e9, True, "bad"):
            bad_t = copy.deepcopy(self.data)
            bad_t["suites"]["q20"]["rx"]["rows"][0]["millis"] = bad_ms
            self.reject(bad_t)
        bad_146 = copy.deepcopy(self.data)
        bad_146["rx_runs"]["17"]["rows"][0]["millis"] = "bad"
        self.reject(bad_146)


if __name__ == "__main__":
    unittest.main()
