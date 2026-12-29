# Repository settings record

These JSON files record the intended live repository settings for `RustXNG/RustXNG`. Committing them does **not** automatically apply settings.
Do not run an unreviewed settings file from a contributor branch with an administrator token.

- `repository.json`: Discussions enabled, squash-only merges, merged branches automatically deleted, auto-merge available.
- `main-protection.json`: up-to-date required check (`CI Gate` from GitHub Actions app 15368), PR workflow,
  conversation resolution, linear history, no force pushes or branch deletion.
- `release-tags.json`: `v*` tag updates/deletion restricted, with no bypass actors. Authorized writers and release automation may create tags; the release pipeline requires matching versions and the exact successful main CI commit before publication.

`CI Gate` aggregates all applicable jobs in [CI](../workflows/ci.yml) (format/docs/tools lint, Linux/macOS/Windows tests,
slim build check, MSRV 1.89, Linux ARM64, MySQL integration, amd64 and arm64 containers, Python/TypeScript SDKs,
website build, workflow/policy lint, and `Security Audit`) while allowing path-filtered PRs to skip unrelated heavy jobs
fail-closed. On pushes to `main` and manual dispatches, every job runs unconditionally.

[Code Quality](../workflows/code-quality.yml) checks Rust, Python and JavaScript/TypeScript on code PRs, pushes to `main`
and a weekly schedule. [Browser Tests](../workflows/browser-tests.yml) runs Playwright Firefox rendering tests on
renderer-related changes and nightly. Neither blocks unrelated PRs or releases. Dependabot alerts and automated security fixes are enabled.

Actions workflow tokens default to read-only. SHA pinning is required at repository level.
`workflow-permissions.json` allows release automation to open PRs; workflows never self-approve PR reviews.
For fully zero-touch automated releases (where Release Please PRs trigger `CI` and auto-merge without manual workflow approval),
configure repository secret `RELEASE_PLEASE_TOKEN` (a scoped token or GitHub App token with `contents: write` and `pull-requests: write`).
See [release operations](../../docs/RELEASING.md) and [maintainer operations](../../docs/MAINTAINING.md).

`actions-permissions.json` records the SHA-pinning policy.
Private vulnerability reporting and first-time fork workflow approval remain enabled.
Collaborator and team access follows [MAINTAINERS.md](../../MAINTAINERS.md); repository configuration grants no invitation automatically.

An owner can reconcile repository and main settings after reviewing the live values:

```bash
gh api repos/RustXNG/RustXNG
gh api repos/RustXNG/RustXNG/branches/main/protection
gh api repos/RustXNG/RustXNG/rulesets
# Writes, only after reviewing the JSON:
gh api --method PATCH repos/RustXNG/RustXNG --input .github/repository-settings/repository.json
gh api --method PUT repos/RustXNG/RustXNG/branches/main/protection --input .github/repository-settings/main-protection.json
gh api --method PUT repos/RustXNG/RustXNG/actions/permissions --input .github/repository-settings/actions-permissions.json
gh api --method PUT repos/RustXNG/RustXNG/actions/permissions/workflow --input .github/repository-settings/workflow-permissions.json
```

The tag ruleset already exists (ID 26350142). Review its live settings before updating it.

```bash
gh api repos/RustXNG/RustXNG/rulesets/26350142
gh api --method PUT repos/RustXNG/RustXNG/rulesets/26350142 --input .github/repository-settings/release-tags.json
```

If ownership or the active maintainer roster changes, review the bypass policy, `CODEOWNERS`, `.mergify.yml`, and approval count together.
