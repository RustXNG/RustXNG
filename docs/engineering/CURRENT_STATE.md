# CURRENT_STATE — RustXNG

基準日 2026-12-19。対象は `v1.0.0-rc.4`（安定化・契約凍結マイルストーン）で、`v1.0.0-rc.4` へ向けた段階リリース（`v0.80.0` → `v0.90.0` → `v1.0.0-rc.4` → `v1.0.0-rc.4`）の状態を記録する。

## 何であるか

RustXNG はセルフホスト型のメタ検索エンジンです。外部プロバイダーとローカルの Tantivy 索引の結果を統合し、HTTP API と MCP で検索結果、ページ本文、構造化抽出、根拠付き調査結果を提供します。ローカル索引には、選択したサイトと Wikipedia ダンプを取り込めます。LLM や外部検索サービスを必須にせず、`clean` プロファイルでは外部検索エンジンを使わずにローカル索引だけで検索できます。

## 構成

| 項目 | 値 | 確認方法 |
| --- | --- | --- |
| パッケージ | `rustxng 1.0.0-rc.4`、edition 2024、MSRV 1.89。`v1.0.0-rc.4` へ段階整備中 | `Cargo.toml` |
| feature | `default = []`。データベース検索元は `--features db-engines` の opt-in | `Cargo.toml` |
| バイナリ | `rustxng`、`rustxng-index`、`rustxng-wikidump` | `Cargo.toml`、`src/bin/` |
| エンジン実装 | `src/engines/` の Rust ファイル 155 件。未検証・使えないアダプター群（計 73 モジュール）を削除済み | `git ls-files 'src/engines/*.rs'` |
| エンジン設定 | `settings.toml` の 178 エントリ（有効 35、無効 143）。応答しない・壊れた・未検証のスクレイパー群を削除済み | TOML の `engines` 配列、[PROVIDERS.md](../PROVIDERS.md) |
| 起動時に登録したエンジン | standard 35、full 40（API キーがある場合は `exaapi` が追加）、clean は外部エンジン 0 | `--check-config`、追加の API キーなし |
| CI / 配布ワークフロー | ci、security、docker、release、release-please、nightly-bench、code-quality、maintenance、retry-ci、stale、dependabot-lint-apply、dependabot-lint-fix の 12 件 | `.github/workflows/` |
| 設定スキーマ | `settings_schema_version = 1` を検証 | `src/settings.rs`、`--check-config` |

### HTTP と MCP

| 用途 | エンドポイント |
| --- | --- |
| 検索・補完 | `/search`、`/autocompleter` |
| 稼働確認・監視 | `/healthz`、`/readyz`、`/stats`、`/stats/errors`、`/metrics`、`/config` |
| 調査・ページ取得 | `/research`、`/map`、`/extract`、`/scrape`、`/crawl` |
| MCP | `/mcp`（Streamable HTTP、既定無効） |
| メディア | `/image_proxy` |

MCP ツールは `search`、`read_page`、`scrape_page`、`research` の 4 件で、stdio と Streamable HTTP の両方に対応します。`/mcp` は Host / Origin validation、設定時の Bearer 認証、共有 `PageReader`、64 セッション上限を持ちます。HTTP の詳細は [OpenAPI 定義](../openapi.yaml) と [CONTENT-API.md](../CONTENT-API.md)、MCP の出力は [AGENT-OUTPUT.md](../AGENT-OUTPUT.md) を参照してください。

### 検索プロファイル

- `standard` は既定のプロファイルです。文書化された API、RSS、JSON を使う 35 件を有効にします。
- `full` は HTML を取得する検索元を追加した 40 件です。従量課金の Exa は API キーを設定した場合だけ追加で登録されます。
- `clean` は `use_default_settings = false` で、ローカル索引と Wikipedia ダンプ索引だけを検索します。外部検索エンジンは 0 件です。

外部検索元の利用条件と台帳の確認方法は [PROVIDERS.md](../PROVIDERS.md) に記載しています。

## v1.0.0 候補で完了した硬化

- `locale` の入力検証と、検索先 URL が設定済みエンジンのホストを外れないことの確認。
- Valkey キャッシュの 250 ms 期限、失敗時の miss 扱い、サーキットブレーカー。
- HTML の深い入れ子を全パーサー経路で拒否する guard、Markdown の入れ子・構造化レコードのメモリ上限、XML depth 128 の上限。
- `X-Forwarded-For` の複数ヘッダー処理とレート制限のハード上限。
- slow header timeout（15 秒）と接続数上限。
- `SIGTERM` で research / MCP stream を終了する graceful shutdown、`SIGHUP` でのローカル索引再読み込み。
- research 出力の `content_trust` メタデータと、取得コンテンツを信頼できないデータとして扱う明示。
- 7 種の fuzz harness（`content_extract`、`proxy_signature`、`resp_reply`、`robots_txt`、`sitemap`、`xml_tree`、`xpath_subset`）。
- 回帰・障害注入テストとして `tests/chaos_v1.rs`、`tests/security_v1.rs`、`tests/parsers_hardening_v1.rs`、`tests/index_integrity_v1.rs`、`tests/core_v1_fixes.rs`。

## 配布と公開契約

- `deploy/` に Docker Compose、systemd、Kubernetes、nginx、Caddy の構成例がある。
- リリースワークフローは CycloneDX SBOM、集約 `SHA256SUMS`、build-provenance attestation を生成する。コンテナイメージにも SBOM と provenance を付ける。
- 公開契約は英語の [OpenAPI 定義](../openapi.yaml)、[STABILITY.md](../STABILITY.md)、[ARCHITECTURE.md](../ARCHITECTURE.md)、[OPERATIONS.md](../OPERATIONS.md)、[CLI.md](../CLI.md)、[MIGRATION.md](../MIGRATION.md)、[SUPPORT.md](../SUPPORT.md) に整理済み。
- Python / TypeScript SDK と Rust クライアント（`src/client.rs`）は `1.0.0-rc.4` の現行 API に同期している。

## 検証（ローカル / オフライン）

| 検証 | 結果 |
| --- | --- |
| オフラインリリースベンチマーク | `bench/harness/run.py --scenario full --binary target/release/rustxng --check-floors` で 15 件の floor がすべて合格 |
| レイテンシ | p50 / p95 / p99 = `0.57 / 1.25 / 1.47 ms`（EN `0.40/0.96/0.96`、JA `1.00/1.47/1.47`、KO `0.55/0.58/0.58`） |
| スループット | `1,347 RPS @ C=1`（p95 1.18 ms）、`2,023 RPS @ C=4`（p95 3.31 ms）、`2,411 RPS @ C=16`（p95 6.76 ms）、error / timeout 0.0% |
| リソース | peak RSS（`VmHWM`）`33,236 KB`（約 32.5 MiB）、CPU `1.204 ms`/request |
| 品質 | `nDCG@10 0.9173`（EN/JA/KO）、`MRR@10 1.0`、dedup P/R `1.0 / 1.0`、extraction retention `97.4%` / noise `0.0%`、citation / conflict accuracy `1.0 / 1.0` |
| release バイナリ | `rustxng` は 31.9 MiB（33,434,880 bytes、10進表記では 33.4 MB）。`db-engines` 既定有効時の 41.74 MB から約 8.3 MB（19.9%）削減 |
| 依存関係 | `cargo deny --locked check` は advisories / bans / licenses / sources が ok。`cargo audit` は脆弱性 0 件。`RUSTSEC-2026-0543`（chrono unmaintained）は 2027-05-21 までの期限付きで追跡 |

詳細な測定条件と値は [PERFORMANCE.md](PERFORMANCE.md) に記録しています。オフライン fixture の結果であり、ライブ Web 検索や外部プロバイダーの品質を直接示すものではありません。

## CI / 外部環境だけの検証と未検証事項

| 項目 | 状態 |
| --- | --- |
| OS / アーキテクチャ matrix | Linux x86_64、Linux ARM64、macOS、Windows、Docker / OCI は CI とリリースワークフロー定義で検証される。今回のローカル記録では再実行していない |
| リリース成果物 | SBOM、checksum、provenance、container attestation はワークフローに実装済み。`v1.0.0` タグの成果物で最終確認が必要 |
| Compose / systemd / Kubernetes / reverse proxy | `deploy/` に構成例がある。本番相当環境への実投入とアップグレード・復旧試験はリリース判定前の外部検証 |
| ライブ検索エンジン | オフライン benchmark の対象外。外部プロバイダーへの送信、レート制限、利用条件を伴うため別途検証する |
| 第三者レビュー / 実運用 | 人間レビュー、独立した導入、実運用は未完了。v1.0.0-rc の release gate に残す |

## 参照

- マイルストーンと到達条件は [ROADMAP.md](ROADMAP.md)。
- 測定記録は [PERFORMANCE.md](PERFORMANCE.md)、残存リスクは [RISKS.md](RISKS.md)。
- 公開契約は [STABILITY.md](../STABILITY.md)、運用手順は [OPERATIONS.md](../OPERATIONS.md)、対応環境は [SUPPORT.md](../SUPPORT.md)。
