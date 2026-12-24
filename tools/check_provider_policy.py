#!/usr/bin/env python3
"""Check affirmative provider reviews for every shipped profile."""
from __future__ import annotations

import hashlib
import json
import tomllib
from datetime import date
from pathlib import Path
from urllib.parse import urlsplit

from provider_policy import GENERIC_MODULES, adapter_source, review_for

ROOT = Path(__file__).resolve().parent.parent

# プロバイダーの条件は変わるので、記録が古いまま有効扱いされないようにする。
# 期限切れは自動的な無効化ではなく、再確認を要求するエラーとして扱う。
REVIEW_MAX_AGE_DAYS = 365


def identity(engine: dict) -> dict:
    return {
        "module": engine.get("engine", engine["name"]),
        "base_url": engine.get("base_url", ""),
        "search_url": engine.get("search_url", ""),
    }


def spacing_for(outgoing: dict, host: str) -> int:
    matches = [
        (domain, millis)
        for key, millis in outgoing.get("host_spacing_overrides", {}).items()
        if (domain := key.strip().lstrip(".").lower())
        and (host == domain or host.endswith("." + domain))
    ]
    return max(matches, key=lambda item: len(item[0]))[1] if matches else outgoing.get("host_spacing_ms", 0)


def profile_settings(settings: dict, overlay: dict) -> dict:
    """Mirror the engine and rate limit settings used by the Rust profile loader."""
    engines = overlay.get("engines", [])
    if overlay.get("use_default_settings", True):
        merged = {entry["name"]: entry.copy() for entry in settings["engines"]}
        for entry in engines:
            name = entry["name"]
            if name not in merged:
                merged[name] = entry.copy()
                continue
            # Rust keeps the original adapter and never clears the inactive flag.
            base = merged[name]
            module = base.get("engine", name)
            inactive = base.get("inactive", False) or entry.get("inactive", False)
            base.update(entry, engine=module, inactive=inactive)
        engines = list(merged.values())
    reviewed = {**settings, "engines": engines}
    for section in ("search", "outgoing"):
        reviewed[section] = {**settings.get(section, {}), **overlay.get(section, {})}
    reviewed["outgoing"]["host_spacing_overrides"] = {
        **settings.get("outgoing", {}).get("host_spacing_overrides", {}),
        **overlay.get("outgoing", {}).get("host_spacing_overrides", {}),
    }
    return reviewed


def validate(settings: dict, policy: dict, pending: dict, profile: str = "standard") -> list[str]:
    errors = []
    allowlist = {name.strip().lower() for name in settings.get("search", {}).get("engine_allowlist", [])}
    for engine in settings["engines"]:
        if engine.get("inactive", False):
            continue
        if allowlist:
            if engine["name"].lower() not in allowlist and engine.get("engine", engine["name"]).lower() not in allowlist:
                continue
        elif engine.get("disabled", False):
            continue
        name = engine["name"]
        module = engine.get("engine", name)
        review = review_for(engine, policy)
        allowed = review.get("standard_allowed")
        full_allowed = profile == "full" and review.get("full_allowed") is True
        if allowed is False and not full_allowed:
            errors.append(f"{name}: {module} must be disabled in {profile.title()} ({review.get('decision')})")
        elif allowed is True or full_allowed:
            standard_review = allowed is True and review.get("status") == "reviewed_allowed_for_scope"
            key_review = full_allowed and review.get("status") == "reviewed_allowed_with_operator_key"
            if not (standard_review or key_review):
                errors.append(f"{name}: affirmative review status required")
            source = adapter_source(ROOT, module)
            if not source.exists() or hashlib.sha256(source.read_bytes()).hexdigest() != review.get("source_sha256"):
                errors.append(f"{name}: adapter changed; verify endpoint/use conditions and update its review")
            if module in GENERIC_MODULES and name not in policy.get("engines", {}):
                errors.append(f"{name}: generic module {module} needs an exact named endpoint review")
            if (name in policy.get("engines", {}) and review.get("module") != module) or review.get("module", module) != module:
                errors.append(f"{name}: reviewed module does not match the configured module")
            for field in ("base_url", "search_url"):
                if engine.get(field, "") != review.get(field, ""):
                    errors.append(f"{name}: configured {field} needs a separate endpoint review")
            for field in ("request_url", "access_method", "status", "decision", "conditions"):
                if not review.get(field):
                    errors.append(f"{name}: reviewed provider needs {field}")
            try:
                terms_url = review.get("terms_url")
                if not isinstance(terms_url, str) or any(c.isspace() for c in terms_url):
                    raise ValueError("invalid terms URL")
                terms = urlsplit(terms_url)
                if terms.scheme not in ("https", "http") or not terms.hostname:
                    raise ValueError("invalid terms URL")
            except ValueError:
                errors.append(f"{name}: reviewed provider needs a valid terms_url")
            try:
                reviewed_on = date.fromisoformat(review.get("review_date", ""))
                if reviewed_on > date.today():
                    raise ValueError("future review date")
                if (date.today() - reviewed_on).days > REVIEW_MAX_AGE_DAYS:
                    errors.append(
                        f"{name}: review is older than {REVIEW_MAX_AGE_DAYS} days; re-check the provider conditions"
                    )
            except (TypeError, ValueError):
                errors.append(f"{name}: valid non-future review_date required")
            if minimum := review.get("minimum_spacing_ms"):
                host = review["rate_limit_host"]
                if spacing_for(settings.get("outgoing", {}), host) < minimum:
                    errors.append(f"{name}: {host} requires at least {minimum} ms between requests")
        else:
            errors.append(f"{name}: {profile.title()} provider needs an affirmative permission review; a pending snapshot is not approval")
    return errors


def main() -> None:
    settings = tomllib.loads((ROOT / "settings.toml").read_text(encoding="utf-8"))
    policy = json.loads((ROOT / "docs/provider-policy.json").read_text(encoding="utf-8"))
    errors = validate(settings, policy, {})
    for profile in ("clean", "full"):
        overlay = tomllib.loads((ROOT / f"settings.{profile}.toml").read_text(encoding="utf-8"))
        errors.extend(validate(profile_settings(settings, overlay), policy, {}, profile))
    if errors:
        raise SystemExit("\n".join(errors))
    print("Standard, Clean and Full policy checks passed: every enabled entry has a recorded conditional review.")


if __name__ == "__main__":
    main()
