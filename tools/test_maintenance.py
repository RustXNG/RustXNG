import unittest
from datetime import datetime, timezone
from unittest.mock import patch

import maintenance as m


class MaintenanceTests(unittest.TestCase):
    def test_streak(self):
        for values, expected in [
            ([], None), (["failure"], None), (["failure", "success"], None),
            (["cancelled", "failure"], None), (["failure", "failure"], True),
            (["success", "failure"], False),
        ]:
            self.assertIs(m.scheduled_state([{"conclusion": v} for v in values]), expected)

    def test_schedule_staleness(self):
        now = datetime(2026, 12, 18, tzinfo=timezone.utc)
        self.assertTrue(m.is_stale([], now))
        self.assertTrue(m.is_stale([{"created_at": "2026-11-21T22:41:06Z"}], now))
        self.assertFalse(m.is_stale([{"created_at": "2026-12-16T22:41:06Z"}], now))

    def test_engine_thresholds(self):
        def sample(errors, suspended, count, total):
            values = dict(consecutive_failures=errors, suspended_seconds=suspended,
                          request_count_total=count, response_time_total_seconds=total)
            return "\n".join(f'searxng_engines_{k}{{engine="test"}} {v}' for k, v in values.items())
        self.assertEqual(m.engine_state(sample(2, 0, 99, 600)), (0, 0))
        self.assertEqual(m.engine_state(sample(3, 0, 100, 501)), (1, 1))
        self.assertEqual(m.engine_state(sample(0, 1, 0, 0)), (1, 0))
        with self.assertRaises(ValueError):
            m.engine_state("unavailable")

    @patch("maintenance.api")
    def test_issue_ownership(self, api):
        issue = dict(number=1, user=dict(login="human"), body="<!-- rustxng-maintenance:test -->")
        m.reconcile([issue], "test", False, "")
        api.assert_not_called()
        m.reconcile([issue], "test", True, "failed")
        api.assert_called_once()
        api.reset_mock()
        issue["user"]["login"] = "github-actions[bot]"
        m.reconcile([issue], "test", True, "")
        m.reconcile([issue], "test", None, "")
        api.assert_not_called()
        m.reconcile([issue], "test", False, "")
        api.assert_called_once_with("issues/1", "-X", "PATCH", "-f", "state=closed")
