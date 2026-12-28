#!/usr/bin/env python3
"""Head-to-head matched benchmark: rxng (ASM+C11+Rust) vs zigxng v0.1.0.

Measures binary size, cold CLI startup, idle RSS/threads, and alternating live search
quality, latency, peak VmHWM, CPU time, dated results, excerpt length, and zero-results.
"""
from __future__ import annotations

import argparse
import json
import os
import pathlib
import re
import statistics
import subprocess
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request

PORTS = {"rxng": 29711, "zigxng": 29712}


def read_proc_stats(pid: int) -> dict:
    status = pathlib.Path(f"/proc/{pid}/status").read_text()
    stat = pathlib.Path(f"/proc/{pid}/stat").read_text().split()
    utime = int(stat[13])
    stime = int(stat[14])
    clk = os.sysconf(os.sysconf_names["SC_CLK_TCK"])
    rss = int(re.search(r"VmRSS:\s+(\d+)", status)[1]) / 1024
    hwm = int(re.search(r"VmHWM:\s+(\d+)", status)[1]) / 1024
    threads = int(re.search(r"Threads:\s+(\d+)", status)[1])
    return {"rss_mib": rss, "hwm_mib": hwm, "threads": threads, "cpu_sec": (utime + stime) / clk}


def start_server(tool: str, binary: str, state_dir: str) -> subprocess.Popen:
    env = {k: v for k, v in os.environ.items() if k != "LD_PRELOAD"}
    proc = subprocess.Popen(
        [binary, "serve", "--bind", "127.0.0.1", "--port", str(PORTS[tool]), "--state-dir", state_dir],
        env=env,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    for _ in range(100):
        try:
            urllib.request.urlopen(f"http://127.0.0.1:{PORTS[tool]}/healthz", timeout=1)
            return proc
        except Exception:
            time.sleep(0.05)
    proc.terminate()
    raise SystemExit(f"{tool} did not start")


def ask(tool: str, query: str) -> tuple[int, list[dict]]:
    params = {"q": query, "format": "json", "max_results": "10", "no_cache": "1"}
    url = f"http://127.0.0.1:{PORTS[tool]}/search?{urllib.parse.urlencode(params)}"
    t0 = time.monotonic()
    try:
        with urllib.request.urlopen(url, timeout=30) as r:
            body = json.load(r)
    except urllib.error.HTTPError as e:
        body = json.loads(e.read() or b"{}")
    except Exception:
        body = {}
    ms = round((time.monotonic() - t0) * 1000)
    return ms, body.get("results", [])[:10]


def rank_of(answer_re: str, results: list[dict]) -> int:
    for i, r in enumerate(results, 1):
        norm = re.sub(r"^https?://(www\.)?", "", r.get("url", ""))
        if re.search(answer_re, norm):
            return i
    return 0


def measure_help(binary: str, runs: int = 20) -> float:
    env = {k: v for k, v in os.environ.items() if k != "LD_PRELOAD"}
    for _ in range(3):
        subprocess.run([binary, "--help"], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    times = []
    for _ in range(runs):
        t0 = time.perf_counter()
        subprocess.run([binary, "--help"], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        times.append((time.perf_counter() - t0) * 1000.0)
    return statistics.median(times)


def summarize(tool: str, rows: list[dict], idle: dict, final: dict, bin_mib: float, help_ms: float) -> dict:
    ranks = [r["rank"] for r in rows]
    times = sorted(r["ms"] for r in rows)
    n = len(ranks)
    p95 = times[max(0, int(n * 0.95) - 1)] if times else 0
    excerpts = [r["excerpt_len"] for r in rows for _ in [0] if r["excerpt_len"] > 0]
    all_excerpts = [l for r in rows for l in r["excerpt_lens"]]
    return {
        "tool": tool,
        "binary_mib": round(bin_mib, 2),
        "help_median_ms": round(help_ms, 2),
        "idle_rss_mib": round(idle["rss_mib"], 2),
        "idle_threads": idle["threads"],
        "peak_hwm_mib": round(final["hwm_mib"], 2),
        "cpu_sec": round(final["cpu_sec"], 3),
        "n": n,
        "hit1": sum(k == 1 for k in ranks),
        "hit3": sum(0 < k <= 3 for k in ranks),
        "hit5": sum(0 < k <= 5 for k in ranks),
        "hit10": sum(0 < k <= 10 for k in ranks),
        "mrr": round(sum(1 / k for k in ranks if k) / n, 3) if n else 0.0,
        "median_ms": round(statistics.median(times), 1) if times else 0.0,
        "p95_ms": p95,
        "max_ms": max(times) if times else 0,
        "dated_results": sum(r["dated"] for r in rows),
        "median_excerpt_chars": round(statistics.median(all_excerpts), 1) if all_excerpts else 0.0,
        "zero_result_queries": sum(r["count"] == 0 for r in rows),
    }


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--rxng", required=True)
    ap.add_argument("--zigxng", required=True)
    ap.add_argument("--questions", required=True)
    ap.add_argument("--set", choices=["A", "B"], default="A")
    ap.add_argument("--limit", type=int, default=60)
    ap.add_argument("--pause", type=float, default=6.0)
    ap.add_argument("--out", default="")
    args = ap.parse_args()

    qlist = json.loads(pathlib.Path(args.questions).read_text())[args.set][: args.limit]
    binaries = {"rxng": args.rxng, "zigxng": args.zigxng}
    sizes = {t: pathlib.Path(b).stat().st_size / (1024 * 1024) for t, b in binaries.items()}
    helps = {t: measure_help(b) for t, b in binaries.items()}

    with tempfile.TemporaryDirectory(prefix="rxng_bench_") as tmp:
        servers = {
            t: start_server(t, b, os.path.join(tmp, t))
            for t, b in binaries.items()
        }
        time.sleep(0.3)
        idle = {t: read_proc_stats(p.pid) for t, p in servers.items()}
        rows = {t: [] for t in servers}
        try:
            for idx, q in enumerate(qlist):
                t0 = time.monotonic()
                order = ["rxng", "zigxng"] if idx % 2 == 0 else ["zigxng", "rxng"]
                for tool in order:
                    ms, res = ask(tool, q["query"])
                    rk = rank_of(q["answer"], res)
                    dated = sum(1 for r in res if r.get("publishedDate"))
                    ex_lens = [len(r.get("content", "")) for r in res if r.get("content")]
                    rows[tool].append({
                        "group": q["group"],
                        "query": q["query"],
                        "rank": rk,
                        "ms": ms,
                        "count": len(res),
                        "dated": dated,
                        "excerpt_len": statistics.median(ex_lens) if ex_lens else 0,
                        "excerpt_lens": ex_lens,
                    })
                print(
                    f"{idx + 1:2}/{len(qlist)} [{q['group']:5}] "
                    f"rxng={rows['rxng'][-1]['rank'] or '-':>2} ({rows['rxng'][-1]['ms']:4}ms)  "
                    f"zigxng={rows['zigxng'][-1]['rank'] or '-':>2} ({rows['zigxng'][-1]['ms']:4}ms)  "
                    f"{q['query']}",
                    flush=True,
                )
                if idx + 1 < len(qlist):
                    time.sleep(max(0.0, args.pause - (time.monotonic() - t0)))
            final = {t: read_proc_stats(p.pid) for t, p in servers.items()}
        finally:
            for p in servers.values():
                p.terminate()
                try:
                    p.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    p.kill()

    summary = {
        t: summarize(t, rows[t], idle[t], final[t], sizes[t], helps[t])
        for t in ["rxng", "zigxng"]
    }
    print("\n=== HEAD-TO-HEAD SUMMARY ===")
    for t in ["rxng", "zigxng"]:
        print(json.dumps(summary[t], ensure_ascii=False))
    if args.out:
        pathlib.Path(args.out).write_text(json.dumps({"summary": summary, "rows": rows}, indent=2, ensure_ascii=False))


if __name__ == "__main__":
    main()
