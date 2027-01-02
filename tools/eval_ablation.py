#!/usr/bin/env python3
"""Reproducible multi-arm search ablation runner with full failure provenance.

Evaluates search arms under counterbalanced order:
  - exa_api:        paid Search API, opt in with EXA_API_KEY and --exa-max-calls
  - exa_standalone: direct calls to Exa's official public MCP endpoint
  - rx_no_exa:      RustXNG with both Exa engines excluded
  - rx_default:     RustXNG default unified configuration (includes `exa mcp`)
  - rx_rerank:      RustXNG with local semantic reranking enabled

Records raw HTTP status, MCP error/rate-limit flags, zero-result reasons,
latency percentiles (p50/p90/p95/p99), provenance hashes, and full per-query rows.
"""

from __future__ import annotations

import argparse
import hashlib
import http.client
import json
import os
import statistics
import subprocess
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from datetime import UTC, datetime
from pathlib import Path
from typing import Any

from eval_quality import domain_hit_rank, hit_rank, normalized_host

ROOT = Path(__file__).resolve().parent.parent
EXA_MCP_ENDPOINT = "https://mcp.exa.ai/mcp"
MAX_RESPONSE_BYTES = 4 * 1024 * 1024


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):  # type: ignore[override]
        return None


_NO_REDIRECT_OPENER = urllib.request.build_opener(_NoRedirect())


def _read_bounded(resp: Any, limit: int = MAX_RESPONSE_BYTES) -> tuple[bytes, bool]:
    data = resp.read(limit + 1)
    if len(data) > limit:
        return data[:limit], True
    return data, False


def _percentile(ordered: list[float], pct: float) -> float:
    if not ordered:
        return 0.0
    index = min(len(ordered) - 1, max(0, round(pct * len(ordered)) - 1))
    return round(ordered[index], 1)


def parse_exa_mcp_blocks(text: str) -> list[str]:
    urls: list[str] = []
    saw_title = False
    for line in text.splitlines():
        if line.startswith("Title: "):
            saw_title = True
            continue
        trimmed = line.strip()
        if saw_title and trimmed.startswith("URL:"):
            url = trimmed.split(":", 1)[1].strip()
            if url.startswith(("http://", "https://")):
                urls.append(url)
            saw_title = False
    return urls[:10]


_EXA_OPENER = urllib.request.build_opener(urllib.request.ProxyHandler({}), _NoRedirect())


def query_exa_api(query: str, api_key: str, timeout: float = 20.0) -> dict[str, Any]:
    if not api_key or not api_key.isascii() or not api_key.isprintable() or " " in api_key:
        raise ValueError("invalid EXA_API_KEY")
    request = urllib.request.Request(
        "https://api.exa.ai/search",
        data=json.dumps({"query": query, "type": "auto", "numResults": 10}).encode(),
        headers={"x-api-key": api_key, "Content-Type": "application/json"},
    )
    started = time.perf_counter()
    row: dict[str, Any] = {"http_status": None, "urls": [], "bytes": 0, "rate_limited": False}
    try:
        with _EXA_OPENER.open(request, timeout=timeout) as response:
            row["http_status"] = response.status
            raw, truncated = _read_bounded(response)
        row["bytes"] = len(raw)
        if truncated:
            row["failure_reason"] = "response_too_large"
        elif api_key.encode() in raw:
            row["failure_reason"] = "unexpected_echo"
        else:
            payload = json.loads(raw)
            results = payload.get("results") if isinstance(payload, dict) else None
            if not isinstance(results, list) or len(results) > 10 or not all(
                isinstance(item, dict) and isinstance(item.get("url"), str)
                and item["url"].startswith(("https://", "http://"))
                and api_key not in item["url"] for item in results
            ):
                row["failure_reason"] = "invalid_response"
            else:
                row["urls"] = [item["url"] for item in results]
                row["failure_reason"] = None if results else "empty_200"
                cost = payload.get("costDollars")
                if isinstance(cost, dict) and type(cost.get("total")) in (int, float) and 0 <= cost["total"] < 100:
                    row["cost_usd"] = cost["total"]
    except urllib.error.HTTPError as exc:
        row.update(http_status=exc.code, rate_limited=exc.code == 429, failure_reason=f"http_{exc.code}")
        exc.close()
    except (OSError, ValueError, RecursionError, http.client.HTTPException) as exc:
        row["failure_reason"] = type(exc).__name__
    row["millis"] = (time.perf_counter() - started) * 1000
    return row


def query_exa_standalone(query: str, timeout: float = 20.0) -> dict[str, Any]:
    payload = json.dumps({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": "web_search_exa",
            "arguments": {"query": query, "numResults": 10, "contextMaxCharacters": 4000},
        },
    }).encode("utf-8")
    headers = {
        "Content-Type": "application/json",
        "Accept": "application/json, text/event-stream",
        "User-Agent": "rustxng-ablation-eval",
    }
    req = urllib.request.Request(EXA_MCP_ENDPOINT, data=payload, headers=headers, method="POST")
    started = time.perf_counter()
    http_status: int | None = None
    try:
        with _NO_REDIRECT_OPENER.open(req, timeout=timeout) as resp:
            http_status = resp.status
            raw, truncated = _read_bounded(resp)
    except urllib.error.HTTPError as exc:
        millis = (time.perf_counter() - started) * 1000
        try:
            raw, _ = _read_bounded(exc)
        except (OSError, http.client.HTTPException):
            raw = b""
        finally:
            exc.close()
        return {
            "millis": millis,
            "http_status": exc.code,
            "bytes": len(raw),
            "urls": [],
            "rate_limited": exc.code == 429,
            "failure_reason": f"http_{exc.code}",
            "raw_snippet": raw[:300].decode("utf-8", errors="replace"),
        }
    except Exception as exc:  # noqa: BLE001
        millis = (time.perf_counter() - started) * 1000
        return {
            "millis": millis,
            "http_status": http_status,
            "bytes": 0,
            "urls": [],
            "rate_limited": False,
            "failure_reason": f"{type(exc).__name__}: {exc}",
            "raw_snippet": "",
        }
    millis = (time.perf_counter() - started) * 1000
    if truncated:
        return {
            "millis": millis,
            "http_status": http_status,
            "bytes": len(raw),
            "urls": [],
            "rate_limited": False,
            "failure_reason": "response_too_large",
            "raw_snippet": "",
        }
    body_text = raw.decode("utf-8", errors="replace")
    rpc: dict[str, Any] | None = None
    stripped = body_text.strip()
    if stripped.startswith("{"):
        try:
            rpc = json.loads(stripped)
        except json.JSONDecodeError:
            rpc = None
    else:
        for block in stripped.replace("\r\n", "\n").split("\n\n"):
            data_lines = [
                ln.split(":", 1)[1].strip()
                for ln in block.splitlines()
                if ln.startswith("data:")
            ]
            if not data_lines:
                continue
            joined = "\n".join(data_lines)
            if not joined.startswith("{"):
                continue
            try:
                candidate = json.loads(joined)
            except json.JSONDecodeError:
                continue
            if isinstance(candidate, dict) and ("result" in candidate or "error" in candidate):
                rpc = candidate
                break
            if rpc is None and isinstance(candidate, dict):
                rpc = candidate

    if not isinstance(rpc, dict):
        return {
            "millis": millis,
            "http_status": http_status,
            "bytes": len(raw),
            "urls": [],
            "rate_limited": False,
            "failure_reason": "parse_error",
            "raw_snippet": body_text[:300],
        }
    result = rpc.get("result") or {}
    meta = result.get("_meta") or {}
    is_error = bool(result.get("isError"))
    rate_limited = bool(meta.get("ai.exa/rateLimited"))
    text_parts = [
        item.get("text", "")
        for item in (result.get("content") or [])
        if isinstance(item, dict) and item.get("type") == "text"
    ]
    joined_text = "\n".join(text_parts)
    urls = parse_exa_mcp_blocks(joined_text)
    lower_text = joined_text.lower()
    if (is_error or not urls) and any(
        tok in lower_text for tok in ("rate limit", "too many requests", "quota", "limit exceeded")
    ):
        rate_limited = True
    failure_reason = None
    if rate_limited:
        failure_reason = "rate_limited"
    elif is_error or "error" in rpc:
        failure_reason = "mcp_error"
    elif not urls:
        failure_reason = "empty_200"
    return {
        "millis": millis,
        "http_status": http_status,
        "bytes": len(raw),
        "urls": urls,
        "rate_limited": rate_limited,
        "failure_reason": failure_reason,
        "raw_snippet": body_text[:300] if failure_reason else "",
    }


def query_rustxng(
    base: str,
    query: str,
    extra: dict[str, str] | None = None,
    timeout: float = 20.0,
) -> dict[str, Any]:
    params = {"q": query, "format": "json", "max_results": "10", **(extra or {})}
    url = base.rstrip("/") + "/search?" + urllib.parse.urlencode(params)
    req = urllib.request.Request(url, headers={"User-Agent": "rustxng-ablation-eval"})
    started = time.perf_counter()
    try:
        with _NO_REDIRECT_OPENER.open(req, timeout=timeout) as resp:
            http_status = resp.status
            raw, truncated = _read_bounded(resp)
    except urllib.error.HTTPError as exc:
        millis = (time.perf_counter() - started) * 1000
        try:
            raw, _ = _read_bounded(exc)
        except (OSError, http.client.HTTPException):
            raw = b""
        finally:
            exc.close()
        return {
            "millis": millis,
            "http_status": exc.code,
            "bytes": len(raw),
            "urls": [],
            "engines": [],
            "unresponsive": [],
            "failure_reason": f"http_{exc.code}",
        }
    except Exception as exc:  # noqa: BLE001
        millis = (time.perf_counter() - started) * 1000
        return {
            "millis": millis,
            "http_status": None,
            "bytes": 0,
            "urls": [],
            "engines": [],
            "unresponsive": [],
            "failure_reason": f"{type(exc).__name__}: {exc}",
        }
    millis = (time.perf_counter() - started) * 1000
    if truncated:
        return {
            "millis": millis,
            "http_status": http_status,
            "bytes": len(raw),
            "urls": [],
            "engines": [],
            "unresponsive": [],
            "failure_reason": "response_too_large",
        }
    try:
        payload = json.loads(raw)
    except json.JSONDecodeError:
        return {
            "millis": millis,
            "http_status": http_status,
            "bytes": len(raw),
            "urls": [],
            "engines": [],
            "unresponsive": [],
            "failure_reason": "invalid_json",
        }
    items = payload.get("results", []) if isinstance(payload, dict) else None
    unresp = payload.get("unresponsive_engines", []) if isinstance(payload, dict) else None
    items = [] if items is None else items
    unresp = [] if unresp is None else unresp
    invalid_shape = (
        not isinstance(payload, dict)
        or not isinstance(items, list)
        or not all(isinstance(item, dict) for item in items)
        or not isinstance(unresp, list)
    )
    if not invalid_shape:
        invalid_shape = any(
            (item.get("engines") is not None and not isinstance(item.get("engines"), list))
            or not isinstance(item.get("score", 0.0), (int, float))
            for item in items
        )
    if invalid_shape:
        return {
            "millis": millis,
            "http_status": http_status,
            "bytes": len(raw),
            "urls": [],
            "engines": [],
            "unresponsive": [],
            "failure_reason": "invalid_response_shape",
        }
    urls = [str(it.get("url", "")) for it in items]
    engines = [list(it.get("engines") or [it.get("engine", "")]) for it in items]
    return {
        "millis": millis,
        "http_status": http_status,
        "bytes": len(raw),
        "urls": urls,
        "engines": engines,
        "unresponsive": [
            [str(u[0]), str(u[1])] if isinstance(u, list) and len(u) >= 2 else [str(u), ""]
            for u in unresp
        ],
        "failure_reason": None if urls else "empty_200",
        "candidates": [
            {
                "url": str(it.get("url", "")),
                "title": str(it.get("title", "")),
                "content": str(it.get("content", "")),
                "score": float(it.get("score", 0.0)),
                "engines": list(it.get("engines") or [it.get("engine", "")]),
            }
            for it in items
        ],
    }


def summarize_arm(rows: list[dict[str, Any]]) -> dict[str, Any]:
    n = len(rows)
    h1 = sum(1 for r in rows if r["rank"] == 1)
    h5 = sum(1 for r in rows if r["rank"] is not None and r["rank"] <= 5)
    h10 = sum(1 for r in rows if r["rank"] is not None and r["rank"] <= 10)
    dom5 = sum(1 for r in rows if 1 <= (r.get("domain_rank") or 0) <= 5)
    zeros = sum(1 for r in rows if not r.get("urls"))
    rate_limited = sum(1 for r in rows if r.get("rate_limited") or r.get("failure_reason") == "rate_limited")
    mrr = sum(1.0 / r["rank"] for r in rows if r["rank"] is not None) / max(n, 1)
    valid = [r for r in rows if r.get("urls")]
    mrr_valid = (
        sum(1.0 / r["rank"] for r in valid if r["rank"] is not None) / max(len(valid), 1)
        if valid
        else 0.0
    )
    lat = sorted(r["millis"] for r in rows)
    wall3s = sum(1 for x in lat if x >= 2990.0)
    return {
        "questions": n,
        "valid_nonempty": len(valid),
        "zero_results": zeros,
        "rate_limited": rate_limited,
        "hit@1": h1,
        "hit@5": h5,
        "hit@10": h10,
        "domain_hit@5": dom5,
        "mrr@10": round(mrr, 4),
        "mrr@10_nonempty": round(mrr_valid, 4),
        "p50_ms": round(statistics.median(lat), 1) if lat else 0.0,
        "p90_ms": _percentile(lat, 0.90),
        "p95_ms": _percentile(lat, 0.95),
        "p99_ms": _percentile(lat, 0.99),
        "at_3s_wall": wall3s,
    }


def _git_sha() -> str | None:
    out = subprocess.run(
        ["git", "rev-parse", "HEAD"], cwd=str(ROOT), capture_output=True, text=True, check=False,
        env={k: v for k, v in os.environ.items() if k != "EXA_API_KEY"},
    )
    return out.stdout.strip() if out.returncode == 0 else None


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--questions", required=True)
    parser.add_argument("--rx-base", default="http://127.0.0.1:19110")
    parser.add_argument("--rx-rerank-base", default="http://127.0.0.1:19111")
    parser.add_argument("--arms", default="rx_no_exa,rx_default,rx_rerank,exa_standalone")
    parser.add_argument("--delay", type=float, default=0.5)
    parser.add_argument("--exa-max-calls", type=int, default=0)
    parser.add_argument("--exa-delay", type=float, default=2.0)
    parser.add_argument("--timeout", type=float, default=20.0)
    parser.add_argument("--out", required=True)
    args = parser.parse_args()

    qpath = Path(args.questions)
    questions = json.loads(qpath.read_text(encoding="utf-8"))["queries"]
    arms = [a.strip() for a in args.arms.split(",") if a.strip()]
    api_key = os.environ.get("EXA_API_KEY", "")

    if not arms or len(set(arms)) != len(arms) or set(arms) - {
        "exa_api", "exa_standalone", "rx_no_exa", "rx_default", "rx_rerank"
    }:
        parser.error("expected unique, known arms")
    if "exa_api" in arms and (not api_key or len(questions) > args.exa_max_calls):
        parser.error("exa_api requires EXA_API_KEY and --exa-max-calls covering the question count")
    if "exa_api" in arms:
        if not api_key.isascii() or not api_key.isprintable() or " " in api_key:
            parser.error("invalid EXA_API_KEY")
        if not isinstance(questions, list) or not questions or not all(
            isinstance(q, dict) and q.get("id") and isinstance(q.get("query"), str)
            and q["query"].strip() and isinstance(q.get("gold"), list) and q["gold"]
            and all(isinstance(url, str) and normalized_host(url) for url in q["gold"])
            for q in questions
        ):
            parser.error("invalid questions or reference URLs")
        with Path(args.out).open("x", encoding="utf-8") as output:
            output.write('{"incomplete": true}\n')
    stopped = False
    results_by_arm: dict[str, list[dict[str, Any]]] = {a: [] for a in arms}
    # Counterbalanced ABBA order per query index to neutralize order/burst bias.
    for idx, q in enumerate(questions):
        order = arms if idx % 2 == 0 else list(reversed(arms))
        for arm in order:
            if arm == "exa_api":
                res = query_exa_api(q["query"], api_key, timeout=args.timeout)
                stopped = res["failure_reason"] not in (None, "empty_200")
                if not stopped and args.exa_delay > 0:
                    time.sleep(args.exa_delay)
            elif arm == "exa_standalone":
                res = query_exa_standalone(q["query"], timeout=args.timeout)
                if args.exa_delay > 0:
                    time.sleep(args.exa_delay)
            elif arm == "rx_no_exa":
                res = query_rustxng(
                    args.rx_base,
                    q["query"],
                    extra={"disabled_engines": "exa mcp,exaapi"},
                    timeout=args.timeout,
                )
            elif arm in ("rx_default", "rx_rerank"):
                res = query_rustxng(
                    args.rx_base if arm == "rx_default" else args.rx_rerank_base,
                    q["query"], extra={"disabled_engines": "exaapi"} if "exa_api" in arms else None,
                    timeout=args.timeout,
                )
            else:
                raise ValueError(f"unknown arm: {arm}")
            urls = res.get("urls") or []
            row = {
                "id": q["id"],
                "lang": q.get("lang"),
                "category": q.get("category"),
                "query": q["query"],
                "gold": q["gold"],
                "rank": hit_rank(urls, q["gold"]),
                "domain_rank": domain_hit_rank(urls, q["gold"]),
                **res,
            }
            results_by_arm[arm].append(row)
            if arm not in ("exa_api", "exa_standalone") and args.delay > 0:
                time.sleep(args.delay)
        if stopped:
            break
        if (idx + 1) % 10 == 0 or idx + 1 == len(questions):
            print(f"progress: {idx + 1}/{len(questions)}", file=sys.stderr, flush=True)

    summary = {arm: summarize_arm(rows) for arm, rows in results_by_arm.items()}
    by_category = {}
    for arm, rows in results_by_arm.items():
        cats = sorted({str(r.get("category") or "unknown") for r in rows})
        by_category[arm] = {
            c: summarize_arm([r for r in rows if str(r.get("category") or "unknown") == c])
            for c in cats
        }

    report = {
        "provenance": {
            "recorded_at": datetime.now(UTC).isoformat(),
            "git_commit": _git_sha(),
            "questions_path": str(qpath),
            "questions_sha256": hashlib.sha256(qpath.read_bytes()).hexdigest(),
            "order_strategy": "ABBA_per_query",
            "arms": arms,
            "stopped_on_api_error": stopped,
        },
        "summary": summary,
        "by_category": by_category,
        "rows": results_by_arm,
    }
    Path(args.out).write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
    if stopped:
        print(f"PARTIAL: stopped on Exa API error after {len(results_by_arm['exa_api'])}/{len(questions)}", file=sys.stderr)
    for arm, s in summary.items():
        print(
            f"{arm:16s} MRR={s['mrr@10']:.4f} (nonempty={s['mrr@10_nonempty']:.4f}) "
            f"H@1={s['hit@1']:2d}/{s['questions']} H@5={s['hit@5']:2d}/{s['questions']} "
            f"Dom@5={s['domain_hit@5']:2d}/{s['questions']} zero={s['zero_results']} "
            f"rl={s['rate_limited']} p50={s['p50_ms']:.0f}ms p90={s['p90_ms']:.0f}ms wall3s={s['at_3s_wall']}"
        )
    return 1 if stopped else 0


if __name__ == "__main__":
    raise SystemExit(main())
