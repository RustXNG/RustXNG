# RISKS — 未解決と追跡項目（2026-12-19）

重大度: P0（即時）/ P1（次リリース前）/ P2（計画対応）/ P3（任意）。対象は v1.0.0 リリース候補 `f6503c2`。未解決の P0 / P1 はないが、P2 の release gate と外部検証は残る。

## 未解決・要追跡

| ID | 重大度 | 内容 | 根拠 | 次の一手 |
| --- | --- | --- | --- | --- |
| R3 | P2 | エンジン側の `pageno` 演算は一部 checked ではない | `src/engines/*.rs`。入口上限 1000 と全エンジンのリクエスト構築テストで実害は抑えている | `max_page` を上げる場合は checked 化する |
| R5 | P3 | 外部ネットワーク、実 DB、実ブラウザーに依存する検証は CI / ignored test に限られる | `tests/mysql.rs`、`tests/rendered_pages.rs`、`src/mcp/benchmark.rs`、CI の `mysql-integration` / `javascript-pages` | CI を維持し、結果をリリース記録に残す |
| R6 | P3 | 実 DNS を使った DNS rebinding 再現は未実施 | `src/fetch/direct.rs`、`src/web/ssrf_tests.rs` では安全側の resolver と接続境界を検証済み | ローカル DNS を使った再現手順を追加する |
| R7 | P2 | オフライン fixture の高い品質値はライブ Web 検索品質を証明しない | `bench/harness` は固定 fixture。外部プロバイダーの coverage、rate limit、利用条件に左右される | 許諾済み広域検索 API または索引拡充を確保し、ライブ評価を分離して記録する |
| R8 | P3 | プロバイダー条件の確認は記録であり法的適合の保証ではない | `docs/PROVIDERS.md`、`docs/provider-policy.json` | 利用者向け注意書きを維持する |
| R12 | P2 | 多ソース融合評価の fixture が商用 API ダンプ依存で、クリーンクローンでは n=13 しか再現できない | `.gitignore` と `bench/local-retrieval/fusion-lab/README.md` | URL と順位だけの派生 fixture を追跡下に作る |
| R13 | P3 | 既存の融合層が単一の最良プロバイダーへ安定して勝つことは示せていない | fusion-lab のローカル限定 fixture。ablation では position-only が solo reference を下回る | 「融合層」と後段の lexical / authority の主張を分け、追加データで再評価する |
| R14 | P2 | capability-aware routing の効果量は仮定依存で、実エンジン A/B がない | `bench/local-retrieval/routing-lab/`。offline 感度分析のみ | ライブ検索の許可と予算を得て A/B する。それまで既定は変えない |
| R16 | P2 | 本番相当環境での install / upgrade / restore / soak は未完了 | `deploy/` と `docs/OPERATIONS.md` はあるが、実投入と長時間稼働は外部検証 | staging または VM で Compose、systemd、Kubernetes、reverse proxy の通し確認を行う |
| R17 | P2 | リリース成果物そのものの独立署名運用は未確立 | SBOM と build-provenance attestation は release workflow にある | 署名方針を決め、検証手順を `docs/OPERATIONS.md` に追加する |
| R18 | P2 | `chrono` の unmaintained advisory は脆弱性ではないが依存更新が必要 | `RUSTSEC-2026-0543`。`cargo audit` は脆弱性 0 件、追跡期限は 2027-05-21 | 代替 crate または修正版へ移行する |
| R19 | P3 | 競合との同等条件比較は現行リリース候補で未実施 | `bench/harness` は offline fixture で、競合比較ではない | 外部 API の制限と corpus 差を明示した比較を別途実施する |
| R20 | P2 | DNS 障害、実ディスク full、物理ネットワーク切断の fault injection は未実施 | chaos test は loopback blackhole、hung cache、corrupt index、slow client を覆う | OS / VM レベルの fault injection を staging 検証に加える |
| R21 | P3 | CPU / memory profiler による関数別分析と低スペック実機検証は未実施 | benchmark は CPU `1.204 ms`/request、peak RSS `33,236 KB` を記録したが内訳分析ではない | flamegraph、heap / mmap 内訳、低リソース環境での測定を追加する |

## v1.0.0 候補で新たに固定した硬化

| 領域 | 解消内容 | 検証 |
| --- | --- | --- |
| parser / memory | HTML nesting guard、XML depth 128、Markdown nesting cap、structured record cap、blocking pool 分離 | `tests/parsers_hardening_v1.rs`、7 種の fuzz harness |
| cache | Valkey 250 ms budget、fail-open、circuit breaker、cache byte accounting | `tests/chaos_v1.rs`、`tests/core_v1_fixes.rs` |
| HTTP / MCP アクセス制御 | `X-Forwarded-For` 複数ヘッダー処理、hard limiter cap、slow header timeout、接続数上限、MCP Bearer / Host / Origin / 64 session cap | `tests/security_v1.rs`、`tests/chaos_v1.rs`、MCP tests |
| shutdown / config | SIGTERM で research / MCP stream を終了、SIGHUP で local index reload、schema version と無効設定の検証 | `tests/chaos_v1.rs`、`tests/security_v1.rs` |
| index integrity | embedding / vector / backup / checkpoint の上限と digest、partial state rejection、restore 検証 | `tests/index_integrity_v1.rs` |
| supply chain | dependency policy、CycloneDX SBOM、checksum、build-provenance attestation | `cargo deny --locked check`、`cargo audit`、release / docker workflows |

## 既に解消した旧項目

| ID | 内容 | 解消根拠 |
| --- | --- | --- |
| R1 | `/research` の全体期限と同時実行制限 | `research.deadline`、`research.max_concurrency`、HTTP / MCP 共通 slot |
| R2 | 画像 / favicon の並列上限と limiter | `Network.media_slots`、期限付き取得、両 handler の limiter |
| R4 | `check_bench.py` の CI 未接続と CHANGELOG の乖離 | `docs/BENCHMARK.md` と `tools/test_check_bench.py` で現行範囲を固定 |
| R9 | デッドコード（i18n / wikidata infobox） | 2026-11-17 に削除 |
| R10 | shutdown drain の期限 | `server.shutdown_grace` と drain watchdog |
| R15 | `v1.0.0` タグ成果物の版とチェックサムの検証 | v1.0.0 から v1.2.0 まで公開済み |
| R11 | engine 例外の適用範囲 | 有効 engine の host 限定、proxy 時 cross-origin 拒否、別 engine への redirect 拒否 |
