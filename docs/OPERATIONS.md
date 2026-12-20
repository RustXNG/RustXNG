# Operations runbook

Production deployment, day-2 operations and disaster recovery for a self-hosted
RustXNG instance. The deployable artifacts live in [../deploy/README.md](../deploy/README.md).

## Deployment

| Option | Entry point |
| --- | --- |
| Docker Compose | [../deploy/docker-compose.yml](../deploy/docker-compose.yml) |
| Single container (Docker/Podman) | `docker run` in [../deploy/README.md](../deploy/README.md) |
| systemd | [../deploy/systemd/rustxng.service](../deploy/systemd/rustxng.service) |
| Kubernetes | [../deploy/kubernetes/](../deploy/kubernetes/deployment.yaml) |
| Public HTTPS endpoint | [../deploy/proxy/nginx.conf](../deploy/proxy/nginx.conf) or [../deploy/proxy/Caddyfile](../deploy/proxy/Caddyfile) |

All options bind the listener to loopback by default, run as a non-root user,
and keep `/healthz` + `/readyz` available for probes. Behind a proxy, keep
`proxy_buffering off` for `/research` so SSE streams are not held back.

## Security checklist

- Bind `127.0.0.1` (default) or keep the port inside a private network; expose
  publicly only through TLS-terminating proxy ([../deploy/proxy/](../deploy/proxy/nginx.conf)).
- Set `server.secret_key` to a long random value; never commit settings with
  secrets.
- Keep `[mcp] http = false` unless agents must reach `/mcp`; when enabled,
  set `mcp.auth_token` and `mcp.allowed_hosts` (non-loopback bind without a
  token logs a startup warning and leaves `/mcp` unauthenticated).
- Keep `server.limiter = true` on public instances; add proxy-level rate
  limiting as a first layer.
- Run the container/root filesystem read-only with a writable index volume
  only (see the Compose file and the systemd unit).
- Pin the image by digest; verify release artifacts against `SHA256SUMS` and
  check the SBOM/attestations (`cosign verify` /
  `gh attestation verify`) before rolling out.
- Outbound SSRF protection is always on (public-address DNS validation,
  redirect re-validation, robots.txt). Do not disable it via proxies the
  validator cannot see.

## Monitoring

- `GET /healthz` → `200 OK` while the process lives (liveness probe).
- `GET /readyz` → `200` when a source can serve searches, `503` with JSON
  reasons otherwise (readiness probe; do not alert on 503 alone). The body
  also lists `engine_status` for each configured engine. A suspended engine
  or an open circuit does not by itself change 200 into 503.
- `GET /metrics` → OpenMetrics text: request counts by status, engine stats,
  cache and limiter counters. `404` when `general.enable_metrics = false`.
- `GET /stats/errors` → per-engine JSON: suspensions, rests, circuit-breaker
  state. Alert on engines stuck suspended/open.
- `/stats` is the human HTML page.

## Graceful shutdown

`SIGTERM` (systemd `KillSignal=SIGTERM`, container stop) stops accepting new
work and drains in-flight requests for up to `server.shutdown_grace` seconds
(default 10). systemd waits `TimeoutStopSec=15`; Kubernetes gets
`terminationGracePeriodSeconds: 20` in the manifests. `RUSTXNG_IDLE_TIMEOUT`
(seconds, 0 = never) lets an idle sidecar exit on its own.

## Index maintenance runbook

Run against the index directory (stop the server first, or use a copy —
concurrent crawls fail fast with exit code 1 on the write lock):

```bash
rustxng-index verify  --index /var/lib/rustxng/index-docs   # JSON report; non-zero when not ok
rustxng-index backup  --index /var/lib/rustxng/index-docs --out /backups/index-$(date +%F)
rustxng-index restore --index /var/lib/rustxng/index-docs --from /backups/index-2026-12-19
rustxng-index compact --index /var/lib/rustxng/index-docs   # merge segments into one
rustxng-index migrate --index /var/lib/rustxng/index-docs   # rebuild to the current schema (v4)
rustxng-index stats   --index /var/lib/rustxng/index-docs
```

- `backup` copies the last commit plus a manifest (document count, schema
  version, checksums). `restore` verifies the staged backup against its own
  manifest and refuses backups whose files, schema version, or document count
  fail verification.
- `migrate` keeps the original index beside the new one as `v<from>-backup`
  and warns that older schemas only stored snippets — re-crawl to restore
  full-text bodies.
- Schedule crawls with `rustxng-index crawl --plan crawl-plan.toml --out … --due`
  from cron/systemd timer; state lives in `crawl-schedule.json` inside the
  index directory. See [LOCAL-INDEX.md](LOCAL-INDEX.md).

## Disaster recovery

1. Restore the index from the latest verified backup (`restore` above) or
   re-crawl from seeds if no backup exists.
2. Redeploy the pinned image digest, then confirm `/healthz` 200 and `/readyz`
   200 before routing traffic.
3. If the index is lost entirely: `rustxng-index crawl --seeds seeds.txt
   --out …` rebuilds it; searches fall back to external engines meanwhile.

## Building and releasing without GitHub

The release tooling is repository-local and works from any checkout:

```bash
# Derive the tag from Cargo.toml (Python 3.11+).
TAG="v$(python3 -c 'import tomllib; print(tomllib.load(open("Cargo.toml", "rb"))["package"]["version"])')"
python3 tools/release_tools.py validate --root . --tag "$TAG"   # tag/Cargo.toml/Cargo.lock agree
python3 tools/release_tools.py manifest --tag "$TAG" --sha <commit> --targets <targets…>
python3 tools/release_tools.py verify   --tag "$TAG" --dist dist --sha <commit> --targets <targets…>
python3 tools/release_tools.py binary   --tag "$TAG" --target x86_64-unknown-linux-gnu --binary dist/…
cargo build --release --locked && cargo audit && cargo publish --locked
```

Build from source with the MSRV toolchain (`rust-version = 1.89`), verify
artifacts against `SHA256SUMS`, and attach the CycloneDX SBOM
(`SBOM.cdx.json`) and build-provenance attestation to whatever registry or
file server you use instead of GitHub Releases.
