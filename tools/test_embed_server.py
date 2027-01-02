"""Offline unit tests for tools/embed_server.py; no ML dependencies or network."""
from __future__ import annotations

import http.client
import json
import sys
import threading
import unittest
from concurrent.futures import ThreadPoolExecutor
from http.server import ThreadingHTTPServer
from pathlib import Path
from unittest.mock import Mock, patch

TOOLS = Path(__file__).resolve().parent
sys.path.insert(0, str(TOOLS))

import embed_server as es  # noqa: E402


class StubEmbedder:
    """Deterministic in-memory embedder that records seen inputs."""

    def __init__(self, mapping: dict[str, list[float]] | None = None) -> None:
        self.mapping = mapping or {}
        self.calls: list[list[str]] = []

    def embed(self, texts: list[str]) -> list[list[float]]:
        self.calls.append(list(texts))
        out: list[list[float]] = []
        for idx, text in enumerate(texts):
            if text in self.mapping:
                out.append(self.mapping[text])
            else:
                out.append([float(len(text)), float(idx + 1)])
        return out


class StubReranker:
    """Deterministic in-memory cross-encoder reranker."""

    def __init__(self, scores: list[float]) -> None:
        self.scores = scores
        self.calls: list[tuple[str, list[str]]] = []

    def rerank(self, query: str, documents: list[str]) -> list[float]:
        self.calls.append((query, list(documents)))
        return list(self.scores[: len(documents)])


class ServerHarness:
    """Context manager running an ephemeral ThreadingHTTPServer on localhost."""

    def __init__(self, service: es.EmbedService) -> None:
        self.server = ThreadingHTTPServer(("127.0.0.1", 0), es.make_handler(service))
        self.port = self.server.server_address[1]
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)

    def __enter__(self) -> ServerHarness:
        self.thread.start()
        return self

    def __exit__(self, *args) -> None:
        self.server.shutdown()
        self.server.server_close()
        self.thread.join(timeout=2)

    def request(
        self,
        method: str,
        path: str,
        body: bytes | None = None,
        headers: dict[str, str] | None = None,
    ) -> tuple[int, dict]:
        conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=5)
        try:
            req_headers = dict(headers or {})
            if body is not None and "Content-Type" not in req_headers:
                req_headers["Content-Type"] = "application/json"
            conn.request(method, path, body=body, headers=req_headers)
            resp = conn.getresponse()
            raw = resp.read()
            return resp.status, json.loads(raw.decode("utf-8"))
        finally:
            conn.close()

    def post_json(self, path: str, payload: object) -> tuple[int, dict]:
        return self.request("POST", path, json.dumps(payload).encode("utf-8"))


class EmbedCacheTest(unittest.TestCase):
    def test_mixed_hits_and_duplicates_preserve_order(self):
        embedder = StubEmbedder({"a": [1.0], "b": [2.0], "c": [3.0]})
        service = es.EmbedService(embedder, "model")
        first = service.embeddings(["a", "a"])
        first["data"][0]["embedding"][0] = -1.0
        inputs = ["c", "a", "b", "c", "a"]
        result = service.embeddings(inputs)
        self.assertEqual(
            [row["embedding"] for row in result["data"]], [[3.0], [1.0], [2.0], [3.0], [1.0]]
        )
        self.assertEqual(service.embeddings(inputs), result)
        self.assertEqual(embedder.calls, [["a"], ["c", "b"]])
        health = service.health()
        self.assertEqual(health["cache_entries"], 3)
        self.assertEqual(health["cache_hits"], 7)
        self.assertEqual(health["cache_misses"], 5)

    def test_lru_promotes_hits_and_handles_batches_larger_than_cache(self):
        embedder = StubEmbedder()
        service = es.EmbedService(embedder, "model", cache_size=2)
        service.embeddings(["a", "b"])
        service.embeddings(["a"])
        service.embeddings(["c"])
        service.embeddings(["a", "b"])
        self.assertEqual(embedder.calls, [["a", "b"], ["c"], ["b"]])
        result = service.embeddings(["d", "a", "e", "f", "d"])
        self.assertEqual(embedder.calls[-1], ["d", "e", "f"])
        self.assertEqual([row["embedding"][1] for row in result["data"]], [1, 1, 2, 3, 1])
        service.embeddings(["e", "f"])
        self.assertEqual(len(embedder.calls), 4)
        self.assertEqual(service.health()["cache_entries"], 2)

    def test_zero_size_disables_retention(self):
        embedder = StubEmbedder()
        service = es.EmbedService(embedder, "model", cache_size=0)
        for _ in range(2):
            service.embeddings(["x", "x"])
        self.assertEqual(embedder.calls, [["x"], ["x"]])
        self.assertEqual(service.health()["cache_entries"], 0)
        self.assertEqual(service.health()["cache_hits"], 0)

    def test_incomplete_batch_does_not_populate_cache(self):
        embedder = Mock()
        embedder.embed.side_effect = [[[1.0]], [[1.0], [2.0]]]
        service = es.EmbedService(embedder, "model")
        with self.assertRaises(ValueError):
            service.embeddings(["a", "b"])
        self.assertEqual(service.health()["cache_entries"], 0)
        service.embeddings(["a", "b"])
        embedder.embed.assert_called_with(["a", "b"])

    def test_e5_shares_prefixed_vectors_and_breaks_ties_by_index(self):
        embedder = StubEmbedder(
            {
                "query: rust": [1.0, 0.0],
                "passage: rust": [0.0, 1.0],
                "passage: match": [1.0, 0.0],
                "passage: opposite": [-1.0, 0.0],
            }
        )
        service = es.EmbedService(embedder, "multilingual-E5-small")
        service.embeddings(["query: rust"])
        docs = ["rust", "match", "opposite", "passage: match"]
        result = service.rerank("rust", docs)
        self.assertEqual(service.rerank("query: rust", docs), result)
        self.assertEqual(
            embedder.calls,
            [["query: rust"], ["passage: rust", "passage: match", "passage: opposite"]],
        )
        self.assertEqual(
            result["results"],
            [
                {"index": 1, "relevance_score": 1.0},
                {"index": 3, "relevance_score": 1.0},
                {"index": 0, "relevance_score": 0.0},
                {"index": 2, "relevance_score": -1.0},
            ],
        )

    def test_concurrent_eviction_does_not_lose_in_flight_hits(self):
        started = threading.Event()
        release = threading.Event()

        class BlockingEmbedder(StubEmbedder):
            def embed(self, texts):
                if "slow" in texts:
                    started.set()
                    if not release.wait(timeout=5):
                        raise TimeoutError("inference did not resume")
                return super().embed(texts)

        service = es.EmbedService(BlockingEmbedder(), "model", cache_size=1)
        service.embeddings(["a"])
        with ThreadPoolExecutor(max_workers=1) as pool:
            pending = pool.submit(service.embeddings, ["a", "slow"])
            try:
                self.assertTrue(started.wait(timeout=2))
                service.embeddings(["other"])
                self.assertEqual(service.health()["cache_entries"], 1)
            finally:
                release.set()
            rows = pending.result(timeout=2)["data"]
        self.assertEqual([row["embedding"][0] for row in rows], [1, 4])
        self.assertEqual(service.health()["cache_entries"], 1)


class TransformersTest(unittest.TestCase):
    def test_batch_limits_and_output_order(self):
        embedder = es.TransformersEmbedder.__new__(es.TransformersEmbedder)
        reranker = es.TransformersReranker.__new__(es.TransformersReranker)
        texts = [str(i) for i in range(129)]
        with patch.object(
            embedder, "_embed_batch", side_effect=lambda batch: [[float(text)] for text in batch]
        ) as embed:
            self.assertEqual(embedder.embed(texts), [[float(i)] for i in range(129)])
            self.assertEqual(
                [len(c.args[0]) for c in embed.call_args_list], [16] * 8 + [1]
            )
        with patch.object(
            reranker,
            "_rerank_batch",
            side_effect=lambda pairs: [float(doc) for query, doc in pairs if query == "q"],
        ) as rerank:
            self.assertEqual(reranker.rerank("q", texts[:128]), list(range(128)))
            self.assertEqual([len(c.args[0]) for c in rerank.call_args_list], [16] * 8)

    def test_length_sorted_batches_preserve_input_order(self):
        embedder = es.TransformersEmbedder.__new__(es.TransformersEmbedder)
        reranker = es.TransformersReranker.__new__(es.TransformersReranker)
        texts = [
            "long snippet " * 20,
            "tiny",
            "medium doc " * 8,
            "",
            "x" * 300,
            "abc",
            "de",
            "another tiny",
        ]
        with patch.object(
            embedder, "_embed_batch", side_effect=lambda batch: [[float(len(t))] for t in batch]
        ) as embed:
            self.assertEqual(embedder.embed(texts), [[float(len(t))] for t in texts])
            flat = [text for call in embed.call_args_list for text in call.args[0]]
            self.assertEqual([len(t) for t in flat], sorted(len(t) for t in texts))
        with patch.object(
            reranker,
            "_rerank_batch",
            side_effect=lambda pairs: [float(len(doc)) for _, doc in pairs],
        ) as rerank:
            self.assertEqual(reranker.rerank("q", texts), [float(len(t)) for t in texts])
            flat_docs = [doc for call in rerank.call_args_list for _, doc in call.args[0]]
            self.assertEqual([len(d) for d in flat_docs], sorted(len(t) for t in texts))

    def test_device_and_threads_cli(self):
        for device, expected in [("auto", "cpu"), ("cuda", "cuda"), ("mps", "mps")]:
            torch, transformers = Mock(), Mock()
            argv = [
                "embed_server.py",
                "--backend",
                "transformers",
                "--rerank-model",
                "rank",
                "--device",
                device,
            ]
            if device == "auto":
                argv.extend(["--threads", "3"])
            with (
                self.subTest(device=device),
                patch.dict(sys.modules, torch=torch, transformers=transformers),
                patch.object(sys, "argv", argv),
                patch.object(es, "ThreadingHTTPServer"),
                patch("builtins.print"),
            ):
                es.main()
                if device == "auto":
                    torch.set_num_threads.assert_called_once_with(3)
                else:
                    torch.set_num_threads.assert_not_called()
                for cls in (
                    transformers.AutoModel,
                    transformers.AutoModelForSequenceClassification,
                ):
                    cls.from_pretrained.return_value.to.assert_called_once_with(expected)

    def test_cpu_auto_threads_int8_quantize_and_health(self):
        torch, transformers = Mock(), Mock()
        with (
            patch.dict(sys.modules, torch=torch, transformers=transformers),
            patch("os.cpu_count", return_value=32),
        ):
            service = es.build_service(
                backend="transformers",
                embed_model="m",
                device="cpu",
                threads=0,
                max_length=96,
                quantize="int8",
            )
            torch.set_num_threads.assert_called_once_with(8)
            health = service.health()
        self.assertEqual(health["max_length"], 96)
        self.assertEqual(health["quantize"], "int8")
        torch.ao.quantization.quantize_dynamic.assert_called_once()
        # Non-CPU devices keep the full-precision model and report "none".
        torch2, transformers2 = Mock(), Mock()
        with (
            patch.dict(sys.modules, torch=torch2, transformers=transformers2),
        ):
            cuda_service = es.build_service(
                backend="transformers",
                embed_model="m",
                device="cuda",
                threads=0,
                quantize="int8",
            )
        torch2.set_num_threads.assert_not_called()
        torch2.ao.quantization.quantize_dynamic.assert_not_called()
        self.assertEqual(cuda_service.health()["quantize"], "none")

    def test_max_length_and_quantize_cli_parsing(self):
        service = Mock()
        service.backend, service.embed_model, service.rerank_model = "transformers", "m", ""
        argv = [
            "embed_server.py",
            "--backend",
            "transformers",
            "--max-length",
            "96",
            "--quantize",
            "int8",
        ]
        with (
            patch.object(sys, "argv", argv),
            patch.object(es, "build_service", return_value=service) as build,
            patch.object(es, "ThreadingHTTPServer"),
            patch("builtins.print"),
        ):
            es.main()
        build.assert_called_once_with(
            backend="transformers",
            embed_model=es.DEFAULT_EMBED_MODEL,
            rerank_model="",
            device=es.DEFAULT_DEVICE,
            threads=0,
            max_length=96,
            quantize="int8",
        )
        with (
            patch.object(sys, "argv", ["embed_server.py"]),
            patch.object(es, "build_service", return_value=service) as build,
            patch.object(es, "ThreadingHTTPServer"),
            patch("builtins.print"),
        ):
            es.main()
        build.assert_called_once_with(
            backend="auto",
            embed_model=es.DEFAULT_EMBED_MODEL,
            rerank_model="",
            device=es.DEFAULT_DEVICE,
            threads=0,
            max_length=es.DEFAULT_MAX_LENGTH,
            quantize="none",
        )


class EmbedServerTest(unittest.TestCase):
    def test_healthz_returns_metadata(self):
        service = es.EmbedService(
            embedder=StubEmbedder(),
            embed_model="intfloat/multilingual-e5-small",
            rerank_model="BAAI/bge-reranker-v2-m3",
            backend="transformers",
        )
        with ServerHarness(service) as srv:
            status, payload = srv.request("GET", "/healthz")
            self.assertEqual(status, 200)
            self.assertEqual(
                payload,
                {
                    "status": "ok",
                    "backend": "transformers",
                    "embed_model": "intfloat/multilingual-e5-small",
                    "rerank_model": "BAAI/bge-reranker-v2-m3",
                    "max_length": es.DEFAULT_MAX_LENGTH,
                    "quantize": "none",
                    "cache_entries": 0,
                    "cache_hits": 0,
                    "cache_misses": 0,
                },
            )
            missing_status, _ = srv.request("GET", "/unknown")
            self.assertEqual(missing_status, 404)

    def test_embeddings_string_and_list_input(self):
        embedder = StubEmbedder({"hello": [0.6, 0.8], "world": [1.0, 0.0]})
        service = es.EmbedService(
            embedder=embedder,
            embed_model="intfloat/multilingual-e5-small",
            backend="fastembed",
        )
        with ServerHarness(service) as srv:
            status, payload = srv.post_json("/v1/embeddings", {"input": "hello"})
            self.assertEqual(status, 200)
            self.assertEqual(
                payload,
                {
                    "object": "list",
                    "model": "intfloat/multilingual-e5-small",
                    "data": [{"object": "embedding", "index": 0, "embedding": [0.6, 0.8]}],
                    "usage": {"prompt_tokens": 0, "total_tokens": 0},
                },
            )

            status2, payload2 = srv.post_json(
                "/custom/embeddings",
                {"model": "custom-alias", "input": ["hello", "world"]},
            )
            self.assertEqual(status2, 200)
            self.assertEqual(payload2["model"], "custom-alias")
            self.assertEqual(len(payload2["data"]), 2)
            self.assertEqual(payload2["data"][0], {"object": "embedding", "index": 0, "embedding": [0.6, 0.8]})
            self.assertEqual(payload2["data"][1], {"object": "embedding", "index": 1, "embedding": [1.0, 0.0]})

    def test_rerank_bi_encoder_e5_prefixes_and_sorting(self):
        embedder = StubEmbedder(
            {
                "query: rust ownership": [1.0, 0.0],
                "passage: unrelated": [0.0, 1.0],
                "passage: borrow checker": [0.9, 0.1],
                "passage: lifetimes": [0.5, 0.5],
            }
        )
        service = es.EmbedService(
            embedder=embedder,
            embed_model="intfloat/multilingual-e5-small",
            backend="transformers",
        )
        with ServerHarness(service) as srv:
            status, payload = srv.post_json(
                "/v1/rerank",
                {
                    "query": "rust ownership",
                    "documents": ["unrelated", "borrow checker", "lifetimes"],
                },
            )
        self.assertEqual(status, 200)
        self.assertEqual(payload["model"], "intfloat/multilingual-e5-small")
        # E5 prefixing must be applied to query and every passage.
        self.assertEqual(
            embedder.calls,
            [[
                "query: rust ownership",
                "passage: unrelated",
                "passage: borrow checker",
                "passage: lifetimes",
            ]],
        )
        indices = [item["index"] for item in payload["results"]]
        self.assertEqual(indices, [1, 2, 0])
        self.assertEqual(sorted(indices), [0, 1, 2])
        scores = [item["relevance_score"] for item in payload["results"]]
        self.assertEqual(scores, sorted(scores, reverse=True))

    def test_rerank_bi_encoder_non_e5_no_prefix(self):
        embedder = StubEmbedder(
            {
                "rust": [1.0, 0.0],
                "doc a": [0.2, 0.8],
                "doc b": [0.8, 0.2],
            }
        )
        service = es.EmbedService(
            embedder=embedder,
            embed_model="BAAI/bge-m3",
            backend="fastembed",
        )
        with ServerHarness(service) as srv:
            status, payload = srv.post_json(
                "/v1/rerank",
                {"query": "rust", "documents": ["doc a", "doc b"]},
            )
        self.assertEqual(status, 200)
        self.assertEqual(embedder.calls, [["rust", "doc a", "doc b"]])
        self.assertEqual([r["index"] for r in payload["results"]], [1, 0])

    def test_rerank_cross_encoder_and_top_n(self):
        reranker = StubReranker([0.15, 0.92, 0.44])
        service = es.EmbedService(
            embedder=StubEmbedder(),
            embed_model="intfloat/multilingual-e5-small",
            reranker=reranker,
            rerank_model="BAAI/bge-reranker-v2-m3",
            backend="transformers",
        )
        with ServerHarness(service) as srv:
            status, payload = srv.post_json(
                "/v1/rerank",
                {
                    "query": "async traits",
                    "documents": ["d0", "d1", "d2"],
                    "top_n": 2,
                },
            )
        self.assertEqual(status, 200)
        self.assertEqual(payload["model"], "BAAI/bge-reranker-v2-m3")
        self.assertEqual(reranker.calls, [("async traits", ["d0", "d1", "d2"])])
        self.assertEqual(
            payload["results"],
            [
                {"index": 1, "relevance_score": 0.92},
                {"index": 2, "relevance_score": 0.44},
            ],
        )

    def test_non_finite_output_returns_500(self):
        service = es.EmbedService(
            embedder=StubEmbedder({"bad": [float("nan"), 1.0]}),
            embed_model="intfloat/multilingual-e5-small",
            backend="transformers",
        )
        with ServerHarness(service) as srv:
            status, payload = srv.post_json("/v1/embeddings", {"input": "bad"})
        self.assertEqual(status, 500)
        self.assertIn("non-finite", payload["error"])

    def test_validation_and_limits(self):
        service = es.EmbedService(
            embedder=StubEmbedder(),
            embed_model="intfloat/multilingual-e5-small",
            backend="custom",
        )
        with ServerHarness(service) as srv:
            # Malformed JSON -> 400
            status, _ = srv.request("POST", "/v1/embeddings", b"{not json")
            self.assertEqual(status, 400)

            # Empty input / documents -> 400
            self.assertEqual(srv.post_json("/v1/embeddings", {"input": ""})[0], 400)
            self.assertEqual(srv.post_json("/v1/embeddings", {"input": []})[0], 400)
            self.assertEqual(srv.post_json("/v1/rerank", {"query": "q", "documents": []})[0], 400)
            self.assertEqual(srv.post_json("/v1/rerank", {"query": "", "documents": ["a"]})[0], 400)

            # Non-string elements / non-string query -> 400
            self.assertEqual(srv.post_json("/v1/embeddings", {"input": ["ok", 123]})[0], 400)
            self.assertEqual(srv.post_json("/v1/embeddings", {"input": 42})[0], 400)
            self.assertEqual(srv.post_json("/v1/rerank", {"query": 123, "documents": ["ok"]})[0], 400)
            self.assertEqual(srv.post_json("/v1/rerank", {"query": "q", "documents": ["ok", None]})[0], 400)

            # >128 items -> 400
            self.assertEqual(srv.post_json("/v1/embeddings", {"input": ["x"] * 129})[0], 400)
            self.assertEqual(srv.post_json("/v1/rerank", {"query": "q", "documents": ["x"] * 129})[0], 400)

            # Negative / non-integer Content-Length -> 400
            conn = http.client.HTTPConnection("127.0.0.1", srv.port, timeout=5)
            try:
                conn.putrequest("POST", "/v1/embeddings")
                conn.putheader("Content-Length", "not-a-number")
                conn.endheaders()
                self.assertEqual(conn.getresponse().status, 400)
            finally:
                conn.close()

            conn = http.client.HTTPConnection("127.0.0.1", srv.port, timeout=5)
            try:
                conn.putrequest("POST", "/v1/embeddings")
                conn.putheader("Content-Length", "-5")
                conn.endheaders()
                self.assertEqual(conn.getresponse().status, 400)
            finally:
                conn.close()

            # >2 MiB Content-Length -> 413 (both full payload and header-only)
            oversized = b" " * (es.MAX_BODY_BYTES + 1)
            status_413, _ = srv.request("POST", "/v1/embeddings", oversized)
            self.assertEqual(status_413, 413)

            conn = http.client.HTTPConnection("127.0.0.1", srv.port, timeout=5)
            try:
                conn.putrequest("POST", "/v1/rerank")
                conn.putheader("Content-Length", str(es.MAX_BODY_BYTES + 1))
                conn.endheaders()
                self.assertEqual(conn.getresponse().status, 413)
            finally:
                conn.close()

    def test_lazy_imports_and_backend_resolution(self):
        self.assertNotIn("fastembed", sys.modules)
        self.assertNotIn("torch", sys.modules)
        self.assertNotIn("transformers", sys.modules)
        self.assertEqual(es.resolve_backend("fastembed"), "fastembed")
        self.assertEqual(es.resolve_backend("transformers"), "transformers")
        with self.assertRaises(ValueError):
            es.resolve_backend("unknown")


if __name__ == "__main__":
    unittest.main()
