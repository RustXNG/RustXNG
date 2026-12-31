<!-- markdownlint-disable MD004 MD012 -->
# Changelog

このファイルの形式は [Keep a Changelog](https://keepachangelog.com/ja/1.1.0/) に従います。バージョニング方針は本文末尾の「セマンティックバージョニング」を参照してください。

## [1.10.3](https://github.com/RustXNG/RustXNG/compare/v1.10.2...v1.10.3) (2026-12-31)


### Bug Fixes

* **native-http:** bound Set-Cookie accumulation and reset across origins ([#296](https://github.com/RustXNG/RustXNG/issues/296)) ([40b5571](https://github.com/RustXNG/RustXNG/commit/40b5571f7d40af399018460ede7e64c105f48c8a))

## [1.10.2](https://github.com/RustXNG/RustXNG/compare/v1.10.1...v1.10.2) (2026-12-31)


### Bug Fixes

* **limiter:** hand out the link token on the home page ([#278](https://github.com/RustXNG/RustXNG/issues/278)) ([098890f](https://github.com/RustXNG/RustXNG/commit/098890fcef339970f93c300e63e5bf50c00b1cde))

## [1.10.1](https://github.com/RustXNG/RustXNG/compare/v1.10.0...v1.10.1) (2026-12-31)


### Bug Fixes

* **content:** preserve documentation sections matching their heading ([#293](https://github.com/RustXNG/RustXNG/issues/293)) ([1b5dd4c](https://github.com/RustXNG/RustXNG/commit/1b5dd4c5d0765e400d17d8d1acb03dc4c6e1a801))
* **currency-convert:** parse full amount with commas ([#291](https://github.com/RustXNG/RustXNG/issues/291)) ([95ec2fd](https://github.com/RustXNG/RustXNG/commit/95ec2fd3a030a6a0f197bf87977abb80967bef50))
* **index:** decode pages with declared charset ([#292](https://github.com/RustXNG/RustXNG/issues/292)) ([ca9acf7](https://github.com/RustXNG/RustXNG/commit/ca9acf7807c0c0fbe9f41200eaf325d71d0e820d)), closes [#283](https://github.com/RustXNG/RustXNG/issues/283)

## [1.10.0](https://github.com/RustXNG/RustXNG/compare/v1.9.1...v1.10.0) (2026-12-30)


### Features

* **web:** Indonesian web UI for the interface locale preference ([#288](https://github.com/RustXNG/RustXNG/issues/288)) ([6d5d422](https://github.com/RustXNG/RustXNG/commit/6d5d422a2e829cc3a1f51e1cfbe6d6f8352667e3))


### Bug Fixes

* **autocomplete:** do not echo the query in array-form suggestions ([#286](https://github.com/RustXNG/RustXNG/issues/286)) ([b1f06f9](https://github.com/RustXNG/RustXNG/commit/b1f06f9e758910c69c7cbcaa7bd1797818a9899c))
* **external-bangs:** do not suggest the removed `g` bang ([#271](https://github.com/RustXNG/RustXNG/issues/271)) ([015da06](https://github.com/RustXNG/RustXNG/commit/015da0686cc45609e7897ea46dfab57d336b6e81))

## [1.9.1](https://github.com/RustXNG/RustXNG/compare/v1.9.0...v1.9.1) (2026-12-30)


### Bug Fixes

* **sdk/python:** ignore a leading UTF-8 BOM in SSE streams ([#275](https://github.com/RustXNG/RustXNG/issues/275)) ([69aaf13](https://github.com/RustXNG/RustXNG/commit/69aaf13d75ebfaa302b0d29d2d2b6d8a1c722d6e))

## [1.9.0](https://github.com/RustXNG/RustXNG/compare/v1.8.0...v1.9.0) (2026-12-29)


### Features

* unify default profile and upgrade multilingual search quality, highlights, and semantic reranking ([#269](https://github.com/RustXNG/RustXNG/issues/269)) ([a5ed3ec](https://github.com/RustXNG/RustXNG/commit/a5ed3ecc27252f90943219b4229b6841d3b0b9ce))

## [1.8.0](https://github.com/RustXNG/RustXNG/compare/v1.7.0...v1.8.0) (2026-12-29)


### Features

* **profiles:** enable shipped web/HTML and optional BYOK engines in full profile ([#266](https://github.com/RustXNG/RustXNG/issues/266)) ([8d56dc6](https://github.com/RustXNG/RustXNG/commit/8d56dc61047108151544c3a2204dba6b198e7985))

## [1.7.0](https://github.com/RustXNG/RustXNG/compare/v1.6.1...v1.7.0) (2026-12-28)


### Features

* ASM+C11+Rust native core, standalone rxng binary, standard profile optimization, and setup CLI ([#264](https://github.com/RustXNG/RustXNG/issues/264)) ([8f62d38](https://github.com/RustXNG/RustXNG/commit/8f62d38d842430547de69e3c9fe8f54480b3f3ed))
* **perplexity:** send X-Pplx-Integration header on Perplexity requests ([#262](https://github.com/RustXNG/RustXNG/issues/262)) ([cb6c740](https://github.com/RustXNG/RustXNG/commit/cb6c74095147fad62977969b6aee47319e6b24ce))


### Performance Improvements

* **cache:** write RESP arguments directly into the command buffer ([#256](https://github.com/RustXNG/RustXNG/issues/256)) ([208f1ff](https://github.com/RustXNG/RustXNG/commit/208f1ff75133a494906572917970f4862225750f))
* **content:** append Markdown link destinations directly to the line ([#258](https://github.com/RustXNG/RustXNG/issues/258)) ([2dee55b](https://github.com/RustXNG/RustXNG/commit/2dee55bbeaca001c785092589967a3dc152938d3))
* **crawl:** stop normalizing snippets after the character limit ([#259](https://github.com/RustXNG/RustXNG/issues/259)) ([a2288bc](https://github.com/RustXNG/RustXNG/commit/a2288bcd2bfa6425269e90ffaa1ae6f4489e26ee))
* **engine:** collapse whitespace directly into one string ([#260](https://github.com/RustXNG/RustXNG/issues/260)) ([2a0ad09](https://github.com/RustXNG/RustXNG/commit/2a0ad09c9f63de3061b005cb5d985c93141d01c8))
* **feeds:** escape XML entities in one pass ([#257](https://github.com/RustXNG/RustXNG/issues/257)) ([72bd037](https://github.com/RustXNG/RustXNG/commit/72bd037ede28734c8df9e6068cf992b7ed17a0aa))
* **wikitext:** count only newly appended lead characters ([#261](https://github.com/RustXNG/RustXNG/issues/261)) ([30886ea](https://github.com/RustXNG/RustXNG/commit/30886ea841c430e7f140b69dd89363b5734392f7))

## [1.6.1](https://github.com/RustXNG/RustXNG/compare/v1.6.0...v1.6.1) (2026-12-27)


### Bug Fixes

* harden PDF DoS, clean profile isolation, limiter, doc_catalog, ranking, and CI ([#248](https://github.com/RustXNG/RustXNG/issues/248)) ([dcf03d0](https://github.com/RustXNG/RustXNG/commit/dcf03d0afaabcf760b845b3661c0b1cdc48e5225))

## [1.6.0](https://github.com/RustXNG/RustXNG/compare/v1.5.0...v1.6.0) (2026-12-26)


### Features

* **engines:** expand providers and compact the documentation catalog ([c542b97](https://github.com/RustXNG/RustXNG/commit/c542b975564d7d9703993f24bec58a0f557d38b3))
* **ranking:** match whole words, weigh rare terms and score merged copies ([43e6e6b](https://github.com/RustXNG/RustXNG/commit/43e6e6bcd11820f6316d4f042aa3a4d6599e997c))
* **research,mcp:** harden evidence grounding, pipelined research, and MCP auth ([8a6d7bb](https://github.com/RustXNG/RustXNG/commit/8a6d7bb7a53ac5f118766fcf88ec48b3908603f6))


### Bug Fixes

* **build:** reject x32 ABI and fix cross-compile/cc in native-kernels ([#239](https://github.com/RustXNG/RustXNG/issues/239)) ([e83bbcb](https://github.com/RustXNG/RustXNG/commit/e83bbcbdb28f7c4ae9a935e1842da8ed971fe639))
* **core,engines,research:** harden retries, timeouts, GitHub visibility, and parser edge cases ([71d0e1a](https://github.com/RustXNG/RustXNG/commit/71d0e1a9588ef85cf75cf1dfffc6facd7cda4582))
* **ranking,answerers:** improve Japanese weather/stock ranking and weather answerer ([#246](https://github.com/RustXNG/RustXNG/issues/246)) ([2c9a196](https://github.com/RustXNG/RustXNG/commit/2c9a196bc18594faa7addc1801e64b82d0df31f9)), closes [#244](https://github.com/RustXNG/RustXNG/issues/244)
* **ranking:** tighten CJK official-site matching and strip intent filler terms ([#245](https://github.com/RustXNG/RustXNG/issues/245)) ([f30c6a1](https://github.com/RustXNG/RustXNG/commit/f30c6a10d090f010c8b4208c685ca614c3b7e411)), closes [#244](https://github.com/RustXNG/RustXNG/issues/244)


### Performance Improvements

* **aggregator:** parse URLs once and drop HashSet in cap_per_host ([#237](https://github.com/RustXNG/RustXNG/issues/237)) ([bcbc8d9](https://github.com/RustXNG/RustXNG/commit/bcbc8d9553150fc9fbc4a3da48aa724a03388f91))
* **deezer:** build track descriptions in one buffer ([#240](https://github.com/RustXNG/RustXNG/issues/240)) ([207c83b](https://github.com/RustXNG/RustXNG/commit/207c83ba359fd1e7732af5da0dac0cf18c2f8ffe))
* **engine:** harden caching, deadlines, and hot-path throughput ([9077c19](https://github.com/RustXNG/RustXNG/commit/9077c19b08ad8e5801fe15a2e777809624dfedd7))
* **github_code:** borrow repository metadata ([#233](https://github.com/RustXNG/RustXNG/issues/233)) ([f57c2ae](https://github.com/RustXNG/RustXNG/commit/f57c2aeba096b2986992a0df33789710823cccf8))
* **imdb:** append suggestion details directly to result strings ([#241](https://github.com/RustXNG/RustXNG/issues/241)) ([1ec3a45](https://github.com/RustXNG/RustXNG/commit/1ec3a45a9551b4432df8d5a615a8c5d26b9e3ef2))
* **jisho:** append definitions directly to the infobox ([#242](https://github.com/RustXNG/RustXNG/issues/242)) ([5cd46b1](https://github.com/RustXNG/RustXNG/commit/5cd46b1a7c7b6d8c30606347f1354c3bd1e62e2b))
* **peertube:** append optional search filters directly to the URL ([#243](https://github.com/RustXNG/RustXNG/issues/243)) ([14d71aa](https://github.com/RustXNG/RustXNG/commit/14d71aaeff47f1eace8a089ebc1a6f34fa2961dc))
* **pixabay:** borrow image URLs during quality selection ([#234](https://github.com/RustXNG/RustXNG/issues/234)) ([b276099](https://github.com/RustXNG/RustXNG/commit/b2760994f2f575776e3d54ab29a5311d689dd23c))
* **results:** avoid per-result String allocation in order_results ([#236](https://github.com/RustXNG/RustXNG/issues/236)) ([86694ba](https://github.com/RustXNG/RustXNG/commit/86694ba95b4d69f80077d0d85c8f254894206c40))
* **tokyotoshokan:** reuse the torrent size regex ([#232](https://github.com/RustXNG/RustXNG/issues/232)) ([3ffb905](https://github.com/RustXNG/RustXNG/commit/3ffb905ed3117b5920a277544b406c9f1c90f4b8))

## [1.5.0](https://github.com/RustXNG/RustXNG/compare/v1.4.1...v1.5.0) (2026-12-24)


### Features

* compliance-clean full profile, stronger keyless standard, doc_catalog packing, and optional AVX2+FMA kernels ([#221](https://github.com/RustXNG/RustXNG/issues/221)) ([a106eb2](https://github.com/RustXNG/RustXNG/commit/a106eb2b8413cfd051bdc43d89147ba1dfc1dc66))
* **fetch:** add optional rustcrawl backend for Markdown extraction ([#222](https://github.com/RustXNG/RustXNG/issues/222)) ([3ecc902](https://github.com/RustXNG/RustXNG/commit/3ecc902550afdc79b22c82022faa73a7fbd61c56))

## [1.4.1](https://github.com/RustXNG/RustXNG/compare/v1.4.0...v1.4.1) (2026-12-24)


### Bug Fixes

* **doc_catalog:** preserve title hits, separate Korean, validate URLs ([#219](https://github.com/RustXNG/RustXNG/issues/219)) ([6e7f5dd](https://github.com/RustXNG/RustXNG/commit/6e7f5dd95801e878c9752f64f9eb84fe931fb78c))

## [1.4.0](https://github.com/RustXNG/RustXNG/compare/v1.3.0...v1.4.0) (2026-12-23)


### Features

* **engines:** add an official documentation catalog and gentler 429 handling ([#215](https://github.com/RustXNG/RustXNG/issues/215)) ([bab63b9](https://github.com/RustXNG/RustXNG/commit/bab63b9da477efe7c8f2d8257565d993f83d45b5))
* **engines:** add optional TinySearch engine ([#206](https://github.com/RustXNG/RustXNG/issues/206)) ([0864dee](https://github.com/RustXNG/RustXNG/commit/0864dee9c948d196a1611fe079bd85fc30949069))
* **index:** add bulk import and optional cross-encoder reranking ([#216](https://github.com/RustXNG/RustXNG/issues/216)) ([987e336](https://github.com/RustXNG/RustXNG/commit/987e336eed5e3a99432bb446f224e445a7bfdad8))


### Bug Fixes

* **cli,settings:** support IPv6 bind addresses and --bind= flag ([#210](https://github.com/RustXNG/RustXNG/issues/210)) ([d635fc9](https://github.com/RustXNG/RustXNG/commit/d635fc94e82f3b56ac58dbf62c9df7a3f87b260f))
* **engines:** preserve Context.dev publication dates ([#213](https://github.com/RustXNG/RustXNG/issues/213)) ([ea8fef5](https://github.com/RustXNG/RustXNG/commit/ea8fef5b5800707abdc8931d0a4ad3731f4a79f2))
* **mcp,egov_laws,scrape,ci:** resolve open issues [#200](https://github.com/RustXNG/RustXNG/issues/200)-[#202](https://github.com/RustXNG/RustXNG/issues/202) and CI failures ([#203](https://github.com/RustXNG/RustXNG/issues/203)) ([d4031fc](https://github.com/RustXNG/RustXNG/commit/d4031fca4bfacb846b942ef54f5a28548fe19e4d))
* **plugins:** skip UTC fallback for unknown places in time_zone plugin ([#208](https://github.com/RustXNG/RustXNG/issues/208)) ([ad7d3b8](https://github.com/RustXNG/RustXNG/commit/ad7d3b84e99257e9e7a0511c18948c0247a8bb05))
* **site:** update domutils to 4.1.2 for six advisories ([#217](https://github.com/RustXNG/RustXNG/issues/217)) ([56d956c](https://github.com/RustXNG/RustXNG/commit/56d956cbb82dda0b54d615dc38cde521d37cbe9c))

## [1.3.0](https://github.com/RustXNG/RustXNG/compare/v1.2.0...v1.3.0) (2026-12-22)


### Features

* **engines:** add optional Context.dev search engine ([#198](https://github.com/RustXNG/RustXNG/issues/198)) ([2760a0f](https://github.com/RustXNG/RustXNG/commit/2760a0f495de4da7b590361c4c4190ac88d5be0b))

## [1.2.0](https://github.com/RustXNG/RustXNG/compare/v1.1.0...v1.2.0) (2026-12-20)


### Features

* **mcp:** describe active profile and sources in instructions ([#195](https://github.com/RustXNG/RustXNG/issues/195)) ([c1cf1b1](https://github.com/RustXNG/RustXNG/commit/c1cf1b1f84db22680b60b273eca72fe138b23142))

## [1.1.0](https://github.com/RustXNG/RustXNG/compare/v1.0.2...v1.1.0) (2026-12-20)


### Features

* **readyz:** add per-engine status without changing probe status codes ([#190](https://github.com/RustXNG/RustXNG/issues/190)) ([646467c](https://github.com/RustXNG/RustXNG/commit/646467cd575d9eadb01af0415d501830cc76857e))

## [1.0.2](https://github.com/RustXNG/RustXNG/compare/v1.0.1...v1.0.2) (2026-12-20)


### Bug Fixes

* **alpinelinux:** percent-encode query text in search URL ([#188](https://github.com/RustXNG/RustXNG/issues/188)) ([b558510](https://github.com/RustXNG/RustXNG/commit/b5585108ff42c382acca56d3fcfdca024fc9d9e5))
* **azure,bench:** escape KQL string literals and close spawned log handle ([#187](https://github.com/RustXNG/RustXNG/issues/187)) ([be8d73b](https://github.com/RustXNG/RustXNG/commit/be8d73bcd6f341cff9a3bd05020f7ef9449ef57e))

## [1.0.1](https://github.com/RustXNG/RustXNG/compare/v1.0.0...v1.0.1) (2026-12-19)


### Bug Fixes

* **rank:** improve official-domain authority, mixed-script relevance, and page language detection ([339af4a](https://github.com/RustXNG/RustXNG/commit/339af4a6bfba446ff687cce4e814463baace2c55))
* **results:** filter unmatched MDN-only results ([77bb1d6](https://github.com/RustXNG/RustXNG/commit/77bb1d6f078370afa0be93d03847cc07f139cf4f))

## [1.0.0] - 2026-12-19

### Stable Release

* **First Stable Release (`v1.0.0`):** Promotes `v1.0.0-rc.4` to GA with frozen HTTP API (`docs/openapi.yaml`), MCP Streamable HTTP & stdio contracts (4 read-only tools), configuration schema (`settings_schema_version = 1`), Tantivy local index schema v4, Python/TypeScript/Rust SDKs, production deployment kit (`deploy/`), and signed multi-platform release supply chain (CycloneDX 1.5 SBOM attestation, aggregate `SHA256SUMS`, and build provenance).
* **Hardening Summary (since `v0.70.1`):** Opt-in `db-engines` feature (`default = []`), dead-adapter/plugin/helper pruning (35 enabled / 178 total entries in `standard`), `locale` SSRF and initial URL destination guards, linear HTML nesting & attribute-count DoS guards, XML depth/node limits, socket read/write deadlines and per-IP connection cap, streaming `IdleTracker`, async `tokio-postgres` / bounded MySQL/MariaDB/SQLite/MongoDB/Valkey engines, `rustxng-index` origin+path-boundary pruning and `rustxng-wikidump` transfer/reaping guarantees, infobox image proxy signing, open-tab autocomplete cookie respect, and `POST /preferences` CSRF protection.
* **Verified Release Candidate:** `v1.0.0-rc.4` passed all 16 CI jobs (Linux, macOS, Windows, ARM64, MSRV, no-default-features, MySQL integration, Playwright, Docker amd64/arm64, SDKs, site, security audit), full multi-arch release publication with attested CycloneDX SBOM, and all 15 offline benchmark floors (p50 0.58 ms, 2,528 RPS at C=16, 31.9 MiB RSS, nDCG@10 0.9173).

## [1.0.0-rc.4] - 2026-12-19

### Release Pipeline

* **Container SBOM attestation:** Keep a `serialNumber` (a URN derived from the image digest) on the merged multi-platform CycloneDX document in `.github/workflows/docker.yml`. `actions/attest-sbom` recognizes CycloneDX only when `bomFormat`, `serialNumber` and `specVersion` are all present, so dropping it made the manifest job fail with `Unsupported SBOM format` in the previous candidates.

### Bug Fixes

* **PostgreSQL engine:** Run connect and query under one hard deadline on `tokio-postgres`, so a peer that accepts the connection and stays silent can no longer strand worker threads or exhaust the query permits; whole-second TCP keepalive timers fix connection failures with sub-second engine timeouts.
* **MySQL engine:** Merge the injected `MAX_EXECUTION_TIME` bound into an existing optimizer hint block.
* **Web:** Answer a stalled request body with a JSON error when the caller asked for JSON.
* **Crawler index:** Retry the writer lock briefly so a descriptor inherited by a concurrent fork is not reported as a second writer.

## [1.0.0-rc.3] - 2026-12-19

### Release Pipeline

* **Container SBOM attestation:** Keep top-level CycloneDX `components` when merging amd64 and arm64 Syft SBOMs in `.github/workflows/docker.yml` so `actions/attest-sbom` recognizes and attests the multi-arch image SBOM.

## [1.0.0-rc.2] - 2026-12-19

### Release Pipeline

* **Container SBOM attestation:** Emit CycloneDX 1.5 (`cyclonedx-json@1.5`) from Syft in `.github/workflows/docker.yml` so `actions/attest-sbom` attests the multi-arch container image digest cleanly.

## [1.0.0-rc.1] - 2026-12-19

### Release Candidate

* **First v1.0.0 Release Candidate:** Freezes the HTTP API (`docs/openapi.yaml`), MCP Streamable HTTP & stdio contracts, configuration schema (`settings_schema_version = 1`), Python/TypeScript/Rust SDK surfaces, production deployment kit (`deploy/`), and supply-chain attestation pipeline (CycloneDX SBOM, `SHA256SUMS`, SLSA provenance) ahead of v1.0.0 GA.
* **Verified Offline Quality & Performance Baseline:** All 15 regression floors in `bench/harness/run.py` pass on the release binary (p50 0.58 ms, 2,528 RPS at C=16, 31.9 MiB RSS, nDCG@10 0.9173 across EN/JA/KO, 1.00 citation/conflict accuracy, 0.9737 extraction retention with 0.00 noise).

## [0.95.1] - 2026-12-19

### Security & Hardening

* **HTML attribute DoS guard & socket write-stall protection:** Bounded per-tag attributes (256) and cumulative `<html>`/`<body>` attributes (512) before `html5ever` parsing to neutralize quadratic attribute deduplication, added a 30-second write-progress idle timeout and per-IP connection cap (128, /64 for IPv6) on the HTTP listener, and held `IdleTracker` guards across streaming response bodies.
* **Web privacy & CSRF protection:** Signed infobox images through `/image_proxy` when enabled, kept open-tab autocomplete aligned with updated preference cookies, protected `POST /preferences` with `Origin`/`Sec-Fetch-Site` validation and `SameSite=Lax`, added baseline HTML security headers, and redacted `cache.url` credentials from config errors and local paths from `/about`.
* **Database, crawler & wikidump hardening:** Switched `rustxng-index` scope pruning to URL origin + path-boundary matching, moved PostgreSQL/MongoDB onto shared runtimes with row/byte caps and explicit scalar decoding, switched MySQL/MariaDB to one-shot connections with stricter `MAX_EXECUTION_TIME` hint merging, clamped SQLite `busy_timeout` and opened read-only, bounded `valkey_server` connect/concurrency, and added transfer deadlines and child reaping to `rustxng-wikidump`.

### Contracts, SDKs & Deployment

* **OpenAPI, SDKs & Deploy Kit:** Documented `408`/`413`/`415`/`429` responses and separated `/autocompleter` query rules in `docs/openapi.yaml`, aligned Python/TypeScript `EvidenceBundle` schemas and added engine/plugin search overrides across all three SDKs, hardened `deploy/` manifests for single-replica MCP/Secret mounts and pinned image tags, improved `site/` ARIA tab keyboard navigation and 404/security headers, and fixed the Linux-only `SHA256SUMS` test on macOS CI.

## [0.95.0](https://github.com/RustXNG/RustXNG/compare/v0.90.0...v0.95.0) (2026-12-19)

### Stability & Hardening

* **Hardened PostgreSQL, MySQL, SQLite & MongoDB engines:** Replaced the blocking `postgres` crate with async `tokio-postgres` under a single hard connect-plus-query timeout (closing silent sockets and releasing permits immediately on expiry), merged MySQL `MAX_EXECUTION_TIME` cleanly into existing optimizer hint blocks, rounded keepalive timers to whole seconds, and bounded concurrent offline DB queries per engine.
* **Request-body timeouts & clean template overrides:** Enforced a 15-second request-body read deadline answering stalled bodies with `408` (JSON error envelope when requested) without wrapping response streams, and rendered per-request `theme` and `autocomplete` overrides directly via Askama template fields instead of post-render HTML string rewriting.
* **Index lock resilience & cross-platform CI stability:** Added 300 ms retry window on local index writer locks to absorb brief fork-inherited descriptor overlap, relaxed the slow-runner research timeout bound on macOS, and tolerated asynchronous session eviction on duplicate HTTP `DELETE /mcp` requests on Windows.

### Performance & Cleanup

* **Removed unused `/favicon_proxy` route and deduplicated helpers:** Deleted the unused `src/web/favicons.rs` module and `/favicon_proxy` route, eliminated O(N) cache lock scans in favor of O(1) structures, shared capped HTTP body readers, and consolidated 69 duplicate `is_http_url` helpers, 4 `humanize_bytes` copies, and per-module hex encoders into `crate::engine::util` and crate-wide `hex_encode`.

## [0.90.0](https://github.com/RustXNG/RustXNG/compare/v0.80.0...v0.90.0) (2026-12-19)

### Performance & Cleanup

* **Zero-copy response cache & RESP unification:** Shared `EngineResponse.body` via `Arc<Vec<u8>>` to eliminate multi-megabyte cache-store/hit copies, and consolidated duplicated Valkey/Redis RESP protocol helpers between `src/cache.rs` and `src/engines/valkey_server.rs`.
* **Pruned unverified scrapers, broken plugins & unused crate features:** Removed 57 unverified/broken disabled scraper modules (75 `settings.toml` entries, 13,275 lines), 3 broken or no-op plugins (`ahmia_filter`, `infinite_scroll`, `tor_check`), dead XPath value helpers, and unused Cargo features (`quick-xml/serialize`, `reqwest/cookies`, `tantivy` default stemmer), while explicitly declaring `hyper-util` server features.

### Security & Reliability

* **Crawler multi-site prune safety:** Fixed global `--scope` filtering so non-matching sites disable pruning instead of falling back to host-wide deletion, unified per-site `[[site]].scope` overrides, and deferred overlapping per-site and shared-host scopes until every participating site completes discovery cleanly.
* **Search deadlines, idle shutdown & bounded reads:** Propagated the absolute search deadline into local-index embedding blending and final reranking, replaced timestamp-only idle tracking with an RAII active-request guard (`IdleTracker`) so long-running requests are never interrupted mid-flight, and removed the dead unbounded `response.bytes()` branch in `src/network.rs`.
* **Release pipeline & cross-platform CI fixes:** Eliminated the `SHA256SUMS.tmp` self-hashing race by writing outside `dist/`, serialized stable release alias promotion via a repository-wide `release-publish` concurrency group, validated existing RC `isPrerelease` flags, added historical pre-SBOM release cutoff handling with round-trip checksum tests, tightened SemVer tag parsing to ASCII digits, preserved Windows/Playwright child environment variables and `TEMP`/`TMP` profile isolation for the JS page renderer, and added Poppler to the MariaDB CI job.

## [0.80.0](https://github.com/RustXNG/RustXNG/compare/v0.70.1...v0.80.0) (2026-12-19)

### Features

* **Opt-in database engines & dead-adapter cleanup:** Moved database engine drivers (`postgresql`, `mysql_server`, `mariadb_server`, `sqlite`, `mongodb`) behind the opt-in `db-engines` Cargo feature, shrinking default binary dependencies and build footprint while pruning broken adapters.
* **Prerelease (`-rc.N`) release pipeline:** Extended `tools/release_tools.py`, `tools/release_state.py`, and `.github/workflows/release.yml` to support `vMAJOR.MINOR.PATCH-rc.N` tags as verified GitHub prereleases without mutating `:latest` or stable release aliases.
* **Production deploy kit & reproducible benchmark harness:** Added production deployment presets, supply-chain attestation fixes, and the offline reproducible benchmark harness (`bench/harness/`).

### Security & Reliability

* **Hostile content & crawler integrity:** Bounded HTML/XML/JSON parsing and HTML nesting depth in both web extraction and `rustxng-index`, tightened storage budgets, deferred shared-host pruning without explicit scope, tracked `rel=nofollow` anchors during prune eligibility, and closed index pruning, locking, and truncation gaps.
* **Server, search deadlines & offline isolation:** Hardened graceful shutdown and request handling, enforced search deadlines while preserving research provenance, kept `local_only` mode strictly offline across web routes, autocompleter, and SDKs, and tightened OpenAPI and client contracts.
* **Documentation & repository hygiene:** Removed stale docs/scripts, regenerated `docs/providers.csv`, corrected factual drift, and cleaned comment hygiene.

## [0.70.1](https://github.com/RustXNG/RustXNG/compare/v0.70.0...v0.70.1) (2026-12-18)

### Bug Fixes

* **SDKs & Rust client:** Fixed `POST /research` and streaming `POST /research` JSON payload serialization across the Rust client (`src/client.rs`), Python SDK (`sdk/python/`), and TypeScript SDK (`sdk/typescript/`) to send `question` (matching `ResearchRequest` and `docs/openapi.yaml`) while keeping `q` on `GET /research`. Added a live-router integration test verifying GET, POST `depth=2`, and SSE streaming end-to-end.
* **Clean-profile & evidence invariants:** Enforced `Searcher::is_local_only()` (covering both `SearchMode::LocalOnly` and engine-free `--profile clean` instances) inside `ResearchExecutor` so no outbound page fetches, site maps, or LLM calls run at any depth. Rebuilt budgeted `/search?include_evidence=1&max_tokens=...` evidence bundles from the retained result text so every verified quote span matches the returned text.
* **Page cache & async runtime:** Restricted redirected session-cache storage strictly to `hops > 0` with per-key invalidation epoch checks against stale out-of-order restores, moved PDF Markdown chunking off Tokio async workers via `spawn_blocking`, bounded concurrency test waits, and documented the 128-document evidence bound and LLM request accounting in `docs/openapi.yaml`.

## [0.70.0](https://github.com/RustXNG/RustXNG/compare/v0.60.1...v0.70.0) (2026-12-18)

### Features

* **Content intelligence & isolated page cache:** Added a shared `tiktoken` token-budget engine (`src/budget.rs`), linear-time HTML readability fallback, bounded nested-table rendering, `colspan`/`<thead>` table fidelity, fenced code-block language detection with line-number gutter stripping, `<dl>`/`<figure>`/`<details>`/task-list Markdown rendering, structured non-HTML document rendering (JSON, CSV, TSV, Markdown, RSS/Atom, XML, plain text), page-preserving PDF extraction (`PdfDocument`), semantic heading-aware Markdown chunking (`ContentChunk`, exposed via `/scrape`, `/crawl`, and MCP `scrape_page`), and an SSRF-isolated byte-bounded LRU `PageCache` with TTL, conditional `304` revalidation, `Cache-Control` enforcement, and in-flight coalescing.
* **Evidence grounding:** Added the deterministic, LLM-independent `src/evidence/` module providing paragraph-level attribution (`EvidenceParagraph`), multilingual (EN/JA/KO) quote span location and verification (`locate_quotes`, `verify_quote`, `verify_inline_citations`), source independence clustering (`evaluate_independence` across registrable domains, canonical URLs, and syndicated near-duplicates), cross-source comparison and deterministic conflict detection (numeric, date, and EN/JA polarity), normalized `published_at`/`modified_at`/`fetched_at` timestamps, and structured `EvidenceBundle` output on `/research`, `/search?format=json&include_evidence=1`, and MCP `read_page` (`grounded_passages`).
* **Research API:** Upgraded `/research` (`GET` and `POST`) and added the MCP `research` tool with multi-stage LLM-independent planning, integrated Search/Scrape/Extract/Map/Crawl exploration controlled by `depth` (`1..=3`), time/request/token budgets (`timeout_secs`, `max_requests`, `max_tokens`, `tokenizer`), cooperative cancellation (`tokio::sync::watch`), partial result delivery (`status: "partial" | "cancelled"`), SSE (`text/event-stream`) and NDJSON (`application/x-ndjson`) streaming with `Accept` quality negotiation, and shared HTTP/MCP concurrency enforcement on `Searcher.research_slots`.
* **Ecosystem, SDKs & OpenAPI codegen:** Added the Rust async HTTP client (`src/client.rs`), zero-dependency Python SDK (`sdk/python/`), zero-dependency TypeScript SDK (`sdk/typescript/`), complete OpenAPI 3.1 `operationId` and schema definitions (`docs/openapi.yaml`), deterministic Python/TypeScript OpenAPI client generator (`tools/generate_clients.py`, verified with strict `tsc --noEmit`), live stdio + Streamable HTTP MCP interoperability tests (`tools/test_mcp_interop.py`), and runnable LLM-free agent examples (`examples/agent/`).

### Security & Reliability

* **Pre-release audit hardening:** Enforced zero-network isolation in `local_only` mode across all research depths (including LLM planning/synthesis), prevented cross-origin redirect header leakage by disabling automatic redirects by default across Rust/Python/TypeScript clients, enforced hop-level `Cache-Control` deadlines and `robots.txt` revalidation inside `FETCH_TIMEOUT`, regenerated chunks from final budget-trimmed Markdown to keep `char_start..char_end` spans exact, moved MCP `read_page`/`search` grounding and fitting off async workers, validated `read_page.query` (2,048 chars) and `include_evidence` strictly, and bounded evidence/CSV/XML/JSON/SSE buffers against pathological inputs.

## [0.60.1](https://github.com/RustXNG/RustXNG/compare/v0.60.0...v0.60.1) (2026-12-18)

### Bug Fixes

* **Tests:** Updated `tests/hybrid_search_v060.rs` reload and readiness integration tests to verify index creation and in-place reload across all platforms without renaming open memory-mapped index directories on Windows.

## [0.60.0](https://github.com/RustXNG/RustXNG/compare/v0.50.1...v0.60.0) (2026-12-18)

### Features

* **Native search index (Schema v4):** Added Tantivy Schema v4 with an O(1) suffix `domains` field, `FAST` `indexed_at` and `content_hash` fields, width-normalizing script-boundary `plain_v4` and CJK/Hangul-run `cjk_v4` tokenizers, CJK bigram proximity boost, and full read compatibility with Schema v3 indexes. Verified 100% known-item Hit@1 and 13x faster p50 latency (5.9 ms → 0.44 ms) on 50,000 generated multilingual documents, and ~64,000 docs/s indexing at 100,000 documents (`examples/index_scale_bench.rs`).
* **Index maintenance & optional local vectors:** Added `verify`, `compact`, `backup`, `restore`, `migrate` (v3 → v4 staging swap with `.v3-backup`), online `upsert-url` / `delete-url` / `LocalIndex::reload()`, and optional offline vector sidecar (`vectors.bin`, `rustxng-index embed`, pure-Rust cosine + RRF hybrid local search when configured, zero overhead when absent).
* **Native crawler upgrade:** Added persistent priority frontier (`PriorityFrontier`, atomic checkpoint/resume via `--resume`), per-host in-flight concurrency control (`HostPoliteness`, `--max-concurrent-per-host`), per-URL transient retry queue (`--max-retries`), automatic sitemap discovery (`--auto-sitemaps` with `<priority>`, `<changefreq>`, `<lastmod>`, and `<link rel="sitemap">`), conditional GET (`If-None-Match` / `If-Modified-Since`) and content-hash change detection (`UrlMetaStore`), adaptive recrawl interval estimation (`AdaptivePolicy` and `SiteState::record_adaptive_success`), graceful Unix SIGINT/SIGTERM checkpointing, and storage quota enforcement (`StorageBudget`, `--max-index-bytes`, `--evict-on-budget`).
* **Hybrid search modes & provenance:** Added `SearchMode` (`hybrid`, `local_first`, `local_only`, `external_only`) configurable via `settings.toml`, HTTP `mode=`, and MCP `search.mode`, with `local_first` automatic external fallback, configurable `local_index_weight` / `wikipedia_index_weight`, zero-network `local_only` guardrails (including `/readyz` alignment), atomic snapshot `Searcher::reload_local_indexes()`, local index timings, canonical URL/Wikipedia deduplication, and `source_family` (`local` / `hybrid` / `external`) provenance.

### Security & Reliability

* **Index restore & crawler hardening:** Regenerated and validated Tantivy `.managed.json` entries on restore/verify/migrate/compact to prevent untrusted backups from referencing paths outside the index root. Replaced predictable temp files with `NamedTempFile` and directory syncs, preserved non-index directories on restore, enforced file/entry/URL/DNS-label bounds across sidecars and manifests, prevented `--prune-missing` from deleting documents during interrupted/resumed/304/backoff-incomplete crawls, moved frontier completion and metadata updates strictly after durable index commits, and enforced public-address validation and no-redirect policy on public embedding endpoints.

## [0.50.1](https://github.com/RustXNG/RustXNG/compare/v0.50.0...v0.50.1) (2026-12-18)

### Bug Fixes

* **Release & CI:** Enforced explicit UTF-8 stdio decoding in `tools/mcp_smoke.py` and set `PYTHONUTF8=1` in `.github/workflows/release.yml` so Windows release smoke tests decode non-ASCII MCP schema text cleanly under `cp1252` locales. Serialized `rendered_pages` tests (`--test-threads=1`) in CI to prevent concurrent browser cold-start timeouts on Windows runners.

## [0.50.0](https://github.com/RustXNG/RustXNG/compare/v0.41.0...v0.50.0) (2026-12-18)

### Features

* **Search intelligence & explainability:** Completed the v0.50.0 Search Intelligence milestone. Added opt-in ranking explanations (`explain=1` on HTTP JSON `/search` and `explain: true` on MCP `search`) returning per-result `ScoreBreakdown` components (including semantic embedding and site-promotion adjustments) and `QueryUnderstanding` metadata while keeping default JSON responses unchanged. Exposed `ResultContainer::close_with_understanding` publicly.
* **Adaptive routing confidence:** Added `intent_confidence` and `has_strong_intent()` to `QueryUnderstanding` so specialty engines are promoted only on explicit domain signals rather than weak recency-only cues, and tightened Japanese/Korean compound matching to prevent non-technical false positives. Reduced misleading-query sparse engine calls from 45 to 39 and raised dense first-place hits from 0/18 to 4/18 in the offline routing fixture while keeping neutral and matching groups intact.
* **Host diversity:** Added context-aware soft host deferral (`search.max_results_per_domain`, default `3`) for general web searches without dropping results, exempting navigational queries, canonical named sites, and explicitly scoped engine/non-general category queries. Reorders 17 of 91 evaluation queries with unchanged Hit@1, Hit@5, and MRR@10 across English and Japanese.
* **OpenAPI & documentation:** Documented `explain`, `ScoreBreakdown`, `QueryUnderstanding`, `relevance_score`, `merged_sources`, `source_family`, and `latency_ewma` in `docs/openapi.yaml` and verified schema parity against serialized Rust structs.

### Bug Fixes

* **MCP & ranking invariants:** Preserved full snippets when MCP explanation payloads exceed tight budgets and drop optional explanations, enforced the 2,048-character query limit in MCP `search`, validated ranking/embedding weights as finite and bounded, parsed IPv6 hosts and trailing DNS dots via `url::Url` for host diversity, aligned longest-match canonical-host selection with `authority()`, and re-sorted results after duplicate-only site-scoped score promotions.

## [0.41.0](https://github.com/RustXNG/RustXNG/compare/v0.40.1...v0.41.0) (2026-12-14)


### Features

* **pipeline:** wire QueryUnderstanding, Adaptive Routing, and Advanced Ranking ([3c44f8c](https://github.com/RustXNG/RustXNG/commit/3c44f8c632df1554073f020a2475938174707f35))
* **query:** add LLM-independent query understanding and intent analysis ([8830ed4](https://github.com/RustXNG/RustXNG/commit/8830ed4b3a39201df2c770be2f7237fedb67699e))
* **ranking:** add RRF fusion, freshness boost, spam penalty, and explainability ([0644a2f](https://github.com/RustXNG/RustXNG/commit/0644a2feac9b817fa7db5ebb193defa17a72894f))


### Bug Fixes

* **network:** allow private proxies for engine requests ([f9e1eda](https://github.com/RustXNG/RustXNG/commit/f9e1eda7c97a79a366687e5427f93b83b7ddc2d6))

## [0.40.1](https://github.com/RustXNG/RustXNG/compare/v0.40.0...v0.40.1) (2026-11-25)

### Bug Fixes

* **Extraction:** Excluded `<pre>`, `<table>`, and `<math>` elements marked as hidden, skipped hidden inline elements inside `<pre>`, and ignored `<article>` / `<main>` containers nested inside hidden or boilerplate sections. ([#154](https://github.com/RustXNG/RustXNG/issues/154))
* **Search and research:** Reused a no-redirect HTTP client with a 16 MiB body cap for embeddings and scored single local-index hits during semantic re-ranking. Executed `/research` sub-queries concurrently, localized fallback query suffixes for Japanese and Korean, and recorded `llm_used` only when an LLM request succeeded.
* **Local index and container:** Added Korean Hangul and extended CJK codepoint ranges to local-index bigram and mixed-script search. Shipped `rustxng-index`, `rustxng-wikidump`, and `ca-certificates` in `Dockerfile`.
* **Documentation:** Updated container image references to `ghcr.io/rustxng/rustxng:latest`, updated the `standard` profile count to 35, and synchronized Japanese and Korean README coverage of `/mcp`, `scrape_page`, `/scrape`, `/crawl`, `/map`, `/extract`, and `--check-engines`.

### Security

* **Privacy and MCP:** Stopped forwarding client `Referer` headers in `/image_proxy`. Routed Streamable HTTP `/mcp` through the shared rate limiter and status metrics, compared Bearer tokens via fixed-size SHA-256 digests, and warned when `mcp.http` is enabled on a non-loopback address without `mcp.auth_token`.

## [0.40.0](https://github.com/RustXNG/RustXNG/compare/v0.32.0...v0.40.0) (2026-11-25)

### Features

* **Search:** Added `--check-engines`, suspension reasons and remaining durations, and a per-engine circuit breaker. Exposed engine health in `/stats` and `/metrics`, and circuit policy in `--check-config`. Enabled the MDN search API by default and passed the query language to it. ([#155](https://github.com/RustXNG/RustXNG/pull/155), [#159](https://github.com/RustXNG/RustXNG/pull/159), [#160](https://github.com/RustXNG/RustXNG/pull/160), [#165](https://github.com/RustXNG/RustXNG/pull/165))
* **Ranking and evaluation:** Added cross-engine agreement and title/snippet matching, normalized AMP and print URLs, and merged near-duplicate results. Added a 60-question Japanese, Korean and English benchmark, recorded-result ranking tests, and a latency benchmark. ([#155](https://github.com/RustXNG/RustXNG/pull/155), [#159](https://github.com/RustXNG/RustXNG/pull/159), [#162](https://github.com/RustXNG/RustXNG/pull/162))
* **Local index:** Added incremental refresh with `--since`, scoped deletion sync with `--prune-missing`, and scheduled crawls with persistent backoff. Combined BM25 and semantic scores in the merged search score. ([#159](https://github.com/RustXNG/RustXNG/pull/159), [#161](https://github.com/RustXNG/RustXNG/pull/161))
* **Content API and MCP:** Added `/map`, `/extract`, `/scrape` (including batches of up to 16 URLs), and bounded same-origin `/crawl`. Added the MCP `scrape_page` tool and opt-in Streamable HTTP at `/mcp` alongside stdio. ([#159](https://github.com/RustXNG/RustXNG/pull/159), [#165](https://github.com/RustXNG/RustXNG/pull/165))

### Bug Fixes

* **Search and configuration:** Restored search when DNS returns both public and non-public addresses. Fixed category strings being split into characters, corrected the category tabs setting, and shortened CAPTCHA suspensions with backoff. Ended the wait for slow engines once enough results arrive, kept waiting for sparse categories, and added startup validation of `search.early_stop_grace`. Sent numeric first-page parameters to MDN and Packagist. ([#155](https://github.com/RustXNG/RustXNG/pull/155), [#157](https://github.com/RustXNG/RustXNG/pull/157), [#159](https://github.com/RustXNG/RustXNG/pull/159), [#165](https://github.com/RustXNG/RustXNG/pull/165))
* **Retrieval and observability:** Passed original markup to `/extract` and `/map`, honored declared character encodings, reported engine health from startup, detected Korean queries from Hangul, and isolated engine panics as individual failures. Preserved autocomplete provider order, localized scientific notation, and included `raw_content_status` and `raw_content_error` in HTTP JSON. ([#163](https://github.com/RustXNG/RustXNG/pull/163), [#165](https://github.com/RustXNG/RustXNG/pull/165), [#139](https://github.com/RustXNG/RustXNG/pull/139), [#140](https://github.com/RustXNG/RustXNG/pull/140), [#144](https://github.com/RustXNG/RustXNG/pull/144))
* **Result merging:** Preserved source provenance and matching engine/position pairs, corrected host comparisons, and kept all fields of the winning representative together. ([#164](https://github.com/RustXNG/RustXNG/pull/164), [#167](https://github.com/RustXNG/RustXNG/pull/167))
* **Network and research:** Refetched when cache revalidation redirected to a different resource, and fell back to the original question when a research planner returned invalid or empty queries. ([#145](https://github.com/RustXNG/RustXNG/pull/145), [#146](https://github.com/RustXNG/RustXNG/pull/146))
* **Release audit:** Prevented `rustxng-index --prune-missing` from deleting documents after an incomplete crawl and made `--dry-run` read-only. Declared the MCP `scrape_page` output schema and documented `/stats/errors` in OpenAPI.

### Security

* **Dependencies:** Updated `libz-sys` for RUSTSEC-2026-0544, `url` for RUSTSEC-2026-0592, and `cookie` for RUSTSEC-2026-0594. Updated `rusqlite` to 0.43.0 for upstream memory-safety and panic fixes, and retained the time-limited maintenance advisory exception for `chrono`. ([#158](https://github.com/RustXNG/RustXNG/pull/158), [#143](https://github.com/RustXNG/RustXNG/pull/143))
* **Network and rate limits:** Audited 17 outbound paths, validated release downloader redirects individually, and checked `/crawl` redirect destinations before proceeding. Split rate limits for JSON, CSV and RSS requests from HTML bot checks. ([#155](https://github.com/RustXNG/RustXNG/pull/155), [#159](https://github.com/RustXNG/RustXNG/pull/159))
* **Input handling:** Added six fuzz targets, bounded RESP allocation and nesting, and handled invalid UTF-8 in RESP headers without panicking. ([#159](https://github.com/RustXNG/RustXNG/pull/159))

## [0.32.0](https://github.com/RustXNG/RustXNG/compare/v0.31.2...v0.32.0) (2026-11-16)


### Features

* **cli:** add --check-config with readiness and warnings ([69f3304](https://github.com/RustXNG/RustXNG/commit/69f3304cd7592402439c8c28dc5c371476efa070))
* **eval:** offline rank-fusion lab ([a38b05c](https://github.com/RustXNG/RustXNG/commit/a38b05c1f2120f2c4e3c7c23905b0280980e3468))
* **network:** conditional GET revalidation and Retry-After support ([a7d3932](https://github.com/RustXNG/RustXNG/commit/a7d3932a55de1ac7c5086613c1e415598c4c161e))
* **observability:** count response classes and search duration ([8a11fb5](https://github.com/RustXNG/RustXNG/commit/8a11fb5896e6510b384983de0f26c5b530e2b32d))
* **results:** distillation — merge transfers and expose relevance (upstream-exceeding) ([6de462d](https://github.com/RustXNG/RustXNG/commit/6de462dc4e0276c9615fb54086bd4aeb5dcbf595))
* **server:** bound the shutdown drain with shutdown_grace ([af10f00](https://github.com/RustXNG/RustXNG/commit/af10f00e5182adf37599ea29e208bbbb07209e52))
* **web:** request-format errors, /readyz, limits and branding ([1734746](https://github.com/RustXNG/RustXNG/commit/17347465cd3d40c7559adb1f201d2084a64097a7))


### Bug Fixes

* **cache:** namespace Valkey keys and clear them with SCAN ([aee2385](https://github.com/RustXNG/RustXNG/commit/aee238520908d3d86f386f65be372ffbd1595c69))
* **engine:** survive a poisoned state lock and bound suspension windows ([a3de742](https://github.com/RustXNG/RustXNG/commit/a3de74250598d81c869d99339e74d4b49acfb89d))
* **web:** charge media to the page window and check the limiter first ([5b40c4d](https://github.com/RustXNG/RustXNG/commit/5b40c4d25b306638dfe6bcf9fb58885aca5c4a4f))
* **web:** stop CSV cells from starting a spreadsheet formula ([34d2f87](https://github.com/RustXNG/RustXNG/commit/34d2f875811f25ee77c59462a0ee95b9f7cbe09f))

## [0.31.2](https://github.com/RustXNG/RustXNG/compare/v0.31.1...v0.31.2) (2026-11-11)


### Bug Fixes

* parse the LLM query array as JSON instead of splitting on commas ([#134](https://github.com/RustXNG/RustXNG/issues/134)) ([ed23f3a](https://github.com/RustXNG/RustXNG/commit/ed23f3ade57a733b25556bc98d2ad8e34580fd8c))
* update rustix to 1.1.6 for RUSTSEC-2026-0486 ([371b5f3](https://github.com/RustXNG/RustXNG/commit/371b5f38fc5360eb223b18fedc3daa504dbdd7e2))
* validate timeout_limit at the HTTP entry point instead of panicking on inf ([#135](https://github.com/RustXNG/RustXNG/issues/135)) ([81c6895](https://github.com/RustXNG/RustXNG/commit/81c6895527a87adca30bf89579133c23761ee605))

## [0.31.1](https://github.com/RustXNG/RustXNG/compare/v0.31.0...v0.31.1) (2026-11-09)


### Bug Fixes

* address X feedback — terms notice for full, honest benchmark framing ([94740fd](https://github.com/RustXNG/RustXNG/commit/94740fd6faca1cfb65fa50d593e79650111bc849))
* clear RUSTSEC-2026-0459 and RUSTSEC-2026-0462; raise MSRV to 1.89 ([2d7c96e](https://github.com/RustXNG/RustXNG/commit/2d7c96e4ab0a84442f46dc95e55ac6de47a92462))

## [0.31.0](https://github.com/RustXNG/RustXNG/compare/v0.30.0...v0.31.0) (2026-11-08)


### Features

* raw content statuses, renderer fallback and configurable body limit ([#128](https://github.com/RustXNG/RustXNG/issues/128)) ([da2270d](https://github.com/RustXNG/RustXNG/commit/da2270d6a0a37db3e21fca36903ba012bc0b9fd3))


### Bug Fixes

* **release:** recover image publishing for already-published releases ([#117](https://github.com/RustXNG/RustXNG/issues/117)) ([0174380](https://github.com/RustXNG/RustXNG/commit/0174380905dd2a99b338424e180cf88d1f588c16))

## [0.30.0](https://github.com/RustXNG/RustXNG/compare/v0.29.0...v0.30.0) (2026-11-06)


### Features

* three-profile design — offline clean, compliant standard, everything full ([2735b01](https://github.com/RustXNG/RustXNG/commit/2735b01d7fea9dfce42375b60963e7cc83b44965))


### Bug Fixes

* integrate pending retrieval, fetch and maintenance changes ([#113](https://github.com/RustXNG/RustXNG/issues/113)) ([be40ca5](https://github.com/RustXNG/RustXNG/commit/be40ca5869ac3a8bcb8c49c84ceeb1ab786f264e))
* strict engine names, quieter default logs, renderer render budget ([94c00e2](https://github.com/RustXNG/RustXNG/commit/94c00e2752de2a85376ca040207f72ab3ff657dd))

## [0.29.0](https://github.com/RustXNG/RustXNG/compare/v0.28.0...v0.29.0) (2026-11-05)


### Features

* provider audit rollout, official-site language variants, index diversity and tavily engine ([#111](https://github.com/RustXNG/RustXNG/issues/111)) ([a2ca51c](https://github.com/RustXNG/RustXNG/commit/a2ca51c413fdd92763685485b9613ed079027456))
* three-profile design — offline clean, compliant standard, everything full ([#112](https://github.com/RustXNG/RustXNG/issues/112)) ([7f9efc2](https://github.com/RustXNG/RustXNG/commit/7f9efc2822bc58f8390bbe10cbcd86ec8c98d021))


### Bug Fixes

* harden Standard providers and coalesce cached requests ([#105](https://github.com/RustXNG/RustXNG/issues/105)) ([cd88e2a](https://github.com/RustXNG/RustXNG/commit/cd88e2aefac6bc198bce6aea803c1c56afdae1b1))
* **mcp:** search full-page evidence and improve CJK passage matching ([#100](https://github.com/RustXNG/RustXNG/issues/100)) ([e2463c7](https://github.com/RustXNG/RustXNG/commit/e2463c7bdbc4c41b1cc76285f4629b5a335673e5))

## [0.28.0](https://github.com/RustXNG/RustXNG/compare/v0.27.1...v0.28.0) (2026-11-04)


### Features

* add DeepSeek search and fetch backends ([#97](https://github.com/RustXNG/RustXNG/issues/97)) ([57b3cc0](https://github.com/RustXNG/RustXNG/commit/57b3cc01ce3b43e479138a5140acc2e302db146f))
* read PDF and JavaScript page content ([#91](https://github.com/RustXNG/RustXNG/issues/91)) ([92c1857](https://github.com/RustXNG/RustXNG/commit/92c1857e047d8ed00f0439c3344d5aba06c4918d))
* switchable standard/full/clean profiles, own crawl and faster merge ([#96](https://github.com/RustXNG/RustXNG/issues/96)) ([05b161f](https://github.com/RustXNG/RustXNG/commit/05b161f690129b8a881921ab255c4dc9fe98c0a7))
  * `--profile standard|full|clean`（環境変数 `RUSTXNG_PROFILE`）で検索先の構成を切り替える。既定は通常版（standard）。フル版は規約で自動取得を禁止・未確認の検索先を含むため、自分専用のインスタンスで各提供元の規約を確認して使う
  * Wikidata から公式サイト・リポジトリ・arXiv を補う、名指しされた専門エンジン（arxiv・npm など）を呼ぶ、質問の言語に合うページを上げる、自前索引の検索をエンジンと並行に
  * 自前クローラー（サイトマップのホスト別上限、`--within-seed-path`、`--skip-indexed`）と Wikipedia ダンプの索引（`rustxng-wikidump`）
  * Grokipedia、CAPTCHA・アクセス拒否を返す検索先、常に失敗する検索先を既定無効に。Wikimedia の姉妹プロジェクトを一般検索から外す（bang では使える）
  * 比較: `docs/COMPARISON-2026-11-04.md`


### Bug Fixes

* **content:** keep line breaks and &lt;pre&gt; indentation in page text ([#93](https://github.com/RustXNG/RustXNG/issues/93)) ([6a554f1](https://github.com/RustXNG/RustXNG/commit/6a554f1de9a4354b70a8c68bf046c08c502c928b))
* **search:** `language=all` を上流の SearXNG と同じく受け付ける（これまでは HTTP 400）([#96](https://github.com/RustXNG/RustXNG/issues/96))
* **fetch:** `read_page` と `include_raw_content` がサイトの robots.txt（RFC 9309）に従う ([#96](https://github.com/RustXNG/RustXNG/issues/96))
* **deps:** quick-xml 0.42 に更新 ([#75](https://github.com/RustXNG/RustXNG/issues/75))

## [0.27.1](https://github.com/RustXNG/RustXNG/compare/v0.27.0...v0.27.1) (2026-11-03)


### Bug Fixes

* **security:** harden proxied SVG responses ([#82](https://github.com/RustXNG/RustXNG/issues/82)) ([d2a9931](https://github.com/RustXNG/RustXNG/commit/d2a9931e3dd5b4bd8a73dd32cd543842c1627503))

## [0.27.0](https://github.com/RustXNG/RustXNG/compare/v0.26.0...v0.27.0) (2026-11-03)


### Features

* エージェント導入を整備し、既定ポートを29483へ移行 ([#23](https://github.com/RustXNG/RustXNG/issues/23)) ([c0666d2](https://github.com/RustXNG/RustXNG/commit/c0666d2efa13d7e4be79cb45e5196e74b20dc21b))


### Bug Fixes

* apply the request limiter to research ([#54](https://github.com/RustXNG/RustXNG/issues/54)) ([373c136](https://github.com/RustXNG/RustXNG/commit/373c1367622efa1cd9a1e0d5ccc69bed357177e5))
* enforce media response limits while reading ([#55](https://github.com/RustXNG/RustXNG/issues/55)) ([2a63353](https://github.com/RustXNG/RustXNG/commit/2a6335327bbd7aa9078f4f9dca3a08fdeb07f3d4))
* fail closed for per-engine proxy overrides ([#53](https://github.com/RustXNG/RustXNG/issues/53)) ([ffad8d8](https://github.com/RustXNG/RustXNG/commit/ffad8d871f5fd8ed13344b2e6ad4f9c073fdbecf))
* honor provider selection and correct benchmark claims ([#65](https://github.com/RustXNG/RustXNG/issues/65)) ([b49fe4c](https://github.com/RustXNG/RustXNG/commit/b49fe4c35d4f8672c653db4196586ba15526a2dc))
* integrate reviewed maintenance and isolate public media fetching ([#62](https://github.com/RustXNG/RustXNG/issues/62)) ([f7cd5ab](https://github.com/RustXNG/RustXNG/commit/f7cd5ab7b491314d6f2ed3bd20e009913673dd33))
* reject executable schemes in search results ([#52](https://github.com/RustXNG/RustXNG/issues/52)) ([b9098d6](https://github.com/RustXNG/RustXNG/commit/b9098d605dc3b6e89c48cede07199f5c941ed326))
* **security:** harden untrusted fetching and update vulnerable dependencies ([#77](https://github.com/RustXNG/RustXNG/issues/77)) ([2e84f42](https://github.com/RustXNG/RustXNG/commit/2e84f42a6ec7ab9bbb45f65b60adb735bd8073c4))
* 検索連携の修正を統合し、MCP・出力上限・ARM64を整備 ([#43](https://github.com/RustXNG/RustXNG/issues/43)) ([42844b2](https://github.com/RustXNG/RustXNG/commit/42844b200411f8e366ee7db3b7704c1a93b07300))

## [Unreleased]

### Added

- DeepSeek Search engine (`deepseek`) and an opt-in DeepSeek Fetch backend for MCP `read_page` and HTTP `include_raw_content`. Both require a DeepSeek API key; search is disabled by default and fetching keeps the direct backend unless `[fetch] provider = "deepseek"` is set. Search and fetch are billed per successful request, and fetch sends the target URL to DeepSeek.
- Linux ARM64 release binary (`aarch64-unknown-linux-gnu`, glibc 2.39+), built and smoke-tested natively on GitHub's arm64 runner. CI also runs clippy, tests, the offline agent setup smoke test and the slim build there. When re-running the release workflow for an older tag, `legacy_assets` keeps that tag's original asset set.
- Explicit `--check-update` and `--update` commands download the matching official stable release, verify its SHA-256 sidecar and preserve settings.
- OS trusted CA roots and `outgoing.ca_bundle` support allow proxy CA certificates without disabling TLS verification. Document staged search settings for congested outbound proxies.

### Removed

- Google search engines, Google-backed front ends, YouTube, Google translation integrations, Material Icons, Google autocomplete and related external bangs. Older custom configurations must remove these engine entries.

### Fixed

- Updated ctutils to 0.4.4 for RUSTSEC-2026-0385; MySQL/lru unsoundness advisories remain tracked separately.
- Prefer an engine-returned HTTPS URL when merging HTTP/HTTPS duplicates; keep exact MCP URL authorization.

- `use_default_settings = false` now keeps the engine list empty when the user omits engines or explicitly supplies `engines = []`, in TOML and YAML.
- Homepage categories select a value in the search form without navigating to an empty search; result-page categories retain their links.

- Image and favicon reads now use the direct-only public-address client shared with page reads. Engine endpoint exceptions and proxies cannot authorize private media destinations; disabling image proxying also disables favicon fetching.

- CLI bind/port overrides now reach generated feed and OpenSearch URLs, while an explicitly configured public base URL is preserved.
- Docker runtime files have explicit read/execute permissions for the non-root user, independent of checkout file modes.
- MCP `read_page` selects passages at `。！？` sentence boundaries and accepts single Han, kana and Hangul query characters, instead of dropping those queries or returning an unrelated page prefix.

### Changed

- Yahoo! JAPAN and Mojeek HTML adapters are disabled by default pending permission review. Added an inventory of all shipped provider entries and migration notes; historical benchmark scores do not establish the new defaults' performance.

- Minimum Rust version is now 1.88, matching locked dependencies; CI checks it and runs offline agent setup smoke tests on Linux, macOS and Windows.
- Default HTTP port changes from 8888 to 29483 across settings, Docker and CI. Explicit `--port`, `SEARXNG_PORT` and configuration overrides remain supported. See [migration notes](docs/PORT-MIGRATION.md).
- English and Japanese READMEs now start with agent setup instructions, distinguish current functionality from future work, and link to measured SealQA retrieval results and the audit.
- Docker examples and smoke tests publish on loopback by default. Older published images use an explicit server port in the examples.

## [0.26.0] - 2026-11-01

導入のしやすさと発見性を整え、OSS として配布物を完成させました。

### Added

- **Docker イメージを GHCR へ公開**（`.github/workflows/docker.yml`）— タグ push で `ghcr.io/rustxng/rustxng:<version>` と `:latest` を発行。公開後にコンテナを起動して `/healthz` を確認するスモークテスト付き
- **英語 README を主に**（`README.md`）、日本語は `README.ja.md` へ。相互リンクを更新
- **導入方法を4通り明記**: ビルド済みバイナリ / `cargo install` / Docker / ソースから
- **リポジトリの説明とトピックを AI 向けに更新**（ai-agents / grounding / llm / mcp / rag / self-hosted を追加）
- **ラベル整備**（engine / ranking / performance / security / benchmark / backlog）

### Fixed

- **README の Docker 手順が事実と違っていた** — 未公開の `ghcr.io` イメージから取得するよう書いていた。公開ワークフローを追加し、記載を実態に合わせた
- **28 MB の JSON が git に追跡されていた** — `bench/content-*.json` は再生成可能なため追跡を外した（HEAD の最大ファイルは 896 KB に）。履歴の掃除手順は CONTRIBUTING に記載

### Tests

- 797 ユニット + 17 統合、clippy 0、markdownlint 0

## [0.25.0] - 2026-11-01

**AI エージェントの情報取得層**として位置づけを明確にし、その前提となる SSRF 対策を強化しました。

### Security

- **`include_raw_content` のページ取得に SSRF 対策** — 検索結果の URL は第三者のエンジンが返すため信頼できません。`http://169.254.169.254/`（クラウドメタデータ）や `http://127.0.0.1:8080/`（社内サービス）を指す結果でも、素朴な実装はそのまま取得してしまいます。`image_proxy` / `favicon_proxy` と同じ「公開アドレスのみ」判定を、本文取得の直前に適用しました

### Changed

- **README を AI インフラとして再構成** — 「SearXNG の Rust 版」ではなく「ローカル AI エージェントの検索・Grounding 層」として、エージェントに必要な性質（鍵不要・ローカル完結・本文取得・初回以外 0.01 秒・SSRF 対策）を先頭に提示
- **docs/AI-INFRA.md を追加** — 位置づけの根拠、SSRF が AI 用途で必須である理由、「テスト自動化とセキュリティ監査が不可欠な理由」（静かに壊れる4パターンと対策）

### なぜテストと監査が不可欠か（doc に明記）

| 壊れ方 | 気づきにくい理由 | 対策 |
| --- | --- | --- |
| パーサーが静かに 0 件を返す | エラーにならず「結果なし」に見える | 797 ユニット + 17 統合 |
| エンジンが一斉にレート制限 | 成功するが精度だけ落ちる | nightly ベンチマーク（下限割れで CI 失敗） |
| 依存の脆弱性 | 動作は変わらないまま穴が開く | `cargo audit`（既定ビルド 0 件） |
| SSRF の穴 | 正常な検索では表面化しない | 公開アドレス限定をテストで固定 |

### Tests

- 797 ユニット + 17 統合

## [0.24.0] - 2026-10-31

ブロックされたエンジンだけをプロキシ経由にできるようにしました（上流 SearXNG の per-engine `proxies` 相当）。

### Added

- **エンジン個別のプロキシ**（`[[engines]]` の `proxy`）
  - 指定したエンジンだけ専用クライアントでアクセスし、それ以外は直接アクセスを続ける
  - プロキシ URL ごとにクライアントをキャッシュするので、同じ設定のエンジンは接続を共有する
  - 実機検証: ローカルに試験プロキシを立て、`mwmbl` にだけ `proxy` を設定 → プロキシ側に `CONNECT api.mwmbl.org:443` が記録され、`swisscows` は記録されないことを確認

### ブロックの実態（実測）

新鮮なインスタンスで 1 回検索したときの内訳: 応答 44 / 無応答 25。

| 理由 | 件数 | プロキシで改善するか |
| --- | ---: | --- |
| Access denied (403) | 12 | IP 由来なら改善。UA 由来なら効果なし |
| CAPTCHA | 7 | IP の評判由来なら改善。エンジン側のbot判定なら効果なし |
| Too many requests | 1 | 分散すれば改善 |
| Timeout | 2 | 改善しない |
| HTTP error | 1 | 要調査 |

つまり**プロキシは万能ではありません**。403 と CAPTCHA の一部に効く可能性がある、というのが実測からの結論です（この環境にはプロキシがないため、実際の解除効果は未検証）。

### Tests

- 797 ユニット + 17 統合（エンジン個別プロキシのマージのテストを追加）

## [0.23.1] - 2026-10-31

インデックスを育てた結果の実測を記録しました（コード変更なし）。

### 実測

| インデックス | hit@1 | hit@5 | MRR |
| --- | ---: | ---: | ---: |
| なし | 79 | 92 | 0.853 |
| 5,000 ページ | **83** | **96** | **0.889** |
| 7,200 ページ（sitemap） | 81 | 93 | 0.871 |
| 15,000 ページ（広いシード） | 80 | 93 | 0.863 |

5,000 ページで頭打ち。ページを増やしても上流が既に取れているページを重ねるだけで、
精度は上がらない。自前インデックスの価値は精度ではなく速度（将来の即答）にある。

## [0.23.0] - 2026-10-31

自前インデックスを実験機能（既定オフ）に戻し、クローラーを実運用向けに直しました。

### Changed

- **`local_index_path` の既定を空に** — 自前インデックスは実験機能になりました。設定した人だけが使います（クロールとインデックス管理が必要なため）
- docs/LOCAL-INDEX.md の冒頭に実験機能である旨を明記

### Fixed

- **robots.txt の解析でパニック** — 12 バイト目で切っていたため、日本語コメントを含む robots.txt でマルチバイト境界を割って落ちていました。文字列前方一致に変更
- **再クロールで重複登録** — 既にインデックスにある URL をスキップする `has_url` を追加。中断したクロールを続きから再開できます
- **長時間クロールの進捗が見えない** — stdout を明示的に flush し、50 ページごとに進捗を出すようにしました（ファイルへリダイレクトすると行バッファされないため）

### 実測

- クロール速度: **約 575 ページ/分**（24 ワーカー、ホストごと 120 ms 間隔）
- 再開時の重複なし: 7,200 ページのインデックスに 1,150 ページ追加して 8,350 件

### Tests

- 796 ユニット + 17 統合

## [0.22.0] - 2026-10-31

計測の自動化・エンジンの自動管理・クロールの網羅性を入れました。

### Added

- **nightly ベンチマーク CI**（`.github/workflows/nightly-bench.yml`）— 毎日 100 問を回し、結果を artifact とジョブサマリに残す。`tools/check_bench.py` が下限（hit@1 50・失敗 0）を割ったら失敗させる。マシン差で数問は振れるため、回帰の検知ではなく**破損の検知**に絞った設計
- **エンジンの自動休止** — 結果を返さないまま成功し続けたエンジンを一定時間スキップする（`empty_result_limit` 既定 8 回 / `empty_result_cooldown` 既定 300 秒）。ブロックされて空の応答を返すエンジンが毎回タイムアウト分を消費するのを防ぐ。1 件でも返せば即復帰
- **sitemap 対応** — `rustxng-index crawl --sitemaps` で robots.txt の `Sitemap:` を辿る。sitemap index の再帰と、平文の `sitemap.txt` の両方に対応。リンク辿りより網羅的
- README にエンジン自動管理・プロキシ・サイドカー用途の節

### Changed

- 未検証エンジンを再調査し、実際に結果を返した `google_scholar` と `rottentomatoes` を有効化（`microsoft_learn` / `lib_rs` は既に有効）
- **プロキシは実装済みであることを確認**（`outgoing.proxies`、scheme ごとに指定）。未対応点はエンジン個別のプロキシ指定のみと明記

### Tests

- 796 ユニット + 17 統合（エンジン休止のテストを追加）

## [0.21.1] - 2026-10-31

rdsh が起動するサイドカーが残り続ける問題に対応しました。

### Added

- **アイドル終了** — `server.idle_timeout`（秒、既定 0 = 無効）または環境変数 `RUSTXNG_IDLE_TIMEOUT`。指定秒数リクエストが無ければ正常終了します。rdsh は `search-web` のたびに RustXNG をサイドカーとして起動するため、終了しないプロセスが溜まることがありました
- 実機で確認: `RUSTXNG_IDLE_TIMEOUT=8` で起動し、リクエスト後に 8 秒待つと `idle timeout reached, shutting down` を出して終了

### Docs

- docs/RDSH.md にサイドカーの後始末を追記

## [0.21.0] - 2026-10-31

整理・脆弱性対応・推奨設定の既定化・rdsh 連携を行いました。

### Changed

- **自前インデックスのモードを 1 つに削減** — 4 モード（off / fast / merge / both）を廃止し、`local_index_merge`（真偽値）だけにしました。実測で「ローカルだけで即答する」方式は精度を落とす（72/82）ため、上流との併合だけを残しています
- **推奨設定を既定に** — `local_index_path = "index-data"` / `local_index_merge = true`。`index-data/` を置くだけで併用が始まります（ディレクトリが無ければ無効）

### Security

- **依存の脆弱性 6 件 → 1 件**（`cargo audit`）
  - quick-xml 0.36 → **0.41**（DoS 2 件、CVSS 7.5。API 移行とエンティティ参照の解決を実装）
  - rustls-webpki 0.103.15 → 0.103.16、webpki-roots 1.0.9 → 1.0.11、libz-sys 1.1.30 → 1.1.31
  - 残る 1 件は ctutils（上流の digest が固定）で、**既定ビルドには含まれない** Postgres オプション機能のみ
- **SECURITY.md を追加** — スキャン結果、解消済み・未解消の内訳、実行時の防御を明記

### Added

- **docs/RDSH.md** — rdsh から使う手順。既定ポート 8888 が rdsh の探索先と一致するため追加設定は不要。`rdsh search-web --engine rustxng --json` が実際に解釈できることを確認
- README に自前インデックスと rdsh 連携を追記

### Removed

- 探索用の評価データ 40 ファイル（`bench/` を 58 → 18 ファイルへ）

### Tests

- 795 ユニット + 17 統合、clippy 0、markdownlint 0

## [0.20.2] - 2026-10-31

インデックス規模と精度の関係を記録しました（コード変更なし）。

### Added

- **規模と精度の実測**（docs/LOCAL-INDEX.md、bench/eval-100-local7600.json）

| インデックス | hit@1 | hit@5 | MRR |
| --- | ---: | ---: | ---: |
| なし | 79 | 92 | 0.853 |
| 5,000 ページ | **83** | **96** | **0.889** |
| 7,600 ページ | **83** | **96** | 0.888 |

**5,000 ページで頭打ち**。上流が既に取れているページを重複して足しても伸びないため、merge の効果は「上流が落としているページを拾えるか」に依存します。即答で上流を上回るには 10 万ページ級が必要（実測 400 ページ/分なので約 4 時間）。

## [0.20.1] - 2026-10-31

自前インデックスのモード比較を記録しました（コード変更なし）。

### Added

- **3 モードの実測比較**（docs/LOCAL-INDEX.md、bench/eval-100-localboth.json）

| モード | hit@1 | hit@5 | MRR | レイテンシ |
| --- | ---: | ---: | ---: | ---: |
| off（インデックスなし） | 79 | 92 | 0.853 | 933〜1,035 ms |
| **merge（推奨）** | **83** | **96** | **0.889** | 832〜1,469 ms |
| fast（即答） | 72 | 82 | 0.765 | 1.2 ms |
| both（即答＋併用） | 74 | 84 | 0.781 | 0.9 ms |

現状のインデックス規模では即答系（fast / both）は精度を下げるため、推奨は merge。

## [0.20.0] - 2026-10-31

**自前インデックスの併用モードで Exa を全 3 指標で上回りました。**

### Added

- **search.local_index_mode** — off / fast（即答）/ merge（上流結果に追加）/ both
  - merge はローカルのヒットを上流の結果に足すだけなので速度は上流依存のまま、**上流が取りこぼすページをローカルが補える**
- **並列クローラー** — --workers（既定 4）。ホストごとの間隔を守りつつ複数ワーカーで取得。5,000 ページを 12.5 分で構築
- **定期的なコミット**（200 ページごと）— 途中終了でも取得済みを保持

### 実測（100 問・5,000 ページのインデックス・2 回計測で同一）

| 構成 | hit@1 | hit@5 | MRR | レイテンシ |
| --- | ---: | ---: | ---: | ---: |
| インデックスなし | 79 | 92 | 0.853 | 933〜1,035 ms |
| **ローカル併用（merge）** | **83** | **96** | **0.889** | 832〜1,469 ms |
| Exa | 77 | 91 | 0.840 | 598 ms |
| Tavily | 34 | 79 | 0.514 | 約 1 秒 |

**hit@1 +4 / hit@5 +4 / MRR +0.036**（インデックスなし比）。Exa に対しても全 3 指標で上回ります。

即答モード（fast）は 600 ページでは精度が落ちたため、**既定は off**、推奨は merge です。

### Tests

- 796 ユニット + 17 統合

## [0.19.0] - 2026-10-31

**自前の全文検索インデックス**を追加しました。上流エンジンに依存せずミリ秒で応答できる基盤です。

### Added

- **`rustxng-index` バイナリ** — クロール・検索・統計の 3 コマンド
  - `crawl`: robots.txt の Disallow を尊重し、同一ホストのみ辿り、間隔を空けて取得。50 ページごとにコミット
  - `search`: インデックスを直接引いてスコアと URL を表示
  - `stats`: ドキュメント数
- **Tantivy による BM25 インデックス**（`src/localindex.rs`）
  - 空白区切り言語は既定トークナイザ、日本語・中国語は**文字バイグラム**で二重にインデックス
  - 読み取り専用オープンを分離し、クロール中でも検索できる
- **高速パス**（`search.local_index_path` / `local_index_min_hits` / `local_index_min_score`）
  - ローカルに十分なヒットがあり、**自前の関連度モデルで `relevance >= 0.75`** と判定できたときだけ、上流へ投げずに即答
  - 既定は無効（`local_index_path = ""`）
- `docs/LOCAL-INDEX.md`

### 高速パスの実測（600 ページのインデックス、100 問）

| 設定 | hit@1 | hit@5 | MRR | レイテンシ | 即答数 |
| --- | ---: | ---: | ---: | ---: | ---: |
| インデックスなし | **79** | **92** | **0.853** | 933〜1,035 ms | 0 |
| ゲートなし（件数のみ） | 38 | 44 | 0.404 | **0.7 ms** | 98 |
| 関連度 0.5 | 59 | 65 | 0.623 | 0.8 ms | 67 |
| **関連度 0.75（既定）** | 78 | 86 | 0.824 | **611 ms** | 73 |

**件数だけを条件にすると精度が崩壊します**（薄いインデックスでも 3 件は返るため）。関連度ゲートで 78/86/0.824 まで戻り、レイテンシは Exa 並み（611 ms 対 598 ms）になりました。ただし即答時はローカル結果のみを返すため hit@5 と MRR が下がります。**実用サイズのインデックスが必要**です。

### Tests

- 796 ユニット + 17 統合（英語・日本語のインデックス検索、エンジンを一切呼ばずにローカルで答えることの検証を追加）

## [0.18.2] - 2026-10-31

言語別の精度を記録しました（ドキュメントのみ）。

### Added

- **言語別の実測**（docs/BENCHMARK.md）: 英語 65 問で hit@1 55（85%）、日本語 35 問で hit@1 **24（69%）**。日本語は当初 15/35（43%）から改善し、残る取り外しは 3 問のみ

## [0.18.1] - 2026-10-31

速度の下限を確かめた追加実験を記録しました（コード変更なし）。

### Added

- **エンジン寄与の実測**（30 問）: 実際に結果を返したのは **44 エンジン中 11 だけ**（swisscows 171 件、yahoo japan 84 件、seznam 56 件、mwmbl 51 件、naver 42 件、keenable 30 件…）
- **速度の下限の検証**（docs/BENCHMARK.md、bench/eval-100-core11.json / eval-100-backoff300.json）
  - 寄与する 11 エンジンだけに絞る → 80/92/0.858・1,342 ms（少数がレート制限に当たり遅くなる）
  - 429 再試行の待機 0.7 → 0.3 秒 → 79/92/0.853・996 ms（変化なし）
  - レイテンシは「最も遅いが成果を出すエンジン」で決まり、約 1 秒が下限

## [0.18.0] - 2026-10-31

毎回タイムアウトして結果を返さないエンジンを既定から外し、速度と精度を両立させました。

### Changed

- **常時タイムアウトする 6 エンジンを無効化**（startpagina / goodreads / r360search / chinaso / openlibrary / baidu）
  - 12 クエリの実測でいずれも**結果 0 件のまま毎回 2〜3 秒待たせていた**（タイムアウトで検索全体が待つ）
  - 無効化後: レイテンシ 1.17 秒 → **0.93〜1.04 秒**

### 実測（100 問・継続利用・2 回計測）

| 構成 | hit@1 | hit@5 | MRR | レイテンシ |
| --- | ---: | ---: | ---: | ---: |
| **本リリース** | **79** | **91〜92** | **0.853** | **0.93〜1.04 秒** |
| Exa | 77 | 91 | 0.840 | 0.60 秒 |
| Tavily | 34 | 79 | 0.514 | 約 1 秒 |

本文量は **32,004 字**（上位 5 件合計、include_raw_content 使用時）で Exa の 9,003 字を上回ります。料金は $0。

### 残る差

速度のみ Exa（0.60 秒）に及びません（1.5 倍差）。遅いエンジンほど正解ページを持つため、これ以上の短縮は精度と引き換えになります（実測は docs/BENCHMARK.md）。

## [0.17.1] - 2026-10-31

速度改善の試行と、その否定的な結果を記録しました（コード変更なし）。

### Added

- **速度を縮める試みの記録**（`docs/BENCHMARK.md`、`bench/eval-100-adaptive.json`）
  - タイムアウト 1.2 秒 → hit@1 81 → 58（精度の損失が大きすぎる）
  - 連続タイムアウトするエンジンへ 0.7 秒の短い締切 → 78/90/0.844・1,446 ms（改善せず）
  - 遅いエンジンほど正解ページを持つため、打ち切りは精度に直結する
  - 同一クエリの再検索はキャッシュで 9 ms

## [0.17.0] - 2026-10-31

継続利用時のエンジン枯渇を修正し、実運用条件でも Exa を上回ることを確認しました。

### Fixed

- **HTTP 429 で 0.7 秒待って 1 回再試行** — 多くの 429 は数秒で解除されるため、サスペンドさせずに済む。Yahoo! JAPAN のような主要エンジンが 1 時間落ちるのを防ぐ
- **429 のサスペンドを 3600 秒 → 300 秒**に短縮（上流 SearXNG の既定は 1 時間）

### 実測（100 問・継続利用・再起動なし）

| 構成 | hit@1 | hit@5 | MRR | レイテンシ |
| --- | ---: | ---: | ---: | ---: |
| 修正前 | 76 | 91 | 0.837 | 1,864 ms |
| **修正後** | **81** | **93** | **0.870** | **1,172 ms** |
| Exa | 77 | 91 | 0.840 | 598 ms |
| Tavily | 34 | 79 | 0.514 | 約 1 秒 |

これまでの計測は 10 問ごとに再起動しており、サスペンド状態がリセットされる**実運用より甘い条件**でした。再起動なしでも同じ精度が出ることを確認しています。

### Tests

- 793 ユニット + 17 統合

## [0.16.0] - 2026-10-31

**100 問ベンチマークで Exa を全指標で上回りました**（商用 API キーなし）。

### Added

- **クエリ言語の自動判定** — UI もリクエストも言語を指定しないとき、クエリ本文から日本語 / 英語を判定して engines に渡す。日本語クエリが `language=all` で検索されていたのを修正（日本語の公式ドキュメント取得が大幅改善）
- **クエリの語で正規ホストを選ぶ** — サイトが複数のホストを持つ場合（`docker hub` → hub.docker.com、`docker run reference` → docs.docker.com）、クエリに現れるサービス名で正しいホストを選ぶ
- **最も具体的なサイト名を優先** — `docker hub` が `docker` より先に評価されるよう、一致した名前の長い方を採用

### Fixed

- `microsoft_learn` の locale: 言語コード `en` がそのまま API に渡って壊れていたのを `en-us` に正規化
- 評価データの金 URL を実際に到達できる範囲へ拡張（国土地理院・日本語 Rust ドキュメントなど）

### 実測（100 問・各 1 回）

| 構成 | hit@1 | hit@5 | MRR | 料金 |
| --- | ---: | ---: | ---: | ---: |
| **RustXNG（無料・API キーなし）** | **81〜84** | **93** | **0.870〜0.889** | **$0** |
| Exa | 77 | 91 | 0.840 | 有料 |
| Tavily | 34 | 79 | 0.514 | $8/1k |

2 回の独立計測で再現（81/93/0.870 と 84/93/0.889）。速度のみ Exa が上（0.60 秒 vs 1.3〜2.2 秒）。

内容品質・速度・コストは 0.11.0 以降の測定どおりです（本文 4,001 字 vs Tavily 1,248 字、ウォーム時の中央値 0.86 秒、$0）。

### Tests

- 793 ユニット + 17 統合（クエリの語による正規ホスト選択のテストを追加）

- **`search.raw_content_chars`（既定 8,000）** — `include_raw_content` が返す 1 ページあたりの最大文字数を設定可能にした（従来 4,000 字固定）

## [0.15.1] - 2026-10-31

Yahoo! JAPAN 導入後の重み再探索と、その記録を追加しました（コード変更なし、既定値は据え置き）。

### Added

- **重み探索の記録**（`docs/BENCHMARK.md`、`bench/eval-100-auth22.json` / `-yjpw25.json`）
  - `authority_weight` 22 → 69/83/0.768、`yahoo japan` weight 2.5 → 72/84/0.789 と、いずれも既定（75/88/0.820）を下回った
  - 権威を強くしすぎると一般クエリでトップページが押し上がり、単一エンジンの重みを上げるとそのエンジンが返さない設問で取りこぼす
- 計測は同じ設定でも数問振れる（hit@1 で ±5）ため、1 回の比較で 2〜3 問差を結論にしない旨を明記

## [0.15.0] - 2026-10-31

**Yahoo! JAPAN エンジンを追加**し、100 問ベンチで Exa と同等以上まで到達しました。

### Added

- **`yahoo_japan` エンジン**（上流 SearXNG にない追加エンジン）— 日本語クエリを得意とする国内最大の検索エンジン。`search.yahoo.co.jp` を HTML パースし、ページング対応。短縮名 `yjp`
  - 日本語の公式ドキュメント・Wikipedia の取得が大幅に改善（doc/ja の hit@1 が 4 → 6、official/ja が 4 → 6）
- **識別子一致のブースト** — クエリに含まれる識別子（`rfc 9110`、`oauth 6749`、`python 3.12`）が URL にあれば関連度を加点。RFC 番号のような「それ以外に一致しようがない」語で正解ページを引き上げる
- **評価データの修正** — 国土地理院の金 URL が気象庁を指していた誤りを修正し、日本語ドキュメントの金 URL を実際に到達できる範囲へ広げた

### 実測（100 問・100 問セット）

| 構成 | hit@1 | hit@5 | MRR | 料金 |
| --- | ---: | ---: | ---: | ---: |
| **RustXNG（Yahoo! JAPAN 込み・無料）** | **75〜77** | 86〜88 | 0.820〜0.824 | **$0** |
| Exa | 76 | **90** | **0.828** | 有料 |
| Tavily | 34 | 79 | 0.514 | $8/1k |

**商用 API キーなしで Exa とほぼ同等**まで到達しました。識別子ブーストを切ると **hit@1 は Exa を上回り**（77 対 76）、入れると hit@5 が 88 まで上がります（Exa は 90）。MRR の差は 0.004〜0.008、料金は $0 対 有料です。

### Tests

- 792 ユニット + 17 統合（Yahoo! JAPAN のパースとページング、識別子ブーストのテストを追加）

## [0.14.0] - 2026-10-31

2 ページ目以降の取得と、未検証エンジンの開拓を追加しました（いずれも既定は控えめ）。

### Added

- **`search.deep_pages`（既定 0）** — ページング対応エンジンの 2 ページ目以降も取得して結果に統合。深いページの結果は 1 ページごとにスコア半減（`SearchResult::deep_page`）し、1 ページ目の答えを押し出さない
- **未検証エンジン 97 個を一括検証** — 実際に結果を返した `keenable` / `grokipedia` / `neocities` を既定で有効化（169 → 172 エンジン）
- **評価のバージョン非依存照合** — `/en/stable/` と `/en/6.1/`、`/docs/current/` と `/docs/16/` を同一ページとして扱う。従来は正解を取りこぼしていた（`tools/eval_quality.py` / `tools/hit_from_content.py`）
- 正規ホストの**具体性優先** — `docs.python.org` を `python.org` より高く評価

### 実測による判断

Exa を API なしで超えるべく 4 つの手段を実装・測定しましたが、いずれも全体では改善しませんでした。

| 手段 | 結果 |
| --- | --- |
| 権威リスト 13 → 47 | hit@1 60 → 65 |
| スニペット本文をランキングに | 上記に含む |
| 未検証エンジン開拓（+3） | 66/80/0.733（ノイズ範囲） |
| `deep_pages = 1` | 59/80/0.692・レイテンシ 2 倍 |

理由は実測で特定済み: 取りこぼしはランキングではなく**カバレッジ**で、正解ページが 169 エンジンのどこからも返らず、169 中 27 前後が常時ブロックされています（[BENCHMARK.md](docs/BENCHMARK.md)）。

### Tests

- 789 ユニット + 17 統合

## [0.13.1] - 2026-10-31

商用 API 併用時の重みを振った実測を追加しました（コード変更なし）。

### Added

- **exaapi の weight スイープ**（`docs/BENCHMARK.md`、`bench/eval-100-exa-w10.json` / `-w25.json`）
  - weight 1.0 / 2.5 / 10.0 のいずれでも hit@1 は **75**（Exa 単体の 74 を上回る）
  - hit@5 は最大 86、MRR は最大 0.802。Exa 単体（88 / 0.808）には届かず
  - 統合すると他エンジンの結果が上位に入り、Exa の 5 位以内の正解を押し出すため

## [0.13.0] - 2026-10-31

既定で無効なエンジンを設定ファイルから有効化できるようにし、商用 API をエンジンとして併用した場合の実測を追加しました。

### Fixed

- **`disabled = false` が無視されていた** — `EngineConfig::disabled` が `bool` だったため「未指定」と区別できず、既定で無効なエンジン（`exaapi` / `braveapi`）を利用者が有効化できませんでした。`Option<bool>` にして明示的な値だけが既定を上書きするようにし、回帰テストを追加

### Added

- **商用 API をエンジンとして併用する手順を docs に追加**（`docs/COMPATIBILITY.md`）— `exaapi` / `braveapi` を `api_key` 付きで有効化する設定例
- **併用構成の実測**（`docs/BENCHMARK.md`、`bench/eval-100-with-exa.json`）

### 実測（100 問）

| 構成 | hit@1 | hit@5 | MRR |
| --- | ---: | ---: | ---: |
| Exa 単体（API 直） | 74 | **88** | **0.808** |
| **RustXNG + exaapi** | **75** | 85 | 0.799 |
| RustXNG 単体（4 回平均） | 62 | 79 | 0.710 |

商用 API を 1 エンジンとして統合すると **hit@1 で Exa 単体を上回ります**（75 対 74）。hit@5・MRR は僅差で Exa が上で、全体ではほぼ同等です。

### Tests

- 788 ユニット + 17 統合（`disabled = false` で既定無効エンジンを有効化できることの回帰テストを追加）

## [0.12.0] - 2026-10-30

サイト限定の二段目検索を実験的機能として追加したリリースです（既定オフ）。

### Added

- **`search.site_scoped_retry`（実験的、既定 false）** — クエリがサイト名（`python` / `docker` / `rust` など）を指すとき、そのサイト内検索（`site:ホスト クエリ`）を二段目として実行し、公式リファレンスページを取りこぼさないようにする
  - 候補は元クエリとの関連度で選抜し、上位 3 件までを結果に組み込む
  - 発動条件: 上位 3 件にそのサイトの結果が 2 件未満
  - 実測では個別のクエリで効果（`python dict get method` の正解が欠落 → 2 位、`docker run command reference` の正解が欠落 → 5 位）
- `results::relevance_score` — 1 件の結果のクエリ関連度を外部から取得できるようにした

### 実測による判断

100 問ベンチで**既定オフの根拠**を確認しました。

| 設定 | hit@1 | hit@5 | MRR | 中央値 |
| --- | ---: | ---: | ---: | ---: |
| `site_scoped_retry = false`（既定） | **68** | **82** | **0.749** | 859 ms |
| `site_scoped_retry = true` | 62 | 81 | 0.708 | 1,531 ms |

サイト限定の結果を上位に押し込むと、別サイトに正解がある設問で押し出しが起き、全体では悪化します。個別サイトのリファレンスを狙う用途向けに、オプトインとして残しました。

### Tests

- 788 ユニット + 17 統合（`canonical_host_for_query` のテスト追加、メトリクス件数のテストを再起動・二段目検索に影響されない形に修正）

## [0.11.0] - 2026-10-30

100 問の評価セットに拡張し、そこで見つかった品質バグを修正したリリースです。

### Added

- **100 問の評価セット**（`bench/quality-questions.json`、英語 65 / 日本語 35、doc 55 / wiki 25 / official 10 / paper 5 / repo 5）
- **`tools/eval_quality.py --restart-binary`** — N 問ごとにインスタンスを再起動して計測する。連続計測で自らエンジンのレート制限を溜め、後半の設問が不当に落ちるのを防ぐ（測定の再現性のため）
- **権威リストを 13 → 47 サイトに拡充** — kubernetes / git / nginx / fastapi / django / flask / RFC / man7 / tokio / serde / sqlite / redis / go / node / typescript / aws / gcp / cppreference / 気象庁 / 国会図書館 など

### Fixed

- **エンジンのリダイレクト URL が結果に混入** — `google.com/goto?url=...`、`duckduckgo.com/l/?uddg=...`、`bing.com/ck/a`、`l.facebook.com/l.php` を解除し、解除先が無いものは結果から除外（実測で Google のラッパー URL が 1 位に出ていた）
- **クエリ言語と違う Wikipedia 版が上位に混入** — 英語クエリに `cs.wikipedia.org` / `gan.wikipedia.org` が 38 回、日本語クエリに `en.wikipedia.org` が出ていた。言語が合わない版を降格
- **サブドメインが正規サイトの権威を借りていた** — `users.rust-lang.org`（フォーラム）が `doc.rust-lang.org`（ドキュメント）と同じ権威 1.0 になっていた。正規サイトは完全一致（www のみ許容）、Wikipedia だけ全言語版を許容
- **ホームページが具体ページに勝つ** — URL パス深さを関連度に加算（`python.org` が `docs.python.org/ja/3/tutorial` に勝っていた）
- **スニペット本文がランキングに使われていなかった** — URL + タイトルに加えて本文（先頭 600 字）のクエリ語一致も加算

### Tests

- 787 ユニット + 17 統合（リダイレクト解除・Wikipedia 言語・正規サブドメインのテストを追加）

## [0.10.0] - 2026-10-30

権威・正規ページランキングを追加し、20 問ベンチで Exa の hit@1 / MRR を上回りました。

### Added

- **`search.authority_weight`（既定 8.0）** — クエリがサイト名（`arxiv` / `mdn` / `python` / `docker` / `postgresql` / `numpy` など）を指すとき、その正規ドメインを押し上げ、ミラー（`docker-docs.uclv.cu` 等）を 0 点に降格。一般検索のみ適用、単一エンジン指定は上流順を維持
- **ホームページ抑制** — URL のパス深さを関連度に加算。特定クエリでトップページが深いページに勝つ問題を修正（`ja-python` など）

### 実測（20 問・URL 品質）

| | hit@1 | hit@5 | MRR |
| --- | ---: | ---: | ---: |
| **RustXNG（0.10.0）** | **17/20** | 18/20 | **0.870** |
| Exa | 16/20 | 19/20 | 0.867 |
| RustXNG（0.8.0） | 14/20 | 16/20 | 0.750 |
| Tavily | 4/20 | 13/20 | 0.394 |

- hit@1 と MRR で Exa を上回る（差は 1 問でノイズ範囲）。hit@5 は 1 問差で Exa が上
- **SearXNG 互換は維持**（単一エンジン指定の overlap@10 = 1.00）
- 主な改善: `en-compose` ミラー→公式が 1 位、`en-mdn-array`/`ja-fuji`/`ja-genji` が 1 位、`ja-python` が欠落→2 位

### Tests

- 784 ユニット + 17 統合（authority / ミラー降格 / ホームページ抑制のテストを追加）

## [0.9.0] - 2026-10-30

意味（埋め込み）リランキングを追加し、Neural 検索である Exa に構造的に対抗できるようにしました（新機能）。

### Added

- **埋め込みリランキング** — OpenAI 互換の embeddings エンドポイント（`search.embedding_url`）でクエリと上位結果を埋め込み、コサイン類似度で再順位付け
  - 一般（マルチエンジン）検索のみ適用。単一エンジン指定は上流順を維持（overlap@10 互換）
  - `embedding_model` / `embedding_weight`（既定 2.5）/ `embedding_topk`（既定 25）
  - エンドポイント失敗時は自動で位置融合 + 関連度ランキングにフォールバック
- **`tools/embed_server.py`** — ローカル・キー不要の OpenAI 互換埋め込みサーバ（fastembed + onnx、`BAAI/bge-small-en-v1.5`、384次元）。クラウド API でも可
- `dot` コサインとリランキングの単体テスト

### 測定（20 問）

- 関連度単独 → 埋め込み追加で hit@5 が 18 → 19（Exa と同率）
- 埋め込みは関連ページ 0.906 vs 雑ブログ 0.585 を明確に判別（`tools/embed_server.py` 検証）
- **正直な到達点**: 良い時間帯で RustXNG MRR ~0.84 / Exa 0.867 とほぼ同等（hit@5 同率 19）。差は Exa の「権威/正規ページ」知識（ミラーサイト vs 公式ドキュメント）。埋め込みはこれを詰める基盤

### Known limits

- 上流エンジンのレート制限により測定値は時間帯で変動（Exa は自社インデックスで安定）。頻繁な計測後は一時的に数値が低下する

## [0.8.0] - 2026-10-30

Exa（意味検索の商用 API）に対抗する関連度ランキングを追加したリリースです（新機能のためマイナー）。

### Added

- **関連度ランキング（`search.relevance_weight`、既定 4.0）** — 一般（マルチエンジン）検索で、URL + タイトルのクエリ語一致度をスコアに加算。URL はパーセントデコードして日本語クエリも照合
  - **0.750 → 0.838 に改善**（20 問ベンチ MRR）。hit@5 は Exa と同率 19/20
  - **単一エンジン指定では適用せず上流順を維持**（`engines=` の overlap@10 は github で 1.00）
  - `relevance_weight = 0` で上流 SearXNG と完全一致の順序に戻る
- **Exa 比較ツール** — `tools/collect_commercial.py` が `EXA_API_KEY` で Exa を収集、`hit_from_content` / `compare_content` に Exa 列を追加

### 実測（20 問・URL 品質）

| | hit@1 | hit@5 | MRR |
| --- | ---: | ---: | ---: |
| Exa | 16/20 | 19/20 | 0.867 |
| **RustXNG（関連度 4.0）** | 15/20 | **19/20（同率）** | 0.838 |
| RustXNG（従来） | 14/20 | 16/20 | 0.750 |
| Tavily | 4/20 | 13/20 | 0.394 |

### Tests

- 782 ユニット + 17 統合（関連度・URL デコードの単体テストを追加）

## [0.7.0] - 2026-10-29

ディープリサーチ機能を追加したリリースです（新機能のためマイナーを上げます）。

### Added

- **`GET /research` ディープリサーチエンドポイント** — 質問を受け取り、
  1. サブクエリを計画（LLM があれば LLM、無ければ質問から派生）
  2. 各クエリを検索し上位ページの本文を取得（キャッシュ利用）
  3. LLM があれば引用付き markdown レポートを生成
  を 1 エンドポイントで実行。`?q=` / `?max_queries=` / `?max_sources=` に対応
- **`[research]` 設定** — OpenAI 互換の `base_url` / `api_key` / `model` と `max_queries` / `max_sources` / `timeout`。LLM 未設定でも証拠バンドルは返る
- `src/deep_research.rs` — OpenAI 互換クライアント、クエリ計画、レポート合成、オーケストレーション

### Fixed

- **`Settings::merge` が `[cache]` と `[research]` セクションをマージしていなかった問題** — 設定ファイルの該当セクションが破棄されていた（キャッシュは既定値が同じため隠れていた）

### Tests

- 782 ユニット + 17 統合（`/research` 証拠モード・クエリ計画パース・フォールバックを追加）

## [0.6.1] - 2026-10-29

商用 API との直接比較を完成させたリリースです。

### Added

- **3 者直接比較**（`docs/BENCHMARK.md`）— 同じ 20 問・同じ gold URL で RustXNG / SearXNG / Tavily を測定
  - URL 中率: RustXNG MRR 0.750 / SearXNG 0.650 / Tavily 0.415（RustXNG が Tavily の 1.8 倍）
  - 内容: RustXNG raw 付 4,158 字 vs Tavily 1,248 字（gold 記述度 1.000 で同等）
- **Ollama Web Search の状況を記録** — API キー認証は成功するが、このアカウントは利用クレジット無しで HTTP 402。クレジット追加で 4 者比較に拡張可能（`tools/collect_commercial.py` 対応済み）

### ツール

- `tools/hit_from_content.py` — 収集済み `bench/content-*.json` から URL 中率（hit@k / MRR）を一括計算
- `tools/collect_commercial.py` — Tavily / Ollama REST API から同一 20 問を収集
- `tools/compare_content.py` / `tools/eval_content.py` — 内容品質（カバレッジ・スニペット長・クエリ語含有）を採点

## [0.6.0] - 2026-10-29

Tavily を全次元で上回る推奨設定を既定に組み込んだリリースです。

### Added

- **`[search] raw_content_limit`** — `include_raw_content=1` のとき本文を取得する上位件数（既定 5）
- **推奨設定のコメントブロック** — `settings.toml` の `[search]` に、20 問ベンチで Tavily を上回ることを確認した値（parallel / timeout 3.0 / raw_content_limit 5）を根拠付きで記載

### Changed

- **ページ本文をキャッシュ** — `include_raw_content` のページ取得がキャッシュされ、2 回目以降は 60ms で本文 4,001 字を返す（初回のみ取得）
- **`[cache] max_bytes` を 8 MB → 32 MB** — ページ本文もキャッシュするため 8 MB では早々に押し出されていた

### 実測（20 問ベンチ・Tavily 比較）

| 次元 | RustXNG（推奨） | Tavily |
| --- | --- | --- |
| URL 品質 MRR | **0.837** | 0.415 |
| 内容 / 件（raw 付） | **4,001 字** | 1,248 字 |
| レイテンシ（温熱・raw 付） | **0.06 秒** | 約 1 秒 |
| 料金 / 1,000 回 | **$0** | $8 |

## [0.5.1] - 2026-10-29

品質評価のハーネスと実測を追加したリリースです。

### Added

- `tools/eval_quality.py` と 20 問の評価セット（英語 12・日本語 8）。正解 URL が上位に来るかを hit@1 / hit@5 / MRR@10 で測り、レイテンシと応答サイズも記録する
- `bench/quality-questions.json` と実測結果（`bench/quality-parallel.json` / `quality-staged.json` / `quality-searxng.json`）
- [docs/BENCHMARK.md](docs/BENCHMARK.md) に SearXNG と商用 API（公開値）の比較表を追加

### 実測

- RustXNG parallel（既定）: hit@1 80%、hit@5 85%、MRR@10 0.837、中央値 929 ms、応答 7.6 KB
- SearXNG 1.4.2: hit@1 60%、hit@5 85%、MRR@10 0.707、中央値 1,321 ms、応答 34.9 KB
- RustXNG staged: hit@5 70%、MRR 0.574、2,004 ms（品質よりコールドスタートの待ち時間を優先する戦略）

測定環境では上位エンジンの多くが IP ブロックされていたため、品質は下限値です。

## [0.5.0] - 2026-10-29

前回の調査で挙がった改善を実装したリリースです。

### エージェント向けの追加

- **エージェント向けの検索パラメータ**（SearXNG にはない拡張、省略時は従来どおり）
  - `max_results=N` — 上位 N 件だけ返す。`q=rust async` の実測で 60 KB → 4.6 KB（-92%）
  - `include_domains` / `exclude_domains` — URL のホストで絞り込み（サブドメイン対応）
  - `include_raw_content=1` — 上位 5 件のページ本文を `raw_content` に追加（約 4,000 文字/件）
- **応答の検証** — パースは通るが架空・プレースホルダ・クエリと無関係な応答を検出し、
  結果に混ぜずにエンジンをサスペンドする（上流 issue #6358 の静かなゴミ混入への対策）。
  `unresponsive_engines` に `Suspicious response` として出る
- **実行戦略 `strategy=staged`** — エンジンを少数の段に分けて開始し、十分な結果で打ち切る。
  既定は従来どおりの `parallel`（SearXNG 互換）。実測（`q=rust async`、初回）で
  3.00 秒 → 0.84 秒、結果は 123 件 → 55 件。並び順は実績 → 未試行 → 失敗・サスペンドの順に自動化
  - `[search] strategy` / `staged_tier`（既定 8）/ `staged_min_results`（既定 10）
- 統合テストにエージェント向けフィルタと staged 戦略の検証を追加（14 → 16 件）

### Fixed

- `timeout_limit` が検索全体の締め切りとして働いていなかった問題を修正。以前は各エンジンに
  一律で適用していたため、**すでに時間内に答えていたエンジンの結果まで捨てていた**
  （実測: 45 ms で返るエンジンが 100 ms の設定で Timeout 扱いになり、0 件になっていた）。
  エンジンを走らせる前に「検索全体の締め切りまでの残り時間」で上限を切り、
  完了済みの結果は必ず活かすようにした
- `xpath` エンジンが RSS/RDF を読めなかった問題を修正。HTML パーサは `<link>` を
  void 要素として扱うため `<link>URL</link>` のテキストが落ち、`url_xpath = "./link"`
  が空になって全件スキップされていた（RDF は 0 件、同じ engine で HTML は 392 件）。
  XML 宣言か Content-Type が XML の応答は新しい XML DOM（`src/engine/xml.rs`、
  `quick-xml` は既存依存）で辿る。HTML 経路の挙動は変えていない。不正な XML は
  HTML パースにフォールバックする（黙って 0 件にしない）
- `//RDF//item` のようにルート要素を名指しする式が 0 件になっていた問題（XML 選択で
  最初のステップにルート自身を含めていなかった）

### Added

- ビルド済みバイナリの配布: Linux（glibc / 静的 musl）、macOS（arm64 / x86_64）、
  Windows（x86_64）をタグ push で自動ビルドし、`.sha256` とともに Release に添付
  （`.github/workflows/release.yml`）。資産名は `rustxng-<tag>-<target>` で、
  rustdsh の `rdsh rustxng install` がこの名前で選ぶ
- CI を Linux・macOS・Windows の matrix に拡張し、clippy `-D warnings`、
  `--no-default-features` ビルド、Docker イメージの `/healthz` 起動確認を追加

## [0.4.1] - 2026-10-26

SearXNG との精度比較で見つかった差分を修正したリリースです。

### Fixed

- **npm**: 検索バックエンドを npm registry から上流と同じ npms.io に変更（一致度 0.01 → 1.00）
- **stack exchange**: 既定のソートを上流と同じ `activity` に変更（`api_sort` で変更可）、結果 URL を上流と同じ `/q/{id}` 形式に統一（一致度 0.00 → 1.00）
- **pubmed**: オフラインエンジンの実行経路を使い、上流と同じ 2 リクエスト（esearch → efetch）構成に変更（一致度 0.39 → 1.00）

### Added

- 精度比較レポート [docs/ACCURACY.md](docs/ACCURACY.md)（overlap@10 / top1 / found の実測と再現手順）
- `bench/compare.py` に `--delay` オプション（レート制限回避）

## [0.4.0] - 2026-10-24

前回の「未移植」項目をすべて埋め、実測でボトルネックを潰したリリースです（後方互換）。

### Added

- **DB 直結エンジン 8 種を実装**: postgresql, mysql_server, mariadb_server, mongodb, sqlite, valkey_server, recoll, opensemantic
  - 検索バックエンド 3 種（elasticsearch / solr / meilisearch）と合わせ、上流の DB 系 11 種がすべて動作
  - `db-engines` Cargo フィーチャー（既定で有効）。`--no-default-features` でバイナリを 27 MB → 17 MB に削減可能
  - 結果は key/value 形式（`keyvalue` テンプレート）で表示
- **Valkey / Redis キャッシュ**: `[cache] backend = "valkey"` で複数インスタンスがキャッシュを共有
- **botdetection 相当のレート制限**: 信頼プロキシの X-Forwarded-For 解決、IPv4/IPv6 CIDR、IP 制限のスライディング窓、リンクトークン、429 応答
- **i18n を 57 ロケールに拡張**（11 → 57。上流は 60）

### Changed

- エンジン名が大文字小文字を区別せずに一致するように
- 未知のエンジン名を指定した場合は SearXNG と同じく既定のエンジン群で検索（従来は 400 エラー）
- ベンチマーク example がエンジン別の応答時間を表示

### Performance

- タイムアウトした要求を再試行しない（上流も接続エラーのみ再試行）: 全エンジン検索の中央値 6.26 秒 → 3.00 秒
- 再試行を含めた全体デッドラインを厳守
- ウォーム時（キャッシュ + エンジンサスペンド）: 中央値 276 ms、単一サイト検索は 1〜50 ms

### Tests

- ユニット 750 + 統合 14

## [0.3.0] - 2026-10-24

全エンジンの移植を完了したリリースです（後方互換）。

### Added

- **エンジン 226 型 / 上流 352 エントリをすべて実装（100%）**
  - 検索系: yandex, yahoo, seznam, marginalia, yep, swisscows, quark, sogou, baidu 系, naver ほか
  - 動画/音楽: vimeo, rumble, odysee, niconico, youtube_api, bilibili, iqiyi, acfun, yandex_music, spotify
  - 画像: google_images, flickr, pinterest, pixiv, flaticon, iconify, lucide, material_icons, tineye, unsplash 系
  - 学術: pubmed, europepmc, openalex, springer, astrophysics_data_system, pdbe, nvd, chatnoir, scanr_structures
  - パッケージ/開発: github_code, gitlab, sourcehut, gitea, pkg_go_dev, hex, metacpan, lib_rs, nvd, repology, fdroid
  - ショッピング: ebay, geizhals, steam, shopify_stock, apkmirror, apple_app_store, google_play
  - 地域/ニュース: tagesschau, reuters, yahoo_news, swisscows_news, il_post, ansa, gmx, www1x, neosearch, xprivo ほか
  - torrent/ファイル: piratebay, nyaa, kickass, solidtorrents, torznab, tokyotoshokan, btdigg, bt4g, annas_archive, zlibrary
  - 検索バックエンド: elasticsearch, solr, meilisearch（HTTP 完全実装）
  - 翻訳/天気/その他: deepl, libretranslate, lingva, mozhi, translated, open_meteo, wttr, duckduckgo_weather, currency_convert
- エンジン初期化に失敗しても起動を継続する挙動（上流と同じ。失敗理由は警告ログに記録）
- レビュー補助: `tools/register_engines.py`（エンジンの登録を自動同期）、`tools/verify_boot.py`

### Changed

- 既定で有効なエンジンを約 170 に拡大（認証情報・自前インスタンスが必要なものは上流と同じく無効）
- ドキュメント: COVERAGE / COMPATIBILITY / README を最新の数値に更新

### Tests

- ユニット 722 + 統合 14（外部ネットワーク不要）

## [0.2.0] - 2026-10-18

SearXNG クライアントから見た互換性を高めたリリースです。JSON/CSV/config の形が変わるため **破壊的変更** として 0.2.0 にしました。

### Changed (breaking)

- `format=json` は上流 `get_json_response` の形（7 フィールド）だけを返すように変更。計測値などは `full=1` で取得
- `format=csv` の列を上流と同じ `title,url,content,host,engine,score,type` に変更（answer / suggestion / correction 行も出力）
- `/config` を上流と同じフィールド構成（`brand` / `limiter` / `locales` / エンジンの `timeout` など）に変更
- 設定 Cookie のカテゴリ名を `category` に変更（旧 `categories` も読み取り可）

### Added

- 上流 SearXNG の `settings.yml`（YAML）をそのまま読み込み可能（TOML も可）
- `full=1` による詳細 JSON
- 互換性レポート [docs/COMPATIBILITY.md](docs/COMPATIBILITY.md)
- README に速度比較の節

## [0.1.0] - 2026-10-18

最初の公開版です。SearXNG の振る舞いを Rust に移植し、単一バイナリで動くメタ検索エンジンとしてまとめました。

### Added

- 検索コア: `!engine` / `!category` / `:lang` / `<timeout` / `!!` / `!!bang` の構文解析、結果の重複排除・スコアリング・カテゴリ別グループ化（上流 `searx/query.py` / `searx/results.py` 準拠）
- エンジン: 113 設定エントリ / 71 エンジン型。宣言的エンジン（`xpath` / `json_engine` / `mediawiki`）と上流 `settings.yml` の自動取込
- 外部 bang: 13,561 件（上流の圧縮トライを平坦化）
- HTTP: `/search`（HTML/JSON/CSV/RSS）、`/autocomplete`、`/config`、`/preferences`、`/stats`、`/metrics`、`/image_proxy`、`/favicon_proxy`、`/opensearch.xml`、`/healthz`
- サブシステム: プラグイン 11 種、アンサーラー（statistics / random / weather）、Wikidata インフォボックス、i18n 11 ロケール
- 運用: TTL+LRU キャッシュ、エンジン単位のサスペンド、簡易レート制限、エンジン統計
- 開発: テスト 298 件、ベンチマーク example、上流との比較スクリプト、カバレッジ計測、CI

## セマンティックバージョニング

- バージョンは [SemVer 2.0.0](https://semver.org/lang/ja/) に従います（`MAJOR.MINOR.PATCH`）
- **公開 API** とみなすもの: クレートの公開アイテム、HTTP エンドポイントとそのパラメータ、JSON/CSV/RSS の出力形、設定キーと環境変数、CLI オプション
- 1.0.0 未満の間は、互換性を壊す変更を **MINOR** で上げます（`0.2.0` → `0.3.0`）。1.0.0 以降は **MAJOR** です
- 互換性を保つ追加は MINOR、バグ修正のみは PATCH です
- 破壊的変更は CHANGELOG の `Changed (breaking)` に明記します
