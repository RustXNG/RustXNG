#!/usr/bin/env python3
"""Build the documentation catalog from inventories that projects publish.

Sources are Sphinx `objects.inv` files and XML sitemaps. Only page URLs and
page titles are kept; page bodies are never fetched. Seeds come from a fixed
list, so catalog coverage does not depend on any benchmark's questions.

Usage:
    python3 tools/build_doc_catalog.py --out data/doc-catalog.tsv.gz
    python3 tools/build_doc_catalog.py --audit data/doc-catalog.tsv.gz
"""

from __future__ import annotations

import argparse
import concurrent.futures
import gzip
import hashlib
import html
import ipaddress
import json
import re
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
import urllib.robotparser
import zlib
from collections import defaultdict
from pathlib import Path
from xml.etree import ElementTree

ROOT = Path(__file__).resolve().parent.parent
AGENT = "rustxng-doc-catalog (+https://github.com/RustXNG/RustXNG)"
MANIFEST = "https://devdocs.io/docs.json"
MAX_BYTES = 24 * 1024 * 1024
DOC_HOST = re.compile(r"^(docs?|developer|devdocs|manual|learn|wiki|api|guides?)\.")
DOC_PATH = re.compile(
    r"/(docs?|documentation|reference|ref|manual|guides?|tutorials?|learn|api|book|handbook|"
    r"userguide|user_guide|howto|how-to|man|std|library|stdlib|cookbook|start|getting-started)(/|$|\.)",
    re.I,
)
SKIP_PATH = re.compile(
    r"/(blog|news|releases?|changelog|whatsnew|_modules|_sources|genindex|tags?|authors?|events?|"
    r"jobs|careers|press|legal|community|showcase|forum|issues?|commit|download)(/|$|-|\.)",
    re.I,
)
VERSION = re.compile(r"^v?\d+(\.(\d+|x))*(\.x)?$|^(master|main|dev|devel|next|nightly|canary|unstable|beta)$", re.I)
CURRENT = re.compile(r"^(stable|latest|current)$", re.I)
LOCALE = re.compile(r"^([a-z]{2})([-_][a-z]{2,4})?$", re.I)
LANGUAGES = set(
    "ar az be bg bn ca cs da de el es et fa fi fr gr he hi hu id it ja ko lt lv mk ms nb nl no pl pt ro ru sk sl sr sv th tl tr uk uz vi zh".split()
)
DOC_LINK = re.compile(
    r"<a\b[^>]*?href=[\"']([^\"'#]+)[\"'][^>]*>\s*(?:<[^>]+>\s*)*"
    r"(docs?|documentation|reference|manual|guides?|learn|api(?: reference)?|user guide)\s*<",
    re.I,
)


ANCHOR = re.compile(r"<a\b[^>]*?href=[\"']([^\"'#?]+)[^\"']*[\"'][^>]*>(.*?)</a>", re.I | re.S)
# Documentation roots with fewer inventory pages also use their contents pages.
SPARSE = 30
WORD = re.compile(r"\w+")
OBJECTS = {"module", "function", "class", "method", "exception", "data", "attribute", "macro", "type", "option", "directive", "command", "envvar", "term"}
MAX_NAMES = 80
# Multi-tenant hubs whose origin sitemaps are blocked entirely.
SHARED = re.compile(r"(^|\.)(github\.com|gitlab\.com|npmjs\.com)$")
# Shared doc hosts whose sitemaps are filtered to the seed's folder prefixes.
PREFIX_SHARED = re.compile(r"(^|\.)(docs\.rs|pkg\.go\.dev|readthedocs\.(io|org)|hexdocs\.pm|github\.io|gitlab\.io)$")
# Abbreviations and product names that the project list does not carry.
ALIASES = {
    "mozilla": ["mdn"], "kubernetes": ["k8s"], "postgresql": ["postgres"], "kernel": ["linux", "linux kernel"],
    "go": ["golang"], "nodejs": ["node.js", "node"], "rust-lang": ["cargo"], "scikit-learn": ["sklearn"],
    "getbootstrap": ["bootstrap"], "vuejs": ["vue", "vue.js"], "expressjs": ["express"], "nextjs": ["next.js"],
    "typescriptlang": ["typescript"], "djangoproject": ["django"], "gnu": ["bash"], "palletsprojects": ["flask"],
    "aws": ["amazon web services"],
}


class Site:
    """Fetches from one host in sequence, honouring its robots.txt."""

    def __init__(self, delay: float, cache: Path | None = None) -> None:
        self.delay = delay
        self.cache = cache
        self.robots: dict[str, urllib.robotparser.RobotFileParser | None] = {}
        self.sitemaps: dict[str, list[str]] = {}
        self.last = 0.0

    def raw(self, url: str) -> tuple[str, bytes]:
        if self.cache is None:
            return self.fetch(url)
        entry = self.cache / hashlib.sha256(url.encode()).hexdigest()
        if entry.exists():
            status, final, body = entry.read_bytes().split(b"\n", 2)
            if status != b"200":
                raise urllib.error.HTTPError(url, int(status), "cached", None, None)
            return final.decode(), body
        try:
            final, body = self.fetch(url)
        except urllib.error.HTTPError as error:
            entry.write_bytes(f"{error.code}\n{url}\n".encode())
            raise
        entry.write_bytes(b"200\n" + final.encode() + b"\n" + body)
        return final, body

    def fetch(self, url: str) -> tuple[str, bytes]:
        time.sleep(max(0.0, self.last + self.delay - time.monotonic()))
        try:
            request = urllib.request.Request(url, headers={"User-Agent": AGENT})
            with urllib.request.urlopen(request, timeout=12) as response:
                body = response.read(MAX_BYTES + 1)
                if len(body) > MAX_BYTES:
                    raise ValueError("inventory is too large")
                return response.url, body
        finally:
            self.last = time.monotonic()

    def rules(self, origin: str) -> urllib.robotparser.RobotFileParser | None:
        if origin not in self.robots:
            parser = urllib.robotparser.RobotFileParser()
            found: list[str] = []
            try:
                text = self.raw(origin + "/robots.txt")[1].decode("utf-8", "replace")
                parser.parse(text.splitlines())
                found = re.findall(r"(?im)^\s*sitemap:\s*(\S+)", text)
            except urllib.error.HTTPError as error:
                # RFC 9309: 4xx means no rules, 5xx means do not crawl.
                if error.code >= 500 or error.code == 429:
                    parser = None
                else:
                    parser.parse([])
            except Exception:  # noqa: BLE001 - unreachable robots forbids crawling
                parser = None
            self.robots[origin] = parser
            self.sitemaps[origin] = found
        return self.robots[origin]

    def get(self, url: str) -> tuple[str, bytes] | None:
        parts = urllib.parse.urlsplit(url)
        rules = self.rules(f"{parts.scheme}://{parts.netloc}")
        if rules is None or not rules.can_fetch(AGENT, url):
            return None
        try:
            return self.raw(url)
        except Exception:  # noqa: BLE001 - a missing inventory is an ordinary outcome
            return None


def sphinx_pages(base: str, blob: bytes) -> list[tuple[str, str, str]]:
    """Returns URL, title and documented names of each page in an `objects.inv`."""
    if not blob.startswith(b"# Sphinx inventory version 2"):
        return []
    head = blob.split(b"\n", 4)
    try:
        dec = zlib.decompressobj()
        raw = dec.decompress(head[4], MAX_BYTES)
        if dec.unconsumed_tail:
            return []
        lines = raw.decode("utf-8", "replace").splitlines()
    except (zlib.error, IndexError):
        return []
    pages: dict[str, str] = {}
    names: dict[str, dict[str, None]] = defaultdict(dict)
    for line in lines:
        match = re.match(r"(.+?)\s+(\S+)\s+(-?\d+)\s+?(\S*)\s+(.*)", line)
        if not match:
            continue
        name, role, _, uri, title = match.groups()
        uri = (uri[:-1] + name) if uri.endswith("$") else uri
        page = uri.split("#", 1)[0]
        if role == "std:doc":
            pages[page] = title if title != "-" else name
        elif role == "std:label":
            if title != "-":
                names[page].update(dict.fromkeys(WORD.findall(title.lower())))
        elif role.split(":")[-1] in OBJECTS:
            names[page].update(dict.fromkeys(WORD.findall(name.lower())))
    out = []
    for page, title in pages.items():
        own = set(WORD.findall(title.lower()))
        extra = [word for word in names[page] if word not in own and len(word) > 1][:MAX_NAMES]
        out.append((urllib.parse.urljoin(base, page), title, " ".join(extra)))
    return out


MAX_SITEMAP_DEPTH = 3
MAX_SITEMAP_PAGES = 5000


def objects_inv_candidates(base: str) -> list[str]:
    """Candidate `objects.inv` URLs for a docs base, best guess first, deduped.

    Pure URL generation: callers probe the candidates through Site.get, so
    robots.txt rules and request pacing still apply to every fetch.
    """
    parts = urllib.parse.urlsplit(base)
    origin = f"{parts.scheme}://{parts.netloc}"
    folder = base if base.endswith("/") else base.rsplit("/", 1)[0] + "/"
    candidates = [urllib.parse.urljoin(folder, "objects.inv")]
    for prefix in ("en/stable", "en/latest", "stable", "latest"):
        candidates.append(f"{origin}/{prefix}/objects.inv")
    pkg = pkg_segment(parts.path)
    if pkg:
        candidates.append(f"{origin}/doc/{pkg}/reference/objects.inv")
    return list(dict.fromkeys(candidates))


def pkg_segment(path: str) -> str | None:
    """First path segment that names a package, skipping version/locale/doc words."""
    for segment in urllib.parse.unquote(path).split("/"):
        slug = re.sub(r"\.[a-z0-9]+$", "", segment, flags=re.I)
        if not slug or VERSION.match(slug) or CURRENT.match(slug) or LOCALE.match(slug):
            continue
        if slug.lower() in ("docs", "doc", "documentation", "index"):
            continue
        if re.match(r"^[a-z0-9][a-z0-9_.-]*$", slug, re.I):
            return slug
    return None


def _allowed_sitemap_loc(loc: str, origin_host: str) -> bool:
    parts = urllib.parse.urlsplit(loc)
    if parts.scheme not in ("http", "https") or not parts.hostname:
        return False
    host = parts.hostname.lower().rstrip(".")
    if host != origin_host:
        return False
    try:
        ip = ipaddress.ip_address(host)
        if not ip.is_global:
            return False
    except ValueError:
        # The host is a DNS name; the same-origin check above has already constrained it.
        pass
    return True


def sitemap_pages(
    site: Site,
    url: str,
    budget: int = 12,
    max_depth: int = MAX_SITEMAP_DEPTH,
    max_pages: int = MAX_SITEMAP_PAGES,
) -> list[str]:
    # `budget` bounds fetched sitemaps, `max_depth` bounds nested sitemapindex
    # recursion, and `max_pages` caps collected URLs against sitemap bombs.
    origin_host = (urllib.parse.urlsplit(url).hostname or "").lower().rstrip(".")
    if not origin_host:
        return []
    queue, seen, pages = [(url, 0)], set(), []
    while queue and budget > 0 and len(pages) < max_pages:
        current, depth = queue.pop(0)
        if current in seen or not _allowed_sitemap_loc(current, origin_host):
            continue
        seen.add(current)
        budget -= 1
        answer = site.get(current)
        if answer is None:
            continue
        body = answer[1]
        if body[:2] == b"\x1f\x8b":
            body = zlib.decompressobj(31).decompress(body, MAX_BYTES)
        if b"<!DOCTYPE" in body[:2000] or b"<!ENTITY" in body[:2000]:
            continue
        try:
            tree = ElementTree.fromstring(body)
        except ElementTree.ParseError:
            continue
        locations = [
            (node.text or "").strip()
            for node in tree.iterfind("./{*}*/{*}loc")
        ]
        if tree.tag.endswith("sitemapindex"):
            if depth < max_depth:
                # Prefer documentation parts of a large index.
                queue += [
                    (item, depth + 1)
                    for item in sorted(locations, key=lambda item: 0 if re.search(r"doc|en|ja|guide|manual", item) else 1)
                ]
        else:
            pages += locations[: max_pages - len(pages)]
    return pages


def is_documentation(url: str) -> bool:
    parts = urllib.parse.urlsplit(url)
    return bool(DOC_HOST.match(parts.netloc) or DOC_PATH.search(parts.path))


def linked_pages(site: Site, base: str, limit: int = 4) -> dict[str, str]:
    """Reads tables of contents: links under the documentation root."""
    folder = ""
    pages: dict[str, str] = {}
    # mdBook keeps its contents in toc.html, not in the pages.
    queue, seen = [base, urllib.parse.urljoin(base, "toc.html")], set()
    while queue and len(seen) < limit:
        current = queue.pop(0)
        if current in seen:
            continue
        seen.add(current)
        answer = site.get(current)
        if answer is None:
            continue
        if current == base:
            folder = answer[0].rsplit("/", 1)[0] + "/"
        for href, inner in ANCHOR.findall(answer[1].decode("utf-8", "replace")):
            url = urllib.parse.urljoin(answer[0], html.unescape(href.strip()))
            title = re.sub(r"\s+", " ", html.unescape(re.sub(r"<[^>]+>", " ", inner))).strip()
            if not url.startswith(folder) or url == folder or not 2 <= len(title) <= 120:
                continue
            if re.search(r"\.(zip|gz|bz2|xz|pdf|epub|png|svg|css|js|xml|txt)$", url):
                continue
            slug = slug_title(url).split(" - ")[0]
            if url not in pages:
                pages[url] = title if slug.lower() in title.lower() else f"{title} - {slug}"
                queue.append(url)
    return pages


def locale_of(url: str) -> str:
    parts = urllib.parse.urlsplit(url)
    label = parts.netloc.split(".")[0].lower()
    if label in LANGUAGES:
        return label
    for segment in parts.path.split("/")[1:5]:
        match = LOCALE.match(segment)
        if match and match[1].lower() in LANGUAGES:
            return match[1].lower()
    return "en"


def slug_title(url: str) -> str:
    parts = urllib.parse.urlsplit(url)
    segments = [urllib.parse.unquote(item) for item in parts.path.split("/") if item]
    segments = [
        item for item in segments
        if not VERSION.match(item) and not CURRENT.match(item)
        and not LOCALE.match(item) and item not in ("docs", "doc", "documentation")
    ]
    if segments:
        segments[-1] = re.sub(r"\.(html?|php|md)$", "", segments[-1])
        if segments[-1] in ("index", "overview") and len(segments) > 1:
            segments.pop()
    words = [re.sub(r"[-_+.]+", " ", item).strip() for item in reversed(segments[-3:])]
    return " - ".join(word for word in words if word)


def family(url: str) -> tuple[str, int]:
    """Returns the URL without its version, and how preferable the version is."""
    parts = urllib.parse.urlsplit(url)
    rank, kept = 1, []
    for segment in re.sub(r"\.html?$", "", parts.path).split("/"):
        if CURRENT.match(segment):
            rank = 0
            kept.append("*")
        elif VERSION.match(segment):
            rank = 2
            kept.append("*")
        else:
            kept.append(segment)
    return parts.netloc + "/".join(item for item in kept if item != "*"), rank


def owner(url: str) -> str:
    return ".".join(urllib.parse.urlsplit(url).netloc.lower().split(":")[0].split(".")[-2:])


def name_of(seed: str) -> str:
    host = urllib.parse.urlsplit(seed).netloc.lower().split(":")[0]
    labels = [label for label in host.split(".") if label not in ("www", "docs", "doc", "ja", "developer")]
    return labels[0] if labels else host


def collect(seeds: list[str], cap: int, delay: float, cache: Path | None) -> list[tuple[str, str, str, str]]:
    site = Site(delay, cache)
    bases = list(dict.fromkeys(seeds))
    owners = {owner(seed) for seed in seeds}
    for seed in seeds[:2]:
        home = site.get(seed)
        if home is None:
            continue
        owners.add(owner(home[0]))
        for href, _ in DOC_LINK.findall(home[1].decode("utf-8", "replace"))[:4]:
            link = urllib.parse.urljoin(home[0], href)
            if urllib.parse.urlsplit(link).scheme in ("http", "https") and "github.com" not in link:
                bases.append(link)
    pages: dict[str, str] = {}
    keywords: dict[str, str] = {}
    seed_prefixes: dict[str, list[str]] = defaultdict(list)
    for seed in dict.fromkeys(seeds):
        seed_parts = urllib.parse.urlsplit(seed)
        seed_origin = f"{seed_parts.scheme}://{seed_parts.netloc}"
        seed_folder = seed if seed.endswith("/") else seed.rsplit("/", 1)[0] + "/"
        if seed_folder not in seed_prefixes[seed_origin]:
            seed_prefixes[seed_origin].append(seed_folder)
    origins = []
    origin_prefixes: dict[str, list[str]] = defaultdict(list)
    for base in dict.fromkeys(bases):
        folder = base if base.endswith("/") else base.rsplit("/", 1)[0] + "/"
        if folder.count("/") >= 3:
            for candidate in objects_inv_candidates(base):
                answer = site.get(candidate)
                if answer is None:
                    continue
                found = sphinx_pages(answer[0].rsplit("/", 1)[0] + "/", answer[1])
                if not found:
                    continue
                for url, title, names in found:
                    pages[url] = title
                    keywords[url] = names
                break
        parts = urllib.parse.urlsplit(base)
        origin = f"{parts.scheme}://{parts.netloc}"
        origins.append(origin)
        if folder not in origin_prefixes[origin]:
            origin_prefixes[origin].append(folder)
    for origin in dict.fromkeys(origins):
        if any(url.startswith(origin) for url in pages):
            continue
        origin_host = urllib.parse.urlsplit(origin).netloc
        if SHARED.search(origin_host) or owner(origin) not in owners:
            continue
        scoped = bool(PREFIX_SHARED.search(origin_host))
        prefixes = seed_prefixes.get(origin) or origin_prefixes[origin]
        site.rules(origin)
        for sitemap in (site.sitemaps.get(origin) or [origin + "/sitemap.xml"])[:3]:
            for url in sitemap_pages(site, urllib.parse.urljoin(origin, sitemap)):
                parts = urllib.parse.urlsplit(url)
                if parts.scheme not in ("http", "https") or parts.query:
                    continue
                if scoped:
                    if not any(url.startswith(prefix) for prefix in prefixes):
                        continue
                elif not is_documentation(url):
                    continue
                pages.setdefault(url, "")
    for base in sorted(dict.fromkeys(bases), key=lambda url: not is_documentation(url))[:6]:
        folder = base.rsplit("/", 1)[0].split("://")[-1] + "/"
        known = sum(1 for url in pages if url.split("://")[-1].startswith(folder))
        if known >= SPARSE or (pages and not is_documentation(base)):
            continue
        for url, title in linked_pages(site, base).items():
            pages.setdefault(url, title)
    best: dict[str, tuple[tuple, str]] = {}
    for url in pages:
        key, rank = family(url)
        if SKIP_PATH.search(urllib.parse.urlsplit(url).path) or locale_of(url) not in ("en", "ja", "ko"):
            continue
        # Among numbered versions the highest number is the newest.
        order = (rank, [-int(n) for n in re.findall(r"\d+", url)[:3]] if rank == 2 else [])
        if key not in best or order < best[key][0]:
            best[key] = (order, url)
    hosts: dict[str, list[str]] = defaultdict(list)
    for url in sorted((url for _, url in best.values()), key=lambda u: (u.count("/"), len(u), u)):
        hosts[urllib.parse.urlsplit(url).netloc].append(url)
    chosen = [url for found in hosts.values() for url in found[: cap // len(hosts)]]
    rows = []
    for url in chosen:
        title = pages[url] or slug_title(url)
        title = re.sub(r"\s+", " ", title).strip()
        if title:
            rows.append((locale_of(url), url, title[:160], keywords.get(url, "")))
    return rows


SEED_LISTINGS = ("seeds.txt", "seeds-devdocs.txt", "seeds-ja.txt")


def seed_projects() -> dict[str, set[str]]:
    """Project key -> matching row labels, from the local seed lists only."""
    projects: dict[str, set[str]] = {}
    for listing in SEED_LISTINGS:
        for line in (ROOT / "bench/clean-profile" / listing).read_text(encoding="utf-8").splitlines():
            if line.startswith("http"):
                key = name_of(line.strip())
                projects.setdefault(key, {key}).update(ALIASES.get(key, []))
    return projects


def read_catalog(path: Path) -> list[list[str]]:
    """Reads a catalog TSV (optionally gzipped) into rows of columns."""
    opener = gzip.open if path.name.endswith(".gz") else open
    with opener(path, "rt", encoding="utf-8") as handle:
        return [line.rstrip("\n").split("\t") for line in handle if line.strip()]


def audit_catalog(catalog: Path, projects: dict[str, set[str]]) -> dict:
    """Pure local inspection of an existing catalog; makes no network requests."""
    labels: dict[str, set[str]] = defaultdict(set)
    for project, names in projects.items():
        for name in names:
            labels[name].add(project)
    rows = read_catalog(catalog)
    by_language: dict[str, int] = defaultdict(int)
    by_project: dict[str, int] = defaultdict(int)
    unmatched = 0
    for row in rows:
        if len(row) < 3:
            continue
        by_language[row[1]] += 1
        hits: set[str] = set()
        for label in row[0].split(","):
            hits.update(labels.get(label, ()))
        if hits:
            for project in hits:
                by_project[project] += 1
        else:
            unmatched += 1
    counts = sorted(
        ((by_project.get(project, 0), project) for project in projects),
        key=lambda item: (item[0], item[1]),
    )
    return {
        "projects": len(projects),
        "rows": len(rows),
        "languages": dict(sorted(by_language.items(), key=lambda item: (-item[1], item[0]))),
        "unmatched": unmatched,
        "zero": [project for count, project in counts if count == 0],
        "top": [(project, count) for count, project in reversed(counts[-10:])],
        "bottom": [(project, count) for count, project in counts[:10]],
    }


def format_audit(stats: dict) -> str:
    lines = [
        f"projects={stats['projects']} rows={stats['rows']} unmatched_rows={stats['unmatched']}",
        "rows per language: " + ", ".join(f"{lang}={count}" for lang, count in stats["languages"].items()),
        f"projects with 0 rows: {len(stats['zero'])}",
    ]
    lines += [f"  gap: {project}" for project in stats["zero"]]
    lines.append("top 10 projects by rows:")
    lines += [f"  {count:>7} {project}" for project, count in stats["top"]]
    lines.append("bottom 10 projects by rows:")
    lines += [f"  {count:>7} {project}" for project, count in stats["bottom"]]
    return "\n".join(lines)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", help="write the catalog here (required unless --audit is given)")
    parser.add_argument("--audit", type=Path, metavar="catalog.tsv[.gz]",
                        help="inspect an existing catalog and exit; local files only, no network")
    parser.add_argument("--cap", type=int, default=6000, help="pages kept per project")
    parser.add_argument("--delay", type=float, default=0.5, help="seconds between requests to one project")
    parser.add_argument("--workers", type=int, default=64)
    parser.add_argument("--report")
    parser.add_argument("--cache", type=Path, help="keep responses here and reuse them")
    args = parser.parse_args()

    if args.audit:
        print(format_audit(audit_catalog(args.audit, seed_projects())))
        return 0
    if not args.out:
        parser.error("--out is required unless --audit is given")

    if args.cache:
        args.cache.mkdir(parents=True, exist_ok=True)
    manifest = json.loads(Site(0).raw(MANIFEST)[1])
    projects: dict[str, tuple[set[str], list[str]]] = {}
    for entry in manifest:
        home = (entry.get("links") or {}).get("home")
        if home:
            names, seeds = projects.setdefault(name_of(home), (set(), []))
            names.add(entry["name"].lower())
            seeds.append(home)
    for listing in SEED_LISTINGS:
        for line in (ROOT / "bench/clean-profile" / listing).read_text(encoding="utf-8").splitlines():
            if line.startswith("http"):
                projects.setdefault(name_of(line), (set(), []))[1].append(line.strip())

    found_by: dict[str, set[str]] = defaultdict(set)
    rows: dict[str, tuple[str, str, str, str]] = {}
    counts: dict[str, int] = {}
    with concurrent.futures.ThreadPoolExecutor(args.workers) as pool:
        jobs = {
            pool.submit(collect, seeds, args.cap, args.delay, args.cache): key
            for key, (_, seeds) in projects.items()
        }
        for job in concurrent.futures.as_completed(jobs):
            try:
                found = job.result()
            except Exception as error:  # noqa: BLE001 - one site must not stop the build
                print(f"{jobs[job]}: {error}", file=sys.stderr)
                found = []
            counts[jobs[job]] = len(found)
            for row in found:
                found_by[row[1]].add(jobs[job])
                rows[row[1]] = max(row, rows.get(row[1], row))
    labels: dict[frozenset[str], str] = {}
    lines = []
    for url, owners in found_by.items():
        key = frozenset(owners)
        if key not in labels:
            labels[key] = ",".join(sorted({n for o in key for n in [o, *projects[o][0], *ALIASES.get(o, [])]}))
        lines.append("\t".join((labels[key], *rows[url])) + "\n")
    body = "".join(sorted(lines))
    out = Path(args.out)
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_bytes(gzip.compress(body.encode(), 9, mtime=0))
    if args.report:
        Path(args.report).write_text(json.dumps(dict(sorted(counts.items())), indent=1) + "\n")
    empty = sum(1 for value in counts.values() if value == 0)
    print(f"projects={len(counts)} empty={empty} pages={len(lines)} bytes={out.stat().st_size}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
