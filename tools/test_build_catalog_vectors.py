import hashlib
import math
import struct
import unittest
from pathlib import Path

import build_catalog_vectors as bcv


class BuildCatalogVectorsTest(unittest.TestCase):
    def test_readable_url_hint_extracts_semantic_segments(self):
        hint = bcv.readable_url_hint(
            "https://doc.rust-lang.org/stable/std/marker/trait.Sync.html"
        )
        self.assertIn("std", hint)
        self.assertIn("marker", hint)
        self.assertIn("trait", hint)
        self.assertIn("Sync", hint)
        self.assertNotIn("html", hint)
        self.assertNotIn("stable", hint)

    def test_quantize_and_encode_rxv1_v3_layout_and_checksum(self):
        vec_a = [3.0, 4.0, 0.0, -5.0]
        vec_b = [-1.0, 2.0, 2.0, 0.0]
        blob = bcv.encode_rxv1_v3([
            ("https://doc.rust-lang.org/std/marker/trait.Sync.html", 12345, vec_a),
            ("https://numpy.org/doc/stable/reference/generated/numpy.tan.html", 67890, vec_b),
        ])
        self.assertEqual(blob[:4], b"RXV1")
        version, dim, count = struct.unpack("<III", blob[4:16])
        self.assertEqual((version, dim, count), (3, 4, 2))
        self.assertEqual(hashlib.sha256(blob[:-32]).digest(), blob[-32:])

        # Decode first entry and verify cosine similarity parity with original unit vector.
        offset = 16
        url_len = struct.unpack("<I", blob[offset : offset + 4])[0]
        offset += 4
        url = blob[offset : offset + url_len].decode("utf-8")
        offset += url_len
        fp, scale = struct.unpack("<Qf", blob[offset : offset + 12])
        offset += 12
        q = struct.unpack("<4b", blob[offset : offset + 4])
        self.assertEqual(url, "https://doc.rust-lang.org/std/marker/trait.Sync.html")
        self.assertEqual(fp, 12345)
        self.assertGreater(scale, 0.0)
        recon = [x * scale for x in q]
        norm_a = math.sqrt(sum(x * x for x in vec_a))
        unit_a = [x / norm_a for x in vec_a]
        cos = sum(x * y for x, y in zip(recon, unit_a)) / math.sqrt(sum(x * x for x in recon))
        self.assertGreater(cos, 0.999)

    def test_duplicate_url_and_zero_vector_rejected(self):
        with self.assertRaises(ValueError):
            bcv.encode_rxv1_v3([("https://a.example", 1, [0.0, 0.0])])
        with self.assertRaises(ValueError):
            bcv.encode_rxv1_v3([
                ("https://a.example", 1, [1.0, 0.0]),
                ("https://a.example", 2, [0.0, 1.0]),
            ])
        with self.assertRaises(ValueError):
            bcv.encode_rxv1_v3([("https://a.example/" + "x" * 4100, 1, [1.0, 0.0])])

    def test_halfway_ties_round_away_from_zero_matching_rust(self):
        q, _scale = bcv.quantize_unit_f32([254.0, 1.0])
        self.assertEqual(struct.unpack("<2b", q), (127, 1))

    def test_load_catalog_entries_reads_shipped_catalog(self):
        rows = bcv.load_catalog_entries(
            Path(bcv.DEFAULT_CATALOG),
            hosts_filter={"doc.rust-lang.org"},
            limit=5,
        )
        self.assertEqual(len(rows), 5)
        for url, _title, _site in rows:
            self.assertIn("doc.rust-lang.org", url)


if __name__ == "__main__":
    unittest.main()
