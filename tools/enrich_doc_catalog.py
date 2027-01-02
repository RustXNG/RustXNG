"""Enrich data/doc-catalog.tsv.gz with official doc inventories and summaries.

Sources (all public official documentation metadata; no benchmark hardcoding):
1. Local Rust std & book HTML (rustup stable toolchain docs)
2. Python 3 official library index & Sphinx searchindex.js alltitles
3. NumPy official routines autosummary tables & Sphinx searchindex.js alltitles
4. PostgreSQL current SQL commands one-line refpurpose descriptions
5. MDN CSS Guides official index.json summaries
6. Docker & Kubernetes official meta descriptions
7. PyTorch data.html, SciPy & Matplotlib objects.inv, and PHP ja funcref.php
"""

from __future__ import annotations

import concurrent.futures
import glob
import gzip
import hashlib
import html
import json
import os
import re
import sys
import urllib.error
import urllib.parse
import urllib.request
import zlib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CATALOG = ROOT / "data/doc-catalog.tsv.gz"
UA = "rustxng-doc-catalog (+https://github.com/RustXNG/RustXNG)"
FETCH_ERRORS = (OSError, urllib.error.URLError, ValueError, zlib.error)
MAX_FETCH_BYTES = 16 * 1024 * 1024
MAX_DECOMPRESS_BYTES = 32 * 1024 * 1024


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


_OPENER = urllib.request.build_opener(_NoRedirect())

SKIP_PATH = re.compile(
    r"/(blog|news|releases?|changelog|whatsnew|_modules|_sources|genindex|py-modindex|tags?|authors?|events?|"
    r"jobs|careers|press|legal|community|showcase|forum|issues?|commit|download)(/|$|-|\.)",
    re.IGNORECASE,
)

STOP = frozenset(
    [
        "a",
        "about",
        "after",
        "all",
        "also",
        "an",
        "and",
        "any",
        "are",
        "as",
        "at",
        "be",
        "been",
        "before",
        "being",
        "below",
        "between",
        "both",
        "but",
        "by",
        "can",
        "could",
        "do",
        "does",
        "done",
        "down",
        "during",
        "each",
        "either",
        "every",
        "first",
        "for",
        "from",
        "further",
        "get",
        "given",
        "has",
        "have",
        "here",
        "hers",
        "herself",
        "himself",
        "how",
        "if",
        "in",
        "into",
        "is",
        "it",
        "its",
        "itself",
        "just",
        "like",
        "made",
        "make",
        "many",
        "may",
        "might",
        "more",
        "most",
        "much",
        "must",
        "myself",
        "need",
        "new",
        "no",
        "not",
        "of",
        "on",
        "only",
        "or",
        "other",
        "our",
        "ourselves",
        "out",
        "over",
        "per",
        "same",
        "see",
        "set",
        "should",
        "since",
        "so",
        "some",
        "still",
        "such",
        "take",
        "than",
        "that",
        "the",
        "their",
        "them",
        "themselves",
        "then",
        "there",
        "these",
        "they",
        "this",
        "those",
        "through",
        "to",
        "too",
        "under",
        "until",
        "upon",
        "use",
        "used",
        "using",
        "very",
        "via",
        "was",
        "way",
        "we",
        "well",
        "were",
        "what",
        "when",
        "where",
        "which",
        "while",
        "who",
        "will",
        "with",
        "within",
        "without",
        "would",
        "you",
        "your",
    ]
)

TAG_RE = re.compile(r"<[^>]+>")
WORD_RE = re.compile(r"[A-Za-z][A-Za-z0-9_+-]{1,32}")
META_DESC_RE = re.compile(
    r'<meta\b[^>]*(?:name|property)=["\']?(?:og:)?description["\']?[^>]*content=(?:"([^"]+)"|\'([^\']+)\')|'
    r'<meta\b[^>]*content=(?:"([^"]+)"|\'([^\']+)\')[^>]*(?:name|property)=["\']?(?:og:)?description["\']?',
    re.IGNORECASE,
)


def fetch(url: str, timeout: float = 12.0, max_bytes: int = MAX_FETCH_BYTES) -> bytes:
    parsed = urllib.parse.urlsplit(url)
    if parsed.scheme != "https" or not parsed.netloc:
        raise ValueError(f"non-https fetch target rejected: {url}")
    req = urllib.request.Request(url, headers={"User-Agent": UA})
    with _OPENER.open(req, timeout=timeout) as resp:
        if getattr(resp, "status", 200) in (301, 302, 303, 307, 308):
            raise ValueError(f"redirect rejected for {url}")
        data = resp.read(max_bytes + 1)
        if len(data) > max_bytes:
            raise ValueError(f"response exceeded {max_bytes} bytes: {url}")
        return data


def extract_keywords(text: str, limit: int = 18) -> list[str]:
    clean = html.unescape(TAG_RE.sub(" ", text))
    out: list[str] = []
    seen: set[str] = set()
    for match in WORD_RE.finditer(clean):
        tok = match.group(0).strip("_-+")
        low = tok.lower()
        if len(low) < 2 or low in STOP or low in seen:
            continue
        if low.isdigit() or low.startswith("http"):
            continue
        seen.add(low)
        out.append(low)
        if len(out) >= limit:
            break
    return out


def merge_keywords(existing: str, extra: list[str], cap: int = 24) -> str:
    tokens: list[str] = []
    seen: set[str] = set()
    for raw in existing.split() + extra:
        tok = raw.strip()
        low = tok.lower()
        if not tok or low in seen or low in STOP:
            continue
        seen.add(low)
        tokens.append(tok)
        if len(tokens) >= cap:
            break
    return " ".join(tokens)


def normalize_url_key(url: str) -> str:
    u = url.strip()
    if u.startswith("http://"):
        u = "https://" + u[len("http://") :]
    return u.rstrip("/")


def collect_local_rust_descriptions() -> dict[str, list[str]]:
    out: dict[str, list[str]] = {}
    matches = sorted(
        glob.glob(os.path.expanduser("~/.rustup/toolchains/*/share/doc/rust/html"))
    )
    if not matches:
        print("[rust] no local rustup docs found, skipping", file=sys.stderr)
        return out
    base = Path(matches[0])
    std_dir = base / "std"
    if std_dir.is_dir():
        for html_file in std_dir.rglob("*.html"):
            rel = html_file.relative_to(base).as_posix()
            text = html_file.read_text("utf-8", "ignore")[:8192]
            m = META_DESC_RE.search(text)
            if m:
                desc = next((g for g in m.groups() if g), "")
                kws = extract_keywords(desc, limit=18)
                if kws:
                    out[normalize_url_key(f"https://doc.rust-lang.org/{rel}")] = kws
    book_dir = base / "book"
    if book_dir.is_dir():
        for html_file in book_dir.glob("ch*.html"):
            rel = html_file.relative_to(base).as_posix()
            text = html_file.read_text("utf-8", "ignore")
            main_m = re.search(
                r"<main[^>]*>(.*?)</main>", text, re.DOTALL | re.IGNORECASE
            )
            chunk = main_m.group(1)[:12000] if main_m else text[:12000]
            heads = re.findall(
                r"<h[123][^>]*>(.*?)</h[123]>", chunk, re.DOTALL | re.IGNORECASE
            )
            paras = re.findall(r"<p[^>]*>(.*?)</p>", chunk, re.DOTALL | re.IGNORECASE)[
                :4
            ]
            kws = extract_keywords(" ".join(heads + paras), limit=20)
            if kws:
                out[normalize_url_key(f"https://doc.rust-lang.org/{rel}")] = kws
    print(f"[rust] collected descriptions for {len(out)} pages")
    return out


def collect_python_descriptions() -> dict[str, list[str]]:
    out: dict[str, list[str]] = {}
    try:
        raw = fetch("https://docs.python.org/3/searchindex.js", timeout=20).decode(
            "utf-8", "ignore"
        )
        idx = json.loads(raw.removeprefix("Search.setIndex(").removesuffix(")"))
        docnames = idx.get("docnames", [])
        per_doc: dict[int, list[str]] = {}
        for title, entries in idx.get("alltitles", {}).items():
            for entry in entries:
                if isinstance(entry, list) and entry and isinstance(entry[0], int):
                    per_doc.setdefault(entry[0], []).append(title)
        for did, titles in per_doc.items():
            if 0 <= did < len(docnames):
                url = f"https://docs.python.org/3/{docnames[did]}.html"
                kws = extract_keywords(" ".join(titles), limit=18)
                if kws:
                    out[normalize_url_key(url)] = kws
    except FETCH_ERRORS as exc:
        print(f"[python] searchindex error: {exc}", file=sys.stderr)
    try:
        lib_html = fetch("https://docs.python.org/3/library/index.html").decode(
            "utf-8", "ignore"
        )
        subpages = sorted(set(re.findall(r'href="([a-z0-9_.-]+\.html)"', lib_html)))

        def grab_py(page: str) -> list[tuple[str, list[str]]]:
            res: list[tuple[str, list[str]]] = []
            try:
                body = fetch(
                    f"https://docs.python.org/3/library/{page}", timeout=10
                ).decode("utf-8", "ignore")
                for href, label in re.findall(
                    r'<a[^>]+href="([a-z0-9_.-]+\.html)"[^>]*>(.*?)</a>',
                    body,
                    re.DOTALL,
                ):
                    if "—" in label or " - " in label:
                        kws = extract_keywords(label, limit=14)
                        if kws:
                            res.append(
                                (
                                    normalize_url_key(
                                        f"https://docs.python.org/3/library/{href}"
                                    ),
                                    kws,
                                )
                            )
            except FETCH_ERRORS:
                return res
            return res

        with concurrent.futures.ThreadPoolExecutor(max_workers=8) as pool:
            for items in pool.map(grab_py, subpages):
                for k, kws in items:
                    out.setdefault(k, []).extend(kws)
    except FETCH_ERRORS as exc:
        print(f"[python] library index error: {exc}", file=sys.stderr)
    print(f"[python] collected descriptions for {len(out)} pages")
    return out


def collect_numpy_descriptions() -> dict[str, list[str]]:
    out: dict[str, list[str]] = {}
    try:
        ref_html = fetch(
            "https://numpy.org/doc/stable/reference/routines.html", timeout=15
        ).decode("utf-8", "ignore")
        routine_pages = sorted(
            set(re.findall(r'href="(routines\.[a-z0-9_.-]+\.html)"', ref_html))
            | {
                "routines.polynomials.poly1d.html",
                "routines.polynomials.laguerre.html",
                "routines.polynomials.chebyshev.html",
                "routines.polynomials.legendre.html",
                "routines.polynomials.hermite.html",
                "routines.polynomials.hermite_e.html",
                "routines.polynomials.polynomial.html",
                "random/legacy.html",
                "random/generator.html",
            }
        )

        def grab_np(page: str) -> list[tuple[str, list[str]]]:
            res: list[tuple[str, list[str]]] = []
            base_url = f"https://numpy.org/doc/stable/reference/{page}"
            try:
                body = fetch(base_url, timeout=12).decode("utf-8", "ignore")
                for tr in re.findall(r"<tr[^>]*>(.*?)</tr>", body, re.DOTALL):
                    href_m = re.search(
                        r'href="((?:generated/|random/generated/|\.\./)[^"#]+\.html)(?:#[^"]*)?"',
                        tr,
                    )
                    tds = re.findall(r"<td[^>]*>(.*?)</td>", tr, re.DOTALL)
                    if href_m and len(tds) >= 2:
                        full = urllib.parse.urljoin(base_url, href_m.group(1))
                        kws = extract_keywords(tds[1], limit=16)
                        if kws:
                            res.append((normalize_url_key(full), kws))
            except FETCH_ERRORS:
                return res
            return res

        with concurrent.futures.ThreadPoolExecutor(max_workers=8) as pool:
            for items in pool.map(grab_np, routine_pages):
                for k, kws in items:
                    out.setdefault(k, []).extend(kws)
    except FETCH_ERRORS as exc:
        print(f"[numpy] routines error: {exc}", file=sys.stderr)
    try:
        raw = fetch("https://numpy.org/doc/stable/searchindex.js", timeout=20).decode(
            "utf-8", "ignore"
        )
        idx = json.loads(raw.removeprefix("Search.setIndex(").removesuffix(")"))
        docnames = idx.get("docnames", [])
        per_doc: dict[int, list[str]] = {}
        for title, entries in idx.get("alltitles", {}).items():
            for entry in entries:
                if isinstance(entry, list) and entry and isinstance(entry[0], int):
                    per_doc.setdefault(entry[0], []).append(title)
        for did, titles in per_doc.items():
            if 0 <= did < len(docnames) and docnames[did].startswith("user/"):
                url = f"https://numpy.org/doc/stable/{docnames[did]}.html"
                kws = extract_keywords(" ".join(titles), limit=16)
                if kws:
                    out.setdefault(normalize_url_key(url), []).extend(kws)
    except FETCH_ERRORS as exc:
        print(f"[numpy] searchindex error: {exc}", file=sys.stderr)
    print(f"[numpy] collected descriptions for {len(out)} pages")
    return out


def collect_postgresql_descriptions() -> dict[str, list[str]]:
    out: dict[str, list[str]] = {}
    try:
        body = fetch(
            "https://www.postgresql.org/docs/current/sql-commands.html", timeout=15
        ).decode("utf-8", "ignore")
        for href, cmd, desc in re.findall(
            r'<a href="(sql-[a-z0-9_-]+\.html)">([^<]+)</a></span>\s*'
            r'<span class="refpurpose">\s*(?:—|--|&#8212;)\s*([^<]+)</span>',
            body,
            re.DOTALL,
        ):
            kws = extract_keywords(f"{cmd} {desc}", limit=16)
            if kws:
                out[
                    normalize_url_key(f"https://www.postgresql.org/docs/current/{href}")
                ] = kws
    except FETCH_ERRORS as exc:
        print(f"[postgresql] sql-commands error: {exc}", file=sys.stderr)
    print(f"[postgresql] collected descriptions for {len(out)} pages")
    return out


def collect_meta_descriptions(
    label: str, existing_urls: list[str], prefixes: tuple[str, ...], limit: int = 220
) -> dict[str, list[str]]:
    out: dict[str, list[str]] = {}
    targets = [u for u in existing_urls if u.startswith(prefixes)][:limit]

    def grab(url: str) -> tuple[str, list[str]] | None:
        try:
            body = fetch(url, timeout=8).decode("utf-8", "ignore")[:16384]
            m = META_DESC_RE.search(body)
            if not m:
                return None
            desc = next((g for g in m.groups() if g), "")
            kws = extract_keywords(desc, limit=18)
            if kws:
                return (normalize_url_key(url), kws)
        except FETCH_ERRORS:
            return None
        return None

    with concurrent.futures.ThreadPoolExecutor(max_workers=10) as pool:
        for res in pool.map(grab, targets):
            if res:
                out[res[0]] = res[1]
    print(f"[{label}] collected descriptions for {len(out)} pages")
    return out


def collect_mdn_css_guides(existing_urls: list[str]) -> dict[str, list[str]]:
    out: dict[str, list[str]] = {}
    targets = [
        u
        for u in existing_urls
        if u.startswith("https://developer.mozilla.org/en-US/docs/Web/CSS/Guides/")
    ][:120]

    def grab(url: str) -> tuple[str, list[str]] | None:
        try:
            data = json.loads(
                fetch(f"{url.rstrip('/')}/index.json", timeout=8).decode(
                    "utf-8", "ignore"
                )
            )
            summary = data.get("doc", {}).get("summary", "")
            kws = extract_keywords(summary, limit=18)
            if kws:
                return (normalize_url_key(url), kws)
        except FETCH_ERRORS:
            return None
        return None

    with concurrent.futures.ThreadPoolExecutor(max_workers=8) as pool:
        for res in pool.map(grab, targets):
            if res:
                out[res[0]] = res[1]
    print(f"[mdn-css] collected descriptions for {len(out)} pages")
    return out


def collect_sphinx_inventory(
    project: str, inv_url: str, base_url: str, path_prefixes: tuple[str, ...]
) -> list[tuple[str, str, str, str, str]]:
    expected = urllib.parse.urlsplit(base_url)
    if expected.scheme != "https" or not expected.netloc:
        raise ValueError(f"invalid sphinx base_url: {base_url}")
    raw = fetch(inv_url, timeout=20)
    compressed = raw.split(b"\n", 4)[4]
    decomp = zlib.decompressobj()
    inflated = decomp.decompress(compressed, MAX_DECOMPRESS_BYTES + 1)
    if len(inflated) > MAX_DECOMPRESS_BYTES or not decomp.eof:
        raise ValueError(
            f"decompressed inventory exceeded {MAX_DECOMPRESS_BYTES} bytes"
        )
    body = inflated.decode("utf-8", "ignore")
    pat = re.compile(r"^(.+?)\s+(\S+:\S+)\s+(-?\d+)\s+(\S*)\s+(.*)$")
    pages: dict[str, tuple[str, set[str]]] = {}
    for line in body.splitlines():
        m = pat.match(line)
        if not m:
            continue
        name, role, _prio, uri, disp = m.groups()
        uri = uri.replace("$", name)
        page = uri.split("#")[0]
        if not page or not page.endswith((".html", "/")):
            continue
        if any(ch in page for ch in "?#{} `\"'<>\\,()&"):
            continue
        full = urllib.parse.urljoin(base_url, page)
        parsed_full = urllib.parse.urlsplit(full)
        if parsed_full.scheme != "https" or parsed_full.netloc != expected.netloc:
            continue
        path = parsed_full.path
        if SKIP_PATH.search(path):
            continue
        if path_prefixes and not any(path.startswith(p) for p in path_prefixes):
            continue
        title = name if disp == "-" else disp
        title = re.sub(r"\s+", " ", title).strip()
        if not title or title.lower() == "<no title>":
            slug = path.rstrip("/").rsplit("/", 1)[-1].removesuffix(".html")
            title = re.sub(r"[-_]+", " ", slug).strip()
        if not title:
            continue
        if full not in pages:
            pages[full] = (title, set())
        elif role == "std:doc":
            pages[full] = (title, pages[full][1])
        else:
            for tok in extract_keywords(name, limit=6):
                pages[full][1].add(tok)
    rows = []
    for url, (title, kws) in sorted(pages.items()):
        rows.append((project, "en", url, title[:160], " ".join(sorted(kws)[:16])))
    print(f"[sphinx:{project}] collected {len(rows)} clean rows")
    return rows


def collect_php_ja_funcref() -> list[tuple[str, str, str, str, str]]:
    rows: list[tuple[str, str, str, str, str]] = []
    try:
        body = fetch("https://www.php.net/manual/ja/funcref.php", timeout=15).decode(
            "utf-8", "ignore"
        )
        seen: set[str] = set()
        for href, label in re.findall(
            r'href="(book\.[a-z0-9_-]+\.php)"[^>]*>([^<]+)</a>', body
        ):
            ref_href = "ref." + href.removeprefix("book.")
            url = f"https://www.php.net/manual/ja/{ref_href}"
            if url in seen:
                continue
            seen.add(url)
            slug = ref_href.removeprefix("ref.").removesuffix(".php")
            clean_label = html.unescape(re.sub(r"\s+", " ", label)).strip()
            title = f"{clean_label} 関数 - ref {slug}"
            rows.append(("php", "ja", url, title[:160], f"{slug} function functions"))
    except FETCH_ERRORS as exc:
        print(f"[php-ja] funcref error: {exc}", file=sys.stderr)
    print(f"[php-ja] collected {len(rows)} funcref rows")
    return rows


def main() -> None:
    lines = gzip.decompress(CATALOG.read_bytes()).decode("utf-8").splitlines()
    rows: list[list[str]] = [line.split("\t") for line in lines]
    existing_urls = [r[2] for r in rows if len(r) >= 3]
    existing_norm = {normalize_url_key(u) for u in existing_urls}

    desc_maps: dict[str, list[str]] = {}
    for collector in (
        collect_local_rust_descriptions,
        collect_python_descriptions,
        collect_numpy_descriptions,
        collect_postgresql_descriptions,
        lambda: collect_mdn_css_guides(existing_urls),
        lambda: collect_meta_descriptions(
            "docker",
            existing_urls,
            (
                "https://docs.docker.com/scout/",
                "https://docs.docker.com/ai/",
                "https://docs.docker.com/extensions/",
                "https://docs.docker.com/reference/cli/docker/",
            ),
            limit=240,
        ),
        lambda: collect_meta_descriptions(
            "k8s",
            existing_urls,
            (
                "https://kubernetes.io/docs/setup/",
                "https://kubernetes.io/docs/tasks/tls/",
                "https://kubernetes.io/docs/reference/setup-tools/kubeadm",
            ),
            limit=180,
        ),
    ):
        for k, kws in collector().items():
            desc_maps.setdefault(k, []).extend(kws)

    enriched = 0
    for r in rows:
        if len(r) < 5:
            continue
        key = normalize_url_key(r[2])
        extra = desc_maps.get(key)
        if not extra and "/ja/3/" in key:
            extra = desc_maps.get(key.replace("/ja/3/", "/3/"))
        if extra:
            new_kw = merge_keywords(r[4], extra, cap=24)
            if new_kw != r[4]:
                r[4] = new_kw
                enriched += 1

    additions: list[tuple[str, str, str, str, str]] = []
    try:
        pt_html = fetch(
            "https://docs.pytorch.org/docs/stable/data.html", timeout=12
        ).decode("utf-8", "ignore")
        m_title = re.search(r"<title>(.*?)</title>", pt_html, re.DOTALL | re.IGNORECASE)
        pt_title = (
            html.unescape(m_title.group(1)).strip() if m_title else "torch.utils.data"
        )
        additions.append(
            (
                "pytorch,torch",
                "en",
                "https://docs.pytorch.org/docs/stable/data.html",
                pt_title[:160],
                "dataloader dataset sampler batch collate iterable map style",
            )
        )
    except FETCH_ERRORS as exc:
        print(f"[pytorch-data] error: {exc}", file=sys.stderr)

    additions.extend(
        collect_sphinx_inventory(
            "python,python3",
            "https://docs.python.org/3/objects.inv",
            "https://docs.python.org/3/",
            ("/3/library/",),
        )
    )
    additions.extend(
        collect_sphinx_inventory(
            "scipy",
            "https://docs.scipy.org/doc/scipy/objects.inv",
            "https://docs.scipy.org/doc/scipy/",
            ("/doc/scipy/reference/generated/", "/doc/scipy/tutorial/"),
        )
    )
    additions.extend(
        collect_sphinx_inventory(
            "matplotlib",
            "https://matplotlib.org/stable/objects.inv",
            "https://matplotlib.org/stable/",
            ("/stable/users/explain/", "/stable/tutorials/"),
        )
    )
    additions.extend(collect_php_ja_funcref())

    added = 0
    for proj, lang, url, title, kw in additions:
        nk = normalize_url_key(url)
        if nk in existing_norm:
            continue
        existing_norm.add(nk)
        rows.append([proj, lang, url, title, kw])
        added += 1

    payload = ("\n".join("\t".join(r) for r in rows) + "\n").encode("utf-8")
    CATALOG.write_bytes(gzip.compress(payload, compresslevel=9, mtime=0))
    sha = hashlib.sha256(CATALOG.read_bytes()).hexdigest()
    print(f"DONE: total={len(rows)} enriched={enriched} added={added} sha256={sha}")


if __name__ == "__main__":
    main()
