#!/usr/bin/env python3
"""Classify changed files for CI path filtering (fail-closed)."""
from __future__ import annotations

import argparse
from pathlib import Path, PurePosixPath

ALL_AREAS = ("rust", "docker", "tools", "docs", "sdk", "site", "workflows")
MAX_API_FILES = 2999

RUST_EXACT = {
    "Cargo.toml",
    "Cargo.lock",
    "build.rs",
    "rustfmt.toml",
    "deny.toml",
    "settings.toml",
    "settings.full.toml",
    "settings.clean.toml",
    ".github/workflows/ci.yml",
    ".github/workflows/security.yml",
    ".github/security-baseline.json",
}
RUST_PREFIXES = (
    "src/",
    "tests/",
    "examples/",
    "native/",
    "templates/",
    "static/",
    "data/",
    "crates/",
    "fuzz/",
)

DOCKER_EXACT = {
    "Dockerfile",
    ".dockerignore",
    "LICENSE",
    "NOTICE",
    "tools/smoke_container.sh",
    ".github/workflows/docker.yml",
    ".github/workflows/ci.yml",
}

WORKFLOW_EXACT = {
    ".mergify.yml",
    "release-please-config.json",
    ".github/dependabot.yml",
    ".github/release-targets.json",
    ".github/security-baseline.json",
    "tools/release_tools.py",
    "tools/release_state.py",
    "tools/check_audit.py",
    "tools/dependabot_autofix.py",
    "tools/maintenance.py",
    "tools/ci_changes.py",
    "tools/test_release_tools.py",
    "tools/test_release_state.py",
    "tools/test_check_audit.py",
    "tools/test_dependabot_autofix.py",
    "tools/test_maintenance.py",
    "tools/test_retry_ci.py",
    "tools/test_ci_changes.py",
}

NON_RUST_KNOWN_EXACT = {
    ".dockerignore",
    ".editorconfig",
    ".gitattributes",
    ".gitignore",
    ".markdownlint.json",
    ".mergify.yml",
    ".release-please-manifest.json",
    "Dockerfile",
    "LICENSE",
    "NOTICE",
    "release-please-config.json",
}
NON_RUST_KNOWN_PREFIXES = (
    ".github/",
    "bench/",
    "deploy/",
    "docs/",
    "sdk/",
    "site/",
    "tools/",
)


def _normalize(raw: str) -> str:
    cleaned = raw.strip().replace("\\", "/")
    while cleaned.startswith("./"):
        cleaned = cleaned[2:]
    return PurePosixPath(cleaned).as_posix() if cleaned else ""


def classify(event_name: str, files: list[str] | None, *, fail_closed: bool = False) -> dict[str, bool]:
    """Return CI area booleans; unknown or non-PR inputs default to all True."""
    if fail_closed or event_name != "pull_request" or not files or len(files) >= MAX_API_FILES:
        return {area: True for area in ALL_AREAS}

    result = {area: False for area in ALL_AREAS}
    for raw in files:
        path = _normalize(raw)
        if not path or path.startswith("/") or ".." in PurePosixPath(path).parts:
            return {area: True for area in ALL_AREAS}

        is_md = path.endswith(".md")
        if is_md or path.startswith(("docs/", "deploy/")) or path == ".markdownlint.json":
            result["docs"] = True
            result["tools"] = True

        if path.startswith("site/") or path == ".github/workflows/ci.yml":
            result["site"] = True

        if path.startswith("sdk/") or path in ("docs/openapi.yaml", ".github/workflows/ci.yml"):
            result["sdk"] = True
            result["tools"] = True

        if path.startswith(".github/") or path in WORKFLOW_EXACT:
            result["workflows"] = True
            result["tools"] = True

        if (
            path.startswith(("tools/", "bench/"))
            or path in (
                "Cargo.toml",
                "Cargo.lock",
                "CHANGELOG.md",
                ".release-please-manifest.json",
                ".editorconfig",
                ".gitattributes",
                ".gitignore",
                "settings.toml",
                "settings.full.toml",
                "settings.clean.toml",
            )
        ):
            result["tools"] = True

        if path in DOCKER_EXACT:
            result["docker"] = True

        if path in RUST_EXACT or path.startswith(RUST_PREFIXES):
            result["rust"] = True
            result["docker"] = True
            result["tools"] = True
        elif not (
            is_md
            or path in NON_RUST_KNOWN_EXACT
            or path.startswith(NON_RUST_KNOWN_PREFIXES)
        ):
            # Fail closed on unrecognized root/config files.
            result["rust"] = True
            result["docker"] = True
            result["tools"] = True

    return result


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--event", required=True)
    parser.add_argument("--files", type=Path)
    parser.add_argument("--fail-closed", action="store_true")
    args = parser.parse_args(argv)

    file_list: list[str] | None = None
    if args.files is not None and args.files.is_file():
        file_list = [
            line.strip()
            for line in args.files.read_text(encoding="utf-8").splitlines()
            if line.strip()
        ]
    flags = classify(args.event, file_list, fail_closed=args.fail_closed)
    for area in ALL_AREAS:
        print(f"{area}={'true' if flags[area] else 'false'}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
