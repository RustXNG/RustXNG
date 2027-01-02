# CLI reference

Platform downloads on GitHub Releases contain the `rustxng` server.
`cargo install rustxng --locked` and the official container images provide
all three binaries.

| Binary | Purpose |
| --- | --- |
| `rustxng` | the metasearch server (web UI + JSON API + optional MCP) |
| `rustxng-index` | build and maintain local Tantivy indexes |
| `rustxng-wikidump` | build a Wikipedia-dump index |

## rustxng

```text
rustxng [OPTIONS]
rustxng --check-engines [--profile NAME] [--query TEXT] [--timeout SECS] [--json]
rustxng mcp [--profile NAME] [--config FILE]     serve MCP tools on stdin/stdout
```

| Flag | Meaning |
| --- | --- |
| `--profile <NAME>` | built-in provider set (`default` or `clean`) |
| `-c`, `--config <FILE>` | settings file laid over the profile (default: `$SEARXNG_SETTINGS_PATH`) |
| `-b`, `--bind <ADDRESS>` | listen address (default: `server.bind_address`, loopback by default) |
| `-p`, `--port <PORT>` | listen port (default: `server.port`, 29483) |
| `--check-config` | validate settings, build engines, print readiness JSON including `engine_status`; opens no socket |
| `--check-engines` | probe every enabled engine once; exit code stays 0 unless the profile cannot be built |
| `--query <TEXT>` | query used by `--check-engines` (default: `rust`) |
| `--timeout <SECS>` | per-engine deadline for `--check-engines` (default: 5) |
| `--json` | print the `--check-engines` report as JSON |
| `--check-update` | check the latest official release |
| `--update` | download, verify and install the latest release |
| `-v`, `--version` | print the version |
| `-h`, `--help` | print help |

Pass the listen address as `--bind 127.0.0.1`. `--config`, `--profile`,
`--bind`, `--port`, `--query`, and `--timeout` also accept the `--flag=value`
form.

### Profiles

- `default` — the unified engine list, including optional providers that
  require API keys. `standard`, `normal` and `full` are aliases.
- `clean` — local search using your own indexes and optionally the
  [built-in references](LOCAL-INDEX.md). Requests that read a URL (such as
  `/scrape`, MCP `read_page` or `research` page reads) still fetch it.

### Online search without provider keys

From the repository root, run
`rustxng --profile default --config settings.keyless.toml`.
The [configuration](../settings.keyless.toml) replaces the engine list,
excludes both Exa adapters and uses public search services alongside the
built-in catalog, identifier resolver and any local indexes. Queries leave
the machine. This enables Keenable's public endpoint. Check
[provider terms and quotas](PROVIDERS.md) before use. No model server is needed.

For ordinary parallel web searches, `accept_single_web_page` lets the grace
period start with ten distinct eligible web URLs even if only one provider
responds. A higher `staged_min_results` still applies. The option defaults
to false. When enabled, MDN alone cannot end a general search while a web
provider is still pending. The 1.6-second search deadline takes precedence
over longer engine timeouts unless the request overrides the deadline.
Outside official-site searches, `host_probe_wait_ms` caps the
extra wait for host checks at 15 ms here. It cannot extend the built-in
90 ms or 160 ms waits. Shorter waits can omit late results.

For a shorter search budget, run
`rustxng --profile default --config settings.keyless-fast.toml`.
This [variant](../settings.keyless-fast.toml) omits Mwmbl, leaving Keenable
as the only general web provider. The search deadline is 540 ms. Ranking,
serialization and transport can add time. Repeated failures can open the circuit for
30 seconds to 10 minutes, leaving no general web results during that time.
See the [keyless evaluation archive](../bench/results/v2-keyless-2027-01-02/README.md).

In bounded parallel searches, `web_drained_grace_ms` caps the remaining wait
once all general web providers have finished without a multi-provider quorum.
The fast variant sets this cap to 28 ms. The default and maximum are 80 ms.
The shorter cap requires an armed early stop and at least six distinct eligible
web URLs or the configured result target, whichever is higher. It skips
navigation, science-gated searches and pending Wikipedia answers for factual
or explicit Wikipedia queries. The overall search deadline still applies.

All profiles now keep the Wikipedia wait for recognized factual questions
until an article arrives, the relevant engines finish or the wait expires.
An empty final Wikipedia reply also releases this wait for explicit requests.

The fast variant sets `ban_time_on_fail` to one second across all providers.
For errors without a dedicated policy, the second failure of the same kind
since the last success triggers a two-second pause. Further failures increase
that pause up to 120 seconds. This can retry sooner after network errors,
HTTP 5xx or a challenge page returned as HTTP 200. Suspicious results are
still discarded. Dedicated backoffs for rate limits, access denials and
recognized CAPTCHAs remain unchanged.

### Local ranking with public web search

Run `rustxng --profile default --config settings.keyless-local.toml`.
This [profile](../settings.keyless-local.toml) uses the same 11 keyless
sources as the fast configuration. Ranking,
identifier resolution and reference matching run locally. **Search queries
leave the machine.** For offline search use the clean profile with
[local references](LOCAL-INDEX.md). No external model is required.

The local profile sets `web_soft_limit_ms` to 480 and the hard provider
budget to 800 ms. For general bounded parallel search, only a pending
general web provider can use the reserve. The soft limit applies once
an eligible web URL arrives or all general web providers finish. Other
early-stop rules and individual engine timeouts can still finish a search
sooner. An explicit request deadline disables this split. The setting
defaults to zero, which keeps the original single budget.

Three optional settings default to false.

- `snippet_hosts` can restore a missing `www.` prefix for Keenable results
  when a snippet cites the HTTPS host. Evidence requires a self-link, a
  parent site's link to its subdomain or two distinct source sites. The site
  grouping uses a suffix heuristic. A cached host decision takes priority.
- `cited_landing_pages` can add one section link on a host present in
  Keenable results for general, first-page searches. Two external sites must
  link to that section and a link label must match a query token. The result
  is labeled `cited link` and shares a ranking vote with Keenable. Links
  inferred from snippets are unverified and never seed the shared host cache.
  Both options are inactive when domain filters or raw content are requested.
- `defer_repeated_title_suspension` still rejects repeated titles and
  records the failure. If most titles mention a query term, the third such
  rejection since the last success triggers suspension. Other failure
  backoffs use the standard settings, including the five-second multiplier.
  The circuit breaker and dedicated limits remain in effect.

See the [keyless evaluation archive](../bench/results/v2-keyless-2027-01-02/README.md)
for coverage, failures and timing.

### Environment variables

| Variable | Effect |
| --- | --- |
| `RUSTXNG_PROFILE` | default profile |
| `SEARXNG_SETTINGS_PATH` | default settings file |
| `SEARXNG_BIND_ADDRESS`, `SEARXNG_PORT` | default bind/port |
| `SEARXNG_SECRET` | `server.secret_key` |
| `SEARXNG_BASE_URL` | public base URL |
| `SEARXNG_DEBUG` | debug logging |
| `SEARXNG_ENABLE_METRICS` | `general.enable_metrics` |
| `SEARXNG_SEARCH_DEFAULT_LANG` | default search language (accepted by settings loader; not listed in `--help`) |
| `RUSTXNG_IDLE_TIMEOUT` | exit after this many idle seconds (0 = never; accepted at runtime, not listed in `--help`) |
| `RUST_LOG` | tracing filter |

### Exit codes (rustxng)

| Code | Meaning |
| --- | --- |
| 0 | success (including `--check-engines` probes that failed; those are reported in the output) |
| 1 | unreadable or invalid settings, startup failure, or update/install failure |
| 2 | CLI usage error (unknown flag, missing argument, or invalid profile) |

## rustxng-index

```text
rustxng-index <command> [options]
```

| Command | Purpose |
| --- | --- |
| `crawl` | crawl seeds (or a `--plan` schedule, `--due` for due sites only) into `--out DIR` |
| `search` | query an index: `rustxng-index search --index DIR [--limit N] QUERY...` |
| `stats` | print index statistics JSON |
| `schedule` | print the recorded crawl schedule state |
| `verify` | check the index, print a JSON report; non-zero exit when not ok |
| `compact` | merge all segments into one, print a JSON report |
| `backup` | copy the last commit + manifest into a backup dir |
| `restore` | replace the index with a verified backup |
| `migrate` | rebuild an older-schema index to the current schema |
| `upsert-url` / `delete-url` | index/remove a single document |
| `import` | add or replace pages from a JSONL file in one commit |
| `embed` | write `<index>/vectors.bin` from an embeddings endpoint |

Selected `crawl` flags:

| Flag | Default | Meaning |
| --- | --- | --- |
| `--seeds FILE` | — | seed URLs, one per line (required without `--plan`) |
| `--plan FILE` / `--due` | — | TOML schedule; `--due` crawls only sites whose turn it is |
| `--out DIR` / `--index DIR` | `index-data` | index directory |
| `--max-pages N` | 500 | stop after N pages |
| `--max-depth N` | 2 | link levels to follow |
| `--max-per-host N` | 2000 | pages per host |
| `--max-queue N` | 10000 | pending URL frontier |
| `--max-sitemaps N` | 64 | sitemap documents per origin |
| `--delay-ms N` | 1000 | pause between requests to one host |
| `--workers N` | 4 | download threads |
| `--contact TEXT` | — | mail address or URL announced in the user agent |
| `--sitemaps` / `--auto-sitemaps` | off | read/discover sitemaps |
| `--resume` / `--checkpoint-interval N` | off / 50 | frontier checkpoints |
| `--within-seed-path` | off | stay under the seeds' directories |
| `--skip-indexed` | off | skip sitemap URLs the index already holds |
| `--since RFC3339` | — | refetch only documents indexed before this instant (needs sitemaps) |
| `--prune-missing` (+`--scope PREFIX`, `--dry-run`) | off | delete in-scope documents this run never visited |

`embed` flags: `--embedding-url`, `--embedding-model`, `--embedding-api-key`
(or `RUSTXNG_EMBEDDING_API_KEY`), `--allow-private-embedding-url`,
`--batch-size N` (default 64), `--index DIR`.

### Exit codes (rustxng-index)

| Code | Meaning |
| --- | --- |
| 0 | success |
| 1 | crawl had site failures, the write lock was taken by another run, or `verify` found the index not ok |
| 2 | usage error (unknown command/flag, missing required option) |

## rustxng-wikidump

```text
rustxng-wikidump --index DIR --base-url URL [--parallel 3] [--max-chars 800]
                 [--min-bytes 1500] [--limit-parts N] [--wiki en]
```

`--base-url` is a Wikimedia dump directory (for example
`https://ftp.acc.umu.se/mirror/wikimedia.org/dumps/enwiki/20261001/`). It lists
the multistream part files in process over HTTP and libbzip2, downloads `--parallel` (1–4) at a time,
and indexes article lead sections of at least `--min-bytes` bytes, at most
`--max-chars` characters each. Exit codes: 0 success, 1 runtime failure,
2 usage error.

See [LOCAL-INDEX.md](LOCAL-INDEX.md) and [WIKIPEDIA-INDEX.md](WIKIPEDIA-INDEX.md)
for index operations in detail, and [OPERATIONS.md](OPERATIONS.md) for the
backup/restore/verify/compact/migrate runbook.
