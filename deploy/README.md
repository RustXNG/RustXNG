# RustXNG deployment kit

Production deployment options for a self-hosted RustXNG instance. Each runs
RustXNG as a non-root user and exposes `/healthz` and `/readyz` for probes.

| Option | Files | Best for |
| --- | --- | --- |
| Docker Compose | [docker-compose.yml](docker-compose.yml) | single host, quickest start |
| Docker / Podman | `docker run` below | single container without Compose |
| systemd | [systemd/rustxng.service](systemd/rustxng.service) | bare-metal or VM, no container runtime |
| Kubernetes | [kubernetes/](kubernetes/deployment.yaml) | clusters |
| Reverse proxy | [proxy/nginx.conf](proxy/nginx.conf), [proxy/Caddyfile](proxy/Caddyfile) | public HTTPS endpoint |

## Before exposing an instance to the internet

The shipped defaults are for loopback use. For any internet-facing deployment,
set all of the following in the deployed `settings.toml`:

- **Public URL:** `server.base_url`, for example
  `"https://search.example.org/"`.
- **Stable secret:** `server.secret_key`, for example the output of
  `openssl rand -hex 32`. An empty value generates a new key at every start and
  in every replica.
- **Limiter:** `server.limiter = true`, or the table form below.
- **Trusted proxies:** `X-Forwarded-For` and `X-Real-IP` are honoured only when
  the direct peer is a trusted proxy. With `server.limiter = true`, only
  loopback (`127.0.0.0/8`, `::1`) is trusted, which fits a proxy on the same
  host as a systemd install.

Behind Compose, `docker run` or Kubernetes the proxy is usually not a loopback
peer, so every client would share one limit. Delete the `limiter = ...` line
under `[server]`, then add this table after the last `[server]` key, just before
`[search]`:

```toml
[server.limiter]
enabled = true
trusted_proxies = ["172.18.0.1/32"] # example: your proxy's address or CIDR
```

Keep the list narrow, because a trusted peer can claim any client address.

The table form replaces `limiter_window` and `limiter_max` with fixed built-in
limits. API formats (`json`, `csv`, `rss`) and `/mcp` requests then share 4
requests per client per hour, which is too few for an MCP session. List the
addresses of your own API and MCP clients to exempt them:

```toml
[server.limiter.botdetection.ip_lists]
pass_ip = ["203.0.113.10/32"] # example client address
```

If `[mcp] http = true`, also set `mcp.auth_token` and add the public host name
to `mcp.allowed_hosts`.

## Image versions

Pin an immutable release instead of `latest`. The examples use
`ghcr.io/rustxng/rustxng:1.6.0`; replace it with the release you deploy. For a
byte-exact pin use `ghcr.io/rustxng/rustxng@sha256:<digest>`, printed by
`docker buildx imagetools inspect ghcr.io/rustxng/rustxng:1.6.0`. A release
candidate is published under its version tag only, for example `:1.6.0-rc.1`,
and never moves `latest`.

## Docker Compose

Defaults and `--profile` provider sets are built into the binary, so put only
the values you override in `deploy/settings.toml` instead of copying the full
repository `settings.toml` (which would clobber `--profile` defaults). The
file holds secrets; `deploy/.gitignore` keeps it and `data/` out of Git. To
find the proxy address for `trusted_proxies`, run
`docker network inspect deploy_default` after the first start, read the
network's gateway, then restart the service.

```bash
cat <<'EOF' > deploy/settings.toml
[server]
base_url = "https://search.example.org/"
secret_key = "replace-with-openssl-rand-hex-32"
limiter = true

[search]
local_index_path = "/var/lib/rustxng/index-docs"
EOF
install -d -o 10001 -g 10001 deploy/data      # writable index volume (uid of the image user)
docker compose -f deploy/docker-compose.yml up -d
docker compose -f deploy/docker-compose.yml ps   # "healthy" once /healthz answers
```

Compose binds RustXNG to `0.0.0.0` inside the container and publishes the port
on host loopback at `127.0.0.1:29483:29483`. It mounts the settings
read-only, keeps the index in `./data`, sets `no-new-privileges:true`, drops
all capabilities, runs the container read-only (tmpfs `/tmp`), and limits
resources to 512 MiB / 2 CPUs. The healthcheck runs
[healthcheck.sh](healthcheck.sh), which probes `/healthz` (must be 200) and
`/readyz` (200 or 503).

## Docker / Podman single container

Create a minimal `overrides.toml` setting `local_index_path = "/var/lib/rustxng/index-docs"`
under `[search]` (and any `[server]` / `[mcp]` overrides) to use the mounted
data directory without replacing built-in defaults.

```bash
install -d -o 10001 -g 10001 ./rustxng-data
docker run -d --name rustxng \
  --user 10001:10001 \
  --security-opt no-new-privileges:true \
  --cap-drop ALL --read-only --tmpfs /tmp \
  -p 127.0.0.1:29483:29483 \
  -v "$PWD/overrides.toml:/app/settings.toml:ro" \
  -v "$PWD/rustxng-data:/var/lib/rustxng" \
  -e SEARXNG_SETTINGS_PATH=/app/settings.toml \
  --memory 512m --cpus 2 \
  ghcr.io/rustxng/rustxng:1.6.0 --bind 0.0.0.0 --port 29483
```

## systemd

```bash
sudo install -m 0644 deploy/systemd/rustxng.service /etc/systemd/system/
sudo install -d -m 0750 /etc/rustxng
sudo install -m 0640 overrides.toml /etc/rustxng/settings.toml
sudo systemctl daemon-reload && sudo systemctl enable --now rustxng
```

systemd loads the root-owned settings file with `LoadCredential=` and passes
the service a read-only copy at `%d/settings.toml`. The unit uses
`DynamicUser=yes`, `ProtectSystem=strict`, `ProtectHome=yes`,
`PrivateTmp=yes`, `NoNewPrivileges=yes`, and only `/var/lib/rustxng` is
writable (`ReadWritePaths`). It stops with `SIGTERM` and waits up to 15 s for
in-flight requests to drain, and caps memory at 512 MiB.

## Kubernetes

All replicas read one overrides `settings.toml` from the Secret `rustxng-settings`,
which carries `server.secret_key` and `mcp.auth_token` (if `mcp.http = true`).
Prepare a minimal private overrides file outside Git with only the keys you
change (do not copy the entire default `settings.toml`, or `--profile` defaults
are clobbered). `mcp.auth_token` has no environment variable, so it must be in
this file.

```bash
(umask 077; cat <<'EOF' > "$HOME/rustxng-k8s.toml"
[server]
base_url = "https://search.example.org/"
secret_key = "replace-with-openssl-rand-hex-32"

[search]
local_index_path = "/var/lib/rustxng/index-docs"
EOF
)
# edit $HOME/rustxng-k8s.toml
kubectl create secret generic rustxng-settings \
  --from-file=settings.toml="$HOME/rustxng-k8s.toml"
# create a PVC named rustxng-index (writable by uid/gid 10001, see fsGroup in the Deployment)
kubectl apply -f deploy/kubernetes/deployment.yaml \
  -f deploy/kubernetes/service.yaml \
  -f deploy/kubernetes/pdb.yaml \
  -f deploy/kubernetes/networkpolicy.yaml
```

The manifests set `runAsNonRoot: true`, `readOnlyRootFilesystem: true`,
`allowPrivilegeEscalation: false`, `capabilities.drop: [ALL]`, liveness on
`/healthz`, readiness on `/readyz`, and request/limit resources
(250m/128Mi → 2 CPU/512Mi). The NetworkPolicy default-denies traffic except
ingress on 29483 from the ingress namespace, DNS, and outbound 80/443 to
public addresses (drop the last rule for local-index-only deployments).

The Deployment runs one replica. MCP HTTP sessions live in the memory of the pod
that created them, so keep `replicas: 1` while `mcp.http = true`, unless your
ingress holds each client on one pod. A plain `ClusterIP` Service does not.
Limiter counters are also per pod.

## Reverse proxy (public access)

Never publish the port directly. Terminate TLS in front:

- [nginx](proxy/nginx.conf): `proxy_buffering off` for `/research` and
  `/mcp` Streamable HTTP/SSE streaming (`proxy_request_buffering off` on `/mcp`),
  `X-Real-IP` / `X-Forwarded-For` pinned to `$remote_addr`, and `limit_req` zones
  (10 r/s API, 5 r/s UI) as a first layer; the server-side `server.limiter` stays
  on as the second.
- [Caddy](proxy/Caddyfile): `reverse_proxy` with `flush_interval -1` so SSE
  frames stream unbuffered; rate-limit guidance in comments.

## Probes and monitoring

- `GET /healthz` → always `200 OK` while the process lives.
- `GET /readyz` → `200` when at least one engine or an open local index can
  serve searches; `503` otherwise (JSON body with reasons and `engine_status`).
- `GET /metrics` → OpenMetrics text (disable with
  `general.enable_metrics = false`, which answers 404).

See [docs/OPERATIONS.md](../docs/OPERATIONS.md) for the full runbook:
backup/restore/verify, graceful shutdown, monitoring and disaster recovery.
