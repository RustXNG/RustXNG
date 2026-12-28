#!/usr/bin/env python3
"""Export a gzipped documentation TSV catalog to the portable RXNGCAT1 binary format.

The binary layout is:
  header: magic "RXNGCAT1", record_count, string_blob_len, token_count, postings_len (u32 LE)
  string_blob: UTF-8 strings referenced by offsets
  records: fixed 32-byte entries (url, title, aliases, lang offsets/lengths)
  tokens: sorted fixed 20-byte entries (token offset/length, posting offset/length, df)
  postings: delta-encoded varint record ids per token

Usage:
    python3 tools/export_rxng_catalog.py --input data/doc-catalog.tsv.gz --output data/doc-catalog.rxng
"""

from __future__ import annotations

import argparse
import gzip
import os
import re
import struct
import sys
import time
from pathlib import Path

MAGIC = b"RXNGCAT1"
HEADER = struct.Struct("<8sIIII")
RECORD = struct.Struct("<8I")
TOKEN = struct.Struct("<5I")
TOKEN_RE = re.compile(r"\w+", re.UNICODE)


def check_u32(*values: int) -> None:
    if not all(0 <= value <= 0xFFFFFFFF for value in values):
        raise OverflowError("catalog field exceeds u32 range")


def tokenize(aliases: str, title: str) -> set[str]:
    found = TOKEN_RE.findall((aliases + " " + title).lower())
    return {tok for tok in found if 2 <= len(tok) <= 64}


def export(input_path: Path, output_path: Path) -> tuple[int, int, int, int]:
    started = time.monotonic()
    string_blob = bytearray()
    string_map: dict[bytes, tuple[int, int]] = {}

    def intern(raw: bytes) -> tuple[int, int]:
        cached = string_map.get(raw)
        if cached is not None:
            return cached
        check_u32(len(string_blob) + len(raw))
        value = (len(string_blob), len(raw))
        string_blob.extend(raw)
        string_map[raw] = value
        return value

    records_blob = bytearray()
    postings: dict[str, list[int]] = {}
    record_count = 0

    with gzip.open(input_path, "rb") as handle:
        for raw_line in handle:
            line = raw_line.decode("utf-8", "replace").rstrip("\r\n")
            if not line:
                continue
            parts = line.split("\t", 4)
            if len(parts) < 4:
                continue
            aliases, lang, url, title = parts[:4]
            alias_lower = aliases.lower()
            url_off, url_len = intern(url.encode("utf-8"))
            title_off, title_len = intern(title.encode("utf-8"))
            alias_off, alias_len = intern(alias_lower.encode("utf-8"))
            lang_off, lang_len = intern(lang.lower().encode("utf-8"))
            check_u32(record_count + 1)
            records_blob.extend(
                RECORD.pack(
                    url_off,
                    url_len,
                    title_off,
                    title_len,
                    alias_off,
                    alias_len,
                    lang_off,
                    lang_len,
                )
            )
            for token in tokenize(alias_lower, title):
                postings.setdefault(token, []).append(record_count)
            record_count += 1

    ordered_tokens = sorted(postings, key=lambda token: token.encode("utf-8"))
    token_table = bytearray()
    postings_blob = bytearray()
    for token in ordered_tokens:
        token_off, token_len = intern(token.encode("utf-8"))
        post_off = len(postings_blob)
        previous = 0
        for position, record_id in enumerate(postings[token]):
            delta = record_id if position == 0 else record_id - previous
            previous = record_id
            while delta >= 0x80:
                postings_blob.append((delta & 0x7F) | 0x80)
                delta >>= 7
            postings_blob.append(delta)
        post_len = len(postings_blob) - post_off
        check_u32(len(postings_blob), len(postings[token]))
        token_table.extend(
            TOKEN.pack(token_off, token_len, post_off, post_len, len(postings[token]))
        )

    counts = (record_count, len(string_blob), len(ordered_tokens), len(postings_blob))
    check_u32(*counts)
    header = HEADER.pack(MAGIC, *counts)
    output_path.parent.mkdir(parents=True, exist_ok=True)
    tmp_path = output_path.with_suffix(f".rxng.tmp.{os.getpid()}")
    tmp_file = tmp_path.open("xb")
    try:
        with tmp_file as out:
            out.write(header)
            out.write(string_blob)
            out.write(records_blob)
            out.write(token_table)
            out.write(postings_blob)
            out.flush()
            os.fsync(out.fileno())
        os.replace(tmp_path, output_path)
    except BaseException:
        tmp_path.unlink(missing_ok=True)
        raise

    elapsed = time.monotonic() - started
    total_bytes = output_path.stat().st_size
    print(
        f"wrote {output_path} records={record_count} tokens={len(ordered_tokens)} "
        f"strings={len(string_map)} bytes={total_bytes} elapsed={elapsed:.2f}s",
        file=sys.stderr,
    )
    return record_count, len(ordered_tokens), len(postings_blob), total_bytes


def main() -> int:
    root = Path(__file__).resolve().parent.parent
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--input", type=Path, default=root / "data" / "doc-catalog.tsv.gz"
    )
    parser.add_argument(
        "--output", type=Path, default=root / "data" / "doc-catalog.rxng"
    )
    args = parser.parse_args()
    export(args.input, args.output)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
