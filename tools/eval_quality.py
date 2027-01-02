#!/usr/bin/env python3
"""Measure the quality of a RustXNG instance on a fixed question set.

For every question the script asks the instance for JSON results and checks
whether one of the gold URL prefixes matches at a structural path boundary
in the top 10 results. It also reports gold-host matches in the top five,
latency, and response size.

Usage:
    python3 tools/eval_quality.py --base http://127.0.0.1:8905
    python3 tools/eval_quality.py --base http://127.0.0.1:8905 \
        --params "strategy=staged&max_results=10" --json bench/quality-staged.json
    python3 tools/eval_quality.py --questions bench/quality-multilingual.json \
        --by-lang --by-category

Use --by-lang or --by-category to group the metrics by language or category.
Use both flags to also group by language/category.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import shutil
import statistics
import subprocess
import sys
import time
import urllib.parse
import urllib.request
from datetime import datetime, timezone
from pathlib import Path
from typing import Callable

from reference_urls import first_hit_rank

ROOT = Path(__file__).resolve().parent.parent


def search(base: str, query: str, extra: dict[str, str], timeout: float, retain_payload: bool = False) -> dict:
    params = {"q": query, "format": "json", "max_results": "10", **extra}
    url = base.rstrip("/") + "/search?" + urllib.parse.urlencode(params)
    request = urllib.request.Request(url, headers={"User-Agent": "rustxng-quality-eval"})
    started = time.perf_counter()
    try:
        with urllib.request.urlopen(request, timeout=timeout) as response:
            body = response.read()
    except Exception as error:  # noqa: BLE001 - the report wants the reason
        millis = (time.perf_counter() - started) * 1000
        return {"error": f"{type(error).__name__}: {error}", "millis": millis, "urls": [], "bytes": 0}
    millis = (time.perf_counter() - started) * 1000
    try:
        payload = json.loads(body)
    except json.JSONDecodeError:
        return {"error": "invalid JSON", "millis": millis, "urls": [], "bytes": len(body)}
    items = payload.get("results") or []
    urls = [str(item.get("url", "")) for item in items]
    # Which engines found each result, for per-engine contribution reports.
    engines = [list(item.get("engines") or [item.get("engine", "")]) for item in items]
    unresponsive = payload.get("unresponsive_engines") or []
    return {
        **({"payload": payload} if retain_payload else {}),
        "millis": millis,
        "urls": urls,
        "engines": engines,
        "bytes": len(body),
        "unresponsive": len(unresponsive),
        "unresponsive_engines": [
            item[0] if isinstance(item, list) and item else str(item)
            for item in unresponsive
        ],
    }


def hit_rank(urls: list[str], gold: list[str]) -> int | None:
    return first_hit_rank(urls[:10], gold)


def normalized_host(url: str) -> str | None:
    try:
        host = urllib.parse.urlsplit(url).hostname
    except ValueError:
        return None
    return (host or "").lower().removeprefix("www.") or None


def domain_hit_rank(urls: list[str], gold: list[str]) -> int | None:
    hosts = {normalized_host(url) for url in gold}
    hosts.discard(None)
    return next(
        (rank for rank, url in enumerate(urls[:10], 1) if normalized_host(url) in hosts),
        None,
    )


def _percentile(ordered: list[float], pct: float) -> float:
    if not ordered:
        return 0.0
    index = min(len(ordered) - 1, max(0, int(round(pct * len(ordered))) - 1))
    return round(ordered[index], 1)


def summarize(rows: list[dict]) -> dict:
    total = len(rows)
    hits5 = sum(1 for row in rows if row["rank"] is not None and row["rank"] <= 5)
    hits1 = sum(1 for row in rows if row["rank"] == 1)
    hits10 = sum(1 for row in rows if row["rank"] is not None and row["rank"] <= 10)
    domain_hits5 = sum(1 for row in rows if 1 <= (row.get("domain_rank") or 0) <= 5)
    zero_results = sum(1 for row in rows if not (row.get("urls") or []))
    mrr = sum(1.0 / row["rank"] for row in rows if row["rank"] is not None) / max(total, 1)
    latencies = sorted(row["millis"] for row in rows)
    return {
        "questions": total,
        "hit@1": hits1,
        "hit@5": hits5,
        "hit@10": hits10,
        "domain_hit@5": domain_hits5,
        "zero_results": zero_results,
        "mrr@10": round(mrr, 3),
        "median_ms": round(statistics.median(latencies), 1) if latencies else 0,
        "p90_ms": _percentile(latencies, 0.90),
        "p95_ms": _percentile(latencies, 0.95),
    }


def _provenance() -> dict[str, str | None]:
    commit = None
    try:
        out = subprocess.run(
            ["git", "rev-parse", "HEAD"],
            cwd=str(ROOT),
            capture_output=True,
            text=True,
            timeout=2,
            check=False,
        )
        if out.returncode == 0:
            commit = out.stdout.strip() or None
    except Exception:  # noqa: BLE001
        commit = None
    settings_path = Path(os.environ.get("SEARXNG_SETTINGS_PATH") or (ROOT / "settings.toml"))
    settings_sha = None
    if settings_path.is_file():
        settings_sha = hashlib.sha256(settings_path.read_bytes()).hexdigest()
    return {
        "recorded_at": datetime.now(timezone.utc).isoformat(),
        "git_commit": commit,
        "settings_path": str(settings_path),
        "settings_sha256": settings_sha,
    }


def summarize_groups(rows: list[dict], key: Callable[[dict], str]) -> dict[str, dict]:
    grouped: dict[str, list[dict]] = {}
    for row in rows:
        grouped.setdefault(key(row), []).append(row)
    return {label: summarize(group) for label, group in grouped.items()}


def by_language(rows: list[dict]) -> dict[str, dict]:
    return summarize_groups(rows, lambda row: str(row.get("lang") or "unknown"))


def format_summary(group: dict) -> str:
    count = group["questions"]
    return (
        f"questions={count}  hit@1={group['hit@1']}/{count}  hit@5={group['hit@5']}/{count}  "
        f"hit@10={group['hit@10']}/{count}  dom@5={group['domain_hit@5']}/{count}  "
        f"MRR@10={group['mrr@10']:.3f}"
    )


def print_groups(label: str, groups: dict[str, dict]) -> None:
    print(f"by {label}:")
    width = max(map(len, groups), default=0)
    for name, group in groups.items():
        print(f"  {name:<{width}}  {format_summary(group)}  median={group['median_ms']:.0f} ms")


def restart_instance(binary: str, port: int, base: str, attempts: int = 40) -> None:
    """Stop whatever listens on the port, start the binary and wait for /healthz.

    Raises ValueError or RuntimeError instead of returning silently: a run that
    kept going would measure whatever else answers on that port.
    """
    if not Path(binary).is_file():
        raise ValueError(f"restart binary not found: {binary}")
    if shutil.which("fuser") is None:
        raise RuntimeError(
            "restarting needs fuser (psmisc) to free the port; install it or "
            "start the instance yourself and pass --base"
        )
    # Kill whatever listens on the port. A pkill -f pattern would also match the
    # shell that launched this script (its command line contains the pattern).
    subprocess.run(
        f"fuser -k {port}/tcp",
        shell=True,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    time.sleep(1)
    process = subprocess.Popen(
        [binary, "--port", str(port)],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    for _ in range(attempts):
        time.sleep(0.5)
        code = process.poll()
        if code is not None:
            raise RuntimeError(
                f"{binary} exited with {code} before becoming ready on port {port}"
            )
        try:
            with urllib.request.urlopen(f"{base}/healthz", timeout=2) as response:
                if response.status == 200:
                    return
        except Exception:  # noqa: BLE001 - still starting
            continue
    process.kill()
    raise RuntimeError(
        f"{binary} did not answer {base}/healthz after {attempts * 0.5:.0f}s"
    )


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--base", default="http://127.0.0.1:8905")
    parser.add_argument("--questions", default=str(ROOT / "bench" / "quality-questions-100.json"))
    parser.add_argument("--params", default="", help="extra query parameters, e.g. strategy=staged")
    parser.add_argument("--timeout", type=float, default=60.0)
    parser.add_argument("--json", dest="json_path", default=None)
    parser.add_argument("--delay", type=float, default=1.0)
    parser.add_argument(
        "--restart-binary",
        default=None,
        help="restart this binary every --restart-every questions, so engine "
        "suspensions from the run itself do not pollute the later questions",
    )
    parser.add_argument("--restart-every", type=int, default=20)
    parser.add_argument(
        "--by-lang",
        action="store_true",
        help="group metrics by each question's lang field",
    )
    parser.add_argument(
        "--by-category",
        action="store_true",
        help="group metrics by each question's category field",
    )
    parser.add_argument(
        "--send-language",
        action="store_true",
        help="pass each question's lang field as the request's language "
        "parameter, comparing explicit-language searches instead of "
        "the default query-script fallback",
    )
    parser.add_argument("--port", type=int, default=8979)
    parser.add_argument("--retain-payload", action="store_true", help="Retain the complete JSON response for offline payload-budget comparisons")
    args = parser.parse_args()

    extra: dict[str, str] = {}
    for item in args.params.split("&"):
        if not item:
            continue
        key, _, value = item.partition("=")
        extra[key] = value

    questions = json.loads(Path(args.questions).read_text(encoding="utf-8"))["queries"]
    base = args.base
    rows = []
    if args.restart_binary:
        # start a fresh instance for the first batch too
        base = f"http://127.0.0.1:{args.port}"
        try:
            restart_instance(args.restart_binary, args.port, base)
        except (ValueError, RuntimeError) as error:
            print(f"error: {error}", file=sys.stderr)
            return 2
        print("  (started instance)", file=sys.stderr)
    for index, question in enumerate(questions):
        if args.restart_binary and index and index % args.restart_every == 0:
            base = f"http://127.0.0.1:{args.port}"
            try:
                restart_instance(args.restart_binary, args.port, base)
            except (ValueError, RuntimeError) as error:
                print(f"error: {error}", file=sys.stderr)
                return 2
            print(f"  (restarted instance at question {index})", file=sys.stderr)
        params = dict(extra)
        if args.send_language and question.get("lang"):
            params["language"] = str(question["lang"])
        result = search(base, question["query"], params, args.timeout, args.retain_payload)
        urls = result.get("urls") or []
        rank = hit_rank(urls, question["gold"])
        domain_rank = domain_hit_rank(urls, question["gold"])
        rows.append({**question, "rank": rank, "domain_rank": domain_rank, **result})
        print(
            f"{question['id']:<18} {('hit@%d' % rank) if rank else 'miss':<8} "
            f"{result.get('millis', 0):>7.0f} ms  {result.get('bytes', 0):>7} B  "
            f"n={len(result.get('urls') or []):>2}  {question['query']}"
        )
        if args.delay:
            time.sleep(args.delay)

    sizes = [row["bytes"] for row in rows if row.get("bytes")]
    report = {
        "provenance": _provenance(),
        "base": base,
        "params": extra,
        "send_language": bool(args.send_language),
        **summarize(rows),
        "median_bytes": int(statistics.median(sizes)) if sizes else 0,
        "errors": sum(1 for row in rows if row.get("error")),
        "rows": rows,
    }
    if args.by_lang:
        report["by_language"] = by_language(rows)
    if args.by_category:
        report["by_category"] = summarize_groups(rows, lambda row: str(row.get("category") or "unknown"))
    if args.by_lang and args.by_category:
        report["by_lang_category"] = summarize_groups(
            rows, lambda row: f"{row.get('lang') or 'unknown'}/{row.get('category') or 'unknown'}"
        )
    print()
    print(format_summary(report))
    print(f"median latency={report['median_ms']} ms  median response={report['median_bytes']} B  errors={report['errors']}")
    if args.by_lang:
        print_groups("language", report["by_language"])
    if args.by_category:
        print_groups("category", report["by_category"])
    if args.by_lang and args.by_category:
        print_groups("language/category", report["by_lang_category"])
    if args.json_path:
        Path(args.json_path).write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
        print(f"wrote {args.json_path}")
    return 0 if report["errors"] == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
