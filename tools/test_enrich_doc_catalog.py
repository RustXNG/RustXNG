"""Offline unit tests for tools/enrich_doc_catalog.py."""

from __future__ import annotations

import unittest.mock
import zlib

import enrich_doc_catalog as edc


class EnrichDocCatalogTests(unittest.TestCase):
    def test_extract_keywords_strips_html_stop_words_and_duplicates(self) -> None:
        html_text = "<p>The <code>DataLoader</code> combines a dataset and a sampler, and provides an iterable over the given dataset.</p>"
        kws = edc.extract_keywords(html_text)
        self.assertEqual(
            kws,
            ["dataloader", "combines", "dataset", "sampler", "provides", "iterable"],
        )

    def test_merge_keywords_preserves_order_and_respects_cap(self) -> None:
        merged = edc.merge_keywords("alpha beta", ["beta", "gamma", "delta"], cap=3)
        self.assertEqual(merged, "alpha beta gamma")

    def test_normalize_url_key_upgrades_http_and_strips_slash(self) -> None:
        self.assertEqual(
            edc.normalize_url_key("http://docs.pytorch.org/docs/stable/data.html/"),
            "https://docs.pytorch.org/docs/stable/data.html",
        )

    def test_meta_desc_regex_matches_quoted_and_unquoted_attributes(self) -> None:
        quoted = '<meta name="description" content="Container runtime reference">'
        unquoted = '<meta name=description content="Kubernetes cluster setup">'
        reversed_attrs = '<meta content="API summary" property="og:description">'
        for sample, expected in (
            (quoted, "Container runtime reference"),
            (unquoted, "Kubernetes cluster setup"),
            (reversed_attrs, "API summary"),
        ):
            match = edc.META_DESC_RE.search(sample)
            self.assertIsNotNone(match, sample)
            assert match is not None
            desc = next((g for g in match.groups() if g), "")
            self.assertEqual(desc, expected)

    def test_collect_sphinx_inventory_filters_skip_paths_and_no_title(self) -> None:
        body = (
            b"scipy.linalg.svd py:function 1 reference/generated/scipy.linalg.svd.html -\n"
            b"genindex std:label -1 genindex.html Index\n"
            b"tutorial/index std:doc -1 tutorial/index.html <no title>\n"
            b"bad std:doc -1 tutorial/foo?x=1.html Bad"
        )
        inv = (
            b"# Sphinx inventory version 2\n# Project: SciPy\n# Version: 1.0\n# The remainder:\n"
            + zlib.compress(body)
        )
        with unittest.mock.patch.object(edc, "fetch", return_value=inv):
            rows = edc.collect_sphinx_inventory(
                "scipy",
                "https://docs.scipy.org/doc/scipy/objects.inv",
                "https://docs.scipy.org/doc/scipy/",
                ("/doc/scipy/reference/generated/", "/doc/scipy/tutorial/"),
            )
        urls = [r[2] for r in rows]
        self.assertEqual(
            urls,
            [
                "https://docs.scipy.org/doc/scipy/reference/generated/scipy.linalg.svd.html",
                "https://docs.scipy.org/doc/scipy/tutorial/index.html",
            ],
        )
        self.assertEqual(rows[1][3], "index")

    def test_collect_sphinx_inventory_rejects_foreign_origins_and_zip_bombs(
        self,
    ) -> None:
        body = (
            b"good std:doc 1 library/ok.html Ok\n"
            b"evil std:doc 1 https://example.invalid/3/library/a.html Evil\n"
            b"proto std:doc 1 //example.invalid/3/library/b.html Proto\n"
        )
        inv = (
            b"# Sphinx inventory version 2\n# Project: Python\n# Version: 3\n# The remainder:\n"
            + zlib.compress(body)
        )
        with unittest.mock.patch.object(edc, "fetch", return_value=inv):
            rows = edc.collect_sphinx_inventory(
                "python,python3",
                "https://docs.python.org/3/objects.inv",
                "https://docs.python.org/3/",
                ("/3/library/",),
            )
        self.assertEqual(
            [r[2] for r in rows], ["https://docs.python.org/3/library/ok.html"]
        )

        bomb = (
            b"# Sphinx inventory version 2\n# Project: Big\n# Version: 1\n# The remainder:\n"
            + zlib.compress(b"A" * 2048)
        )
        with (
            unittest.mock.patch.object(edc, "MAX_DECOMPRESS_BYTES", 512),
            unittest.mock.patch.object(edc, "fetch", return_value=bomb),
            self.assertRaises(ValueError),
        ):
            edc.collect_sphinx_inventory(
                "python",
                "https://docs.python.org/3/objects.inv",
                "https://docs.python.org/3/",
                ("/3/library/",),
            )

    def test_fetch_rejects_non_https_and_oversized_responses(self) -> None:
        with self.assertRaises(ValueError):
            edc.fetch("http://docs.python.org/3/objects.inv")

        class _FakeResp:
            status = 200

            def __enter__(self):
                return self

            def __exit__(self, *args):
                return False

            def read(self, n: int = -1) -> bytes:
                return b"x" * n

        with (
            unittest.mock.patch.object(edc._OPENER, "open", return_value=_FakeResp()),
            self.assertRaises(ValueError),
        ):
            edc.fetch("https://docs.python.org/3/objects.inv", max_bytes=16)


if __name__ == "__main__":
    unittest.main()
