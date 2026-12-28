<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="static/logo-wordmark-light.png">
    <img src="static/logo-wordmark.png" alt="RustXNG" width="340">
  </picture>
</h1>

<p align="center">
  Rust 기반 셀프 호스팅 메타 검색 및 웹 추출 서버. 단일 바이너리로 HTTP API, 웹 UI, MCP를 제공합니다.
</p>

<p align="center">
  <a href="README.md">English</a> · <a href="README.ja.md">日本語</a> · <a href="https://xng.sahen.site/">웹사이트</a> · <a href="docs/README.md">문서</a> · <a href="https://github.com/RustXNG/RustXNG/releases">Releases</a>
</p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="static/screenshot-dark.png">
    <img src="static/screenshot-light.png" alt="rust programming language 검색에 대한 RustXNG 결과 화면 (mwmbl, local_index, wiby 통합)" width="820">
  </picture>
</p>

```bash
cargo install rustxng --locked
rustxng setup        # standard / full 선택 (AI·자동화용: --profile standard|full --json)
# 이어서 `rustxng setup`이 출력하는 실행 명령을 실행하세요 (예: `rustxng --profile standard`)
```

API 키나 외부 색인은 필요하지 않습니다. 기본적으로 `http://127.0.0.1:29483/`에 바인딩됩니다. 배포 바이너리와 Docker는 [설치](#설치)를 참고하세요.

### AI 설정 프롬프트

AI 코딩 어시스턴트에 아래 프롬프트를 붙여 넣어 RustXNG를 자동으로 설치하고 구성할 수 있습니다:

```text
docs/AGENT-SETUP.md를 따라 이 환경에 RustXNG (https://github.com/RustXNG/RustXNG)를 설치하고 구성해 주세요.
1. 실행 중인 RustXNG 서비스(http://127.0.0.1:29483/healthz 및 /config)나 설치된 바이너리(`rustxng --version`)를 먼저 확인하고, 없으면 `cargo install rustxng --locked` 또는 SHA-256 검증을 거친 릴리스 바이너리로 설치해 주세요.
2. 먼저 `standard`(기본값: API 키 불필요, 45개 항목)와 `full`(`standard` + Exa, Perplexity, Tavily, Serper, Firecrawl 등 선택형 BYOK API; 키 미설정 시 자동 건너뜀, 제공자 약관 적용) 중 어떤 프로필을 사용할지 물어봐 주세요.
3. 선택한 프로필로 `rustxng setup --profile <standard|full> --json`을 실행해 준비 상태(ready), 실행 명령, MCP 설정을 확인해 주세요.
4. MCP(`rustxng mcp --profile <선택값>`)를 구성하거나 로컬 HTTP 서버(`127.0.0.1:29483`)를 시작하고 `/readyz`와 소규모 JSON `/search` 요청으로 검증한 뒤 활성 프로필과 엔드포인트를 보고해 주세요.
```

## 사용 예

### 검색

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
    res = client.search("tokio runtime", language="ko", max_results=5)
    for item in res.results:
        print(item.title, item.url)
```

#### TypeScript ([`sdk/typescript`](sdk/typescript/README.md))

```ts
import { RustXNGClient } from "rustxng";

const client = new RustXNGClient({ baseUrl: "http://127.0.0.1:29483" });
const res = await client.search("tokio runtime", { language: "ko" });
console.log(res.results.map((r) => [r.title, r.url]));
```

</details>

<details>
<summary><b>추출 예</b> (<code>GET /scrape</code>)</summary>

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
<summary><b>조사 예</b> (<code>GET /research</code>, SSE / NDJSON 스트림)</summary>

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

위 JSON 및 SSE 출력은 생략된 예시입니다.

## MCP

stdio 설정 예:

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

읽기 전용 도구 4개를 제공합니다.

| 도구 | 동작 |
| --- | --- |
| `search` | 순위순 최대 10개(기본 5개), 발췌문 500자 제한. `explain: true`로 점수 내역 포함. |
| `read_page` | 같은 세션의 `search`가 반환한 URL 본문 읽기(기본 4,000자, 최대 20,000자). `query`로 관련 구절 최대 3개 선택. |
| `scrape_page` | `search`가 반환한 URL의 Markdown, 메타데이터, 링크, 레코드, 핑거프린트 반환. |
| `research` | 다중 쿼리 검색, 본문 읽기, 중복 제거를 수행하며 `depth >= 2`에서 근거 포함. |

MCP `initialize`의 `instructions`는 활성 프로필과 실제로 응답 가능한 검색원으로 시작합니다(예: `Profile: clean. External engines: not used (local-only); local indexes: none.`).

<details>
<summary>HTTP 전송, 토큰 예산, 안전 제한</summary>

`http://127.0.0.1:29483/mcp`에서 Streamable HTTP를 활성화하는 경우:

```toml
[mcp]
http = true
auth_token = "change-me"
```

루프백 밖에 공개할 때는 `mcp.auth_token`(`Authorization: Bearer <token>`)을 설정하거나 인증 프록시 뒤에 두고, `mcp.allowed_hosts`로 허용 `Host` 헤더를 제한하세요.

`search`, `read_page`, `scrape_page`는 `max_payload_chars`와 `max_payload_bytes`를 받습니다. `tokenizer`(`cl100k_base` 또는 `o200k_base`)와 `max_payload_tokens`를 함께 지정하면 직렬화된 `structuredContent` 토큰 수를 제한합니다(JSON-RPC 외피 제외). `research`는 `max_tokens`를 사용하며 `max_payload_*`를 거부합니다. 자세한 내용은 [docs/AGENT-OUTPUT.md](docs/AGENT-OUTPUT.md)를 참고하세요.

요청 시 대상 주소와 리디렉션마다 비공용 IP를 검사하고 `robots.txt`(RFC 9309)를 따릅니다. MCP는 같은 세션의 `search`가 반환한 URL만 읽을 수 있습니다. 반환된 페이지 텍스트는 신뢰할 수 없는 외부 데이터로 취급하세요.

</details>

## 설치

- **바이너리:** [Releases](https://github.com/RustXNG/RustXNG/releases)(Linux, macOS, Windows). 실행 전에 `.sha256` 체크섬을 확인하세요.
- **Cargo**(Rust 1.89 이상, C 빌드 도구): `cargo install rustxng --locked`. PostgreSQL, MySQL, MariaDB, SQLite, MongoDB, Valkey를 쓰려면 `--features db-engines`를 추가하세요([docs/LIGHTWEIGHT.md](docs/LIGHTWEIGHT.md)).
- **Docker**(Linux AMD64 / ARM64, [GHCR](https://github.com/orgs/RustXNG/packages/container/package/rustxng)):

  <!-- x-release-please-start-version -->
  안정 버전은 `latest`, 버전 고정은 `ghcr.io/rustxng/rustxng:1.6.1`처럼 지정하세요.
  <!-- x-release-please-end -->

  ```bash
  docker run --rm -p 127.0.0.1:29483:29483 \
    ghcr.io/rustxng/rustxng:latest \
    --bind 0.0.0.0 --port 29483
  ```

확인:

```bash
curl --fail http://127.0.0.1:29483/healthz
curl --fail --get 'http://127.0.0.1:29483/search' \
  --data-urlencode 'q=tokio runtime documentation' -d format=json -d max_results=5
```

`/healthz`는 프로세스 응답만 확인합니다. 결과 반환 여부는 `/search`로 확인하세요.

## 프로필

`--profile`로 검색원 구성을 선택합니다(기본값: `standard`).

| 프로필 | 명령 | 검색원 | 외부 검색 |
| --- | --- | --- | --- |
| `standard` | `rustxng` | 키 없는 항목 45개(문서화된 API·RSS·JSON 외부 43개 + 내장 공식 문서 카탈로그·식별자 리졸버 로컬 2개)와 로컬 색인. | 있음 |
| `clean` | `rustxng --profile clean` | 크롤 색인(`rustxng-index`)과 Wikipedia 덤프 색인(`rustxng-wikidump`)만 사용. | 없음 |
| `full` | `rustxng --profile full` | `standard`의 모든 검색원에 이용 조건을 검토한 선택적 BYOK/API 검색원을 추가(예: `EXA_API_KEY` 설정 시 유료 Exa Search). 금지되거나 미검토된 HTML 스크레이퍼는 기본으로 활성화되지 않습니다. | 있음 |

`full`은 제공자 약관을 우회하지 않습니다. 허가된 검색원만 활성화하세요. `clean`은 외부 검색 요청을 보내지 않지만 명시적 본문 가져오기는 외부 통신을 발생시킵니다. [docs/PROVIDERS.md](docs/PROVIDERS.md) · [docs/CLEAN-PROFILE.md](docs/CLEAN-PROFILE.md).

### 웹 화면의 검색 프로필

**Preferences → Search profile**에서 여섯 분야의 우선순위를 각각 조절할 수 있습니다. 예를 들어 기술과 학술 자료를 우선하고 뉴스 순위를 낮추면서 MIT로 표시된 항목을 우대할 수 있습니다. 검색원이 항목별로 명시한 라이선스가 일치할 때만 가점을 줍니다. 상위 12개 결과 안에서 최대 두 자리까지 이동합니다. API와 검색 엔진 하나를 지정한 검색은 원래 순서를 유지합니다.

**Learn from recent result topics**는 기본적으로 꺼져 있습니다. 켜면 정렬 전 상위 5개 결과에서 분야별 가중치 6개를 계산하고 브라우저가 유효 기간 30일인 쿠키로 전송합니다. 오래된 검색의 영향은 점차 줄어듭니다. 이 쿠키에는 검색어, URL, 클릭 기록이 없습니다. **Clear learned weights on save**를 선택하거나 자동 학습을 끄고 저장하면 가중치가 삭제됩니다.

## HTTP API

| 엔드포인트 | 설명 |
| --- | --- |
| `GET /search` | 통합 결과를 JSON, CSV, RSS, HTML로 반환 |
| `GET` / `POST /scrape` | 단일/배치 페이지를 Markdown, 링크, 레코드, 메타데이터로 반환 |
| `GET /crawl` | `robots.txt`와 지연을 지키는 제한된 너비 우선 크롤 |
| `GET /map` | 사이트맵과 시드 링크에서 URL 목록 추출 |
| `GET /extract` | JSON-LD, 정의 목록, 표 레코드 추출 |
| `GET` / `POST /research` | 다단계 근거 기반 리서치(SSE / NDJSON) |
| `POST /mcp` | MCP Streamable HTTP 전송(`mcp.http = true`) |
| `GET /healthz`, `/readyz` | 생존 및 준비 상태(검색원 없음 시 `503`) |
| `GET /stats`, `/metrics` | 런타임 지표 |

SDK: [Rust(`RustXngClient`)](src/client.rs) · [Python](sdk/python/README.md) · [TypeScript](sdk/typescript/README.md) · [에이전트 예제](examples/agent/README.md)

<details>
<summary>검색 매개변수, 설정, 운영</summary>

### 주요 `/search` 매개변수

- `max_results`(1~200): 반환 개수 제한(생략 시 수집 전체).
- `language`, `accept_language`, `time_range`: 언어·기간 힌트(제공자 지원 의존).
- `engines`, `include_domains`, `exclude_domains`: 검색원·호스트 필터. `strict_engines=1`은 알 수 없는 검색원 이름을 오류로 반환합니다(기본값은 SearXNG 호환 대체).
- `explain=1`: JSON 응답에 `score_breakdown`과 `query_understanding` 추가.
- `include_raw_content=1`: 본문과 `raw_content_status`, `raw_content_error` 포함(상한 `raw_content_max_bytes`: 기본 4 MiB, 최대 32 MiB). PDF 추출에는 Poppler(`pdftotext`), 스캔 PDF에는 OCR, JS 페이지에는 선택 사항인 [Firefox 렌더러](tools/page-renderer/README.md)가 필요합니다.

호스트 다양성(`search.max_results_per_domain`)과 전체 스키마는 [docs/CONTENT-API.md](docs/CONTENT-API.md), [docs/RANKING-QUALITY.md](docs/RANKING-QUALITY.md), [docs/openapi.yaml](docs/openapi.yaml)을 참고하세요.

### 설정 및 사전 점검

기본 설정은 바이너리에 내장되어 있습니다. TOML 파일에는 변경할 항목만 작성하세요.

```toml
[server]
idle_timeout = 600
```

```bash
rustxng --config my-settings.toml
```

- `rustxng --check-config`: 소켓을 열지 않고 설정 검증 및 엔진 빌드 확인.
- `rustxng --check-engines`: 활성화된 검색원 1회 점검(`--json`, `--query`, `--timeout`). 차단 표시는 상류 제공자 상태입니다.
- `--check-update` / `--update`: 배포 바이너리 업데이트 확인 및 갱신.
- `SIGTERM` 및 Ctrl-C 시 진행 중인 요청 완료 후 종료합니다.

</details>

## 벤치마크

개발자 한 명의 환경에서 측정한 참조 페이지 검색률 기록입니다(생성 답변 정확도가 아님).

| 프로필 | 데이터셋 | 점수 | 비고 |
| --- | --- | --- | --- |
| `standard` | 기술 문서 100문항 ([11월 5일 기록](docs/ISSUE-RESOLUTION-2026-11-05.md)) | 67–69 / 100 Hit@5 | 권한 검토 전 84/100 |
| `clean` | SealQA 254문항 ([측정 기록](docs/CLEAN-PROFILE.md)) | 85 / 254 Hit@10 (중앙값 42.7 ms) | 로컬 색인 전용 |

데이터셋이 달라 상호 비교나 단일 색인 API(Exa / Tavily 등)와의 직접 비교는 불가능합니다. 재현 절차는 [docs/BENCHMARK.md](docs/BENCHMARK.md)에 있습니다.

주석: 기술 문서 100문항의 정답 페이지는 내장 문서 카탈로그가 다루는 공식 문서 사이트(로컬 색인을 만든 경우 그 시드도)와 겹쳐 RustXNG 자체 검색원에 유리하게 작용합니다. 유의점은 [구성별 비교 기록](docs/COMPARISON-2026-11-04.md)을 참고하세요.

### MCP compact 형식과 원시 HTTP JSON 비교

저장된 100문항·1,000개 URL을 모두 유지한 중앙값(JSON-RPC 외피 제외, [summary.json](bench/results/issue-resolution-2026-11-05/summary.json)):

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="static/mcp-payload-dark.png">
    <img src="static/mcp-payload-light.png" alt="MCP compact 형식(6,433 B, cl100k_base 1,542 tok)과 원시 HTTP JSON(9,978 B, 2,429 tok)의 비교 막대그래프." width="720">
  </picture>
</p>

## 문서

| 시작 | 레퍼런스 | 색인 및 제공자 | 운영 및 프로젝트 |
| --- | --- | --- | --- |
| [문서 색인](docs/README.md) | [CLI](docs/CLI.md) | [로컬 색인](docs/LOCAL-INDEX.md) | [아키텍처](docs/ARCHITECTURE.md) |
| [에이전트 설치](docs/AGENT-SETUP.md) | [콘텐츠 API](docs/CONTENT-API.md) | [Wikipedia 색인](docs/WIKIPEDIA-INDEX.md) | [운영 가이드](docs/OPERATIONS.md) |
| [출력 계약](docs/AGENT-OUTPUT.md) | [OpenAPI 스펙](docs/openapi.yaml) | [제공자 약관](docs/PROVIDERS.md) | [안정성](docs/STABILITY.md) · [마이그레이션](docs/MIGRATION.md) |
| [배포 키트](deploy/README.md) | [SearXNG 호환](docs/COMPATIBILITY.md) | [벤치마크](docs/BENCHMARK.md) | [보안](SECURITY.md) · [기여](CONTRIBUTING.md) |

## 라이선스

[AGPL-3.0-or-later](LICENSE). SearXNG의 설계와 엔진 동작을 기반으로 하며, 출처 표시는 [NOTICE](NOTICE)에 남아 있습니다. 이 코드 라이선스는 외부 검색 제공자의 데이터 수집·재배포를 허용하지 않습니다.

[Issues](https://github.com/RustXNG/RustXNG/issues) · [Discussions](https://github.com/RustXNG/RustXNG/discussions) · [GOVERNANCE.md](GOVERNANCE.md) · [MAINTAINERS.md](MAINTAINERS.md)
