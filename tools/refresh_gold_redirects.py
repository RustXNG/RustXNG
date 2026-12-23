#!/usr/bin/env python3
"""Accept the current address of reference pages that their site has moved.

A gold URL that now redirects keeps counting, and its target is added next to
it. Redirects to a landing page or an error page are ignored. The rule never looks
at search results, so it cannot favour one engine.

Usage:
    python3 tools/refresh_gold_redirects.py bench/quality-heldout-60.json
"""

from __future__ import annotations

import concurrent.futures
import json
import re
import sys
import urllib.parse
import urllib.request
from pathlib import Path

from reference_urls import matches_reference


def target(url: str) -> str | None:
    for candidate in (url, url + ".html"):
        try:
            request = urllib.request.Request(candidate, headers={"User-Agent": "rustxng-quality-eval"})
            with urllib.request.urlopen(request, timeout=12) as response:
                return response.url
        except Exception:  # noqa: BLE001 - unreachable references stay unchanged
            continue
    return None


def moved(url: str, final: str | None) -> str | None:
    """Returns the prefix to add, or None when the reference still matches."""
    if final is None:
        return None
    parts = urllib.parse.urlsplit(final)
    if len(parts.path) <= 1 or re.search(r"404|not-?found", parts.path):
        return None
    clean = urllib.parse.urlunsplit((parts.scheme, parts.hostname or "", parts.path, "", ""))
    # A detailed page that redirects to a landing page has been removed.
    if clean.count("/") + 1 < url.rstrip("/").count("/"):
        return None
    clean = re.sub(r"(/index)?\.html?$", "", clean).rstrip("/")
    if matches_reference(clean, url) or matches_reference(clean + ".html", url):
        return None
    return clean


def main() -> int:
    for name in sys.argv[1:]:
        path = Path(name)
        data = json.loads(path.read_text(encoding="utf-8"))
        urls = sorted({gold for row in data["queries"] for gold in row["gold"]})
        with concurrent.futures.ThreadPoolExecutor(12) as pool:
            found = {url: moved(url, final) for url, final in zip(urls, pool.map(target, urls))}
        for row in data["queries"]:
            extra = [found[gold] for gold in row["gold"] if found[gold]]
            row["gold"] = list(dict.fromkeys(row["gold"] + extra))
        for url, new in found.items():
            if new:
                print(f"{path.name}: {url} -> {new}")
        path.write_text(json.dumps(data, ensure_ascii=False, indent=1) + "\n", encoding="utf-8")
    return 0


if __name__ == "__main__":
    sys.exit(main())
