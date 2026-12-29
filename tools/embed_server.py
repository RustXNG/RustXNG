#!/usr/bin/env python3
"""Local OpenAI-compatible embedding and rerank HTTP server.

Supports `fastembed` and `transformers` + `torch` backends with lazy imports so
tests and tooling can import this module without ML dependencies installed.

    python3 tools/embed_server.py --port 18998
"""
from __future__ import annotations

import argparse
import importlib.util
import json
import math
import sys
import urllib.parse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from typing import Any, Sequence

MAX_BODY_BYTES = 2 * 1024 * 1024
MAX_ITEMS = 128
DEFAULT_HOST = "127.0.0.1"
DEFAULT_PORT = 18998
DEFAULT_EMBED_MODEL = "intfloat/multilingual-e5-small"
DEFAULT_DEVICE = "cpu"
DEFAULT_MAX_LENGTH = 256


def _has_module(name: str) -> bool:
    if name in sys.modules:
        return sys.modules[name] is not None
    try:
        return importlib.util.find_spec(name) is not None
    except ValueError:
        return False


def resolve_backend(choice: str) -> str:
    """Resolve `auto` to an available ML backend name."""
    if choice in ("fastembed", "transformers"):
        return choice
    if choice != "auto":
        raise ValueError(f"unsupported backend: {choice}")
    if _has_module("fastembed"):
        return "fastembed"
    if _has_module("transformers") and _has_module("torch"):
        return "transformers"
    raise RuntimeError("no supported backend found: install fastembed or transformers+torch")


def cosine_similarity(a: Sequence[float], b: Sequence[float]) -> float:
    """Compute cosine similarity between two equal-length vectors."""
    if not a or len(a) != len(b):
        return 0.0
    dot = sum(x * y for x, y in zip(a, b))
    norm_a = math.sqrt(sum(x * x for x in a))
    norm_b = math.sqrt(sum(y * y for y in b))
    if norm_a == 0.0 or norm_b == 0.0:
        return 0.0
    return dot / (norm_a * norm_b)


class FastEmbedEmbedder:
    """Embedding backend backed by `fastembed.TextEmbedding`."""

    def __init__(self, model_name: str) -> None:
        from fastembed import TextEmbedding

        self._model = TextEmbedding(model_name)

    def embed(self, texts: list[str]) -> list[list[float]]:
        """Encode texts into embedding vectors."""
        return [[float(x) for x in vec] for vec in self._model.embed(texts)]


class FastEmbedReranker:
    """Cross-encoder reranker backed by `fastembed.rerank.cross_encoder`."""

    def __init__(self, model_name: str) -> None:
        try:
            from fastembed.rerank.cross_encoder import TextCrossEncoder
        except ImportError as exc:
            raise RuntimeError(
                "fastembed.rerank.cross_encoder.TextCrossEncoder is required for --rerank-model"
            ) from exc

        self._model = TextCrossEncoder(model_name)

    def rerank(self, query: str, documents: list[str]) -> list[float]:
        """Score each document against `query` in document order."""
        return [float(score) for score in self._model.rerank(query, documents)]


class TransformersEmbedder:
    """Embedding backend using `transformers` mean pooling + L2 normalization."""

    def __init__(
        self,
        model_name: str,
        device: str = DEFAULT_DEVICE,
        max_length: int = DEFAULT_MAX_LENGTH,
    ) -> None:
        import torch
        from transformers import AutoModel, AutoTokenizer

        self._torch = torch
        self._device = device
        self._max_length = max(32, min(int(max_length), 512))
        self._tokenizer = AutoTokenizer.from_pretrained(model_name)
        self._model = AutoModel.from_pretrained(model_name)
        self._model.to(device)
        self._model.eval()

    def embed(self, texts: list[str]) -> list[list[float]]:
        """Encode texts with attention-masked mean pooling and L2 normalization."""
        torch = self._torch
        encoded = self._tokenizer(
            texts,
            padding=True,
            truncation=True,
            max_length=self._max_length,
            return_tensors="pt",
        )
        encoded = {key: value.to(self._device) for key, value in encoded.items()}
        with torch.inference_mode():
            outputs = self._model(**encoded)
            token_embeddings = outputs.last_hidden_state
            mask = encoded["attention_mask"].unsqueeze(-1).expand(token_embeddings.size()).float()
            summed = (token_embeddings * mask).sum(dim=1)
            counts = mask.sum(dim=1).clamp(min=1e-9)
            pooled = summed / counts
            normalized = torch.nn.functional.normalize(pooled, p=2, dim=1)
        return [[float(x) for x in row] for row in normalized.cpu().tolist()]


class TransformersReranker:
    """Cross-encoder reranker backed by `AutoModelForSequenceClassification`."""

    def __init__(
        self,
        model_name: str,
        device: str = DEFAULT_DEVICE,
        max_length: int = DEFAULT_MAX_LENGTH,
    ) -> None:
        import torch
        from transformers import AutoModelForSequenceClassification, AutoTokenizer

        self._torch = torch
        self._device = device
        self._max_length = max(32, min(int(max_length), 512))
        self._tokenizer = AutoTokenizer.from_pretrained(model_name)
        self._model = AutoModelForSequenceClassification.from_pretrained(model_name)
        self._model.to(device)
        self._model.eval()

    def rerank(self, query: str, documents: list[str]) -> list[float]:
        """Score `(query, document)` pairs in document order."""
        torch = self._torch
        pairs = [(query, doc) for doc in documents]
        encoded = self._tokenizer(
            pairs,
            padding=True,
            truncation=True,
            max_length=self._max_length,
            return_tensors="pt",
        )
        encoded = {key: value.to(self._device) for key, value in encoded.items()}
        with torch.inference_mode():
            logits = self._model(**encoded).logits
            if logits.ndim == 2 and logits.shape[1] == 1:
                scores = torch.sigmoid(logits.squeeze(-1))
            elif logits.ndim == 2 and logits.shape[1] >= 2:
                scores = torch.softmax(logits, dim=-1)[:, -1]
            else:
                scores = torch.sigmoid(logits.reshape(-1))
        return [float(x) for x in scores.cpu().tolist()]


class EmbedService:
    """In-process embedding and rerank service decoupled from HTTP transport."""

    def __init__(
        self,
        embedder: Any,
        embed_model: str,
        reranker: Any = None,
        rerank_model: str = "",
        backend: str = "custom",
    ) -> None:
        self.embedder = embedder
        self.embed_model = embed_model
        self.reranker = reranker
        self.rerank_model = rerank_model
        self.backend = backend

    def health(self) -> dict[str, Any]:
        """Return server health and loaded model metadata."""
        return {
            "status": "ok",
            "backend": self.backend,
            "embed_model": self.embed_model,
            "rerank_model": self.rerank_model,
        }

    def embeddings(self, texts: list[str], model: str | None = None) -> dict[str, Any]:
        """Compute OpenAI-compatible embeddings payload for `texts`."""
        vectors = self.embedder.embed(texts)
        return {
            "object": "list",
            "model": model or self.embed_model,
            "data": [
                {"object": "embedding", "index": i, "embedding": [float(x) for x in vec]}
                for i, vec in enumerate(vectors)
            ],
            "usage": {"prompt_tokens": 0, "total_tokens": 0},
        }

    def rerank(
        self,
        query: str,
        documents: list[str],
        top_n: int | None = None,
        model: str | None = None,
    ) -> dict[str, Any]:
        """Score and sort documents descending by relevance score."""
        if self.reranker is not None:
            scores = [float(score) for score in self.reranker.rerank(query, documents)]
            used_model = model or self.rerank_model or self.embed_model
        else:
            # E5 models require asymmetric query/passage prefixes for retrieval.
            if "e5" in self.embed_model.lower():
                q_text = query if query.startswith("query: ") else f"query: {query}"
                d_texts = [
                    doc if doc.startswith("passage: ") else f"passage: {doc}"
                    for doc in documents
                ]
            else:
                q_text = query
                d_texts = list(documents)
            vectors = self.embedder.embed([q_text, *d_texts])
            q_vec = vectors[0]
            scores = [cosine_similarity(q_vec, doc_vec) for doc_vec in vectors[1:]]
            used_model = model or self.embed_model

        results = [
            {"index": i, "relevance_score": float(score)}
            for i, score in enumerate(scores)
        ]
        results.sort(key=lambda item: (-item["relevance_score"], item["index"]))
        if isinstance(top_n, int) and not isinstance(top_n, bool) and top_n > 0:
            results = results[:top_n]
        return {"model": used_model, "results": results}


def build_service(
    backend: str = "auto",
    embed_model: str = DEFAULT_EMBED_MODEL,
    rerank_model: str = "",
    device: str = DEFAULT_DEVICE,
) -> EmbedService:
    """Construct an `EmbedService` with the selected ML backend."""
    chosen = resolve_backend(backend)
    if chosen == "fastembed":
        embedder: Any = FastEmbedEmbedder(embed_model)
        reranker: Any = FastEmbedReranker(rerank_model) if rerank_model else None
    else:
        embedder = TransformersEmbedder(embed_model, device=device)
        reranker = TransformersReranker(rerank_model, device=device) if rerank_model else None
    return EmbedService(
        embedder=embedder,
        embed_model=embed_model,
        reranker=reranker,
        rerank_model=rerank_model,
        backend=chosen,
    )


def make_handler(service: EmbedService) -> type[BaseHTTPRequestHandler]:
    """Build a request handler class bound to `service`."""

    class Handler(BaseHTTPRequestHandler):
        def do_GET(self) -> None:
            path = urllib.parse.urlsplit(self.path).path
            if path == "/healthz":
                self._send(200, service.health())
                return
            self._send(404, {"error": "not found"})

        def do_POST(self) -> None:
            path = urllib.parse.urlsplit(self.path).path
            if path.endswith("/embeddings"):
                body = self._read_json_body()
                if body is None:
                    return
                self._handle_embeddings(body)
                return
            if path.endswith("/rerank"):
                body = self._read_json_body()
                if body is None:
                    return
                self._handle_rerank(body)
                return
            self._send(404, {"error": "only /embeddings and /rerank are supported"})

        def _drain_oversized(self, length: int) -> None:
            # Drain modest oversized bodies briefly so blocking HTTP clients
            # receive the 413 response instead of hitting BrokenPipeError.
            limit = min(length, 8 * 1024 * 1024)
            drained = 0
            old_timeout = self.connection.gettimeout()
            self.connection.settimeout(0.02)
            try:
                while drained < limit:
                    chunk = self.rfile.read1(min(65536, limit - drained))
                    if not chunk:
                        break
                    drained += len(chunk)
            except (TimeoutError, OSError):
                pass
            finally:
                self.connection.settimeout(old_timeout)

        def _read_json_body(self) -> dict[str, Any] | None:
            raw_length = self.headers.get("Content-Length")
            if raw_length is None:
                length = 0
            else:
                try:
                    length = int(raw_length)
                except ValueError:
                    self._send(400, {"error": "invalid Content-Length"})
                    return None
                if length < 0:
                    self._send(400, {"error": "invalid Content-Length"})
                    return None
            if length > MAX_BODY_BYTES:
                self._drain_oversized(length)
                self.close_connection = True
                self._send(413, {"error": "request body exceeds 2 MiB limit"})
                return None
            raw = self.rfile.read(length) if length > 0 else b""
            try:
                body = json.loads(raw)
            except Exception:  # noqa: BLE001
                self._send(400, {"error": "invalid JSON"})
                return None
            if not isinstance(body, dict):
                self._send(400, {"error": "JSON body must be an object"})
                return None
            return body

        def _handle_embeddings(self, body: dict[str, Any]) -> None:
            raw_input = body.get("input")
            if isinstance(raw_input, str):
                if not raw_input:
                    self._send(400, {"error": "input must not be empty"})
                    return
                texts = [raw_input]
            elif isinstance(raw_input, list):
                if not raw_input:
                    self._send(400, {"error": "input must not be empty"})
                    return
                if len(raw_input) > MAX_ITEMS:
                    self._send(400, {"error": f"input exceeds max {MAX_ITEMS} items"})
                    return
                if not all(isinstance(item, str) for item in raw_input):
                    self._send(400, {"error": "input items must be strings"})
                    return
                texts = raw_input
            else:
                self._send(400, {"error": "input must be a string or list of strings"})
                return

            req_model = body.get("model")
            if req_model is not None and not isinstance(req_model, str):
                self._send(400, {"error": "model must be a string"})
                return

            self._send(200, service.embeddings(texts, model=req_model or None))

        def _handle_rerank(self, body: dict[str, Any]) -> None:
            query = body.get("query")
            if not isinstance(query, str) or not query:
                self._send(400, {"error": "query must be a non-empty string"})
                return

            documents = body.get("documents")
            if not isinstance(documents, list) or not documents:
                self._send(400, {"error": "documents must be a non-empty list of strings"})
                return
            if len(documents) > MAX_ITEMS:
                self._send(400, {"error": f"documents exceeds max {MAX_ITEMS} items"})
                return
            if not all(isinstance(item, str) for item in documents):
                self._send(400, {"error": "documents items must be strings"})
                return

            req_model = body.get("model")
            if req_model is not None and not isinstance(req_model, str):
                self._send(400, {"error": "model must be a string"})
                return

            top_n = body.get("top_n")
            self._send(
                200,
                service.rerank(query, documents, top_n=top_n, model=req_model or None),
            )

        def _send(self, status: int, obj: dict[str, Any]) -> None:
            try:
                data = json.dumps(obj, allow_nan=False).encode("utf-8")
            except ValueError:
                status = 500
                data = json.dumps({"error": "non-finite numeric output"}).encode("utf-8")
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def log_message(self, *args: Any) -> None:
            pass

    return Handler


def main() -> None:
    parser = argparse.ArgumentParser(description="Local OpenAI-compatible embedding and rerank server")
    parser.add_argument("--host", default=DEFAULT_HOST)
    parser.add_argument("--port", type=int, default=DEFAULT_PORT)
    parser.add_argument("--backend", choices=("auto", "fastembed", "transformers"), default="auto")
    parser.add_argument("--model", default=DEFAULT_EMBED_MODEL)
    parser.add_argument("--rerank-model", default="")
    parser.add_argument("--device", default=DEFAULT_DEVICE)
    args = parser.parse_args()

    service = build_service(
        backend=args.backend,
        embed_model=args.model,
        rerank_model=args.rerank_model,
        device=args.device,
    )
    print(
        f"embedding server on {args.host}:{args.port} "
        f"backend={service.backend} model={service.embed_model} "
        f"rerank_model={service.rerank_model or 'bi-encoder'}",
        flush=True,
    )
    ThreadingHTTPServer((args.host, args.port), make_handler(service)).serve_forever()


if __name__ == "__main__":
    main()
