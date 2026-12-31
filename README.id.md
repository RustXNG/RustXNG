<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="static/logo-wordmark-light.png">
    <img src="static/logo-wordmark.png" alt="RustXNG" width="340">
  </picture>
</h1>

<p align="center">
  Server metasearch dan ekstraksi web self-hosted berbasis Rust. HTTP API, web UI, dan MCP dalam satu binary.
</p>

<p align="center">
  <a href="README.md">English</a> · <a href="README.ja.md">日本語</a> · <a href="README.ko.md">한국어</a> · <a href="https://xng.sahen.site/">Website</a> · <a href="docs/README.md">Dokumentasi</a> · <a href="https://github.com/RustXNG/RustXNG/releases">Releases</a>
</p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="static/screenshot-dark.png">
    <img src="static/screenshot-light.png" alt="Hasil pencarian RustXNG yang menggabungkan mwmbl, local_index, dan wiby untuk 'rust programming language'" width="820">
  </picture>
</p>

```bash
cargo install rustxng --locked
rustxng setup        # membuat konfigurasi & snippet MCP (opsional: --json)
rustxng
```

Tidak perlu API key atau indeks eksternal. Secara default, server berjalan di `http://127.0.0.1:29483/`; lihat [Instalasi](#instalasi) untuk binary rilis dan Docker.

### Prompt Setup AI

Tempel prompt ini ke asisten coding AI untuk memasang dan mengonfigurasi RustXNG secara otomatis:

```text
Siapkan RustXNG (https://github.com/RustXNG/RustXNG) untuk pencarian di mesin ini mengikuti docs/AGENT-SETUP.md:
1. Periksa apakah server RustXNG sudah berjalan (http://127.0.0.1:29483/healthz dan /config) atau sudah terpasang (`rustxng --version`). Jika belum, pasang lewat `cargo install rustxng --locked` atau binary rilis yang checksum-nya sudah diverifikasi.
2. Jalankan `rustxng setup --json` untuk memvalidasi kesiapan dan menghasilkan perintah serve yang tepat, status API key BYOK opsional (Exa, Perplexity, Tavily, Serper, Firecrawl, DeepSeek, Linkup, dll. dilewati otomatis bila belum diatur), dan konfigurasi MCP.
3. Konfigurasikan MCP (`rustxng mcp`) atau jalankan server HTTP loopback (`127.0.0.1:29483`), verifikasi `/readyz` dan contoh request JSON `/search`, lalu laporkan endpoint yang aktif.
```

## Contoh

### Pencarian

```bash
curl -sG 'http://127.0.0.1:29483/search' \
  --data-urlencode 'q=tokio runtime' -d format=json -d max_results=3 \
  | jq '.results[:3]'
```

```json
[
  {
    "title": "Tutorial | Tokio — An asynchronous Rust runtime",
    "url": "https://tokio.rs/tokio/tutorial",
    "engines": ["github", "crates.io", "wikipedia"],
    "score": 11.48
  },
  {
    "title": "tokio::task::spawn — API Documentation",
    "url": "https://docs.rs/tokio/latest/tokio/task/fn.spawn.html",
    "engines": ["crates.io", "github"],
    "score": 9.84
  },
  {
    "title": "Asynchronous Programming in Rust",
    "url": "https://rust-lang.github.io/async-book/",
    "engines": ["github", "local_index"],
    "score": 8.41
  }
]
```

<details>
<summary>Python / TypeScript</summary>

#### Python ([`sdk/python`](sdk/python/README.md))

```python
from rustxng import RustXNGClient

with RustXNGClient("http://127.0.0.1:29483") as client:
    res = client.search("tokio runtime", language="id", max_results=5)
    for item in res.results:
        print(item.title, item.url)
```

#### TypeScript ([`sdk/typescript`](sdk/typescript/README.md))

```ts
import { RustXNGClient } from "rustxng";

const client = new RustXNGClient({ baseUrl: "http://127.0.0.1:29483" });
const res = await client.search("tokio runtime", { language: "id" });
console.log(res.results.map((r) => [r.title, r.url]));
```

</details>

<details>
<summary><b>Contoh scrape</b> (<code>GET /scrape</code>)</summary>

```bash
curl -sG 'http://127.0.0.1:29483/scrape' \
  --data-urlencode 'url=https://tokio.rs/tokio/tutorial' \
  -d formats=markdown,links -d include_fingerprint=1
```

```json
{
  "url": "https://tokio.rs/tokio/tutorial",
  "status": "ok",
  "elapsed_ms": 50,
  "title": "Tutorial | Tokio",
  "markdown": "# Tokio tutorial\n\nTokio is an asynchronous runtime for Rust.",
  "links": ["https://tokio.rs/tokio/tutorial/spawning"],
  "fingerprint": "18e03168ad0a065b"
}
```

```python
page = client.scrape("https://tokio.rs/tokio/tutorial", formats=["markdown", "links"])
print(page.markdown)
```

```ts
const page = await client.scrape("https://tokio.rs/tokio/tutorial", {
  formats: ["markdown", "links"],
});
console.log(page.markdown);
```

</details>

<details>
<summary><b>Contoh research</b> (<code>GET /research</code>, stream SSE / NDJSON)</summary>

```bash
curl -sN -G 'http://127.0.0.1:29483/research' \
  --data-urlencode 'q=tantivy bm25 scoring' -d depth=2 -d stream=true
```

```text
event: stage
data: {"type":"stage","stage":1,"name":"plan","state":"completed"}

event: query
data: {"type":"query","stage":1,"query":"tantivy bm25 scoring"}

event: source
data: {"type":"source","stage":1,"url":"https://docs.rs/tantivy/latest/tantivy/","title":"tantivy — Rust","fetched":true}

event: evidence
data: {"type":"evidence","sources":8,"independent_sources":6,"quotes":12,"conflicts":0}

event: done
data: {"type":"done","report":{"sources":[...],"elapsed_ms":8412}}
```

</details>

Output JSON dan SSE di atas adalah contoh yang dipersingkat.

## MCP

Konfigurasi stdio:

```json
{
  "mcpServers": {
    "rustxng": {
      "command": "rustxng",
      "args": ["mcp"]
    }
  }
}
```

Empat tool read-only yang disediakan:

| Tool | Perilaku |
| --- | --- |
| `search` | Hingga 10 hasil berperingkat (default 5), snippet dibatasi 500 karakter. `explain: true` menambahkan rincian skor. |
| `read_page` | Teks dari URL yang dikembalikan `search` dalam sesi yang sama (default 4.000 karakter, maks. 20.000). `query` opsional memilih hingga 3 kutipan. |
| `scrape_page` | Markdown, metadata, tautan, record, dan fingerprint untuk URL yang dikembalikan `search`. |
| `research` | Pencarian multi-query dan pembacaan halaman dengan deduplikasi; `depth >= 2` menyertakan entri bukti. |

Instruksi `initialize` MCP diawali profil aktif dan sumber pencarian yang benar-benar bisa menjawab, misalnya `Profile: clean. External engines: not used (local-only); local indexes: none.`

<details>
<summary>Transport HTTP, anggaran token, dan batas keamanan</summary>

Untuk mengaktifkan Streamable HTTP di `http://127.0.0.1:29483/mcp`:

```toml
[mcp]
http = true
auth_token = "change-me"
```

Bila `/mcp` dibuka di luar loopback, atur `mcp.auth_token` (`Authorization: Bearer <token>`) atau letakkan di belakang proxy terautentikasi, dan batasi header `Host` yang diterima dengan `mcp.allowed_hosts`.

`search`, `read_page`, dan `scrape_page` menerima `max_payload_chars` dan `max_payload_bytes`. Mengisi `tokenizer` (`cl100k_base` atau `o200k_base`) sekaligus `max_payload_tokens` menerapkan anggaran token yang tepat pada `structuredContent` hasil serialisasi (framing JSON-RPC tidak dihitung). `research` memakai `max_tokens` dan menolak `max_payload_*`. Lihat [docs/AGENT-OUTPUT.md](docs/AGENT-OUTPUT.md).

Setiap fetch memvalidasi tujuan dan semua redirect terhadap rentang IP non-publik serta mematuhi `robots.txt` (RFC 9309). MCP hanya membaca URL yang dikembalikan `search` dalam sesi yang sama. Teks halaman yang dikembalikan adalah data eksternal yang tidak tepercaya.

</details>

## Instalasi

- **Binary:** Unduh dari [Releases](https://github.com/RustXNG/RustXNG/releases) (Linux, macOS, Windows) dan verifikasi file pendamping `.sha256` sebelum menjalankan.
- **Cargo** (Rust 1.89+ dan toolchain C): `cargo install rustxng --locked`. Tambahkan `--features db-engines` untuk PostgreSQL, MySQL, MariaDB, SQLite, MongoDB, dan Valkey ([docs/LIGHTWEIGHT.md](docs/LIGHTWEIGHT.md)).
- **Docker** (Linux AMD64 / ARM64, [GHCR](https://github.com/orgs/RustXNG/packages/container/package/rustxng)):

  <!-- x-release-please-start-version -->
  Gunakan `latest` untuk rilis stabil, atau sematkan tag versi seperti `ghcr.io/rustxng/rustxng:1.10.0`:
  <!-- x-release-please-end -->

  ```bash
  docker run --rm -p 127.0.0.1:29483:29483 \
    ghcr.io/rustxng/rustxng:latest \
    --bind 0.0.0.0 --port 29483
  ```

Verifikasi:

```bash
curl --fail http://127.0.0.1:29483/healthz
curl --fail --get 'http://127.0.0.1:29483/search' \
  --data-urlencode 'q=tokio runtime documentation' -d format=json -d max_results=5
```

`/healthz` hanya memeriksa proses masih hidup; jalankan `/search` untuk memastikan hasil benar-benar dikembalikan.

## Sumber Pencarian

`rustxng` menjalankan kumpulan provider terpadu langsung dari awal—flag `--profile` tidak wajib:

- **Default (`rustxng`)**: Engine web bawaan, API spesialis developer/akademik/referensi, katalog dokumentasi bawaan & resolver identifier, API pencarian BYOK opsional (Exa, Perplexity, Tavily, Serper, Firecrawl, DeepSeek, Linkup, Kagi, Context.dev, TinySearch — dilewati otomatis sampai API key diatur), dan indeks Tantivy lokal bila ada.
- **Kompatibilitas**: Flag lama `--profile full` dan `--profile standard` tetap diterima sebagai alias default terpadu. `--profile clean` tetap didukung untuk operasi khusus indeks lokal (tanpa request pencarian eksternal; lihat [docs/CLEAN-PROFILE.md](docs/CLEAN-PROFILE.md)). Lihat [docs/PROVIDERS.md](docs/PROVIDERS.md) untuk detail provider.

### Profil pencarian di web UI

Buka **Preferences → Search profile** untuk menaikkan atau menurunkan enam topik yang tersedia. Misalnya, utamakan software dan riset, turunkan berita, dan beri dorongan ekstra untuk item berlabel MIT. Hanya lisensi item yang dilaporkan secara persis yang cocok. Lisensi yang tidak diketahui tetap netral. Profil ini bisa menggeser hasil hingga dua posisi dalam dua belas hasil pertama. Respons API dan pencarian yang disematkan ke satu engine mempertahankan urutan aslinya.

**Learn from recent result topics** nonaktif secara default. Bila diaktifkan, browser mengirim cookie 30 hari berisi enam bobot yang diturunkan dari lima hasil pertama sebelum pengurutan ulang. Pencarian yang lebih lama pengaruhnya berangsur melemah. Cookie ini tidak berisi query, URL, atau klik. Pilih **Clear learned weights on save** atau matikan pembelajaran lalu simpan untuk menghapusnya.

## HTTP API

| Endpoint | Deskripsi |
| --- | --- |
| `GET /search` | Hasil gabungan sebagai JSON, CSV, RSS, atau HTML |
| `GET` / `POST /scrape` | Satu halaman atau batch sebagai Markdown, tautan, record, dan metadata |
| `GET /crawl` | Crawl breadth-first terbatas yang mematuhi `robots.txt` dan crawl delay |
| `GET /map` | Daftar URL dari sitemap dan tautan seed |
| `GET /extract` | Record JSON-LD, definition list, dan tabel |
| `GET` / `POST /research` | Research multi-tahap dengan bukti (SSE atau NDJSON) |
| `POST /mcp` | Transport Streamable HTTP MCP (`mcp.http = true`) |
| `GET /healthz`, `/readyz` | Liveness dan readiness (`503` bila tidak ada sumber yang dikonfigurasi) |
| `GET /stats`, `/metrics` | Metrik runtime |

SDK klien: [Rust (`RustXngClient`)](src/client.rs) · [Python](sdk/python/README.md) · [TypeScript](sdk/typescript/README.md) · [Contoh agent](examples/agent/README.md)

<details>
<summary>Parameter query, konfigurasi, dan operasi</summary>

### Parameter utama `/search`

- `max_results` (1–200): membatasi jumlah hasil yang dikembalikan (bila dikosongkan, semua hasil yang terkumpul dikembalikan).
- `language`, `accept_language`, `time_range`: petunjuk locale dan kesegaran hasil (bergantung provider).
- `engines`, `include_domains`, `exclude_domains`: filter sumber dan host. `strict_engines=1` mengembalikan error untuk nama engine yang tidak dikenal, bukan fallback kompatibel SearXNG.
- `explain=1`: menambahkan `score_breakdown` dan `query_understanding` ke respons JSON.
- `include_raw_content=1`: mengambil teks halaman bersama hasil, dengan `raw_content_status` dan `raw_content_error` opsional (batas body `raw_content_max_bytes`: default 4 MiB, maks. 32 MiB). Ekstraksi PDF memerlukan Poppler (`pdftotext`), PDF hasil pindai memerlukan OCR terpisah, dan halaman hasil render JS memerlukan [renderer Firefox](tools/page-renderer/README.md) opsional.

Keragaman host (`search.max_results_per_domain`) dan skema lengkap ada di [docs/CONTENT-API.md](docs/CONTENT-API.md), [docs/RANKING-QUALITY.md](docs/RANKING-QUALITY.md), dan [docs/openapi.yaml](docs/openapi.yaml).

### Konfigurasi dan pemeriksaan awal

Pengaturan default tertanam di binary. Isi file TOML Anda hanya dengan override:

```toml
[server]
idle_timeout = 600
```

```bash
rustxng --config my-settings.toml
```

- `rustxng --check-config`: memvalidasi pengaturan dan membangun engine tanpa membuka socket.
- `rustxng --check-engines`: menguji setiap engine aktif satu kali (`--json`, `--query`, `--timeout`). Status blocked menandakan pemblokiran di sisi upstream.
- `--check-update` / `--update`: memeriksa dan memperbarui instalasi binary standalone.
- Berhenti saat menerima `SIGTERM` dan Ctrl-C setelah request yang sedang berjalan selesai.

</details>

## Benchmark

Dicatat dari satu lingkungan maintainer (pengambilan halaman referensi, bukan akurasi jawaban):

| Profil | Dataset | Skor | Catatan |
| --- | --- | --- | --- |
| `standard` | Docs 100 ([run 5 Nov](docs/ISSUE-RESOLUTION-2026-11-05.md)) | 67–69 / 100 Hit@5 | 84/100 sebelum perubahan izin provider |
| `clean` | SealQA 254 ([run tercatat](docs/CLEAN-PROFILE.md)) | 85 / 254 Hit@10 (median 42,7 ms) | Hanya indeks lokal |

Datasetnya berbeda dan tidak bisa diperingkat satu sama lain atau dibandingkan langsung dengan API indeks tunggal seperti Exa atau Tavily. Langkah reproduksi ada di [docs/BENCHMARK.md](docs/BENCHMARK.md).

Catatan: halaman gold Docs 100 tumpang tindih dengan situs dokumentasi resmi yang dicakup katalog dokumentasi bawaan (dan, bila indeks lokal dibangun, dengan seed crawl-nya), sehingga menguntungkan sumber RustXNG sendiri. Lihat catatan peringatan di [catatan perbandingan](docs/COMPARISON-2026-11-04.md).

### Payload ringkas MCP vs JSON HTTP mentah

Median dari 100 query beku dengan seluruh 1.000 URL sumber dipertahankan (tidak termasuk framing JSON-RPC; lihat [summary.json](bench/results/issue-resolution-2026-11-05/summary.json)):

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="static/mcp-payload-dark.png">
    <img src="static/mcp-payload-light.png" alt="Grafik batang yang membandingkan payload ringkas MCP (6.433 B, 1.542 token cl100k_base) dengan JSON HTTP mentah (9.978 B, 2.429 token)." width="720">
  </picture>
</p>

## Dokumentasi

| Setup | Referensi | Indeks dan provider | Operasi dan proyek |
| --- | --- | --- | --- |
| [Indeks dokumentasi](docs/README.md) | [CLI](docs/CLI.md) | [Indeks lokal](docs/LOCAL-INDEX.md) | [Arsitektur](docs/ARCHITECTURE.md) |
| [Setup agent](docs/AGENT-SETUP.md) | [Content API](docs/CONTENT-API.md) | [Indeks Wikipedia](docs/WIKIPEDIA-INDEX.md) | [Operasi](docs/OPERATIONS.md) |
| [Output agent](docs/AGENT-OUTPUT.md) | [Spesifikasi OpenAPI](docs/openapi.yaml) | [Ketentuan provider](docs/PROVIDERS.md) | [Stabilitas](docs/STABILITY.md) · [Migrasi](docs/MIGRATION.md) |
| [Kit deploy](deploy/README.md) | [Kompatibilitas SearXNG](docs/COMPATIBILITY.md) | [Benchmark](docs/BENCHMARK.md) | [Keamanan](SECURITY.md) · [Kontribusi](CONTRIBUTING.md) |

## Lisensi

[AGPL-3.0-or-later](LICENSE). Berdasarkan desain dan perilaku engine SearXNG; atribusi upstream dan pihak ketiga ada di [NOTICE](NOTICE). Lisensi ini tidak memberi izin untuk mengumpulkan atau mendistribusikan ulang data dari provider pencarian eksternal.

[Issues](https://github.com/RustXNG/RustXNG/issues) · [Discussions](https://github.com/RustXNG/RustXNG/discussions) · [GOVERNANCE.md](GOVERNANCE.md) · [MAINTAINERS.md](MAINTAINERS.md)
