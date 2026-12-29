# syntax=docker/dockerfile:1
# Build stage: templates and static files are embedded at compile time.
FROM rust:1.100.1-slim-bookworm AS build
ARG TARGETARCH=default
WORKDIR /app
COPY Cargo.toml Cargo.lock build.rs ./
COPY settings.toml settings.full.toml settings.clean.toml ./
COPY src ./src
COPY templates ./templates
COPY static ./static
COPY data ./data
RUN --mount=type=cache,id=rustxng-cargo-registry,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=rustxng-cargo-git,target=/usr/local/cargo/git,sharing=locked \
    --mount=type=cache,id=rustxng-target-${TARGETARCH},target=/app/target,sharing=locked \
    cargo build --release --locked \
    && mkdir -p /out \
    && cp /app/target/release/rustxng /app/target/release/rustxng-index /app/target/release/rustxng-wikidump /out/

# Runtime stage
FROM debian:bookworm-slim
RUN apt-get update \
    && apt-get install --no-install-recommends -y ca-certificates poppler-utils poppler-data \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --create-home searxng
WORKDIR /app
COPY --chmod=755 --from=build /out/rustxng /out/rustxng-index /out/rustxng-wikidump /usr/local/bin/
# The defaults and the profiles (--profile) are built into the binary. This
# file only holds overrides; mount your own over it.
RUN printf '%s\n' '# Overrides laid over the built-in defaults and the chosen --profile.' \
    '# Mount your own file here; put only the values you change.' > /app/settings.toml \
 && chmod 644 /app/settings.toml
RUN printf '%s\n' \
    '#!/usr/bin/env bash' \
    'set -euo pipefail' \
    'host="${HEALTHCHECK_HOST:-127.0.0.1}"' \
    'port="${SEARXNG_PORT:-29483}"' \
    'req() {' \
    '  timeout 4 bash -c '\''exec 3<>"/dev/tcp/$1/$2"; printf "GET /%s HTTP/1.0\r\nHost: %s\r\n\r\n" "$3" "$1" >&3; head -n 1 <&3; exec 3<&- 3>&-'\'' _ "$host" "$port" "$1"' \
    '}' \
    's=$(req healthz); [[ "$s" == *" 200 "* ]] || exit 1' \
    's=$(req readyz); [[ "$s" == *" 200 "* || "$s" == *" 503 "* ]] || exit 1' \
    > /usr/local/bin/healthcheck.sh \
 && chmod 755 /usr/local/bin/healthcheck.sh
COPY --chmod=644 LICENSE NOTICE /app/
USER searxng
ENV SEARXNG_SETTINGS_PATH=/app/settings.toml
EXPOSE 29483
HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 CMD ["/usr/local/bin/healthcheck.sh"]
ENTRYPOINT ["/usr/local/bin/rustxng"]
CMD ["--bind", "0.0.0.0", "--port", "29483"]
