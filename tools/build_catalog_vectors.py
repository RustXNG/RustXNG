#!/usr/bin/env python3
"""Build an RXV1 Version 3 (symmetric INT8 quantized) vector store for doc-catalog.tsv.gz.

The output binary matches `src/localindex/vector.rs` (`RXV1` v3) bit-for-bit:
  - Header (16 B): b"RXV1", u32 version=3, u32 dimension, u32 count (LE)
  - Per entry: u32 url_len, url UTF-8, u64 fingerprint (LE), f32 scale (LE), i8[dim]
  - Trailer (32 B): SHA-256 of all preceding bytes

Usage:
    python3 tools/build_catalog_vectors.py --out /tmp/doc-catalog-vectors.bin \
        --hosts doc.rust-lang.org,developer.mozilla.org,docs.docker.com,numpy.org,docs.python.org,kubernetes.io,www.postgresql.org,git-scm.com
"""

from __future__ import annotations

import argparse
import gzip
import hashlib
import math
import os
import re
import struct
import sys
import time
import urllib.parse
from pathlib import Path
from typing import Iterable, Sequence

ROOT = Path(__file__).resolve().parent.parent
DEFAULT_CATALOG = ROOT / "data" / "doc-catalog.tsv.gz"
MAGIC = b"RXV1"
VERSION_V3 = 3
MAX_VECTOR_BYTES = 256 * 1024 * 1024
MAX_VECTORS = 1_000_000
MAX_INDEX_URL_BYTES = 4096

_PATH_SPLIT = re.compile(r"[^a-zA-Z0-9]+")
_NOISE_SEGMENTS = frozenset({
    "html", "htm", "index", "en", "en-us", "ja", "ja-jp", "ko", "docs", "doc",
    "stable", "latest", "current", "reference", "www",
})


def readable_url_hint(url: str) -> str:
    """Turn a documentation URL path into readable semantic keywords."""
    parsed = urllib.parse.urlsplit(url)
    tokens: list[str] = []
    seen: set[str] = set()
    for raw in _PATH_SPLIT.split(parsed.path):
        tok = raw.strip()
        low = tok.lower()
        if len(tok) < 2 or low in _NOISE_SEGMENTS or low in seen:
            continue
        seen.add(low)
        tokens.append(tok)
        if len(tokens) >= 12:
            break
    return " ".join(tokens)


def catalog_passage_text(site: str, title: str, url: str, e5_prefix: bool = True) -> str:
    """Format one doc-catalog entry as a compact semantic passage."""
    hint = readable_url_hint(url)
    parts = [p.strip() for p in (site, title, hint) if p and p.strip()]
    body = " | ".join(parts)
    return f"passage: {body}" if e5_prefix else body


def input_fingerprint(text: str) -> int:
    digest = hashlib.sha256(text.encode("utf-8")).digest()
    return int.from_bytes(digest[:8], "little")


def quantize_unit_f32(vector: Sequence[float]) -> tuple[bytes, float]:
    """L2-normalize a float vector and encode symmetric INT8 bytes + scale."""
    norm_sq = sum(float(x) * float(x) for x in vector)
    if not math.isfinite(norm_sq) or norm_sq <= 0.0:
        raise ValueError("vector must be finite and non-zero")
    inv_norm = 1.0 / math.sqrt(norm_sq)
    unit = [float(x) * inv_norm for x in vector]
    max_abs = max(abs(x) for x in unit)
    if not math.isfinite(max_abs) or max_abs <= 0.0:
        raise ValueError("normalized vector has zero max_abs")
    scale = max_abs / 127.0
    q = bytearray(len(unit))
    for i, val in enumerate(unit):
        scaled = val / scale
        # Match Rust `f32::round` (ties away from zero) for bit-exact V3 parity.
        rounded = math.copysign(math.floor(abs(scaled) + 0.5), scaled)
        iv = max(-127, min(127, int(rounded)))
        q[i] = iv & 0xFF
    return bytes(q), scale


def encode_rxv1_v3(entries: Sequence[tuple[str, int, Sequence[float]]]) -> bytes:
    """Encode `(url, fingerprint, vector)` entries into verified RXV1 Version 3 bytes."""
    if len(entries) > MAX_VECTORS:
        raise ValueError("too many vectors")
    if not entries:
        header = MAGIC + struct.pack("<III", VERSION_V3, 0, 0)
        return header + hashlib.sha256(header).digest()

    dim = len(entries[0][2])
    if dim <= 0 or dim > 65_536:
        raise ValueError(f"unsupported dimension {dim}")

    buf = bytearray()
    buf.extend(MAGIC)
    buf.extend(struct.pack("<III", VERSION_V3, dim, len(entries)))
    seen: set[str] = set()
    for url, fp, vec in entries:
        if url in seen:
            raise ValueError(f"duplicate url: {url}")
        seen.add(url)
        if len(vec) != dim:
            raise ValueError(f"dimension mismatch for {url}: {len(vec)} != {dim}")
        url_bytes = url.encode("utf-8")
        if len(url_bytes) > MAX_INDEX_URL_BYTES:
            raise ValueError(f"vector URL exceeds {MAX_INDEX_URL_BYTES} bytes: {url[:64]}")
        q_bytes, scale = quantize_unit_f32(vec)
        buf.extend(struct.pack("<I", len(url_bytes)))
        buf.extend(url_bytes)
        buf.extend(struct.pack("<Qf", fp, scale))
        buf.extend(q_bytes)
        if len(buf) + 32 > MAX_VECTOR_BYTES:
            raise ValueError("vector file exceeds MAX_VECTOR_BYTES")

    buf.extend(hashlib.sha256(buf).digest())
    return bytes(buf)


def load_catalog_entries(
    catalog_path: Path,
    hosts_filter: set[str] | None = None,
    limit: int = 0,
) -> list[tuple[str, str, str]]:
    """Return `(url, title, site)` rows from `doc-catalog.tsv.gz`."""
    rows: list[tuple[str, str, str]] = []
    seen_urls: set[str] = set()
    with gzip.open(catalog_path, "rt", encoding="utf-8") as handle:
        for line in handle:
            line = line.rstrip("\n")
            if not line or line.startswith("#"):
                continue
            parts = line.split("\t")
            url = ""
            url_idx = -1
            for idx, col in enumerate(parts):
                if col.startswith(("http://", "https://")):
                    url = col.strip()
                    url_idx = idx
                    break
            if not url or url in seen_urls:
                continue
            host = (urllib.parse.urlsplit(url).hostname or "").lower()
            host_bare = host.removeprefix("www.")
            if hosts_filter and host not in hosts_filter and host_bare not in hosts_filter:
                continue
            # Standard TSV columns: site/project, url, title (or url, title).
            title = parts[url_idx + 1].strip() if url_idx + 1 < len(parts) else ""
            site = parts[0].strip() if url_idx > 0 else host
            seen_urls.add(url)
            rows.append((url, title, site))
            if limit > 0 and len(rows) >= limit:
                break
    return rows


def embed_texts_local(
    texts: Sequence[str],
    model_name: str,
    device: str = "cpu",
    max_length: int = 64,
    batch_size: int = 64,
    threads: int = 0,
    quantize: str = "int8",
) -> list[list[float]]:
    """Embed texts locally with `transformers` + `torch` (length-sorted micro-batches)."""
    import warnings
    import torch
    from transformers import AutoModel, AutoTokenizer

    if device == "cpu":
        torch.set_num_threads(threads if threads > 0 else min(8, os.cpu_count() or 4))
    tok = AutoTokenizer.from_pretrained(model_name)
    model = AutoModel.from_pretrained(model_name)
    model.to(device)
    model.eval()
    if quantize == "int8" and device == "cpu":
        try:
            with warnings.catch_warnings():
                warnings.simplefilter("ignore")
                model = torch.ao.quantization.quantize_dynamic(
                    model, {torch.nn.Linear}, dtype=torch.qint8
                )
        except Exception:  # noqa: BLE001
            pass

    order = sorted(range(len(texts)), key=lambda i: len(texts[i]))
    out: list[list[float] | None] = [None] * len(texts)
    started = time.perf_counter()
    for start in range(0, len(order), batch_size):
        idxs = order[start : start + batch_size]
        batch = [texts[i] for i in idxs]
        enc = tok(batch, padding=True, truncation=True, max_length=max_length, return_tensors="pt")
        enc = {k: v.to(device) for k, v in enc.items()}
        with torch.inference_mode():
            hidden = model(**enc).last_hidden_state
            mask = enc["attention_mask"].unsqueeze(-1).expand(hidden.size()).float()
            pooled = (hidden * mask).sum(dim=1) / mask.sum(dim=1).clamp(min=1e-9)
            normed = torch.nn.functional.normalize(pooled, p=2, dim=1)
        vecs = normed.cpu().tolist()
        for idx, vec in zip(idxs, vecs, strict=True):
            out[idx] = [float(x) for x in vec]
        done = min(start + batch_size, len(order))
        if done % (batch_size * 20) == 0 or done == len(order):
            elapsed = time.perf_counter() - started
            rate = done / max(elapsed, 1e-6)
            print(f"embedded {done}/{len(order)} ({rate:.0f} docs/s)", file=sys.stderr, flush=True)
    return [v for v in out if v is not None]


def main(argv: Iterable[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--catalog", default=str(DEFAULT_CATALOG))
    parser.add_argument("--out", required=True)
    parser.add_argument("--model", default="intfloat/multilingual-e5-small")
    parser.add_argument("--hosts", default="", help="Comma-separated host filter (empty = all)")
    parser.add_argument("--limit", type=int, default=0)
    parser.add_argument("--max-length", type=int, default=64)
    parser.add_argument("--batch-size", type=int, default=64)
    parser.add_argument("--threads", type=int, default=0)
    parser.add_argument("--quantize", choices=["none", "int8"], default="int8")
    parser.add_argument("--device", default="cpu")
    args = parser.parse_args(list(argv) if argv is not None else None)

    hosts = {h.strip().lower().removeprefix("www.") for h in args.hosts.split(",") if h.strip()} or None
    rows = load_catalog_entries(Path(args.catalog), hosts_filter=hosts, limit=args.limit)
    if not rows:
        print("error: no matching catalog rows", file=sys.stderr)
        return 1
    e5 = "e5" in args.model.lower()
    passages = [catalog_passage_text(site, title, url, e5_prefix=e5) for url, title, site in rows]
    print(f"embedding {len(rows)} catalog rows with {args.model} ({args.device}, {args.quantize})...", file=sys.stderr)
    vectors = embed_texts_local(
        passages,
        model_name=args.model,
        device=args.device,
        max_length=args.max_length,
        batch_size=args.batch_size,
        threads=args.threads,
        quantize=args.quantize,
    )
    entries = [
        (url, input_fingerprint(text), vec)
        for (url, _, _), text, vec in zip(rows, passages, vectors, strict=True)
    ]
    blob = encode_rxv1_v3(entries)
    out_path = Path(args.out)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    tmp_path = out_path.with_suffix(out_path.suffix + ".tmp")
    tmp_path.write_bytes(blob)
    tmp_path.replace(out_path)
    print(f"wrote {len(entries)} INT8 vectors ({len(blob):,} bytes) to {out_path}", file=sys.stderr)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
