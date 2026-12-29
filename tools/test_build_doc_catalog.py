"""Offline unit tests for tools/build_doc_catalog.py; no network access."""
from __future__ import annotations

import gzip
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

TOOLS = Path(__file__).resolve().parent
ROOT = TOOLS.parent
sys.path.insert(0, str(TOOLS))

import build_doc_catalog as bdc  # noqa: E402


def sitemap_index(*locs: str) -> bytes:
    body = '<?xml version="1.0"?><sitemapindex xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">'
    body += "".join(f"<sitemap><loc>{loc}</loc></sitemap>" for loc in locs)
    return (body + "</sitemapindex>").encode()


def url_set(*locs: str) -> bytes:
    body = '<?xml version="1.0"?><urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">'
    body += "".join(f"<url><loc>{loc}</loc></url>" for loc in locs)
    return (body + "</urlset>").encode()


class FakeSite:
    """Stand-in for Site: serves canned bodies and records every request."""

    def __init__(self, responses: dict[str, bytes], sitemaps: dict[str, list[str]] | None = None) -> None:
        self.responses = responses
        self.sitemaps = dict(sitemaps or {})
        self.requests: list[str] = []

    def rules(self, origin: str):
        return None

    def get(self, url: str):
        self.requests.append(url)
        body = self.responses.get(url)
        return None if body is None else (url, body)


class ObjectsInvCandidatesTest(unittest.TestCase):
    def test_versioned_candidates_in_order(self):
        got = bdc.objects_inv_candidates("https://docs.djangoproject.com/en/stable/")
        self.assertEqual(got[0], "https://docs.djangoproject.com/en/stable/objects.inv")
        self.assertIn("https://docs.djangoproject.com/en/latest/objects.inv", got)
        self.assertIn("https://docs.djangoproject.com/stable/objects.inv", got)
        self.assertIn("https://docs.djangoproject.com/latest/objects.inv", got)

    def test_dedup_preserves_order(self):
        got = bdc.objects_inv_candidates("https://docs.example.com/en/stable/")
        self.assertEqual(len(got), len(set(got)))
        # The base folder already is /en/stable/, so it must appear only once.
        self.assertEqual(got.count("https://docs.example.com/en/stable/objects.inv"), 1)
        self.assertEqual(len(got), 4)

    def test_pkg_reference_candidate_when_applicable(self):
        got = bdc.objects_inv_candidates("https://example.com/mypkg/guide/")
        self.assertIn("https://example.com/doc/mypkg/reference/objects.inv", got)
        self.assertEqual(got[0], "https://example.com/mypkg/guide/objects.inv")

    def test_no_pkg_candidate_for_version_only_paths(self):
        got = bdc.objects_inv_candidates("https://docs.python.org/3/")
        self.assertEqual(got[0], "https://docs.python.org/3/objects.inv")
        self.assertFalse(any("/doc/" in url for url in got))

    def test_base_without_trailing_slash_uses_parent_folder(self):
        got = bdc.objects_inv_candidates("https://go.dev/doc")
        self.assertEqual(got[0], "https://go.dev/objects.inv")

    def test_doc_word_segment_is_not_a_pkg(self):
        self.assertIsNone(bdc.pkg_segment("/docs.html"))
        self.assertEqual(bdc.pkg_segment("/en/stable/"), None)
        self.assertEqual(bdc.pkg_segment("/widgets/guide/"), "widgets")


class SitemapPagesTest(unittest.TestCase):
    def test_flat_urlset(self):
        site = FakeSite({"https://ex.com/sitemap.xml": url_set("https://ex.com/a", "https://ex.com/b")})
        pages = bdc.sitemap_pages(site, "https://ex.com/sitemap.xml")
        self.assertEqual(pages, ["https://ex.com/a", "https://ex.com/b"])
        self.assertEqual(site.requests, ["https://ex.com/sitemap.xml"])

    def test_sitemapindex_expands_children_doc_first(self):
        site = FakeSite({
            "https://ex.com/sitemap.xml": sitemap_index("https://ex.com/sitemap_blog.xml", "https://ex.com/sitemap_docs.xml"),
            "https://ex.com/sitemap_docs.xml": url_set("https://ex.com/d1"),
            "https://ex.com/sitemap_blog.xml": url_set("https://ex.com/b1"),
        })
        pages = bdc.sitemap_pages(site, "https://ex.com/sitemap.xml")
        self.assertEqual(pages, ["https://ex.com/d1", "https://ex.com/b1"])
        # The doc-flavoured child is fetched before the blog one.
        self.assertLess(site.requests.index("https://ex.com/sitemap_docs.xml"),
                        site.requests.index("https://ex.com/sitemap_blog.xml"))

    def test_nested_sitemapindex_respects_max_depth(self):
        site = FakeSite({
            "https://ex.com/sitemap.xml": sitemap_index("https://ex.com/s1.xml", "https://ex.com/s2.xml"),
            "https://ex.com/s1.xml": sitemap_index("https://ex.com/s11.xml"),
            "https://ex.com/s2.xml": url_set("https://ex.com/a", "https://ex.com/b"),
            "https://ex.com/s11.xml": url_set("https://ex.com/deep"),
        })
        pages = bdc.sitemap_pages(site, "https://ex.com/sitemap.xml", budget=12, max_depth=1)
        self.assertEqual(pages, ["https://ex.com/a", "https://ex.com/b"])
        self.assertNotIn("https://ex.com/s11.xml", site.requests)

    def test_budget_bounds_number_of_fetches(self):
        site = FakeSite({
            "https://ex.com/sitemap.xml": sitemap_index("https://ex.com/s1.xml", "https://ex.com/s2.xml", "https://ex.com/s3.xml"),
            "https://ex.com/s1.xml": url_set("https://ex.com/a"),
            "https://ex.com/s2.xml": url_set("https://ex.com/b"),
            "https://ex.com/s3.xml": url_set("https://ex.com/c"),
        })
        pages = bdc.sitemap_pages(site, "https://ex.com/sitemap.xml", budget=2)
        self.assertEqual(len(site.requests), 2)
        self.assertEqual(len(pages), 1)

    def test_max_pages_caps_sitemap_bomb(self):
        locs = [f"https://ex.com/p{i}" for i in range(50)]
        site = FakeSite({"https://ex.com/sitemap.xml": url_set(*locs)})
        pages = bdc.sitemap_pages(site, "https://ex.com/sitemap.xml", max_pages=5)
        self.assertEqual(len(pages), 5)

    def test_missing_and_broken_sitemaps_are_skipped(self):
        site = FakeSite({"https://ex.com/sitemap.xml": b"not xml at all"})
        self.assertEqual(bdc.sitemap_pages(site, "https://ex.com/sitemap.xml"), [])
        self.assertEqual(bdc.sitemap_pages(site, "https://ex.com/gone.xml"), [])


class AuditTest(unittest.TestCase):
    @staticmethod
    def write_catalog(directory: str, rows: list[tuple[str, ...]]) -> Path:
        path = Path(directory) / "catalog.tsv.gz"
        body = "".join("\t".join(row) + "\n" for row in rows)
        path.write_bytes(gzip.compress(body.encode(), mtime=0))
        return path

    def test_audit_stats_on_synthetic_catalog(self):
        rows = [
            ("cpython,python", "en", "https://docs.python.org/3/", "Python", ""),
            ("python", "ja", "https://docs.python.org/ja/3/", "Python ja", ""),
            ("rust", "en", "https://doc.rust-lang.org/book/", "The Book", ""),
            ("mystery", "en", "https://x.example/", "x", ""),
        ]
        projects = {"python": {"python", "cpython"}, "rust": {"rust"}, "golang": {"golang", "go"}}
        with tempfile.TemporaryDirectory() as tmp:
            stats = bdc.audit_catalog(self.write_catalog(tmp, rows), projects)
        self.assertEqual(stats["projects"], 3)
        self.assertEqual(stats["rows"], 4)
        self.assertEqual(stats["languages"], {"en": 3, "ja": 1})
        self.assertEqual(stats["unmatched"], 1)
        self.assertEqual(stats["zero"], ["golang"])
        self.assertEqual(stats["top"][0], ("python", 2))
        self.assertEqual(stats["bottom"][0], ("golang", 0))
        text = bdc.format_audit(stats)
        self.assertIn("projects=3 rows=4", text)
        self.assertIn("en=3", text)
        self.assertIn("gap: golang", text)
        self.assertIn("top 10 projects by rows:", text)
        self.assertIn("bottom 10 projects by rows:", text)

    def test_read_catalog_plain_tsv(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "catalog.tsv"
            path.write_text("rust\ten\thttps://doc.rust-lang.org/\tRust\t\n", encoding="utf-8")
            self.assertEqual(bdc.read_catalog(path), [["rust", "en", "https://doc.rust-lang.org/", "Rust", ""]])

    def test_audit_cli_on_shipped_catalog_is_offline_and_clean(self):
        result = subprocess.run(
            [sys.executable, str(TOOLS / "build_doc_catalog.py"), "--audit", "data/doc-catalog.tsv.gz"],
            cwd=ROOT, capture_output=True, text=True, timeout=120,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("projects=", result.stdout)
        self.assertIn("rows=", result.stdout)
        self.assertIn("rows per language:", result.stdout)
        self.assertIn("en=", result.stdout)
        self.assertIn("projects with 0 rows:", result.stdout)
        self.assertIn("top 10 projects by rows:", result.stdout)
        self.assertIn("bottom 10 projects by rows:", result.stdout)


class CollectTest(unittest.TestCase):
    def test_collect_retains_ko_alongside_en_and_ja(self):
        responses = {
            "https://docs.example.com/sitemap.xml": url_set(
                "https://docs.example.com/en/guide.html",
                "https://docs.example.com/ja/guide.html",
                "https://docs.example.com/ko/guide.html",
                "https://docs.example.com/fr/guide.html",
            ),
        }
        with mock.patch.object(bdc, "Site", side_effect=lambda delay, cache: FakeSite(responses)):
            rows = bdc.collect(["https://docs.example.com/"], cap=50, delay=0.0, cache=None)
        by_url = {url: locale for locale, url, _, _ in rows}
        self.assertEqual(by_url.get("https://docs.example.com/en/guide.html"), "en")
        self.assertEqual(by_url.get("https://docs.example.com/ja/guide.html"), "ja")
        self.assertEqual(by_url.get("https://docs.example.com/ko/guide.html"), "ko")
        self.assertNotIn("https://docs.example.com/fr/guide.html", by_url)

    def test_collect_prefix_scoped_shared_doc_host(self):
        responses = {
            "https://example.github.io/sitemap.xml": url_set(
                "https://example.github.io/myproj/intro.html",
                "https://example.github.io/myproj/docs/api.html",
                "https://example.github.io/otherproj/docs/api.html",
                "https://example.github.io/myproj-extra/docs/api.html",
            ),
        }
        with mock.patch.object(bdc, "Site", side_effect=lambda delay, cache: FakeSite(responses)):
            rows = bdc.collect(["https://example.github.io/myproj/"], cap=50, delay=0.0, cache=None)
        urls = {url for _, url, _, _ in rows}
        self.assertIn("https://example.github.io/myproj/intro.html", urls)
        self.assertIn("https://example.github.io/myproj/docs/api.html", urls)
        self.assertNotIn("https://example.github.io/otherproj/docs/api.html", urls)
        self.assertNotIn("https://example.github.io/myproj-extra/docs/api.html", urls)

    def test_collect_still_blocks_whole_host_multi_tenant_hubs(self):
        responses = {
            "https://github.com/sitemap.xml": url_set("https://github.com/org/repo/docs/guide.html"),
        }
        with mock.patch.object(bdc, "Site", side_effect=lambda delay, cache: FakeSite(responses)):
            rows = bdc.collect(["https://github.com/org/repo/"], cap=50, delay=0.0, cache=None)
        self.assertEqual(rows, [])


if __name__ == "__main__":
    unittest.main()
