import difflib
import json
import unittest

import rescore_saved_benchmarks as rescore

SAVED = rescore.ROOT / "bench/rescore-2026-11-03.json"


class SavedRescoreTest(unittest.TestCase):
    # Mirrors the nightly `cmp` so renames of gold, matcher or archives fail at PR time.
    def test_saved_rescore_matches_regenerated_output(self):
        expected = SAVED.read_text(encoding="utf-8")
        actual = rescore.render(rescore.build_report())
        if actual != expected:
            diff = "".join(difflib.unified_diff(
                expected.splitlines(keepends=True), actual.splitlines(keepends=True),
                SAVED.name, "regenerated", n=1))
            self.fail("Saved rescore is stale; rerun tools/rescore_saved_benchmarks.py "
                      f"--output {SAVED.relative_to(rescore.ROOT)}\n{diff}")

    def test_saved_gold_file_reference_exists(self):
        saved = json.loads(SAVED.read_text(encoding="utf-8"))
        self.assertTrue((rescore.ROOT / saved["gold_file"]).is_file(), saved["gold_file"])


if __name__ == "__main__":
    unittest.main()
