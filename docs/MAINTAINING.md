# Maintainer Operations Guide

This runbook lets any active maintainer operate `RustXNG/RustXNG` day to day without waiting on the repository owner.
For roles and access policy see [GOVERNANCE.md](../GOVERNANCE.md) and [MAINTAINERS.md](../MAINTAINERS.md).
For release internals and supply-chain verification see [RELEASING.md](RELEASING.md).

## Workflows at a glance

| Workflow | File | Trigger | Purpose |
| --- | --- | --- | --- |
| `CI` | `.github/workflows/ci.yml` | PR, push to `main`, manual | Path-filtered PR checks and full `main` verification; ends in `CI Gate` |
| `Browser Tests` | `.github/workflows/browser-tests.yml` | Renderer-related PR/push, nightly, manual | Real Firefox Playwright tests (Linux, Windows; macOS off-PR) |
| `Release Automation` | `.github/workflows/release-please.yml` | After `CI` succeeds on `main`, manual | Opens Release Please PR or starts `Release` for a newly merged version |
| `Release` | `.github/workflows/release.yml` | Called by `Release Automation`, `v*` tag, manual | Builds 6 binaries + containers in parallel, attests SBOM/provenance, publishes GitHub Release, GHCR, crates.io |
| `Container Build` | `.github/workflows/docker.yml` | Called by `Release` | Builds & verifies native `amd64` + `arm64` OCI images and attests SBOM/provenance |
| `Security Audit` | `.github/workflows/security.yml` | Called by `CI`, nightly, manual | `cargo audit` (vs `.github/security-baseline.json`) and `cargo deny` |
| `Code Quality` | `.github/workflows/code-quality.yml` | Code PR, push to `main`, weekly, manual | CodeQL code-quality suites (Rust, Python, JS/TS) |
| `Nightly Checks` | `.github/workflows/nightly-bench.yml` | Nightly, manual | Offline retrieval rescore, provider inventory, fuzz harness smoke |
| `Maintenance` | `.github/workflows/maintenance.yml` | Daily, push to `main`, manual | Opens/closes `[maintenance]` issues when scheduled workflows fail or stall |
| `CI Auto-Retry` | `.github/workflows/retry-ci.yml` | After `CI` / `Release Automation` fails | Reruns only unstarted / runner-setup-failed jobs (up to 3 attempts) |
| `Dependabot Autofix` / `Dependabot Autofix Apply` | `.github/workflows/dependabot-lint-*.yml` | Dependabot PRs | Applies validated `.rs`/`.md` formatting/clippy fixes on Dependabot PRs |
| `Stale Cleanup` | `.github/workflows/stale.yml` | Daily, manual | Marks/closes inactive Issues/PRs after 60+14 days |

## PR review, labels, and Mergify

Branch protection requires a single status check: **`CI Gate`** (from `CI`).
`.mergify.yml` manages squash merging automatically when `CI Gate` is green, review conversations are resolved, and no changes are requested:

- **Maintainer PRs** (`sahenjp`, `RNA4219`, `eightman999`): queue automatically once `CI Gate` passes. Add `merge:hold` if you want another maintainer's review before merging.
- **External contributor PRs**:
  1. For first-time contributors, inspect the diff for workflow/script safety first, then click **Approve and run** so `CI` executes.
  2. Review code, tests, and limitations.
  3. Approve the PR — any maintainer's approval satisfies `.mergify.yml` and queues the PR for squash merge.
- **Dependabot PRs**: queue automatically once `CI Gate` passes. If `Dependabot Autofix` left remaining errors, inspect its PR comment or check out the Dependabot branch to fix it.
- **Control labels**:
  - `merge:hold` — pause automatic queuing/merging (works on regular PRs, Dependabot PRs, and Release Please PRs).
  - `merge:fast` — move the PR to the front of the merge queue without skipping checks.
  - `needs-design` / `needs-ci` — block queuing until resolved.

## Automated releases

1. Merge Conventional Commit PRs (`fix:`, `feat:`, `feat!:`) into `main`.
2. After `CI` passes on `main`, `Release Automation` opens or updates a `chore(main): release X.Y.Z` PR labeled `autorelease: pending`.
3. Once `CI Gate` passes on that release PR, Mergify automatically squash-merges it unless a maintainer adds `merge:hold`.
4. After `CI` passes on the merged release commit on `main`, `Release Automation` invokes `Release`, which builds the 6 binaries and the `amd64`/`arm64` containers in parallel, verifies checksums/SBOM/provenance, publishes the GitHub Release, updates GHCR tags (`:X.Y.Z`, `:X.Y`, `:latest`), and publishes to crates.io.

### Zero-touch CI trigger (`RELEASE_PLEASE_TOKEN`)

By GitHub security rules, PRs opened with the default `GITHUB_TOKEN` do not trigger `pull_request` workflows automatically until a maintainer clicks **Approve workflows to run** (or pushes/reopens).
To make the entire release loop zero-touch:

1. An owner creates a repository secret named `RELEASE_PLEASE_TOKEN` using either a Fine-grained PAT owned by a listed maintainer scoped strictly to `RustXNG/RustXNG` with **`Contents: Read and write`** and **`Pull requests: Read and write`**, or a dedicated organization GitHub App token (if using a GitHub App, also add its `<app-slug>[bot]` login to `.mergify.yml` alongside `github-actions[bot]`).
2. `Release Automation` automatically uses `RELEASE_PLEASE_TOKEN` only for opening/updating the Release Please PR (draft release creation continues to use `GITHUB_TOKEN` so `tools/release_state.py` preserves `github-actions[bot]` verification).
3. If `RELEASE_PLEASE_TOKEN` is unset or empty, `Release Automation` falls back to `GITHUB_TOKEN` (any maintainer can click **Approve workflows to run** on the release PR to proceed). If the secret is set to an expired or revoked token, PR creation will fail with HTTP 401 until an owner rotates or deletes the secret.

### Pausing, recovering, or cutting a manual release

- **Hold the next release**: add `merge:hold` to the open `chore(main): release X.Y.Z` PR. Remove the label when ready.
- **Retry a failed release**:

  ```bash
  gh workflow run release.yml -R RustXNG/RustXNG -f tag=vX.Y.Z -f dry_run=false
  ```

- **Run a release dry run** (builds and verifies everything without publishing):

  ```bash
  gh workflow run release.yml -R RustXNG/RustXNG -f tag=vX.Y.Z -f source_ref=<commit-sha> -f dry_run=true
  ```

- **Cut a release candidate (`-rc.N`)**: follow the RC steps in [RELEASING.md](RELEASING.md).

## Routine maintenance tasks

### `[maintenance]` Issues

`Maintenance` opens an automated Issue when `Nightly Checks` or `Security Audit` fails twice in a row on schedule or stops running for 3+ days.
Inspect the linked workflow run, fix the cause via PR, and trigger the workflow manually (`workflow_dispatch`) or wait for the next green scheduled run — `Maintenance` closes the Issue automatically on recovery.

### Updating `.github/security-baseline.json`

When `Security Audit` fails on a new non-vulnerability RustSec warning (`unmaintained` / `unsound` / `yanked`) that cannot be upgraded immediately:

1. Verify whether a safe upgrade exists (`cargo update` / `Cargo.toml`). Prefer upgrading over baselining.
2. Never add real security vulnerabilities (`vulnerabilities` list) to the baseline — `tools/check_audit.py` always rejects them.
3. If a transitive warning must be tracked temporarily, add it to `.github/security-baseline.json` with a short expiry date and an issue/reason, then open a PR.

### Handling flaky CI or macOS runner stalls

`CI Auto-Retry` automatically retries `CI` and `Release Automation` runs (up to 3 attempts) if every failed job stopped before starting steps (`Set up job` or unassigned).
For other transient upstream/runner errors, any maintainer can rerun failed jobs:

```bash
gh run rerun <run-id> --failed -R RustXNG/RustXNG
```

## Owner-only escalation

Contact an owner (`sahenjp`, listed in [MAINTAINERS.md](../MAINTAINERS.md)) when you need:

- Secret rotation (`CARGO_REGISTRY_TOKEN`, `RELEASE_PLEASE_TOKEN`, `RUSTXNG_METRICS_URL`, `AUTOFIX_TOKEN`).
- Branch protection, tag ruleset, or repository settings sync (recorded in `.github/repository-settings/`).
- Adding or removing collaborators or `@RustXNG/maintainers` org team members.
