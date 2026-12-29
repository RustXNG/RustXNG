#!/usr/bin/env python3
"""Check provider reviews and spacing invariants for shipped profiles."""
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


def normalize_domain(key: str) -> str:
    return key.strip().lstrip(".").lower()


def spacing_for(outgoing: dict, host: str) -> int:
    matches = [
        (domain, millis)
        for key, millis in outgoing.get("host_spacing_overrides", {}).items()
        if (domain := normalize_domain(key))
        and (host == domain or host.endswith("." + domain))
    ]
    return max(matches, key=lambda item: len(item[0]))[1] if matches else outgoing.get("host_spacing_ms", 0)


def duplicate_spacing_domains(outgoing: dict) -> list[str]:
    seen: dict[str, str] = {}
    duplicates: list[str] = []
    for key in outgoing.get("host_spacing_overrides", {}):
        domain = normalize_domain(key)
        if not domain:
            continue
        if domain in seen:
            duplicates.append(domain)
        else:
            seen[domain] = key
    return sorted(set(duplicates))


def has_startup_key_gate(source: Path) -> bool:
    if not source.exists():
        return False
    text = source.read_text(encoding="utf-8")
    _, sep, after = text.partition("fn from_config")
    if not sep:
        return False
    # Inspect the from_config block (before the next `impl ` or `fn ` at column 0..4).
    body = after.split("\nimpl ", 1)[0]
    has_key = "api_key" in body or "_API_KEY" in body
    fails_closed = "Err(" in body or "?" in body
    return has_key and fails_closed


def profile_settings(settings: dict, overlay: dict) -> dict:
    """Mirror the engine and rate limit settings used by the Rust profile loader."""
    engines = overlay.get("engines", [])
    if overlay.get("use_default_settings", True):
        merged = {entry["name"]: entry.copy() for entry in settings["engines"]}
        for entry in engines:
            name = entry["name"]
            if name not in merged:
                copy = entry.copy()
                copy["_overlay_only"] = True
                merged[name] = copy
                continue
            # Rust keeps the original adapter and never clears the inactive flag.
            base = merged[name]
            module = base.get("engine", name)
            inactive = base.get("inactive", False) or entry.get("inactive", False)
            endpoint_overridden = any(
                field in entry and entry.get(field, "") != base.get(field, "")
                for field in ("base_url", "search_url")
            )
            base.update(entry, engine=module, inactive=inactive)
            if endpoint_overridden:
                base["_endpoint_overridden"] = True
        engines = list(merged.values())
    else:
        engines = [{**entry, "_overlay_only": True} for entry in engines]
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
    for domain in duplicate_spacing_domains(settings.get("outgoing", {})):
        errors.append(f"host_spacing_overrides: duplicate normalized domain {domain}")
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
        if engine.get("_overlay_only") and not engine.get("engine"):
            errors.append(f"{name}: overlay-only engine requires an explicit engine type")
            continue
        module = engine.get("engine", name)
        review = review_for(engine, policy)
        allowed = review.get("standard_allowed")
        full_allowed = profile == "full" and review.get("full_allowed") is True
        if allowed is True or full_allowed:
            standard_review = allowed is True and review.get("status") == "reviewed_allowed_for_scope"
            key_review = full_allowed and review.get("status") == "reviewed_allowed_with_operator_key"
            if not (standard_review or key_review):
                errors.append(f"{name}: affirmative review status required")
            source = adapter_source(ROOT, module)
            if not source.exists() or hashlib.sha256(source.read_bytes()).hexdigest() != review.get("source_sha256"):
                errors.append(f"{name}: adapter changed; verify endpoint/use conditions and update its review")
            if key_review and not standard_review and not has_startup_key_gate(source):
                errors.append(f"{name}: reviewed_allowed_with_operator_key requires a startup key gate in from_config")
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
        elif profile == "full":
            if review.get("full_allowed") is False or review.get("status") == "reviewed_allowed_with_operator_key":
                errors.append(f"{name}: {module} must be disabled in Full ({review.get('decision')})")
                continue
            source = adapter_source(ROOT, module)
            if engine.get("_overlay_only") or not source.exists():
                errors.append(
                    f"{name}: Full provider must reference an existing shipped adapter or hold an affirmative review"
                )
                continue
            if engine.get("_endpoint_overridden"):
                errors.append(f"{name}: overriding base_url/search_url in Full requires an affirmative endpoint review")
                continue
            if minimum := review.get("minimum_spacing_ms"):
                host = review["rate_limit_host"]
                if spacing_for(settings.get("outgoing", {}), host) < minimum:
                    errors.append(f"{name}: {host} requires at least {minimum} ms between requests")
        elif allowed is False:
            errors.append(f"{name}: {module} must be disabled in {profile.title()} ({review.get('decision')})")
        else:
            errors.append(f"{name}: {profile.title()} provider needs an affirmative permission review; a pending snapshot is not approval")
    return errors


def main() -> None:
    settings = tomllib.loads((ROOT / "settings.toml").read_text(encoding="utf-8"))
    policy = json.loads((ROOT / "docs/provider-policy.json").read_text(encoding="utf-8"))
    errors = validate(settings, policy, {})
    for profile in ("clean", "full"):
        overlay = tomllib.loads((ROOT / f"settings.{profile}.toml").read_text(encoding="utf-8"))
        merged = profile_settings(settings, overlay)
        errors.extend(validate(merged, policy, {}, profile))
        if profile == "clean":
            if merged.get("search", {}).get("mode") != "local_only":
                errors.append("clean: settings.clean.toml must enforce search.mode = 'local_only'")
            if any(
                not e.get("inactive", False) and not e.get("disabled", False)
                for e in merged["engines"]
            ):
                errors.append("clean: settings.clean.toml must enable zero external engines")
    if errors:
        raise SystemExit("\n".join(errors))
    print(
        "Standard, Clean and Full policy checks passed: Standard/Clean entries hold recorded "
        "conditional reviews; Full reviewed entries, shipped adapters, and host spacing verified."
    )


if __name__ == "__main__":
    main()
