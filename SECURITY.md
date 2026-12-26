# Security

## Private reporting

Please report vulnerabilities through [GitHub private vulnerability reporting](https://github.com/RustXNG/RustXNG/security/advisories/new),
not a public Issue or Discussion. This feature is enabled for the repository.
Include the affected version, configuration, minimal reproduction and expected impact, without real credentials or private data.
The owner coordinates investigation and disclosure; no response-time guarantee is currently offered.

## Current limitations

RustXNG retrieves untrusted upstream information. Local hosting and a successful health check do not establish safety.
The [2026-11-02 audit](docs/AUDIT-2026-11-02.md) records findings against commit fef998b, including DNS/IPv6/redirect
SSRF gaps, unsafe result URL schemes, response-size limits, cache identity and research API resource limits.
Read that report and the current fixes before exposing the service or enabling untrusted page fetching.

Bind local-agent services to loopback; publish container ports with an explicit host IP.
`/mcp` validates both `Host` (via `mcp.allowed_hosts`, defaulting to loopback authorities) and
`Origin` to block DNS-rebinding attacks from browsers. Non-MCP HTTP endpoints (`/search`,
`/scrape`, `/crawl`, `/map`, `/extract`, `/research`, `/config`, `/stats`, `/metrics`, etc.)
do **not** enforce `Host` or `Origin` allowlisting by themselves; rely on loopback binding
for local use, and configure your reverse proxy to allowlist expected `Host` headers (and reject
unexpected origins or untrusted `X-Forwarded-For` headers) for any networked deployment.
The engine timeout and suspension mechanisms are availability controls, not complete SSRF or memory-exhaustion defenses.
An authenticated proxy is not automatically a safe resolver for untrusted destinations.

## Untrusted destination checks

Page reads (MCP `read_page`, search raw content and research), images and favicons
use a direct-only client with URL checks on every redirect. DNS is resolved once
per connection; non-global addresses are dropped and only the global ones reach
the connector, and an answer with no global address at all is refused.
The connector uses those checked addresses. Private configured engine endpoints
do not grant exceptions to page or media fetching. IPv4, IPv6, mapped addresses,
NAT64 and 6to4 destinations are checked. Proxies, including environment proxies,
disable these reads because remote DNS cannot be validated by this client.
Administrators should also enforce network egress restrictions for their deployment;
application checks cannot control local routing or custom address translation.

Engine requests use a separate client because an engine may legitimately be
self-hosted. It applies the same per-hop rule: a redirect may stay on the
engine's own origin (same scheme, host and port), and every other target has to
be a public http(s) URL whose DNS answer contains at least one global address;
non-global addresses in that answer are not connected to.
On direct connections, only configured engine hosts are exempt from that
address rule. A proxy selected by the engine, outgoing settings or environment
may resolve to a private address. This trust applies only to the connection
to the proxy. Direct requests, including `NO_PROXY` matches, still use the
validating resolver. Proxied engine requests allow only same-origin redirects.
Use a trusted proxy that enforces destination restrictions.

Decoded engine response bodies are cut while streaming at
8 MiB (previously unbounded), so one hostile or compromised upstream cannot
inflate the process by the size of its reply.

`server.secret_key` defaults to empty. At startup RustXNG replaces an empty key
or the historical `ultrasecretkey` example with 32 cryptographically random bytes.
The generated key lasts for that Searcher instance; signed media links expire on
restart. For multiple workers or stable links, set your own shared random secret
through the configuration or `SEARXNG_SECRET`. Signatures do not replace destination checks.

`format=csv` prefixes a value that starts with `=`, `+`, `-`, `@`, a tab or a
carriage return with an apostrophe, so a spreadsheet stores text instead of
evaluating a formula taken from an engine title or snippet. The visible value is
unchanged and other formats are unaffected.

Offline regression tests exercise image, favicon, raw-content and research routes
against owned local servers and injected DNS answers. They verify no TCP connections
reach the private destination, including after redirects; no external DNS service or LLM is used.

## Dependency checks

The current lockfile no longer includes `basic-toml`, `fxhash` or `unsafe-libyaml`. The checked-in
[`.github/security-baseline.json`](.github/security-baseline.json) tracks one accepted finding:
`RUSTSEC-2026-0543` marks `chrono` unmaintained, and it cannot be dropped from this crate's tree because
`rmcp` and `schemars` declare it as a non-optional dependency. That advisory records no vulnerability,
unsoundness or memory-safety finding; [deny.toml](deny.toml) ignores that single identifier and every other
advisory still fails. These are repository-state observations, **not** a claim that a fresh RustSec advisory
scan was run for this documentation update or that no future advisory can affect a dependency. The reports
below are dated historical snapshots.

```bash
cargo install cargo-audit --locked
cargo audit
```

Licences, banned constructs and registry sources are checked by `cargo deny` using [deny.toml](deny.toml);
see [docs/DEPENDENCIES.md](docs/DEPENDENCIES.md) for the policy and the process for adding an exception.

The 2026-11-02 audit found `ctutils 0.4.2` / RUSTSEC-2026-0385 and unsoundness advisories for `lru 0.12.5`,
plus maintenance warnings. The PostgreSQL and MySQL dependency chains now require the optional `db-engines`
feature. See the [recorded advisory output](https://github.com/RustXNG/RustXNG/blob/c0666d2efa13d7e4be79cb45e5196e74b20dc21b/docs/audit/2026-11-02/dependencies.json).

The [2026-11-03 audit comparison](https://github.com/RustXNG/RustXNG/blob/b49fe4c35d4f8672c653db4196586ba15526a2dc/docs/audit/2026-11-03/dependencies-summary.json) records an update to
ctutils 0.4.4 for RUSTSEC-2026-0385. The vulnerability section is then empty, but two `lru 0.12.5`
unsoundness advisories through MySQL and three maintenance warnings remain. They are tracked in
[issue #64](https://github.com/RustXNG/RustXNG/issues/64); this is not an advisory-free dependency tree.

The [subsequent dependency update](docs/DEPENDENCY-SECURITY-2026-11-03.md) removes
the affected `lru` version and updates `serde_with` for GHSA-7gcf-g7xr-8hxj.
That dated RustSec scan found no vulnerabilities or unsoundness findings, but **at that time** three
maintenance warnings remained under [issue #79](https://github.com/RustXNG/RustXNG/issues/79). Those three packages have since been removed from the current lockfile.

Updates require review of actual usage, a locked dependency check, tests and platform/MSRV verification.
Do not silently suppress a security advisory or present a clean normal CI run as a security audit.

## Maintainer and workflow access

Workflow tokens are read-only by default. Release automation requests PR-creation and publication permissions only in its trusted jobs; it does not approve reviews or merge release PRs.
Version tags are protected against updates and deletion; publication requires the exact versioned commit to have passed main CI. New collaborators must follow the review and access procedure in [MAINTAINERS.md](MAINTAINERS.md).
No application, PR, social-media reply, or AI recommendation automatically grants write or administrative access.

## Continuous advisory checks

The CI and daily security workflow record the complete RustSec report. Vulnerabilities always fail.
One maintenance finding is accepted in `.github/security-baseline.json`, tracked in
[issue #158](https://github.com/RustXNG/RustXNG/issues/158): `RUSTSEC-2026-0543` for `chrono`, an
unmaintained crate that `rmcp` and `schemars` declare as a non-optional dependency. It is recorded with an
exit condition (an `rmcp` release without `chrono`, or withdrawal of the advisory).
New warnings or vulnerabilities, invalid reports, and an expired nonempty baseline fail the check.
The recorded expiry is 2027-05-21; the baseline is not a safety certification.
