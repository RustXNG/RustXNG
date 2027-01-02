"""Verify the self-contained v2 keyless benchmark archive against same-day Live Exa."""

import gzip
import hashlib
import ipaddress
import itertools
import json
import math
import random
import socket
import statistics
import subprocess
import sys
import tempfile
import tomllib
import unicodedata
from collections import Counter
from datetime import UTC, datetime
from pathlib import Path
from urllib.parse import urlsplit

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
sys.path.insert(0, str(ROOT / "tools"))
from reference_urls import first_hit_rank, matches_reference

ARCHIVE = HERE / "observations.json.gz"
ARCHIVE_SHA256 = "b4f97188e572a80d41ac357faf2beb2cf4cf4e69503c3d4ace23fa632ab69311"
BASELINE_ARCHIVE = HERE / "exa-baseline.json.gz"
BASELINE_SHA256 = "06c523c5d982c7a9b8a7048d5cb658a4e79f9ba09fbc0ce5c7964c227a238551"
CANDIDATE_BINARY = "de75746c23d5073be303634b0f98a2196109e15ab99020ffce0f39451d4306b7"
CATALOG_PATH = ROOT / "data/doc-catalog.tsv.gz"
CATALOG_SHA256 = "3c6264462385589ff92bf003bdd111da012b1c9b5202df3a438ec76d0551e184"
CONFIG = ROOT / "settings.keyless-local.toml"
CONFIG_SHA256 = "297d45dd6bdcdfc7e58933470b58e1a1ba4b54aab8670d1b21f3b7029795d499"
INDEX_META_SHA256 = "ae20e77e6539b141706a0e5f5ebb104417617ca2872cbb132386c3464ec2aef5"
SEEDS = (17, 41, 89)
MIN_CAPTURE_TIME = datetime(2027, 1, 2, 14, 50, 0, tzinfo=UTC)
MAX_CAPTURE_TIME = datetime(2027, 1, 2, 16, 0, 0, tzinfo=UTC)

SUITES = {
    "q20": ROOT / "bench/quality-questions-20.json",
    "heldout60": ROOT / "bench/quality-heldout-60.json",
    "verify9": ROOT / "bench/quality-verification.json",
    "ja_intent58": ROOT / "bench/quality-ja-intent-test.json",
    "q100": ROOT / "bench/quality-questions-100-2026-12.json",
}

TOP_KEYS = {
    "binary",
    "catalog",
    "config",
    "settings",
    "lock",
    "index_meta",
    "baseline_archive_sha256",
    "prior_v10_archive_sha256",
    "prior_v16_archive_sha256",
    "rx_runs",
    "suites",
}
RX_RUN_KEYS = {"completed", "sources", "rows"}
RX_ROW_KEYS = (
    "id",
    "millis",
    "rank",
    "http_status",
    "failure_reason",
    "engines",
    "unresponsive",
    "urls",
)
RX_ROW_KEY_SET = set(RX_ROW_KEYS)
SUITE_KEYS = {"input_sha256", "rx"}
ALLOWED_UNRESPONSIVE_REASONS = {
    "Timeout",
    "Repeated titles",
    "Circuit open: skipped after repeated failures",
    "Resting: no results lately",
    "Suspended: Too many requests",
    "Suspended: Access denied",
    "Suspended: HTTP error",
    "HTTP error",
    "Too many requests",
    "Access denied",
    "Parse error",
    "Network error",
    "Unexpected error",
}


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def _queries(name):
    return json.loads(
        (ROOT / f"bench/quality-{name}.json").read_text(encoding="utf-8")
    )["queries"]


def _norm_key(row):
    return " ".join(unicodedata.normalize("NFKC", row["query"]).casefold().split())


def questions():
    seen = {_norm_key(row) for row in _queries("questions-20")}
    rows = []
    for source in ("audit-v3-frozen", "heldout-general-v2", "multilingual"):
        for row in _queries(source):
            if _norm_key(row) not in seen:
                seen.add(_norm_key(row))
                rows.append(row)
    if len(rows) != 146 or len({r["id"] for r in rows}) != 146:
        raise ValueError("unexpected 146-query set size")
    return rows


def ordered_questions(seed):
    ordered = questions()
    random.Random(seed).shuffle(ordered)
    return ordered


def providers(config_path):
    settings = tomllib.loads(config_path.read_text(encoding="utf-8"))
    engines = settings["engines"]
    if settings["use_default_settings"] or any(
        e.get("api_key") or "exa" in e["engine"].lower() for e in engines
    ):
        raise ValueError("unexpected provider configuration")
    return sorted(e["name"] for e in engines)


def metrics(rows):
    times = sorted(row["millis"] for row in rows)
    ranks = [row["rank"] or 100 for row in rows]
    return {
        "p50_ms": statistics.median(times),
        "p90_ms": times[round(len(times) * 0.9) - 1],
        "hit1": statistics.fmean(r == 1 for r in ranks),
        "hit5": statistics.fmean(r <= 5 for r in ranks),
        "mrr": statistics.fmean(1 / r if r <= 10 else 0 for r in ranks),
    }


def parse_timestamp(value, label):
    try:
        parsed = datetime.fromisoformat(value)
    except (TypeError, ValueError) as exc:
        raise ValueError(f"invalid {label} timestamp") from exc
    if parsed.tzinfo is None:
        raise ValueError(f"naive {label} timestamp")
    if parsed < MIN_CAPTURE_TIME or parsed > MAX_CAPTURE_TIME:
        raise ValueError(f"out-of-range {label} timestamp: {value}")
    return parsed


def _is_non_public_host(host):
    cleaned = host.rstrip(".").lower()
    if not cleaned or cleaned == "localhost" or cleaned.endswith(".localhost"):
        return True
    try:
        return not ipaddress.ip_address(cleaned).is_global
    except ValueError:
        pass
    try:
        packed = socket.inet_aton(cleaned)
        return not ipaddress.IPv4Address(packed).is_global
    except OSError:
        return False


def check_clean_urls(rows, label):
    for row in rows:
        urls = row.get("urls", [])
        if not isinstance(urls, list) or len(urls) > 10:
            raise ValueError(f"invalid url list length in {label}: {row.get('id')}")
        for url in urls:
            if (
                not isinstance(url, str)
                or "?" in url
                or "#" in url
                or ";" in url
                or "%3f" in url.lower()
                or any(ch.isspace() or ord(ch) < 0x20 or ord(ch) == 0x7F for ch in url)
            ):
                raise ValueError(f"unstripped URL in {label}: {row.get('id')}")
            parsed = urlsplit(url)
            host = (parsed.hostname or "").lower()
            if (
                parsed.scheme not in ("http", "https")
                or not host
                or parsed.port is not None
                or parsed.netloc.lower() != host
                or _is_non_public_host(host)
            ):
                raise ValueError(f"non-public http(s) URL in {label}: {row.get('id')}")
            if parsed.username is not None or parsed.password is not None:
                raise ValueError(f"embedded credentials in {label}: {row.get('id')}")


def validate_millis(val, label):
    if (
        not isinstance(val, (int, float))
        or isinstance(val, bool)
        or not math.isfinite(val)
        or val <= 0
        or val > 300_000
    ):
        raise ValueError(f"invalid latency in {label}: {val}")


def validate_rx_rows(rows, q_list, allowed, label):
    if not isinstance(rows, list) or len(rows) != len(q_list):
        raise ValueError(f"row count mismatch in {label}")
    check_clean_urls(rows, label)
    for row, q in zip(rows, q_list, strict=True):
        if not isinstance(row, dict) or set(row) != RX_ROW_KEY_SET:
            raise ValueError(f"unexpected row fields in {label}: {row.get('id')}")
        if row["id"] != q["id"]:
            raise ValueError(f"query ID/order mismatch in {label}: {row['id']}")
        validate_millis(row["millis"], f"{label}:{row['id']}")
        if row["http_status"] != 200:
            raise ValueError(f"non-200 status in {label}: {row['id']}")
        if row["urls"]:
            if row["failure_reason"] is not None:
                raise ValueError(f"unexpected failure_reason in {label}: {row['id']}")
        elif row["failure_reason"] != "empty_200":
            raise ValueError(f"unreported empty row in {label}: {row['id']}")
        if (
            not isinstance(row["engines"], list)
            or len(row["engines"]) != len(row["urls"])
            or any(not isinstance(g, list) or not g for g in row["engines"])
        ):
            raise ValueError(
                f"missing or misaligned engine attribution in {label}: {row['id']}"
            )
        if (row["rank"] is not None and type(row["rank"]) is not int) or row[
            "rank"
        ] != first_hit_rank(row["urls"], q["gold"]):
            raise ValueError(f"rank mismatch in {label}: {row['id']}")
        sources = {e for group in row["engines"] for e in group}
        if type(row["unresponsive"]) is not list:
            raise ValueError(f"malformed unresponsive list in {label}: {row['id']}")
        failed = set()
        for entry in row["unresponsive"]:
            if not isinstance(entry, list) or len(entry) != 2:
                raise ValueError(
                    f"malformed unresponsive entry in {label}: {row['id']}"
                )
            eng, reason = entry
            failed.add(eng)
            if reason not in ALLOWED_UNRESPONSIVE_REASONS:
                raise ValueError(f"unexpected unresponsive reason in {label}: {reason}")
        if not sources <= allowed or not failed <= allowed:
            raise ValueError(f"unexpected source in {label}: {row['id']}")
        if any("exa" in e.lower() for e in sources | failed):
            raise ValueError(f"Exa engine in {label}: {row['id']}")


def read_verified_json_gz(path, expected_sha, label):
    raw = path.read_bytes()
    actual = hashlib.sha256(raw).hexdigest()
    if actual != expected_sha:
        raise ValueError(f"{label} digest mismatch: {actual}")
    return json.loads(gzip.decompress(raw))


def format_gap(t_cand, t_base):
    secs = round((t_cand - t_base).total_seconds())
    h, rem = divmod(secs, 3600)
    m, s = divmod(rem, 60)
    return f"{h}h{m:02d}m{s:02d}s"


def suite_stats(rows):
    m = metrics(rows)
    h1 = sum((r["rank"] or 99) == 1 for r in rows)
    h5 = sum((r["rank"] or 99) <= 5 for r in rows)
    emp = sum(not r["urls"] for r in rows)
    return h1, h5, m["mrr"], m["p50_ms"], m["p90_ms"], emp


def report_146(name, runs, is_rx):
    grouped = {}
    samples = []
    for seed in SEEDS:
        s = str(seed)
        rows = runs[s]["rows"]
        for row in rows:
            grouped.setdefault(row["id"], []).append(row)
        samples.append(metrics(rows))
        print(name, seed, {k: round(v, 5) for k, v in samples[-1].items()})
    pooled = [row for group in grouped.values() for row in group]
    totals = metrics(pooled)
    hits = [sum((r["rank"] or 99) <= k for r in pooled) for k in (1, 5, 10)]
    print(
        name,
        len(pooled),
        {k: round(v, 5) for k, v in totals.items()},
        "hits",
        hits,
        "empty",
        sum(not r["urls"] for r in pooled),
    )
    if is_rx:
        keen = Counter(
            reason
            for r in pooled
            for eng, reason in r["unresponsive"]
            if eng == "keenable"
        )
        print("Keenable errors", keen)
    pass_sd = {
        k: round(statistics.stdev(sample[k] for sample in samples), 5)
        for k in samples[0]
    }
    print(name, "pass SD", pass_sd)
    gold = {q["id"]: q for q in questions()}
    for label in ("ja", "ko", "en", "nontech_general"):
        field = "lang" if label != "nontech_general" else "category"
        sub = [r for r in pooled if gold[r["id"]][field] == label]
        sub_hits = [sum((r["rank"] or 99) <= k for r in sub) for k in (1, 5)]
        print(
            name,
            label,
            sub_hits,
            "empty",
            sum(not r["urls"] for r in sub),
            {k: round(v, 5) for k, v in metrics(sub).items()},
        )
    per_query = {}
    for qid, rows in grouped.items():
        per_query[qid] = {
            "hit1": statistics.fmean((r["rank"] or 99) == 1 for r in rows),
            "hit5": statistics.fmean((r["rank"] or 99) <= 5 for r in rows),
            "mrr": statistics.fmean(
                1 / r["rank"] if r["rank"] and r["rank"] <= 10 else 0 for r in rows
            ),
            "p50_ms": statistics.median(r["millis"] for r in rows),
        }
    return per_query


def report_146_intervals(candidate, control):
    for key in ("hit1", "hit5", "mrr", "p50_ms"):
        diffs = [row[key] - control[q][key] for q, row in candidate.items()]
        center = statistics.median if key == "p50_ms" else statistics.fmean
        rng = random.Random(17041)
        draws = sorted(center(rng.choices(diffs, k=len(diffs))) for _ in range(5000))
        print("rx minus exa_live", key, center(diffs), draws[125], draws[4874])


def report_categories(rx_runs, exa_runs):
    gold = {q["id"]: q for q in questions()}
    rx_rows = [r for s in SEEDS for r in rx_runs[str(s)]["rows"]]
    ex_rows = [r for s in SEEDS for r in exa_runs[str(s)]["rows"]]
    cats = sorted({q["category"] for q in gold.values()})
    print("=== 9-category head-to-head (438 calls each) ===")
    for cat in cats:
        rs = [r for r in rx_rows if gold[r["id"]]["category"] == cat]
        es = [r for r in ex_rows if gold[r["id"]]["category"] == cat]
        rm, em = metrics(rs), metrics(es)
        rh1 = sum((r["rank"] or 99) == 1 for r in rs)
        rh5 = sum((r["rank"] or 99) <= 5 for r in rs)
        eh1 = sum((r["rank"] or 99) == 1 for r in es)
        eh5 = sum((r["rank"] or 99) <= 5 for r in es)
        print(
            f"{cat:16s} n={len(rs):3d} | "
            f"RX H1={rh1:3d}({100 * rm['hit1']:5.1f}%) H5={rh5:3d}({100 * rm['hit5']:5.1f}%) "
            f"MRR={rm['mrr']:.4f} p50={rm['p50_ms']:.1f} p90={rm['p90_ms']:.1f} | "
            f"EXA H1={eh1:3d}({100 * em['hit1']:5.1f}%) H5={eh5:3d}({100 * em['hit5']:5.1f}%) "
            f"MRR={em['mrr']:.4f} p50={em['p50_ms']:.1f} p90={em['p90_ms']:.1f}"
        )


def report_suite_bootstraps(data, base):
    print(
        "=== Secondary-suite bootstrap 95% CIs (rx minus exa_live, 5000 draws, seed 17041) ==="
    )
    for name in ("q20", "heldout60", "verify9", "ja_intent58", "q100"):
        rx_rows = data["suites"][name]["rx"]["rows"]
        ex_rows = base["suites"][name]["exa"]["rows"]
        n = len(rx_rows)
        pairs = list(zip(rx_rows, ex_rows, strict=True))
        out = {}
        for metric in ("hit1", "hit5", "mrr", "p50_ms"):
            rng = random.Random(17041)
            if metric == "p50_ms":
                point = statistics.median(r["millis"] for r in rx_rows) - (
                    statistics.median(e["millis"] for e in ex_rows)
                )
                draws = []
                for _ in range(5000):
                    sample = rng.choices(pairs, k=n)
                    draws.append(
                        statistics.median(r["millis"] for r, _ in sample)
                        - statistics.median(e["millis"] for _, e in sample)
                    )
                draws.sort()
                out[metric] = (point, draws[125], draws[4874])
            else:
                diffs = []
                for r, e in pairs:
                    if metric == "hit1":
                        diffs.append(
                            int((r["rank"] or 99) == 1) - int((e["rank"] or 99) == 1)
                        )
                    elif metric == "hit5":
                        diffs.append(
                            int((r["rank"] or 99) <= 5) - int((e["rank"] or 99) <= 5)
                        )
                    else:
                        rv = 1 / r["rank"] if r["rank"] and r["rank"] <= 10 else 0.0
                        ev = 1 / e["rank"] if e["rank"] and e["rank"] <= 10 else 0.0
                        diffs.append(rv - ev)
                point = statistics.fmean(diffs)
                draws = sorted(
                    statistics.fmean(rng.choices(diffs, k=n)) for _ in range(5000)
                )
                out[metric] = (point, draws[125], draws[4874])
        print(
            f"{name:11s}: "
            f"hit1={out['hit1'][0]:+.4f}[{out['hit1'][1]:+.4f},{out['hit1'][2]:+.4f}] "
            f"hit5={out['hit5'][0]:+.4f}[{out['hit5'][1]:+.4f},{out['hit5'][2]:+.4f}] "
            f"mrr={out['mrr'][0]:+.4f}[{out['mrr'][1]:+.4f},{out['mrr'][2]:+.4f}] "
            f"p50_ms={out['p50_ms'][0]:+.1f}[{out['p50_ms'][1]:+.1f},{out['p50_ms'][2]:+.1f}]"
        )


def report_forensics(data):
    gold = {q["id"]: q for q in questions()}
    rows_146 = [r for s in SEEDS for r in data["rx_runs"][str(s)]["rows"]]
    builtins = {"doc catalog", "resolver", "local_index"}
    first_local = 0
    all_local = 0
    cited_qids = set()
    keen_rep = 0
    keen_to = 0
    wiki_counts = Counter()
    for r in rows_146:
        for eng, reason in r["unresponsive"]:
            if eng == "keenable":
                if reason == "Repeated titles":
                    keen_rep += 1
                elif reason == "Timeout":
                    keen_to += 1
            elif eng == "wikipedia":
                wiki_counts[reason] += 1
        if any("cited link" in g for g in r["engines"]):
            cited_qids.add(r["id"])
        if r["rank"] and r["rank"] <= 5:
            if set(r["engines"][r["rank"] - 1]) <= builtins:
                first_local += 1
            golds = gold[r["id"]]["gold"]
            top5_matches = [
                set(r["engines"][i])
                for i, u in enumerate(r["urls"][:5])
                if any(matches_reference(u, g) for g in golds)
            ]
            if top5_matches and all(engs <= builtins for engs in top5_matches):
                all_local += 1
    total_urls = sum(len(r["urls"]) for r in rows_146) + sum(
        len(r["urls"]) for s in data["suites"].values() for r in s["rx"]["rows"]
    )
    empties = []
    for s in SEEDS:
        for r in data["rx_runs"][str(s)]["rows"]:
            if not r["urls"]:
                empties.append((f"order{s}", r["id"], r["millis"], r["unresponsive"]))
    for name, s in data["suites"].items():
        for r in s["rx"]["rows"]:
            if not r["urls"]:
                empties.append((name, r["id"], r["millis"], r["unresponsive"]))
    print(
        f"FORENSICS(146x3): >490ms={sum(r['millis'] > 490 for r in rows_146)} "
        f"slowest={max(r['millis'] for r in rows_146):.2f}ms "
        f"first_hit_local={first_local} all_hits_local={all_local} "
        f"cited_qids={sorted(cited_qids)} keen_rep={keen_rep} keen_to={keen_to} "
        f"wiki_unresp={sum(wiki_counts.values())}({dict(sorted(wiki_counts.items()))}) "
        f"total_urls={total_urls}"
    )
    print(f"EMPTIES(all685): count={len(empties)} items={empties}")


def verify(data, baseline_path=BASELINE_ARCHIVE):
    if not isinstance(data, dict) or set(data) != TOP_KEYS:
        raise ValueError("unexpected archive top-level fields")
    if data["index_meta"] != INDEX_META_SHA256:
        raise ValueError("unexpected index metadata digest")
    if data["binary"] != CANDIDATE_BINARY:
        raise ValueError("unexpected candidate binary digest")
    if data["catalog"] != CATALOG_SHA256 or digest(CATALOG_PATH) != CATALOG_SHA256:
        raise ValueError("unexpected doc-catalog.tsv.gz digest")
    if data["config"] != CONFIG_SHA256 or digest(CONFIG) != CONFIG_SHA256:
        raise ValueError("unexpected settings.keyless-local.toml digest")
    if data["baseline_archive_sha256"] != BASELINE_SHA256:
        raise ValueError("unexpected baseline archive digest")

    base = read_verified_json_gz(baseline_path, BASELINE_SHA256, "baseline archive")

    registry = providers(CONFIG)
    allowed = {*registry, "local_index", "official site", "cited link"}

    if set(data["rx_runs"]) != set(map(str, SEEDS)):
        raise ValueError("unexpected 146-query seed keys")
    order_times = {}
    for seed in SEEDS:
        s = str(seed)
        run = data["rx_runs"][s]
        if set(run) != RX_RUN_KEYS:
            raise ValueError(f"unexpected rx_runs[{s}] fields")
        order_times[s] = parse_timestamp(run["completed"], f"rx_runs[{s}]")
        if run["sources"] != registry:
            raise ValueError(f"unexpected provider registry in rx_runs[{s}]")
        validate_rx_rows(run["rows"], ordered_questions(seed), allowed, f"rx_runs[{s}]")

    if set(data["suites"]) != set(SUITES):
        raise ValueError("unexpected suite keys")
    suite_times = {}
    print("=== Secondary suites (RustXNG keyless vs same-day Live Exa) ===")
    for name, path in SUITES.items():
        s = data["suites"][name]
        if set(s) != SUITE_KEYS:
            raise ValueError(f"unexpected suite fields in {name}")
        if s["input_sha256"] != digest(path):
            raise ValueError(f"input digest mismatch in {name}")
        rx = s["rx"]
        if set(rx) != RX_RUN_KEYS:
            raise ValueError(f"unexpected rx fields in {name}")
        suite_times[name] = parse_timestamp(rx["completed"], f"suite {name}")
        if rx["sources"] != registry:
            raise ValueError(f"unexpected provider registry in {name}")
        q_list = json.loads(path.read_text(encoding="utf-8"))["queries"]
        validate_rx_rows(rx["rows"], q_list, allowed, f"suite {name}")

        ex_rows = base["suites"][name]["exa"]["rows"]
        if len(ex_rows) != len(q_list):
            raise ValueError(f"Exa baseline row count mismatch in {name}")
        rx_s = suite_stats(rx["rows"])
        ex_s = suite_stats(ex_rows)
        print(
            f"{name:11s} n={len(q_list):3d} | "
            f"RX H1={rx_s[0]:2d} H5={rx_s[1]:2d} MRR={rx_s[2]:.4f} p50={rx_s[3]:5.1f} p90={rx_s[4]:5.1f} emp={rx_s[5]} | "
            f"EXA H1={ex_s[0]:2d} H5={ex_s[1]:2d} MRR={ex_s[2]:.4f} p50={ex_s[3]:5.1f} p90={ex_s[4]:5.1f} emp={ex_s[5]}"
        )

    sequence = [
        suite_times["q20"],
        suite_times["heldout60"],
        suite_times["verify9"],
        suite_times["ja_intent58"],
        suite_times["q100"],
        order_times["17"],
        order_times["41"],
        order_times["89"],
    ]
    if any(a > b for a, b in itertools.pairwise(sequence)):
        raise ValueError("non-monotonic suite/order completion timestamps")

    rx_146 = report_146("rx_keyless", data["rx_runs"], True)
    ex_146 = report_146("exa_live", base["exa_runs"], False)
    report_categories(data["rx_runs"], base["exa_runs"])
    report_146_intervals(rx_146, ex_146)
    report_suite_bootstraps(data, base)
    report_forensics(data)

    print("=== Exact capture timestamps and gaps vs exa-baseline.json.gz ===")
    for seed in SEEDS:
        s = str(seed)
        tr = datetime.fromisoformat(data["rx_runs"][s]["completed"])
        te = datetime.fromisoformat(base["exa_runs"][s]["completed"])
        print(
            f"order {s}: rx={tr.isoformat()} exa={te.isoformat()} gap={format_gap(tr, te)}"
        )
    for name in ("q20", "heldout60", "verify9", "ja_intent58", "q100"):
        tr = datetime.fromisoformat(data["suites"][name]["rx"]["completed"])
        te = datetime.fromisoformat(base["suites"][name]["exa"]["completed"])
        print(
            f"{name:11s}: rx={tr.isoformat()} exa={te.isoformat()} gap={format_gap(tr, te)}"
        )


def verify_archive(path=ARCHIVE):
    data = read_verified_json_gz(path, ARCHIVE_SHA256, "archive")
    verify(data)
    return data


def _exp_rigor_compare(baseline_vals, candidate_vals, metric_name):
    with tempfile.TemporaryDirectory() as tmp:
        b = Path(tmp) / "baseline.json"
        c = Path(tmp) / "candidate.json"
        b.write_text(json.dumps(baseline_vals), encoding="utf-8")
        c.write_text(json.dumps(candidate_vals), encoding="utf-8")
        proc = subprocess.run(
            [
                "exp-rigor",
                "compare",
                "--baseline",
                str(b),
                "--candidate",
                str(c),
                "--paired",
                "--direction",
                "two-sided",
            ],
            check=True,
            capture_output=True,
            text=True,
        )
        print(f"-- {metric_name} --")
        print(proc.stdout.strip())


def run_exp_rigor(data):
    base = read_verified_json_gz(BASELINE_ARCHIVE, BASELINE_SHA256, "baseline archive")

    def compare_group(label, base_map, cand_map):
        qids = sorted(cand_map)
        print(f"=== exp-rigor two-sided paired: {label} (n={len(qids)}) ===")
        for metric, fn in (
            (
                "hit1",
                lambda rows: sum((r["rank"] or 99) == 1 for r in rows) / len(rows),
            ),
            (
                "hit5",
                lambda rows: sum((r["rank"] or 99) <= 5 for r in rows) / len(rows),
            ),
            (
                "mrr",
                lambda rows: (
                    sum(
                        1 / r["rank"] if r["rank"] and r["rank"] <= 10 else 0
                        for r in rows
                    )
                    / len(rows)
                ),
            ),
            ("p50_ms", lambda rows: statistics.median(r["millis"] for r in rows)),
        ):
            _exp_rigor_compare(
                [fn(base_map[q]) for q in qids],
                [fn(cand_map[q]) for q in qids],
                metric,
            )

    rx_146, ex_146 = {}, {}
    for seed in SEEDS:
        s = str(seed)
        for r in data["rx_runs"][s]["rows"]:
            rx_146.setdefault(r["id"], []).append(r)
        for r in base["exa_runs"][s]["rows"]:
            ex_146.setdefault(r["id"], []).append(r)
    compare_group("146q x 3 (rx_keyless vs exa_live)", ex_146, rx_146)
    for name in ("heldout60", "q100", "ja_intent58", "q20", "verify9"):
        rx_s = {r["id"]: [r] for r in data["suites"][name]["rx"]["rows"]}
        ex_s = {r["id"]: [r] for r in base["suites"][name]["exa"]["rows"]}
        compare_group(f"{name} (rx_keyless vs exa_live)", ex_s, rx_s)


def main():
    args = sys.argv[1:]
    if args == ["--exp-rigor"]:
        data = verify_archive()
        run_exp_rigor(data)
        return
    if args:
        raise SystemExit("usage: verify.py [--exp-rigor]")
    verify_archive()


if __name__ == "__main__":
    main()
