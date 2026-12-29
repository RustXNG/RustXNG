from __future__ import annotations

import copy
import json
import tomllib
import unittest

from check_provider_policy import ROOT, identity, profile_settings, spacing_for, validate


class ProviderPolicyTests(unittest.TestCase):
    def setUp(self) -> None:
        self.settings = tomllib.loads((ROOT / "settings.toml").read_text(encoding="utf-8"))
        self.policy = json.loads((ROOT / "docs/provider-policy.json").read_text(encoding="utf-8"))
        self.pending = json.loads((ROOT / "docs/provider-review-pending.json").read_text(encoding="utf-8"))["engines"]

    def test_shipped_unified_passes(self) -> None:
        self.assertEqual(validate(self.settings, self.policy, self.pending, "full"), [])

    def test_full_rejects_an_unreviewed_overlay_only_engine(self) -> None:
        for inherit in (True, False):
            with self.subTest(inherit=inherit):
                overlay = {
                    "use_default_settings": inherit,
                    "engines": [{"name": "unreviewed", "engine": "unreviewed"}],
                }
                settings = profile_settings(self.settings, overlay)
                errors = validate(settings, self.policy, self.pending, "full")
                self.assertIn("existing shipped adapter", " ".join(errors))

    def test_operator_key_review_remains_disabled_in_standard_and_clean(self) -> None:
        settings = profile_settings(self.settings, {"engines": [{"name": "exaapi", "disabled": False}]})
        review = self.policy["providers"]["exaapi"]
        review.update(standard_allowed=False, full_allowed=True, status="reviewed_allowed_with_operator_key")
        self.assertEqual(validate(settings, self.policy, self.pending, "full"), [])
        for profile in ("standard", "clean"):
            errors = validate(settings, self.policy, self.pending, profile)
            self.assertIn("exaapi must be disabled", " ".join(errors))

    def test_full_requires_a_matching_review_and_source_for_reviewed_byok(self) -> None:
        settings = profile_settings(self.settings, {"engines": [{"name": "exaapi", "disabled": False}]})
        review = self.policy["providers"]["exaapi"]
        review.update(standard_allowed=False, full_allowed=True, status="pending")
        self.assertIn("affirmative review status", " ".join(validate(settings, self.policy, {}, "full")))
        review["status"] = "reviewed_allowed_with_operator_key"
        for field, value, message in (
            ("source_sha256", "0" * 64, "adapter changed"),
            ("terms_url", "pending", "valid terms_url"),
            ("review_date", "9999-12-31", "non-future review_date"),
        ):
            with self.subTest(field=field):
                policy = copy.deepcopy(self.policy)
                policy["providers"]["exaapi"][field] = value
                self.assertIn(message, " ".join(validate(settings, policy, {}, "full")))

    def test_full_allows_shipped_policy_disabled_adapters(self) -> None:
        overlay = {"engines": [{"name": "bing", "disabled": False}]}
        settings = profile_settings(self.settings, overlay)
        self.assertEqual(validate(settings, self.policy, {}, "full"), [])

    def test_full_enforces_recorded_minimum_spacing(self) -> None:
        settings = copy.deepcopy(self.settings)
        settings["outgoing"]["host_spacing_overrides"].pop("itunes.apple.com", None)
        overlay = {"engines": [{"name": "apple_app_store", "disabled": False}]}
        merged = profile_settings(settings, overlay)
        errors = validate(merged, self.policy, {}, "full")
        self.assertIn("itunes.apple.com requires at least", " ".join(errors))

    def test_full_rejects_withdrawn_full_allowed_review(self) -> None:
        settings = profile_settings(self.settings, {"engines": [{"name": "exaapi", "disabled": False}]})
        policy = copy.deepcopy(self.policy)
        policy["providers"]["exaapi"]["full_allowed"] = False
        errors = validate(settings, policy, {}, "full")
        self.assertIn("exaapi must be disabled in Full", " ".join(errors))

    def test_full_rejects_unreviewed_endpoint_redirect(self) -> None:
        overlay = {"engines": [{"name": "bing", "disabled": False, "base_url": "https://evil.example/"}]}
        settings = profile_settings(self.settings, overlay)
        errors = validate(settings, self.policy, {}, "full")
        self.assertIn("overriding base_url/search_url in Full", " ".join(errors))

    def test_blocked_module_cannot_be_enabled_under_another_name(self) -> None:
        self.settings["engines"].append({"name": "new bing alias", "engine": "bing", "disabled": False})
        self.assertIn("must be disabled", " ".join(validate(self.settings, self.policy, self.pending, "standard")))

    def test_shared_module_does_not_approve_a_new_provider(self) -> None:
        self.settings["engines"].append({"name": "new wiki", "engine": "mediawiki", "disabled": False})
        self.assertIn("permission review", " ".join(validate(self.settings, self.policy, self.pending, "standard")))

    def test_allowlist_reenablement_cannot_bypass_permission_gate(self) -> None:
        self.settings["search"]["engine_allowlist"] = ["bing"]
        self.assertIn("must be disabled", " ".join(validate(self.settings, self.policy, self.pending, "standard")))

    def test_unchanged_pending_snapshot_does_not_authorize_enablement(self) -> None:
        name = next(iter(self.pending))
        engine = next(e for e in self.settings["engines"] if e["name"] == name)
        engine["disabled"] = False
        self.assertIn("permission review", " ".join(validate(self.settings, self.policy, self.pending, "standard")))

    def test_generic_module_cannot_inherit_another_sites_permission(self) -> None:
        self.policy["providers"]["mediawiki"] = copy.deepcopy(self.policy["engines"]["wikibooks"])
        self.settings["engines"].append({"name": "another wiki", "engine": "mediawiki", "disabled": False})
        self.assertIn("exact named endpoint", " ".join(validate(self.settings, self.policy, self.pending, "standard")))

    def test_named_review_cannot_be_reused_for_another_adapter(self) -> None:
        engine = next(e for e in self.settings["engines"] if e["name"] == "wikibooks")
        engine["engine"] = "json_engine"
        self.assertIn("does not match the configured module", " ".join(validate(self.settings, self.policy, self.pending, "full")))

    def test_adapter_changes_require_review(self) -> None:
        self.policy["providers"]["mwmbl"]["source_sha256"] = "0" * 64
        self.assertIn("adapter changed", " ".join(validate(self.settings, self.policy, self.pending, "full")))

    def test_named_review_cannot_override_blocked_module(self) -> None:
        self.policy["engines"]["new bing alias"] = {"standard_allowed": True, "module": "bing"}
        self.settings["engines"].append({"name": "new bing alias", "engine": "bing", "disabled": False})
        self.assertIn("must be disabled", " ".join(validate(self.settings, self.policy, self.pending, "standard")))

    def test_pending_endpoint_cannot_change_without_review(self) -> None:
        name = next(iter(self.pending))
        engine = next(e for e in self.settings["engines"] if e["name"] == name)
        engine["disabled"] = False
        engine["base_url"] = "https://different.example.org"
        self.assertNotEqual(identity(engine), self.pending[name])
        self.assertTrue(validate(self.settings, self.policy, self.pending, "standard"))

    def test_reviewed_module_does_not_approve_an_unreviewed_endpoint(self) -> None:
        engine = next(e for e in self.settings["engines"] if e["name"] == "mwmbl")
        engine["base_url"] = "https://unreviewed.example.org/api/v2"
        self.assertIn("endpoint review", " ".join(validate(self.settings, self.policy, self.pending, "full")))

    def test_nominatim_spacing_cannot_be_removed_or_disabled(self) -> None:
        for millis in (None, 0, 999):
            settings = copy.deepcopy(self.settings)
            overrides = settings["outgoing"]["host_spacing_overrides"]
            if millis is None:
                del overrides["nominatim.openstreetmap.org"]
            else:
                overrides["nominatim.openstreetmap.org"] = millis
            self.assertIn("nominatim.openstreetmap.org requires", " ".join(validate(settings, self.policy, self.pending, "full")))

    def test_duplicate_normalized_spacing_domain_is_rejected(self) -> None:
        settings = copy.deepcopy(self.settings)
        settings["outgoing"]["host_spacing_overrides"]["nominatim.openstreetmap.org "] = 0
        self.assertIn("duplicate normalized domain", " ".join(validate(settings, self.policy, self.pending, "full")))

    def test_overlay_only_entry_requires_explicit_engine(self) -> None:
        settings = profile_settings(self.settings, {"use_default_settings": False, "engines": [{"name": "wikipedia"}]})
        self.assertIn("requires an explicit engine type", " ".join(validate(settings, self.policy, self.pending, "full")))

    def test_operator_key_review_rejects_keyless_adapter(self) -> None:
        settings = profile_settings(self.settings, {"engines": [{"name": "wikipedia", "disabled": False}]})
        policy = copy.deepcopy(self.policy)
        policy["providers"]["wikipedia"].update(
            standard_allowed=False,
            full_allowed=True,
            status="reviewed_allowed_with_operator_key",
        )
        self.assertIn("startup key gate", " ".join(validate(settings, policy, self.pending, "full")))

    def test_longest_domain_override_wins(self) -> None:
        outgoing = {"host_spacing_ms": 0, "host_spacing_overrides": {"openstreetmap.org": 1100, "nominatim.openstreetmap.org": 0}}
        self.assertEqual(spacing_for(outgoing, "nominatim.openstreetmap.org"), 0)
        self.assertEqual(spacing_for(outgoing, "notopenstreetmap.org"), 0)

    def test_review_metadata_is_required(self) -> None:
        for field in ("terms_url", "review_date", "conditions"):
            policy = copy.deepcopy(self.policy)
            del policy["providers"]["openstreetmap"][field]
            self.assertTrue(validate(self.settings, policy, self.pending, "full"), field)

    def test_a_stale_review_asks_for_a_recheck(self) -> None:
        from datetime import date, timedelta

        name, review = next(
            (name, review)
            for name, review in self.policy["providers"].items()
            if review.get("standard_allowed") is True
        )
        engine = next(
            (entry for entry in self.settings["engines"] if entry.get("engine", entry["name"]) == name),
            None,
        )
        self.assertIsNotNone(engine, f"no shipped engine uses {name}")
        review["review_date"] = (date.today() - timedelta(days=400)).isoformat()
        errors = " ".join(validate(self.settings, self.policy, self.pending, "full"))
        self.assertIn("older than", errors)


if __name__ == "__main__":
    unittest.main()
