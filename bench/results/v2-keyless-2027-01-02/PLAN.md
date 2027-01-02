# Pre-Run Evaluation Plan — Keyless RustXNG v2 Six-Suite Verification (685 queries)

**Pre-run plan timestamp**: `2027-01-02T14:48Z` (written before the `2027-01-02T14:57Z–15:02Z` uninterrupted 685-query capture).

## 1. Frozen Artifacts Under Test

- **Candidate binary (`target/release/rustxng`, `--release --locked --features native-kernels`)**:
  SHA-256 `de75746c23d5073be303634b0f98a2196109e15ab99020ffce0f39451d4306b7`.
- **Config (`settings.keyless-local.toml`)**:
  SHA-256 `297d45dd6bdcdfc7e58933470b58e1a1ba4b54aab8670d1b21f3b7029795d499` (11 keyless engines plus local index, Exa API and Exa MCP excluded).
- **Documentation catalog (`data/doc-catalog.tsv.gz`, 124,985 rows)**:
  SHA-256 `3c6264462385589ff92bf003bdd111da012b1c9b5202df3a438ec76d0551e184`.
- **Local index (`index-docs/meta.json`, 1,277 documents)**:
  SHA-256 `ae20e77e6539b141706a0e5f5ebb104417617ca2872cbb132386c3464ec2aef5`.
- **Reference baseline (read-only, SHA-256 verified, zero new paid Exa API calls)**:
  Same-day Live Exa Search `auto` capture archived in `exa-baseline.json.gz` (`06c523c5d982c7a9b8a7048d5cb658a4e79f9ba09fbc0ce5c7964c227a238551`, 685 HTTP 200 calls).

## 2. Protocol

- Single uninterrupted 685-query session (`2027-01-02T14:57:14Z–15:02:42Z`), fresh `env -i` loopback server on `127.0.0.1:18899` per suite/order, `0.10 s` spacing, `rx_no_exa` arm only, `--exa-max-calls 0`.
- Exact suite sequence: `q20` → `heldout60` → `verify9` → `ja_intent58` → `q100` → `146q` order 17 → order 41 → order 89.
- All 685 rows retained without selective stitching (URLs stripped of query/fragment parameters and raw metadata omitted); two-sided paired `exp-rigor` tests and 5,000-draw seed-`17041` bootstrap CIs across all six suites; exploratory / non-blind status disclosed.
