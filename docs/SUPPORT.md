# Support matrix

What RustXNG runs on, and where each row is verified. "CI verified" means the
GitHub Actions matrix runs it on every push and pull request; "release
verified" means the release workflow builds, smoke-tests and publishes the
artifact; "locally verified" means it was exercised on a maintainer machine
outside CI. Rows marked CI/release are not additionally claimed as locally
verified unless stated.

## Server binary (rustxng)

GitHub Releases provide platform downloads of `rustxng`. Install all three
binaries (`rustxng`, `rustxng-index`, and `rustxng-wikidump`) with
`cargo install rustxng --locked` or use the official container images.

| Platform | Target | Status | Verified |
| --- | --- | --- | --- |
| Linux x86_64 (glibc) | `x86_64-unknown-linux-gnu` | supported | CI matrix (ubuntu-latest) + release artifact, native smoke test |
| Linux x86_64 (musl) | `x86_64-unknown-linux-musl` | supported | release artifact, native smoke test |
| Linux ARM64 | `aarch64-unknown-linux-gnu` | supported | CI job on `ubuntu-24.04-arm` (native aarch64) + release artifact |
| macOS ARM64 | `aarch64-apple-darwin` | supported | CI matrix (macos-latest) + release artifact, native |
| macOS x86_64 | `x86_64-apple-darwin` | supported | release artifact (cross-built on macos-15) |
| Windows x86_64 | `x86_64-pc-windows-msvc` | supported | CI matrix (windows-latest) + release artifact (`.exe`) |
| Docker / OCI image | `ghcr.io/rustxng/rustxng` (linux amd64 + arm64) | supported | CI `docker` and `docker-arm64` jobs + per-release container smoke test |

## Toolchain and SDKs

| Component | Requirement | Verified |
| --- | --- | --- |
| Rust toolchain (building from source) | MSRV 1.89 (`rust-version` in `Cargo.toml`) | dedicated `msrv` CI job (1.89.0, `cargo check --locked --all-targets`); newer stable in the main matrix |
| Python SDK (`sdk/python`) | Python >= 3.11 | `sdk` CI job (`python -m unittest discover -s tests`) |
| TypeScript SDK (`sdk/typescript`) | Node >= 20, npm | `sdk` CI job (`npm ci`, typecheck, `npm test`) |
| PDF text extraction | `pdftotext` (Poppler) on the host/container | CI installs Poppler on all OSes; container image ships it |
| Page rendering (optional) | `page_renderer_command` external tool | configured per deployment; fallback policy in settings |

## Notes

- The container image is `debian:bookworm-slim`-based, runs as uid 10001,
  and includes `ca-certificates` and Poppler. See [../deploy/README.md](../deploy/README.md)
  for Compose/systemd/Kubernetes deployment.
- End-of-life: each minor release line is supported until the next minor
  release; security fixes land on the latest minor only. See
  [STABILITY.md](STABILITY.md) for the compatibility guarantee and
  [SECURITY.md](../SECURITY.md) for how to report vulnerabilities.
