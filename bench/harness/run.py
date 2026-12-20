#!/usr/bin/env python3
"""Unified offline reproducible benchmark harness (ROADMAP 8.2).

One command produces the full v0.80.0 evaluation table without any network:

    python3 bench/harness/run.py --scenario quick \
        --binary target/release/rustxng --out bench/harness/result.json
    python3 bench/harness/run.py --scenario full \
        --binary target/release/rustxng --out bench/harness/result.json \
        --markdown bench/harness/result.md --check-floors

The harness builds a throwaway local index from the fixture documents,
starts the binary in an offline local-index configuration on loopback,
starts a deterministic loopback replay server (pages, slow endpoint) and
measures latency, throughput, memory, CPU, token consumption and the
quality metrics (nDCG@10, MRR@10, P@10, Recall@10, dedup P/R, extraction
retention/noise, citation verification accuracy, conflict detection).
Ranking, dedup and citation probes run through the Rust probe example
(`examples/bench_harness_probe.rs`); extraction and stability probes use
live server calls against the replay fixtures. Nothing leaves loopback.
"""

from __future__ import annotations

import argparse
import concurrent.futures
import hashlib
import json
import math
import os
import platform
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from datetime import datetime, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

try:
    import tomllib
except ImportError:  # pragma: no cover - Python < 3.11
    tomllib = None

ROOT = Path(__file__).resolve().parents[2]
FIXTURES = Path(__file__).resolve().parent / "fixtures"
SHARED_EXTRACTION = ROOT / "tests" / "fixtures" / "extraction"
FLOORS = Path(__file__).resolve().parent / "floors.toml"

SCENARIOS = {
    "quick": {
        "latency_rounds": 2,
        "concurrencies": [1, 4],
        "requests_per_level": 12,
    },
    "full": {
        "latency_rounds": 5,
        "concurrencies": [1, 4, 16],
        "requests_per_level": 36,
    },
}
LANGS = ("en", "ja", "ko")


# Metric primitives

def percentile_nearest_rank(values: list[float], pct: float) -> float:
    """Nearest-rank percentile: the ceil(p/100 * n)-th smallest value."""
    if not values:
        return 0.0
    ordered = sorted(values)
    rank = max(1, math.ceil(pct / 100.0 * len(ordered)))
    return ordered[min(rank, len(ordered)) - 1]


def _dcg(gains: list[float]) -> float:
    return sum(gain / math.log2(index + 2) for index, gain in enumerate(gains))


def ndcg_at_k(ranked: list[str], grades: dict[str, int], k: int = 10) -> float:
    """nDCG@10 with graded relevance (2^grade - 1 gain)."""
    gains = [2.0 ** grades.get(url, 0) - 1.0 for url in ranked[:k]]
    ideal_gains = [2.0 ** grade - 1.0
                   for grade in sorted(grades.values(), reverse=True)[:k]]
    denominator = _dcg(ideal_gains)
    if denominator <= 0.0:
        return 0.0
    return _dcg(gains) / denominator


def mrr_at_k(ranked: list[str], grades: dict[str, int], k: int = 10) -> float:
    for index, url in enumerate(ranked[:k]):
        if grades.get(url, 0) > 0:
            return 1.0 / (index + 1)
    return 0.0


def precision_at_k(ranked: list[str], grades: dict[str, int], k: int = 10) -> float:
    if k <= 0:
        return 0.0
    hits = sum(1 for url in ranked[:k] if grades.get(url, 0) > 0)
    return hits / k


def recall_at_k(ranked: list[str], grades: dict[str, int], k: int = 10) -> float:
    total = sum(1 for grade in grades.values() if grade > 0)
    if total == 0:
        return 0.0
    hits = sum(1 for url in ranked[:k] if grades.get(url, 0) > 0)
    return hits / total


def ranking_summary(rows: list[dict], grades_by_query: dict[str, dict[str, int]]) -> dict:
    """Aggregate nDCG@10 / MRR@10 / P@10 / Recall@10 over scored rows."""
    if not rows:
        return {"queries": 0, "ndcg_at_10": 0.0, "mrr_at_10": 0.0,
                "precision_at_10": 0.0, "recall_at_10": 0.0}
    return {
        "queries": len(rows),
        "ndcg_at_10": round(sum(ndcg_at_k(row["urls"], grades_by_query[row["id"]]) for row in rows) / len(rows), 4),
        "mrr_at_10": round(sum(mrr_at_k(row["urls"], grades_by_query[row["id"]]) for row in rows) / len(rows), 4),
        "precision_at_10": round(sum(precision_at_k(row["urls"], grades_by_query[row["id"]]) for row in rows) / len(rows), 4),
        "recall_at_10": round(sum(recall_at_k(row["urls"], grades_by_query[row["id"]]) for row in rows) / len(rows), 4),
    }


def dedup_precision_recall(decisions: list[dict]) -> dict:
    """Precision/recall over pair merge decisions.

    Each decision is {"duplicate": bool, "merged": bool}. Pairs whose URLs
    never surfaced are unobservable and reported as skipped.
    """
    tp = sum(1 for d in decisions if d["duplicate"] and d["merged"] and not d.get("unobservable"))
    fp = sum(1 for d in decisions if not d["duplicate"] and d["merged"] and not d.get("unobservable"))
    fn = sum(1 for d in decisions if d["duplicate"] and not d["merged"] and not d.get("unobservable"))
    skipped = sum(1 for d in decisions if d.get("unobservable"))
    precision = tp / (tp + fp) if tp + fp else 0.0
    recall = tp / (tp + fn) if tp + fn else 0.0
    return {
        "precision": round(precision, 4),
        "recall": round(recall, 4),
        "true_positives": tp,
        "false_positives": fp,
        "false_negatives": fn,
        "unobservable": skipped,
        "pairs": len(decisions),
    }


def extraction_metrics(pages: list[dict]) -> dict:
    """Retention of essential text and leakage of noise markers.

    Each page entry carries essential_hits/essential_total/noise_hits/
    noise_total counts for one scraped page.
    """
    essential_hits = sum(p["essential_hits"] for p in pages)
    essential_total = sum(p["essential_total"] for p in pages)
    noise_hits = sum(p["noise_hits"] for p in pages)
    noise_total = sum(p["noise_total"] for p in pages)
    return {
        "retention": round(essential_hits / essential_total, 4) if essential_total else 0.0,
        "noise_ratio": round(noise_hits / noise_total, 4) if noise_total else 0.0,
        "essential_hits": essential_hits,
        "essential_total": essential_total,
        "noise_hits": noise_hits,
        "noise_total": noise_total,
        "pages": len(pages),
    }


def citation_accuracy(results: list[dict], conflicts: list[dict]) -> dict:
    """Share of citation cases with the expected verification status plus
    conflict-detection accuracy."""
    correct = sum(1 for r in results if r["status"] == r["expected"])
    conflict_ok = sum(1 for c in conflicts if c["detected"] == c["expect_conflict"])
    return {
        "accuracy": round(correct / len(results), 4) if results else 0.0,
        "conflict_accuracy": round(conflict_ok / len(conflicts), 4) if conflicts else 0.0,
        "cases": len(results),
        "correct": correct,
        "conflict_cases": len(conflicts),
        "conflict_correct": conflict_ok,
        "by_status": {
            status: sum(1 for r in results if r["status"] == status)
            for status in ("ExactMatch", "NormalizedMatch", "PartialMatch", "Mismatch")
        },
    }


def check_floors(metrics: dict, floors: dict) -> list[str]:
    """Return a list of floor violations ("path=value outside [min, max]")."""
    failures = []
    for path, bounds in floors.items():
        value = metrics
        try:
            for part in path.split("."):
                value = value[part]
        except (KeyError, TypeError):
            failures.append(f"{path}: metric missing")
            continue
        if isinstance(value, bool) or not isinstance(value, (int, float)):
            failures.append(f"{path}: metric is not numeric")
            continue
        low = bounds.get("min")
        high = bounds.get("max")
        if low is not None and value < low:
            failures.append(f"{path}: {value} < min {low}")
        if high is not None and value > high:
            failures.append(f"{path}: {value} > max {high}")
    return failures


# Fixtures

FIXTURE_FILES = ("citation_cases.json", "dedup_pairs.jsonl",
                 "extraction_gold.json", "multilingual_queries.json")


def sha256_file(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def load_manifest() -> dict[str, str]:
    expected = {}
    for line in (FIXTURES / "manifest.sha256").read_text(encoding="utf-8").splitlines():
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        checksum, name = line.split(None, 1)
        expected[name.strip()] = checksum
    return expected


def verify_manifest() -> tuple[bool, list[str]]:
    problems = []
    expected = load_manifest()
    for name in FIXTURE_FILES:
        if name not in expected:
            problems.append(f"{name}: missing from manifest")
            continue
        if sha256_file(FIXTURES / name) != expected[name]:
            problems.append(f"{name}: sha256 mismatch")
    problems.extend(f"{name}: not a harness fixture"
                    for name in sorted(set(expected) - set(FIXTURE_FILES)))
    return not problems, problems


def load_fixture(name: str):
    return json.loads((FIXTURES / name).read_text(encoding="utf-8"))


def load_dedup_pairs() -> list[dict]:
    return [json.loads(line) for line in
            (FIXTURES / "dedup_pairs.jsonl").read_text(encoding="utf-8").splitlines()
            if line.strip()]


# Replay server (deterministic loopback content)

def render_page(title: str, body: str) -> bytes:
    paragraphs = "".join(f"<p>{paragraph.strip()}.</p>"
                         for paragraph in body.split(". ") if paragraph.strip())
    html = ("<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">"
            f"<title>{title}</title></head><body><article>{paragraphs}"
            "</article></body></html>")
    return html.encode("utf-8")


class ReplayHandler(BaseHTTPRequestHandler):
    """Deterministic loopback content: fixture pages and a slow endpoint."""

    pages: dict[str, bytes] = {}

    def do_GET(self):  # noqa: N802 - http.server API
        parsed = urllib.parse.urlparse(self.path)
        if parsed.path == "/slow":
            query = urllib.parse.parse_qs(parsed.query)
            time.sleep(float(query.get("delay", ["5.0"])[0]))
            self._respond(200, b"finally served\n")
            return
        if parsed.path.startswith("/pages/"):
            body = self.pages.get(parsed.path[len("/pages/"):])
            if body is not None:
                self._respond(200, body)
                return
        self._respond(404, b"not found\n")

    def _respond(self, code: int, body: bytes) -> None:
        self.send_response(code)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, format: str, *args) -> None:  # silence request log
        pass


class ReplayServer:
    def __init__(self, citation: dict, extraction: dict):
        pages: dict[str, bytes] = {}
        for page in citation["pages"]:
            pages[page["page"]] = render_page(page["title"], page["passage"])
        for entry in extraction["pages"]:
            pages[entry["file"]] = (SHARED_EXTRACTION / entry["file"]).read_bytes()
        ReplayHandler.pages = pages
        self.server = ThreadingHTTPServer(("127.0.0.1", 0), ReplayHandler)
        self.server.daemon_threads = True
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()

    @property
    def base(self) -> str:
        host, port = self.server.server_address[:2]
        return f"http://{host}:{port}"

    def stop(self) -> None:
        self.server.shutdown()
        self.server.server_close()


# rustxng server under test

def free_port() -> int:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def clean_env() -> dict:
    env = dict(os.environ)
    env.pop("LD_LIBRARY_PATH", None)
    return env


class RustXngServer:
    def __init__(self, binary: Path, workdir: Path, index_dir: Path, fetch_timeout: float):
        self.port = free_port()
        settings = workdir / "settings.toml"
        settings.write_text(
            "use_default_settings = false\n\n"
            "[general]\ninstance_name = \"RustXNG bench harness\"\n\n"
            "[server]\nbind_address = \"127.0.0.1\"\n"
            f"port = {self.port}\n\n"
            "[search]\nautocomplete = \"\"\nofficial_sites = false\n"
            f"local_index_path = \"{index_dir}\"\nlocal_index_merge = true\n\n"
            "[fetch]\n"
            f"timeout = {fetch_timeout}\n\n"
            "[outgoing]\n"
            f"request_timeout = {fetch_timeout + 1.0}\n"
            f"max_request_timeout = {fetch_timeout + 1.0}\n",
            encoding="utf-8",
        )
        self.log = workdir / "rustxng-server.log"
        # Close the parent handle once Popen duplicates it for the child process.
        with open(self.log, "wb") as log_file:
            self.process = subprocess.Popen(
                [str(binary), "--config", str(settings),
                 "--bind", "127.0.0.1", "--port", str(self.port)],
                stdout=subprocess.DEVNULL, stderr=log_file, env=clean_env(),
            )
        self.base = f"http://127.0.0.1:{self.port}"
        deadline = time.monotonic() + 30.0
        while time.monotonic() < deadline:
            if self.process.poll() is not None:
                raise RuntimeError(
                    f"{binary} exited with code {self.process.returncode}: "
                    f"{self.log.read_text(errors='replace')[-500:]}")
            try:
                with urllib.request.urlopen(f"{self.base}/healthz", timeout=1.0):
                    return
            except Exception:
                time.sleep(0.1)
        raise RuntimeError("rustxng server did not become healthy in 30s")

    def stop(self) -> None:
        self.process.terminate()
        try:
            self.process.wait(timeout=10)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait(timeout=10)


def get_json(url: str, timeout: float = 10.0) -> tuple[str, float, str | None]:
    """Return the original UTF-8 JSON body, elapsed milliseconds, and error."""
    request = urllib.request.Request(url, headers={"User-Agent": "rustxng-bench-harness"})
    started = time.perf_counter()
    try:
        with urllib.request.urlopen(request, timeout=timeout) as response:
            body = response.read()
    except urllib.error.HTTPError as error:
        return "", (time.perf_counter() - started) * 1000.0, f"HTTP {error.code}"
    except Exception as error:  # noqa: BLE001 - reported as an error sample
        return "", (time.perf_counter() - started) * 1000.0, \
            f"{type(error).__name__}: {error}"
    millis = (time.perf_counter() - started) * 1000.0
    try:
        payload = body.decode("utf-8")
        json.loads(payload)
    except (UnicodeDecodeError, json.JSONDecodeError):
        return "", millis, "invalid JSON"
    return payload, millis, None


# Index building and probes

def build_index(index_bin: Path, index_dir: Path, docs: list[dict]) -> None:
    for doc in docs:
        result = subprocess.run(
            [str(index_bin), "upsert-url", doc["url"],
             "--title", doc["title"], "--lang", doc.get("lang", "en"),
             "--body", doc["body"], "--index", str(index_dir)],
            stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, env=clean_env(),
        )
        if result.returncode != 0:
            raise RuntimeError(
                f"upsert-url failed for {doc['url']}: "
                f"{result.stderr.decode(errors='replace')}")


def dedup_index_docs(pairs: list[dict]) -> list[dict]:
    docs = []
    for pair in pairs:
        if pair["duplicate"]:
            for url in (pair["url_a"], pair["url_b"]):
                docs.append({"url": url, "title": pair["title"], "lang": "en",
                             "body": f"{pair['title']}. {pair['query']}"})
        else:
            for url_key, title_key in (("url_a", "title_a"), ("url_b", "title_b")):
                docs.append({"url": pair[url_key], "title": pair[title_key],
                             "lang": "en",
                             "body": f"{pair[title_key]}. {pair['query']}"})
    return docs


def locate_probe_example(binary: Path) -> Path | None:
    target_dir = binary.resolve().parent.parent
    for profile in (binary.parent.name, "debug", "release"):
        for name in ("bench_harness_probe", "bench-harness-probe"):
            candidate = target_dir / profile / "examples" / name
            if candidate.is_file():
                return candidate
    return None


def run_probe_example(example: Path, subcommand: str, payload: dict) -> dict:
    with tempfile.NamedTemporaryFile("w", encoding="utf-8", suffix=".json", delete=False) as handle:
        json.dump(payload, handle, ensure_ascii=False)
        probe_path = handle.name
    env = clean_env()
    if subcommand == "tokens":
        env = {key: value for key, value in env.items() if not key.lower().endswith("_proxy")}
    try:
        result = subprocess.run(
            [str(example), subcommand, probe_path],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, env=env,
        )
        if result.returncode != 0:
            raise RuntimeError(result.stderr.decode(errors="replace").strip())
        return json.loads(result.stdout)
    finally:
        os.unlink(probe_path)


def quality_metrics(example: Path | None, index_dir: Path, fixture: dict,
                    limit: int = 10) -> tuple[dict | None, str | None]:
    if example is None:
        return None, "probe example bench-harness-probe not built"
    grades = {query["id"]: dict(query["relevant"]) for query in fixture["queries"]}
    payload = {
        "index": str(index_dir),
        "limit": limit,
        "queries": [{"id": q["id"], "query": q["query"]} for q in fixture["queries"]],
    }
    try:
        output = run_probe_example(example, "quality", payload)
    except Exception as error:  # noqa: BLE001 - reported as a metric gap
        return None, str(error)
    lang_of = {query["id"]: query["lang"] for query in fixture["queries"]}
    by_lang = {lang: ranking_summary(
        [row for row in output["rows"] if lang_of[row["id"]] == lang], grades)
        for lang in LANGS}
    return {"overall": ranking_summary(output["rows"], grades), "by_lang": by_lang}, None


def dedup_metrics(example: Path | None, index_dir: Path,
                  pairs: list[dict]) -> tuple[dict | None, str | None]:
    if example is None:
        return None, "probe example bench-harness-probe not built"
    payload = {
        "index": str(index_dir),
        "limit": 30,
        "queries": [{"id": pair["id"], "query": pair["query"]} for pair in pairs],
    }
    try:
        output = run_probe_example(example, "quality", payload)
    except Exception as error:  # noqa: BLE001
        return None, str(error)
    by_query = {row["id"]: row["urls"] for row in output["rows"]}
    decisions = []
    for pair in pairs:
        urls = set(by_query.get(pair["id"], []))
        present_a, present_b = pair["url_a"] in urls, pair["url_b"] in urls
        if not present_a and not present_b:
            decisions.append({"id": pair["id"], "duplicate": pair["duplicate"],
                              "merged": False, "unobservable": True})
            continue
        decisions.append({"id": pair["id"], "duplicate": pair["duplicate"],
                          "merged": not (present_a and present_b)})
    return dedup_precision_recall(decisions), None


def fetch_text(url: str, timeout: float = 10.0) -> tuple[str | None, str | None]:
    """GET a text body from the replay server (loopback, no SSRF limits)."""
    request = urllib.request.Request(url, headers={"User-Agent": "rustxng-bench-harness"})
    try:
        with urllib.request.urlopen(request, timeout=timeout) as response:
            return response.read().decode("utf-8"), None
    except Exception as error:  # noqa: BLE001 - reported as an error sample
        return None, f"{type(error).__name__}: {error}"


def scrape_error_kind(server_base: str, url: str) -> tuple[str | None, str | None]:
    """One /scrape call returning (error_kind, error) from a failure body."""
    endpoint = server_base + "/scrape?" + urllib.parse.urlencode(
        {"url": url, "formats": "markdown"})
    request = urllib.request.Request(endpoint,
                                     headers={"User-Agent": "rustxng-bench-harness"})
    try:
        with urllib.request.urlopen(request, timeout=30.0) as response:
            body = json.loads(response.read())
        entry = (body.get("results") or [body])[0]
        return entry.get("error_kind"), entry.get("error")
    except urllib.error.HTTPError as error:
        try:
            body = json.loads(error.read())
            return body.get("error_kind"), body.get("error")
        except Exception:  # noqa: BLE001 - diagnostic only
            return None, f"HTTP {error.code}"
    except Exception as error:  # noqa: BLE001
        return None, f"{type(error).__name__}: {error}"


def extraction_probe(replay_base: str, example: Path | None,
                     fixture: dict) -> tuple[dict | None, str | None]:
    if example is None:
        return None, "probe example bench-harness-probe not built"
    cases = []
    for entry in fixture["pages"]:
        html, error = fetch_text(f"{replay_base}/pages/{entry['file']}")
        if html is None:
            return None, f"{entry['id']}: {error}"
        cases.append({"id": entry["id"], "html": html})
    try:
        output = run_probe_example(example, "extract", {"cases": cases})
    except Exception as error:  # noqa: BLE001
        return None, str(error)
    markdown_by_id = {row["id"]: row["markdown"] for row in output["cases"]}
    pages = []
    for entry in fixture["pages"]:
        text = markdown_by_id.get(entry["id"], "")
        pages.append({
            "id": entry["id"],
            "essential_hits": sum(1 for needle in entry["essential"] if needle in text),
            "essential_total": len(entry["essential"]),
            "noise_hits": sum(1 for needle in entry["noise"] if needle in text),
            "noise_total": len(entry["noise"]),
        })
    return extraction_metrics(pages), None


def citation_probes(replay_base: str, example: Path | None,
                    fixture: dict) -> tuple[dict | None, str | None]:
    if example is None:
        return None, "probe example bench-harness-probe not built"
    page_html: dict[str, str] = {}
    for page in fixture["pages"]:
        html, error = fetch_text(f"{replay_base}/pages/{page['page']}")
        if html is None:
            return None, f"{page['page']}: {error}"
        page_html[page["page"]] = html
    # The probe extracts the source text with the release extractor and then
    # runs the release quote verifier over it.
    payload = {"cases": [
        {"id": case["id"], "quote": case["quote"], "html": page_html[case["page"]]}
        for case in fixture["cases"]
    ]}
    try:
        output = run_probe_example(example, "citation", payload)
        conflict_output = run_probe_example(example, "conflicts",
                                            {"cases": fixture["conflicts"]})
    except Exception as error:  # noqa: BLE001
        return None, str(error)
    statuses = {row["id"]: row["status"] for row in output["cases"]}
    results = [{"id": case["id"], "expected": case["expected"],
                "status": statuses.get(case["id"], "Mismatch")}
               for case in fixture["cases"]]
    detected = {row["id"]: bool(row["conflict_pairs"])
                for row in conflict_output["cases"]}
    conflicts = [{"id": case["id"], "expect_conflict": case["expect_conflict"],
                  "detected": detected.get(case["id"], False)}
                 for case in fixture["conflicts"]]
    return citation_accuracy(results, conflicts), None


# Load runner

def latency_probe(server_base: str, queries: list[dict], rounds: int) -> tuple[dict, list[str]]:
    samples: list[float] = []
    errors = 0
    by_lang: dict[str, list[float]] = {lang: [] for lang in LANGS}
    payloads: list[str] = []
    for _ in range(rounds):
        for query in queries:
            url = server_base + "/search?" + urllib.parse.urlencode({
                "q": query["query"], "format": "json",
                "engines": "local_index", "max_results": "10"})
            payload, millis, error = get_json(url)
            if error:
                errors += 1
                continue
            samples.append(millis)
            by_lang[query["lang"]].append(millis)
            payloads.append(payload)

    def summary(values: list[float]) -> dict:
        return {
            "p50_ms": round(percentile_nearest_rank(values, 50), 2),
            "p95_ms": round(percentile_nearest_rank(values, 95), 2),
            "p99_ms": round(percentile_nearest_rank(values, 99), 2),
            "samples": len(values),
        }

    return {
        **summary(samples),
        "errors": errors,
        "by_lang": {lang: summary(values) for lang, values in by_lang.items()},
    }, payloads


def throughput_probe(server_base: str, queries: list[dict], concurrency: int,
                     total: int) -> dict:
    counter = iter(range(total))
    lock = threading.Lock()
    latencies: list[float] = []
    errors = 0
    timeouts = 0

    def worker() -> None:
        nonlocal errors, timeouts
        while True:
            with lock:
                try:
                    index = next(counter)
                except StopIteration:
                    return
            query = queries[index % len(queries)]
            url = server_base + "/search?" + urllib.parse.urlencode({
                "q": query["query"], "format": "json",
                "engines": "local_index", "max_results": "10"})
            _, millis, error = get_json(url, timeout=10.0)
            with lock:
                if error:
                    errors += 1
                    if "timed out" in error or "Timeout" in error:
                        timeouts += 1
                else:
                    latencies.append(millis)

    started = time.perf_counter()
    with concurrent.futures.ThreadPoolExecutor(max_workers=concurrency) as pool:
        for _ in range(concurrency):
            pool.submit(worker)
    wall = time.perf_counter() - started
    return {
        "concurrency": concurrency,
        "requests": total,
        "wall_s": round(wall, 3),
        "rps": round(total / wall, 2) if wall > 0 else 0.0,
        "p95_ms": round(percentile_nearest_rank(latencies, 95), 2),
        "error_rate": round(errors / total, 4),
        "timeout_rate": round(timeouts / total, 4),
    }


def read_proc_metrics(pid: int) -> tuple[dict, dict | None]:
    """(status fields, cpu ticks) from /proc; empty dicts off Linux."""
    try:
        status = {}
        for line in Path(f"/proc/{pid}/status").read_text(encoding="utf-8").splitlines():
            key, _, value = line.partition(":")
            status[key.strip()] = value.strip()
        stat = Path(f"/proc/{pid}/stat").read_text(encoding="utf-8").split()
        return status, {"utime": int(stat[13]), "stime": int(stat[14])}
    except (OSError, IndexError):
        return {}, None


# Token counting

def token_metrics(example: Path | None, search_payloads: list[str],
                  replay: str, files: list[str]) -> tuple[dict, str | None]:
    metrics = {"method": None, "search_mean_tokens": None, "scrape_mean_tokens": None}
    if example is None:
        return metrics, "probe example bench_harness_probe not built"
    try:
        output = run_probe_example(example, "tokens", {
            "search_payloads": search_payloads,
            "scrape": {"replay": replay, "files": files},
        })
    except Exception as error:  # noqa: BLE001 - reported as a metric gap
        return metrics, str(error)

    metrics["method"] = "rust-cl100k_base"
    for endpoint in ("search", "scrape"):
        counts = output[endpoint]
        if counts:
            metrics[f"{endpoint}_mean_tokens"] = round(sum(counts) / len(counts), 1)
    return metrics, output["scrape_error"] or (
        "no successful /search responses" if not search_payloads else None)


# Reporting

def markdown_report(scenario: str, metrics: dict) -> str:
    """The ROADMAP 8.2 evaluation table from one run."""
    latency = metrics["latency"]
    quality = metrics["quality"] or {}
    overall = quality.get("overall", {})
    by_lang = quality.get("by_lang", {})
    dedup = metrics["dedup"] or {}
    extraction = metrics["extraction"] or {}
    citation = metrics["citation"] or {}
    memory = metrics["memory"]
    tokens = metrics["tokens"]

    def fmt(value):
        return "-" if value is None else str(value)

    def lang_cell(lang: str) -> str:
        cell = by_lang.get(lang, {}).get("ndcg_at_10")
        return "-" if cell is None else str(cell)

    lines = [
        f"# RustXNG benchmark harness ({scenario})",
        "",
        f"Generated {metrics['generated_at']} - git {metrics['git_sha'][:12]} - "
        f"binary `{metrics['binary']}`",
        "",
        "| Roadmap 8.2 item | Metric | Value |",
        "| --- | --- | --- |",
        f"| Response latency | p50 / p95 / p99 (ms) | {fmt(latency['p50_ms'])} / "
        f"{fmt(latency['p95_ms'])} / {fmt(latency['p99_ms'])} "
        f"({latency['samples']} samples) |",
    ]
    for lang in LANGS:
        stats = latency["by_lang"][lang]
        lines.append(f"| Response latency ({lang}) | p50 / p95 / p99 (ms) | "
                     f"{stats['p50_ms']} / {stats['p95_ms']} / {stats['p99_ms']} |")
    for level in metrics["throughput"]:
        lines.append(f"| Throughput | RPS at C={level['concurrency']} | {level['rps']} |")
        lines.append(f"| Throughput | p95@C={level['concurrency']} (ms) | {level['p95_ms']} |")
        lines.append(f"| Stability | error / timeout rate at C={level['concurrency']} | "
                     f"{level['error_rate']} / {level['timeout_rate']} |")
    lines += [
        f"| Memory | RSS / peak VmHWM (KB) | {fmt(memory.get('rss_kb'))} / "
        f"{fmt(memory.get('peak_kb'))} |",
        f"| CPU | CPU time per request (ms) | "
        f"{fmt(metrics['cpu'].get('cpu_ms_per_request'))} |",
        f"| Ranking quality | nDCG@10 (overall) | {fmt(overall.get('ndcg_at_10'))} |",
        f"| Top-result precision | MRR@10 / P@10 | {fmt(overall.get('mrr_at_10'))} / "
        f"{fmt(overall.get('precision_at_10'))} |",
        f"| Search coverage | Recall@10 | {fmt(overall.get('recall_at_10'))} |",
        f"| Multilingual | nDCG@10 en/ja/ko | {lang_cell('en')} / {lang_cell('ja')} / "
        f"{lang_cell('ko')} |",
        f"| Deduplication | Precision / Recall | {fmt(dedup.get('precision'))} / "
        f"{fmt(dedup.get('recall'))} |",
        f"| Content extraction | Retention / Noise ratio | "
        f"{fmt(extraction.get('retention'))} / {fmt(extraction.get('noise_ratio'))} |",
        f"| AI efficiency | Tokens per search / scrape response | "
        f"{fmt(tokens.get('search_mean_tokens'))} / "
        f"{fmt(tokens.get('scrape_mean_tokens'))} ({fmt(tokens.get('method'))}) |",
        f"| Citation quality | Verification accuracy / conflict accuracy | "
        f"{fmt(citation.get('accuracy'))} / {fmt(citation.get('conflict_accuracy'))} |",
    ]
    return "\n".join(lines) + "\n"


# Main

def git_sha() -> str:
    try:
        return subprocess.run(["git", "rev-parse", "HEAD"], cwd=ROOT,
                              stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                              env=clean_env()).stdout.decode().strip()
    except OSError:
        return "unknown"


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--scenario", choices=sorted(SCENARIOS), default="quick")
    parser.add_argument("--binary", type=Path, default=ROOT / "target/release/rustxng")
    parser.add_argument("--out", type=Path, help="machine-readable JSON output path")
    parser.add_argument("--markdown", type=Path, help="Markdown summary output path")
    parser.add_argument("--check-floors", action="store_true",
                        help="gate the run on floors.toml")
    parser.add_argument("--keep-workdir", type=Path,
                        help="keep the throwaway index under this directory")
    args = parser.parse_args()

    ok, problems = verify_manifest()
    for problem in problems:
        print(f"fixture problem: {problem}", file=sys.stderr)
    if not ok:
        return 2

    binary = args.binary if args.binary.is_absolute() else ROOT / args.binary
    if not binary.is_file():
        print(f"binary not found: {binary}", file=sys.stderr)
        return 2
    index_bin = binary.parent / "rustxng-index"
    if not index_bin.is_file():
        print(f"rustxng-index not found next to the binary: {index_bin}", file=sys.stderr)
        return 2

    multilingual = load_fixture("multilingual_queries.json")
    citation = load_fixture("citation_cases.json")
    extraction = load_fixture("extraction_gold.json")
    pairs = load_dedup_pairs()
    scenario = SCENARIOS[args.scenario]

    workdir_holder = tempfile.TemporaryDirectory(prefix="rustxng-bench-")
    workdir = Path(args.keep_workdir) if args.keep_workdir else Path(workdir_holder.name)
    if args.keep_workdir:
        workdir.mkdir(parents=True, exist_ok=True)
    index_dir = workdir / "index"
    print(f"building throwaway local index in {index_dir}")
    build_index(index_bin, index_dir, multilingual["documents"] + dedup_index_docs(pairs))

    example = locate_probe_example(binary)
    if example is None:
        print("note: examples/bench-harness-probe not built; ranking/dedup/citation "
              "and token metrics are unavailable (cargo build --example bench_harness_probe)")
    else:
        print(f"probe example: {example}")

    replay = ReplayServer(citation, extraction)
    print(f"replay server: {replay.base}")
    server = None
    status: dict = {}
    try:
        server = RustXngServer(binary, workdir, index_dir, fetch_timeout=1.0)
        print(f"server under test: {server.base} (pid {server.process.pid})")

        quality, quality_error = quality_metrics(example, index_dir, multilingual)
        dedup, dedup_error = dedup_metrics(example, index_dir, pairs)
        extraction_result, extraction_error = extraction_probe(
            replay.base, example, extraction)
        citation_result, citation_error = citation_probes(
            replay.base, example, citation)

        latency, search_payloads = latency_probe(
            server.base, multilingual["queries"], scenario["latency_rounds"])

        cpu_before = read_proc_metrics(server.process.pid)[1]
        levels = [throughput_probe(server.base, multilingual["queries"], c,
                                   scenario["requests_per_level"])
                  for c in scenario["concurrencies"]]
        status, cpu_after = read_proc_metrics(server.process.pid)
        total_requests = sum(level["requests"] for level in levels)
        cpu_ms_per_request = None
        if cpu_before and cpu_after and total_requests:
            clk_tck = os.sysconf("SC_CLK_TCK") if hasattr(os, "sysconf") else 100
            cpu_ms = ((cpu_after["utime"] + cpu_after["stime"])
                      - (cpu_before["utime"] + cpu_before["stime"])) * 1000.0 / clk_tck
            cpu_ms_per_request = round(cpu_ms / total_requests, 3)

        # Deterministic timeout probe: the replay server's slow endpoint
        # outlasts the harness's 1s client budget, so the request must time
        # out. The scrape of a loopback URL is also recorded: the server's
        # SSRF guard refuses non-globally-routable targets by design.
        started = time.perf_counter()
        _, timeout_error = fetch_text(f"{replay.base}/slow?delay=5.0", timeout=1.0)
        timeout_probe = {
            "timed_out": bool(timeout_error and "timed out" in timeout_error.lower()),
            "elapsed_ms": round((time.perf_counter() - started) * 1000.0, 1),
            "error": timeout_error,
            "loopback_scrape_guard": None,
        }
        guard_kind, _ = scrape_error_kind(
            server.base, f"{replay.base}/slow?delay=0.1")
        timeout_probe["loopback_scrape_guard"] = guard_kind
        tokens, token_error = token_metrics(
            example, search_payloads, replay.base.removeprefix("http://"),
            [entry["file"] for entry in extraction["pages"]])

    finally:
        if server is not None:
            server.stop()
        replay.stop()
    workdir_holder.cleanup()

    metrics = {
        "schema": 1,
        "scenario": args.scenario,
        "generated_at": datetime.now(timezone.utc).isoformat(timespec="seconds"),
        "git_sha": git_sha(),
        "binary": str(binary),
        "fixture_manifest_ok": ok,
        "fixtures": {name: sha256_file(FIXTURES / name) for name in FIXTURE_FILES},
        "environment": {
            "python": sys.version.split()[0],
            "platform": platform.platform(),
            "cpus": os.cpu_count(),
            "tokenizer_method": tokens["method"],
        },
        "metric_gaps": {
            key: value for key, value in {
                "quality": quality_error, "dedup": dedup_error,
                "extraction": extraction_error, "citation": citation_error, "tokens": token_error,
            }.items() if value
        },
        "latency": latency,
        "throughput": levels,
        "memory": {
            "rss_kb": int(status["VmRSS"].split()[0]) if "VmRSS" in status else None,
            "peak_kb": int(status["VmHWM"].split()[0]) if "VmHWM" in status else None,
        },
        "cpu": {
            "cpu_ms_per_request": cpu_ms_per_request,
            "method": ("/proc/<pid>/stat utime+stime"
                       if cpu_ms_per_request is not None else "unavailable"),
        },
        "tokens": tokens,
        "quality": quality,
        "dedup": dedup,
        "extraction": extraction_result,
        "citation": citation_result,
        "timeout_probe": timeout_probe,
    }

    report = json.dumps(metrics, ensure_ascii=False, indent=2)
    if args.out:
        args.out.parent.mkdir(parents=True, exist_ok=True)
        args.out.write_text(report + "\n", encoding="utf-8")
        print(f"json report: {args.out}")
    else:
        print(report)
    if args.markdown:
        args.markdown.parent.mkdir(parents=True, exist_ok=True)
        args.markdown.write_text(markdown_report(args.scenario, metrics), encoding="utf-8")
        print(f"markdown summary: {args.markdown}")

    if args.check_floors:
        if tomllib is None:
            print("floor check needs Python 3.11+ (tomllib)", file=sys.stderr)
            return 2
        floors = tomllib.loads(FLOORS.read_text(encoding="utf-8"))["floors"]
        failures = check_floors(metrics, floors)
        if failures:
            print("floor violations:", file=sys.stderr)
            for failure in failures:
                print(f"  {failure}", file=sys.stderr)
            return 1
        print(f"all {len(floors)} floors passed")
    return 0


if __name__ == "__main__":
    sys.exit(main())
