<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="static/logo-wordmark-light.png">
    <img src="static/logo-wordmark.png" alt="RustXNG" width="340">
  </picture>
</h1>

<p align="center">
  Rust 製のセルフホスト型メタ検索・Web 抽出サーバー。単一バイナリで HTTP API・Web UI・MCP を提供します。
</p>

<p align="center">
  <a href="README.md">English</a> · <a href="README.ko.md">한국어</a> · <a href="https://xng.sahen.site/">ウェブサイト</a> · <a href="docs/README.md">ドキュメント</a> · <a href="https://github.com/RustXNG/RustXNG/releases">Releases</a>
</p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="static/screenshot-dark.png">
    <img src="static/screenshot-light.png" alt="rust programming language で検索した RustXNG の結果画面（mwmbl・local_index・wiby を統合表示）" width="820">
  </picture>
</p>

```bash
cargo install rustxng --locked
rustxng setup        # standard / full を選択（AI・スクリプト向け: --profile standard|full --json）
# 続けて `rustxng setup` が表示する起動コマンドを実行（例: `rustxng --profile standard`）
```

API キーや外部索引は不要です。既定で `http://127.0.0.1:29483/` にバインドします。配布バイナリと Docker は [インストール](#インストール) を参照してください。

### AI 向けセットアッププロンプト

AI コーディングアシスタントにこのまま貼り付けて RustXNG をセットアップできます：

```text
docs/AGENT-SETUP.md に従ってこの環境に RustXNG (https://github.com/RustXNG/RustXNG) をセットアップしてください。
1. 既存の RustXNG サービス（http://127.0.0.1:29483/healthz と /config）や導入済みバイナリ（`rustxng --version`）を確認し、未導入なら `cargo install rustxng --locked` または SHA-256 検証済みのリリースバイナリを導入してください。
2. 最初に私へプロファイルを `standard`（既定：API キー不要の 45 エントリ）と `full`（`standard` + Exa / Perplexity / Tavily / Serper / Firecrawl 等の任意 BYOK API、キー未設定時は自動スキップ・提供元規約が適用）のどちらにするか確認してください。
3. 選択したプロファイルで `rustxng setup --profile <standard|full> --json` を実行し、起動コマンド・MCP 設定・準備状態（ready）を確認してください。
4. MCP（`rustxng mcp --profile <選択値>`）の設定またはローカル HTTP サーバー（`127.0.0.1:29483`）の起動を行い、`/readyz` と JSON 形式の `/search` で動作確認したうえで、有効なプロファイルとエンドポイントを報告してください。
```

## 使用例

### 検索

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
    res = client.search("tokio runtime", language="ja", max_results=5)
    for item in res.results:
        print(item.title, item.url)
```

#### TypeScript ([`sdk/typescript`](sdk/typescript/README.md))

```ts
import { RustXNGClient } from "rustxng";

const client = new RustXNGClient({ baseUrl: "http://127.0.0.1:29483" });
const res = await client.search("tokio runtime", { language: "ja" });
console.log(res.results.map((r) => [r.title, r.url]));
```

</details>

<details>
<summary><b>抽出の例</b>（<code>GET /scrape</code>）</summary>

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
<summary><b>調査の例</b>（<code>GET /research</code>、SSE / NDJSON ストリーム）</summary>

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

上記の JSON と SSE 出力は省略した例です。

## MCP

stdio の設定例:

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

提供するツールは読み取り専用の 4 種です。

| ツール | 動作 |
| --- | --- |
| `search` | 順位順に最大 10 件（既定 5 件）、抜粋は 500 文字まで。`explain: true` でスコア内訳を追加。 |
| `read_page` | 同一セッションの `search` が返した URL の本文を取得（既定 4,000 文字、最大 20,000 文字）。`query` で関連箇所を最大 3 件選択。 |
| `scrape_page` | `search` が返した URL から Markdown・メタデータ・リンク・レコード・フィンガープリントを取得。 |
| `research` | 複数クエリ検索とページ読解・重複除去を行い、`depth >= 2` で根拠を含める。 |

MCP の `initialize` の `instructions` は、有効なプロファイルと実際に回答できる検索元で始まります（例: `Profile: clean. External engines: not used (local-only); local indexes: none.`）。

<details>
<summary>HTTP トランスポート・トークン予算・安全制限</summary>

`http://127.0.0.1:29483/mcp` で Streamable HTTP を有効にする場合:

```toml
[mcp]
http = true
auth_token = "change-me"
```

ループバック以外で公開する場合は、`mcp.auth_token`（`Authorization: Bearer <token>`）を設定するか認証プロキシを前段に置き、`mcp.allowed_hosts` で受け付ける `Host` ヘッダーを制限してください。

`search`・`read_page`・`scrape_page` は `max_payload_chars` と `max_payload_bytes` を受け付けます。`tokenizer`（`cl100k_base` または `o200k_base`）と `max_payload_tokens` を同時指定すると、直列化した `structuredContent` のトークン数を制限します（JSON-RPC 外枠は除外）。`research` は `max_tokens` を使用し、`max_payload_*` は拒否します。詳細は [docs/AGENT-OUTPUT.md](docs/AGENT-OUTPUT.md) を参照してください。

取得時は接続先とリダイレクト先の非公開 IP アドレスを検査し、robots.txt（RFC 9309）に従います。MCP から読めるのは同一セッションの `search` が返した URL のみです。取得したテキストは信頼できない外部データとして扱ってください。

</details>

## インストール

- **配布バイナリ:** [Releases](https://github.com/RustXNG/RustXNG/releases)（Linux / macOS / Windows）。実行前に `.sha256` チェックサムを照合してください。
- **Cargo**（Rust 1.89 以降と C ビルド環境）: `cargo install rustxng --locked`。PostgreSQL / MySQL / MariaDB / SQLite / MongoDB / Valkey を使う場合は `--features db-engines` を付けてください（[docs/LIGHTWEIGHT.md](docs/LIGHTWEIGHT.md)）。
- **Docker**（Linux AMD64 / ARM64、[GHCR](https://github.com/orgs/RustXNG/packages/container/package/rustxng)）:

  <!-- x-release-please-start-version -->
  安定版は `latest`、版固定は `ghcr.io/rustxng/rustxng:1.6.1` のように指定します。
  <!-- x-release-please-end -->

  ```bash
  docker run --rm -p 127.0.0.1:29483:29483 \
    ghcr.io/rustxng/rustxng:latest \
    --bind 0.0.0.0 --port 29483
  ```

確認:

```bash
curl --fail http://127.0.0.1:29483/healthz
curl --fail --get 'http://127.0.0.1:29483/search' \
  --data-urlencode 'q=tokio runtime documentation' -d format=json -d max_results=5
```

`/healthz` はプロセス応答のみを確認します。結果の取得確認は `/search` で行ってください。

## プロファイル

`--profile` で検索元の構成を選びます（既定: `standard`）。

| プロファイル | コマンド | 検索元 | 外部検索 |
| --- | --- | --- | --- |
| `standard` | `rustxng` | キー不要の 45 エントリ（文書化された API・RSS・JSON の外部 43 件＋内蔵の公式文書カタログ・識別子リゾルバーのローカル 2 件）とローカル索引。 | あり |
| `clean` | `rustxng --profile clean` | クロール索引（`rustxng-index`）と Wikipedia ダンプ索引（`rustxng-wikidump`）のみ。 | なし |
| `full` | `rustxng --profile full` | `standard` の全検索元に加え、利用条件を確認済みの任意の BYOK/API 検索元（例: `EXA_API_KEY` 設定時の有料 Exa Search）。禁止・未確認の HTML スクレイパーは既定で有効になりません。 | あり |

`full` は提供元の規約を回避しません。許可を確認した検索元のみ有効にしてください。`clean` は外部検索を送らずローカル索引だけを引きます（明示的な本文取得時は外部通信が発生します）。詳細は [docs/PROVIDERS.md](docs/PROVIDERS.md)・[docs/CLEAN-PROFILE.md](docs/CLEAN-PROFILE.md) を参照してください。

### Web 画面の検索プロファイル

**Preferences → Search profile** で、6分野ごとに「優先・標準・控えめ」を選べます。たとえば技術と学術を優先し、ニュースを控えめにし、MIT 表記のある結果を優先できます。ライセンスは検索元が各項目に明示した値との一致で判定し、不明なものは中立に扱います。順位調整は上位12件の中で最大2つまでです。API と単一エンジンを指定した検索では元の順序を保ちます。

**Learn from recent result topics** は初期設定でオフです。有効にすると並べ替え前の上位5件から6分野の重みを更新し、ブラウザから有効期間30日の Cookie で送信します。古い検索の影響は徐々に弱まります。この Cookie に検索語・URL・クリック履歴は入りません。**Clear learned weights on save** にチェックを入れるか、自動学習をオフにして保存すると消去できます。

## HTTP API

| エンドポイント | 内容 |
| --- | --- |
| `GET /search` | 統合結果を JSON / CSV / RSS / HTML で返す |
| `GET` / `POST /scrape` | 1 ページまたは複数ページを Markdown・リンク・レコード・メタデータで返す |
| `GET /crawl` | robots.txt と間隔を守る上限付き幅優先クロール |
| `GET /map` | sitemap とシードリンクから URL 一覧を取得 |
| `GET /extract` | JSON-LD・定義リスト・表のレコードを抽出 |
| `GET` / `POST /research` | 根拠付き複数段階リサーチ（SSE / NDJSON） |
| `POST /mcp` | MCP Streamable HTTP トランスポート（`mcp.http = true`） |
| `GET /healthz`, `/readyz` | 稼働確認・検索準備完了確認（検索元なし時は `503`） |
| `GET /stats`, `/metrics` | 実行時メトリクス |

SDK: [Rust（`RustXngClient`）](src/client.rs) · [Python](sdk/python/README.md) · [TypeScript](sdk/typescript/README.md) · [エージェント実行例](examples/agent/README.md)

<details>
<summary>検索パラメーター・設定・運用</summary>

### 主な `/search` パラメーター

- `max_results`（1〜200）: 返却件数を制限（省略時は収集した全件）。
- `language` / `accept_language` / `time_range`: 言語や期間のヒント（検索元の対応状況に依存）。
- `engines` / `include_domains` / `exclude_domains`: 検索元やホストの指定。`strict_engines=1` は未知の検索元名をエラーにします（既定は SearXNG 互換のフォールバック）。
- `explain=1`: JSON 応答に `score_breakdown` と `query_understanding` を追加。
- `include_raw_content=1`: 本文と `raw_content_status` / `raw_content_error` を付与（上限 `raw_content_max_bytes`: 既定 4 MiB、最大 32 MiB）。PDF には Poppler（`pdftotext`）、スキャン PDF には OCR、JS 描画ページには任意の [Firefox レンダラー](tools/page-renderer/README.md) が必要です。

ホスト分散（`search.max_results_per_domain`）や全スキーマは [docs/CONTENT-API.md](docs/CONTENT-API.md)・[docs/RANKING-QUALITY.md](docs/RANKING-QUALITY.md)・[docs/openapi.yaml](docs/openapi.yaml) を参照してください。

### 設定と起動前チェック

既定設定はバイナリ内蔵です。TOML ファイルには変更する項目だけ書いてください。

```toml
[server]
idle_timeout = 600
```

```bash
rustxng --config my-settings.toml
```

- `rustxng --check-config`: ソケットを開かずに設定検証とエンジン構築を実行。
- `rustxng --check-engines`: 各検索元を 1 回ずつ診断（`--json` / `--query` / `--timeout`）。ブロック表示は上流側の状態です。
- `--check-update` / `--update`: 配布バイナリの更新確認と更新。
- `SIGTERM` と Ctrl-C で処理中リクエストの完了後に終了します。

</details>

## ベンチマーク

開発者 1 名の環境で取得した参照ページ到達率の記録です（生成回答の正確さではありません）。

| プロファイル | データセット | スコア | 備考 |
| --- | --- | --- | --- |
| `standard` | 技術文書 100 問（[11 月 5 日測定](docs/ISSUE-RESOLUTION-2026-11-05.md)） | 67–69 / 100 Hit@5 | 権限見直し前は 84/100 |
| `clean` | SealQA 254 問（[測定記録](docs/CLEAN-PROFILE.md)） | 85 / 254 Hit@10（中央値 42.7 ms） | ローカル索引のみ |

データセットが異なるため相互比較や単一索引 API（Exa / Tavily 等）との直接比較はできません。再現手順は [docs/BENCHMARK.md](docs/BENCHMARK.md) にあります。

注記: 技術文書 100 問の正解ページは、内蔵の文書カタログが対象とする公式文書サイト（ローカル索引を作った場合はそのシードも）と重なっており、RustXNG 自身の検索元が有利に出ます。留意点は [構成別の比較記録](docs/COMPARISON-2026-11-04.md) を参照してください。

### MCP compact 形式と生 HTTP JSON の比較

保存済み 100 問・1,000 件の URL をすべて保持した中央値（JSON-RPC 外枠を除く。[summary.json](bench/results/issue-resolution-2026-11-05/summary.json)）:

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="static/mcp-payload-dark.png">
    <img src="static/mcp-payload-light.png" alt="MCP compact 形式（6,433 B、cl100k_base 1,542 tok）と生 HTTP JSON（9,978 B、2,429 tok）の比較棒グラフ。" width="720">
  </picture>
</p>

## ドキュメント

| 導入 | リファレンス | 索引・検索元 | 運用・プロジェクト |
| --- | --- | --- | --- |
| [ドキュメント索引](docs/README.md) | [CLI](docs/CLI.md) | [ローカル索引](docs/LOCAL-INDEX.md) | [アーキテクチャ](docs/ARCHITECTURE.md) |
| [エージェント導入](docs/AGENT-SETUP.md) | [コンテンツ API](docs/CONTENT-API.md) | [Wikipedia 索引](docs/WIKIPEDIA-INDEX.md) | [運用ガイド](docs/OPERATIONS.md) |
| [出力契約](docs/AGENT-OUTPUT.md) | [OpenAPI 仕様](docs/openapi.yaml) | [検索元の利用条件](docs/PROVIDERS.md) | [安定性](docs/STABILITY.md) · [移行](docs/MIGRATION.md) |
| [本番配備キット](deploy/README.md) | [SearXNG 互換](docs/COMPATIBILITY.md) | [ベンチマーク](docs/BENCHMARK.md) | [セキュリティ](SECURITY.md) · [貢献](CONTRIBUTING.md) |

## ライセンス

[AGPL-3.0-or-later](LICENSE)。SearXNG の設計とエンジン挙動を土台にしており、上流と第三者の帰属表示は [NOTICE](NOTICE) に残しています。このコードライセンスは外部検索プロバイダーのデータの取得や再配布を許可するものではありません。

[Issues](https://github.com/RustXNG/RustXNG/issues) · [Discussions](https://github.com/RustXNG/RustXNG/discussions) · [GOVERNANCE.md](GOVERNANCE.md) · [MAINTAINERS.md](MAINTAINERS.md)
