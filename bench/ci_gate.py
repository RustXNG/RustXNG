#!/usr/bin/env python3
"""Reproducible benchmark and regression gate for `rxng` and `rustxng` (Linux).

`--mode quick` needs no search provider: binary size, `--help` cold start, idle
RSS and threads, and the native SIMD tests. `--mode full` adds a live
multi-genre diversity check and accuracy/latency summaries, read from recorded
reports (`--report`) or measured on question sets (`--questions`).

Exit status: 0 all gates pass, 1 a gate failed, 2 the run could not be done.
"""

from __future__ import annotations

import argparse
import contextlib
import json
import os
import pathlib
import platform
import re
import socket
import statistics
import subprocess
import sys
import tempfile
import time
import urllib.parse
import urllib.request

ROOT = pathlib.Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "tools"))
from reference_urls import first_hit_rank  # noqa: E402

# Override with --threshold NAME=VALUE.
THRESHOLDS = {
    "max_binary_mib.rxng": 2.0,
    "max_binary_mib.rustxng": 32.0,
    "max_help_ms": 100.0,
    "max_idle_rss_mib.rxng": 8.0,
    "max_idle_rss_mib.rustxng": 64.0,
    "max_idle_threads.rxng": 8,
    "max_idle_threads.rustxng": 64,
    "min_hit1_rate": 0.40,
    "min_mrr": 0.50,
    "min_unique_domains": 4.0,
    "max_zero_results": 0,
}

DIVERSITY_QUERIES = (
    "rust async trait documentation",
    "serendipity meaning",
    "map of kyoto station",
    "transformer attention paper",
    "serde crate",
    "python list sort",
    "富士山の標高",
    "量子コンピュータとは",
)

SERVER_ARGS = {"rxng": ["serve"], "rustxng": ["--profile", "standard"]}


class Gate:
    def __init__(self, thresholds: dict) -> None:
        self.thresholds = thresholds
        self.checks: list[dict] = []

    def check(self, name: str, value: float, limit: str) -> None:
        bound = self.thresholds[limit]
        ok = value >= bound if limit.startswith("min_") else value <= bound
        relation = ">=" if limit.startswith("min_") else "<="
        self.record(name, ok, f"{value:g} (need {relation} {bound:g})")

    def record(self, name: str, ok: bool, detail: str) -> None:
        self.checks.append({"name": name, "ok": ok, "detail": detail})
        print(f"{'PASS' if ok else 'FAIL'}  {name}: {detail}", flush=True)


def clean_env() -> dict:
    """Drops preloads and instance settings that would change the measurement."""
    drop = ("LD_PRELOAD", "SEARXNG_", "RUSTXNG_", "RXNG_")
    return {k: v for k, v in os.environ.items() if not k.startswith(drop)}


def help_ms(binary: str, runs: int) -> float:
    times = []
    for _ in range(runs + 3):
        start = time.perf_counter()
        subprocess.run(
            [binary, "--help"], env=clean_env(), capture_output=True, check=True, timeout=30
        )
        times.append((time.perf_counter() - start) * 1000)
    return round(statistics.median(times[3:]), 3)


def proc_stats(pid: int) -> tuple[float, int]:
    status = pathlib.Path(f"/proc/{pid}/status").read_text()
    rss = int(re.search(r"VmRSS:\s+(\d+)", status)[1]) / 1024
    return round(rss, 2), int(re.search(r"Threads:\s+(\d+)", status)[1])


def get_json(url: str, timeout: float) -> dict:
    with urllib.request.urlopen(url, timeout=timeout) as response:
        return json.load(response)


@contextlib.contextmanager
def server(tool: str, binary: str):
    """Runs a binary as a loopback server in a throwaway directory."""
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    with tempfile.TemporaryDirectory(prefix="ci-gate-") as state:
        command = [binary, *SERVER_ARGS[tool], "--bind", "127.0.0.1", "--port", str(port)]
        if tool == "rxng":
            command += ["--state-dir", state]
        process = subprocess.Popen(
            command,
            cwd=state,
            env=clean_env(),
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        base = f"http://127.0.0.1:{port}"
        try:
            deadline = time.monotonic() + 15
            while True:
                if process.poll() is not None:
                    raise RuntimeError(f"{tool} exited with {process.returncode} at startup")
                try:
                    with urllib.request.urlopen(f"{base}/healthz", timeout=1):
                        break
                except OSError:
                    if time.monotonic() > deadline:
                        raise RuntimeError(f"{tool} did not answer /healthz") from None
                    time.sleep(0.05)
            yield process, base
        finally:
            process.terminate()
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()


def check_binary(gate: Gate, tool: str, binary: str, runs: int) -> None:
    size = os.path.getsize(binary) / (1024 * 1024)
    gate.check(f"{tool}.binary_mib", round(size, 2), f"max_binary_mib.{tool}")
    gate.check(f"{tool}.help_ms", help_ms(binary, runs), "max_help_ms")
    with server(tool, binary) as (process, _):
        time.sleep(0.5)
        rss, threads = proc_stats(process.pid)
    gate.check(f"{tool}.idle_rss_mib", rss, f"max_idle_rss_mib.{tool}")
    gate.check(f"{tool}.idle_threads", threads, f"max_idle_threads.{tool}")


def check_native_tests(gate: Gate) -> None:
    if platform.machine() not in ("x86_64", "aarch64"):
        gate.record("native_tests", False, f"unsupported machine {platform.machine()}")
        return
    command = ["cargo", "test", "--locked", "--features", "native-kernels", "--lib", "native_"]
    done = subprocess.run(command, cwd=ROOT, capture_output=True, text=True, timeout=1800)
    counts = [int(n) for n in re.findall(r"test result: \w+\. (\d+) passed", done.stdout)]
    ok = done.returncode == 0 and sum(counts) > 0
    gate.record("native_tests", ok, f"{sum(counts)} passed, cargo exit {done.returncode}")
    if not ok:
        print((done.stdout + done.stderr)[-4000:], file=sys.stderr)


def domain(url: str) -> str:
    host = urllib.parse.urlsplit(url).hostname or ""
    return host.removeprefix("www.")


def search(base: str, query: str) -> tuple[list[str], float]:
    params = urllib.parse.urlencode({"q": query, "format": "json", "max_results": "10"})
    start = time.monotonic()
    try:
        body = get_json(f"{base}/search?{params}", 30)
    except (OSError, ValueError):
        body = {}
    millis = (time.monotonic() - start) * 1000
    return [r.get("url", "") for r in body.get("results", [])[:10]], millis


def summarize(rows: list[dict]) -> dict:
    """Aggregates rows of `rank` (0/None = miss), `ms`, `n` and optional `urls`."""
    if not rows:
        raise RuntimeError("no rows to summarize")
    ranks = [row["rank"] or 0 for row in rows]
    times = [row["ms"] for row in rows if row["ms"] is not None]
    spread = [len({domain(u) for u in row["urls"]} - {""}) for row in rows if row.get("urls")]
    return {
        "n": len(rows),
        "hit1": sum(rank == 1 for rank in ranks),
        "hit5": sum(0 < rank <= 5 for rank in ranks),
        "mrr": round(sum(1 / rank for rank in ranks if 0 < rank <= 10) / len(rows), 4),
        "median_ms": round(statistics.median(times)) if times else None,
        "unique_domains": round(statistics.mean(spread), 2) if spread else None,
        "zero_results": sum(row["n"] == 0 for row in rows),
    }


def report_rows(path: str) -> list[dict]:
    """Reads an `eval_quality.py` or `bench_standard.py` JSON report."""
    rows = []
    for row in json.loads(pathlib.Path(path).read_text())["rows"]:
        urls = row.get("urls")
        count = row.get("n", None if urls is None else len(urls))
        if count is None:
            raise RuntimeError(f"{path}: rows need `urls` or `n`")
        millis = row.get("ms", row.get("millis"))
        rows.append({"rank": row["rank"], "ms": millis, "n": count, "urls": urls})
    return rows


def question_sets(path: str) -> dict[str, list[dict]]:
    """Accepts `{"A": [...], "B": [...]}` regex sets or a `queries` gold-URL set."""
    data = json.loads(pathlib.Path(path).read_text())
    if "queries" in data:
        return {pathlib.Path(path).stem: data["queries"]}
    return {name: items for name, items in data.items() if isinstance(items, list)}


def rank_of(question: dict, urls: list[str]) -> int:
    if "gold" in question:
        return first_hit_rank(urls, question["gold"]) or 0
    for rank, url in enumerate(urls, 1):
        if re.search(question["answer"], re.sub(r"^https?://(www\.)?", "", url)):
            return rank
    return 0


def gate_accuracy(gate: Gate, label: str, summary: dict) -> None:
    print(f"      {label}: {json.dumps(summary)}")
    gate.check(f"{label}.hit1_rate", round(summary["hit1"] / summary["n"], 4), "min_hit1_rate")
    gate.check(f"{label}.mrr", summary["mrr"], "min_mrr")
    gate.check(f"{label}.zero_results", summary["zero_results"], "max_zero_results")


def check_live(gate: Gate, tool: str, binary: str, question_files: list[str], pause: float) -> None:
    with server(tool, binary) as (_, base):
        rows = []
        for query in DIVERSITY_QUERIES:
            urls, millis = search(base, query)
            rows.append({"rank": 0, "ms": millis, "n": len(urls), "urls": urls})
            time.sleep(pause)
        summary = summarize(rows)
        print(f"      {tool}.diversity: median_ms={summary['median_ms']}")
        gate.check(
            f"{tool}.diversity.unique_domains",
            summary["unique_domains"] or 0,
            "min_unique_domains",
        )
        gate.check(f"{tool}.diversity.zero_results", summary["zero_results"], "max_zero_results")
        for path in question_files:
            for name, questions in question_sets(path).items():
                rows = []
                for question in questions:
                    urls, millis = search(base, question["query"])
                    rank = rank_of(question, urls)
                    rows.append({"rank": rank, "ms": millis, "n": len(urls), "urls": urls})
                    time.sleep(pause)
                gate_accuracy(gate, f"{tool}.set_{name}", summarize(rows))


def parse_thresholds(overrides: list[str]) -> dict:
    thresholds = dict(THRESHOLDS)
    for item in overrides:
        name, _, value = item.partition("=")
        if name not in thresholds:
            raise RuntimeError(f"unknown threshold {name!r}; known: {', '.join(thresholds)}")
        thresholds[name] = float(value)
    return thresholds


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--mode", choices=("quick", "full"), default="quick")
    parser.add_argument("--rxng", help="path to the rxng binary")
    parser.add_argument("--rustxng", help="path to the rustxng binary")
    parser.add_argument("--report", action="append", default=[], metavar="LABEL=PATH")
    parser.add_argument("--questions", action="append", default=[], help="live question set JSON")
    parser.add_argument("--pause", type=float, default=1.0, help="seconds between live queries")
    parser.add_argument("--help-runs", type=int, default=20)
    parser.add_argument("--skip-native-tests", action="store_true")
    parser.add_argument("--threshold", action="append", default=[], metavar="NAME=VALUE")
    parser.add_argument("--out", help="write the gate result as JSON")
    args = parser.parse_args()

    binaries = {
        tool: str(pathlib.Path(path).resolve())
        for tool, path in (("rxng", args.rxng), ("rustxng", args.rustxng))
        if path
    }
    if not binaries:
        parser.error("give --rxng and/or --rustxng")
    if args.mode == "quick" and (args.report or args.questions):
        parser.error("--report and --questions need --mode full")
    if args.help_runs < 1:
        parser.error("--help-runs must be at least 1")

    try:
        gate = Gate(parse_thresholds(args.threshold))
        for tool, binary in binaries.items():
            check_binary(gate, tool, binary, args.help_runs)
        if args.skip_native_tests:
            print("SKIP  native_tests: --skip-native-tests")
        else:
            check_native_tests(gate)
        if args.mode == "full":
            for item in args.report:
                label, separator, path = item.partition("=")
                if not separator:
                    label, path = pathlib.Path(item).stem, item
                gate_accuracy(gate, label, summarize(report_rows(path)))
            for tool, binary in binaries.items():
                check_live(gate, tool, binary, args.questions, args.pause)
    except (OSError, RuntimeError, ValueError, KeyError, subprocess.SubprocessError) as error:
        print(f"ERROR {type(error).__name__}: {error}", file=sys.stderr)
        return 2

    failed = [check["name"] for check in gate.checks if not check["ok"]]
    if args.out:
        result = {"mode": args.mode, "passed": not failed, "checks": gate.checks}
        pathlib.Path(args.out).write_text(json.dumps(result, indent=2) + "\n")
    print(f"{len(gate.checks) - len(failed)}/{len(gate.checks)} gates passed")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
