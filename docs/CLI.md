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
| `--profile <NAME>` | built-in provider set: `standard` (default), `full`, `clean` |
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

- `standard` — keyless providers that allow automated use (default).
- `full` — standard plus shipped web/HTML scrapers and optional BYOK API
  providers (key-gated APIs are skipped at startup when unset; operator terms,
  rate limits, and charges apply).
- `clean` — your own crawl and Wikipedia-dump indexes only; zero external
  search engines. Requests that read a URL (such as `/scrape`, MCP `read_page`
  or `research` page reads) still fetch it. `/readyz` reports not ready without
  a local index.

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
