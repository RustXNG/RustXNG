#!/usr/bin/env python3
"""Benchmark `rustxng --profile standard` latency, accuracy, RSS, threads, and CPU time."""

import argparse
import json
import os
import pathlib
import re
import statistics
import subprocess
import time
import urllib.parse
import urllib.request


def proc_stats(pid: int) -> dict:
    st = pathlib.Path(f"/proc/{pid}/status").read_text()
    sp = pathlib.Path(f"/proc/{pid}/stat").read_text().split()
    clk = os.sysconf(os.sysconf_names["SC_CLK_TCK"])
    return {
        "rss_mib": round(int(re.search(r"VmRSS:\s+(\d+)", st)[1]) / 1024, 2),
        "hwm_mib": round(int(re.search(r"VmHWM:\s+(\d+)", st)[1]) / 1024, 2),
        "threads": int(re.search(r"Threads:\s+(\d+)", st)[1]),
        "cpu_s": round((int(sp[13]) + int(sp[14])) / clk, 3),
    }


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--bin", required=True, help="Path to rustxng binary")
    ap.add_argument("--questions", required=True, help="Path to questions.json")
    ap.add_argument("--port", type=int, default=29741)
    ap.add_argument("--out", help="Optional path to write raw JSON output")
    args = ap.parse_args()

    with open(args.questions, encoding="utf-8") as fh:
        qs = json.load(fh)["A"]
    sample = (
        [q for q in qs if q["group"] == "tech"][:6]
        + [q for q in qs if q["group"] == "ja"][:2]
        + [q for q in qs if q["group"] == "local"][:1]
        + [q for q in qs if q["group"] == "en"][:1]
        + [q for q in qs if q["group"] == "paper"][:2]
    )

    env = {k: v for k, v in os.environ.items() if k != "LD_PRELOAD"}
    proc = subprocess.Popen(
        [args.bin, "--profile", "standard", "--bind", "127.0.0.1", "--port", str(args.port)],
        env=env,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    for _ in range(100):
        try:
            with urllib.request.urlopen(f"http://127.0.0.1:{args.port}/healthz", timeout=1):
                pass
            break
        except Exception:
            time.sleep(0.05)
    time.sleep(0.3)
    idle = proc_stats(proc.pid)

    rows = []
    try:
        for i, q in enumerate(sample):
            t0 = time.monotonic()
            url = (
                f"http://127.0.0.1:{args.port}/search?"
                + urllib.parse.urlencode({"q": q["query"], "format": "json", "max_results": "10"})
            )
            with urllib.request.urlopen(url, timeout=30) as resp:
                body = json.load(resp)
            ms = round((time.monotonic() - t0) * 1000)
            res = body.get("results", [])[:10]
            rk = 0
            for j, it in enumerate(res, 1):
                norm = re.sub(r"^https?://(www\.)?", "", it.get("url", ""))
                if re.search(q["answer"], norm):
                    rk = j
                    break
            rows.append({"group": q["group"], "query": q["query"], "rank": rk, "ms": ms, "n": len(res)})
            rk_s = str(rk) if rk else "-"
            print(
                f"{i + 1:2}/{len(sample)} [{q['group']:5}] rank={rk_s:>2} ({ms:4}ms, n={len(res):2}) {q['query']}",
                flush=True,
            )
        final = proc_stats(proc.pid)
    finally:
        proc.terminate()
        proc.wait(timeout=5)

    ranks = [r["rank"] for r in rows]
    times = [r["ms"] for r in rows]
    summary = {
        "idle": idle,
        "final": final,
        "n": len(ranks),
        "hit1": sum(k == 1 for k in ranks),
        "hit5": sum(0 < k <= 5 for k in ranks),
        "hit10": sum(0 < k <= 10 for k in ranks),
        "mrr": round(sum(1 / k for k in ranks if k) / len(ranks), 3),
        "median_ms": round(statistics.median(times)),
        "q1_ms": times[0],
        "max_ms": max(times),
        "rows": rows,
    }
    print("IDLE:", idle)
    print("FINAL:", final)
    print(
        f"SUMMARY Hit@1={summary['hit1']}/{summary['n']} Hit@5={summary['hit5']}/{summary['n']} "
        f"Hit@10={summary['hit10']}/{summary['n']} MRR={summary['mrr']:.3f} "
        f"median={summary['median_ms']}ms q1={summary['q1_ms']}ms max={summary['max_ms']}ms"
    )
    if args.out:
        pathlib.Path(args.out).write_text(json.dumps(summary, ensure_ascii=False, indent=2) + "\n")


if __name__ == "__main__":
    main()
