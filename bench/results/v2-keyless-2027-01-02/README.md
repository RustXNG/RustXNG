# Keyless RustXNG v2 Six-Suite Benchmark Archive (685 queries)

Self-contained six-suite evaluation of keyless RustXNG (`settings.keyless-local.toml`,
11 free keyless engines plus the 1,277-document local index and 124,985-row
embedded documentation catalog, Exa API and Exa MCP excluded), compared against
a SHA-256-verified same-day Live Exa Search `auto` baseline archived in
[`exa-baseline.json.gz`](exa-baseline.json.gz).

**Zero new paid Exa API calls were made** during the candidate capture
(`--exa-max-calls 0`, `env -i`). All 685 reference rows come from the same-day
Live Exa baseline (`06c523c5...`, 685 HTTP 200 calls, `$4.795`).

## Summary

Across **all six suites (685 observations spanning 367 distinct normalized query
strings)** in one uninterrupted session (`2027-01-02T14:57:14Z`–`15:02:42Z`),
keyless RustXNG (`de75746c...`) exceeds the archived same-day Live Exa Search
`auto` baseline on **Hit@1, Hit@5, MRR@10, and p50 latency in every suite**
(all p-values below are nominal, unadjusted exploratory results on previously
inspected suites):

| Suite | n | RustXNG Keyless H@1 | H@5 | MRR@10 | p50 / p90 (ms) | Empty | Live Exa `auto` H@1 | H@5 | MRR@10 | p50 / p90 (ms) | Empty |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| **`146q × 3`** | 438 | **340 (77.6%)** | **400 (91.3%)** | **0.8363** | **330.7 / 480.7** | 0 | 297 (67.8%) | 365 (83.3%) | 0.7456 | 374.2 / 570.2 | 0 |
| **`heldout60`** | 60 | **56 (93.3%)** | **56 (93.3%)** | **0.9361** | **340.7** / 482.6 | 0 | 51 (85.0%) | 55 (91.7%) | 0.8764 | 359.5 / **469.2** | 0 |
| **`q100`** | 100 | **86 (86.0%)** | **92 (92.0%)** | **0.8826** | **348.9** / 756.5 | 1 | 78 (78.0%) | 91 (91.0%) | 0.8370 | 362.5 / **569.3** | **0** |
| **`ja_intent58`** | 58 | **20 (34.5%)** | **32 (55.2%)** | **0.4193** | **330.7 / 484.4** | 0 | 19 (32.8%) | 27 (46.6%) | 0.3793 | 385.5 / 628.2 | 0 |
| **`verify9`** | 9 | **7 (77.8%)** | **8 (88.9%)** | **0.8000** | **413.3 / 481.9** | 0 | 6 (66.7%) | 7 (77.8%) | 0.6889 | 415.9 / 497.5 | 0 |
| **`q20`** *(⊂ `q100`)* | 20 | **17 (85.0%)** | **19 (95.0%)** | **0.8850** | **342.7** / 519.1 | 0 | 16 (80.0%) | 17 (85.0%) | 0.8250 | 375.0 / **480.9** | 0 |

*(Bold marks the better value between RustXNG Keyless and Live Exa `auto`; ties are left unbolded.)*

## `146q × 3` Breakdown

### Per-Order Stability

| Order | RustXNG H@1 | H@5 | MRR | p50 / p90 (ms) | Exa H@1 | H@5 | MRR | p50 / p90 (ms) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| 17 | 76.7% | 91.1% | 0.8312 | 336.1 / 482.0 | 68.5% | 83.6% | 0.7513 | 380.4 / 582.2 |
| 41 | 77.4% | 91.1% | 0.8347 | 337.7 / 479.7 | 67.1% | 83.6% | 0.7410 | 375.0 / 545.8 |
| 89 | 78.8% | 91.8% | 0.8429 | 314.8 / 465.7 | 67.8% | 82.9% | 0.7444 | 367.6 / 570.2 |
| **Pass SD** | 1.05 pp | 0.40 pp | 0.0060 | 12.8 / 8.8 | 0.68 pp | 0.40 pp | 0.0052 | 6.4 / 18.6 |

### Language & Nontechnical Slices

| Slice | n | RustXNG H@1 | H@5 | MRR | p50 / p90 (ms) | Empty | Exa H@1 | H@5 | MRR | p50 / p90 (ms) | Empty |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Japanese | 183 | **133 (72.7%)** | **165 (90.2%)** | **0.7949** | **349.8 / 486.3** | 0 | 102 (55.7%) | 139 (76.0%) | 0.6490 | 382.2 / 607.3 | 0 |
| Korean | 66 | **54 (81.8%)** | **63 (95.5%)** | **0.8884** | **326.6 / 366.9** | 0 | 53 (80.3%) | 60 (90.9%) | 0.8561 | 359.1 / 424.9 | 0 |
| English | 189 | **153 (81.0%)** | **172 (91.0%)** | **0.8581** | **320.9 / 458.7** | 0 | 142 (75.1%) | 166 (87.8%) | 0.8004 | 374.1 / 547.3 | 0 |
| `nontech_general` | 36 | **31 (86.1%)** | 31 (86.1%) | 0.8611 | **354.2 / 530.8** | 0 | 30 (83.3%) | **33 (91.7%)** | **0.8750** | 382.9 / 591.8 | 0 |

### 9-Category Head-to-Head

| Category | n | RustXNG H@1 | H@5 | MRR | p50 / p90 (ms) | Exa H@1 | H@5 | MRR | p50 / p90 (ms) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `doc` | 204 | **159 (77.9%)** | **180 (88.2%)** | **0.8300** | **329.5 / 421.2** | 124 (60.8%) | 158 (77.5%) | 0.6833 | 367.7 / 512.1 |
| `fresh_standards` | 36 | **24 (66.7%)** | **36 (100.0%)** | **0.7949** | **369.6 / 475.7** | 21 (58.3%) | 30 (83.3%) | 0.6944 | 391.9 / 578.2 |
| `general` | 24 | **19 (79.2%)** | **24 (100.0%)** | **0.8958** | **399.4** / 768.5 | 12 (50.0%) | 15 (62.5%) | 0.5479 | 540.5 / **642.4** |
| `intent_prose` | 36 | 21 (58.3%) | 33 (91.7%) | 0.7361 | **324.9** / 467.3 | **27 (75.0%)** | **36 (100.0%)** | **0.8588** | 371.8 / **413.6** |
| `nontech_general` | 36 | **31 (86.1%)** | 31 (86.1%) | 0.8611 | **354.2 / 530.8** | 30 (83.3%) | **33 (91.7%)** | **0.8750** | 382.9 / 591.8 |
| `official` | 48 | **42 (87.5%)** | 45 (93.8%) | **0.8906** | **320.5 / 458.7** | 41 (85.4%) | 45 (93.8%) | 0.8771 | 401.1 / 598.3 |
| `paper` | 6 | **6 (100.0%)** | 6 (100.0%) | **1.0000** | **325.2 / 345.2** | 3 (50.0%) | 6 (100.0%) | 0.7500 | 387.1 / 438.1 |
| `repo` | 12 | 9 (75.0%) | 12 (100.0%) | **0.8750** | **322.6 / 386.7** | 9 (75.0%) | 12 (100.0%) | 0.8333 | 379.1 / 403.4 |
| `unseen_tech` | 36 | 29 (80.6%) | **33 (91.7%)** | **0.8361** | **322.9 / 396.5** | **30 (83.3%)** | 30 (83.3%) | 0.8333 | 367.5 / 570.9 |

## Six-Suite Bootstrap 95% CIs (`RustXNG − Live Exa`, 5,000 draws, seed `17041`)

| Suite | Hit@1 Δ (95% CI) | Hit@5 Δ (95% CI) | MRR@10 Δ (95% CI) | p50 Latency Δ ms (95% CI) |
|---|---:|---:|---:|---:|
| `146q × 3` | +9.82 pp `[0.00, +19.41]` | **+7.99 pp** `[+1.14, +14.84]` | **+0.0907** `[+0.0109, +0.1667]` | **−41.3** `[−49.7, −33.8]` |
| `heldout60` | +8.33 pp `[0.00, +16.67]` | +1.67 pp `[−5.00, +8.33]` | +0.0597 `[−0.0125, +0.1375]` | **−18.8** `[−35.9, −0.6]` |
| `q100` | +8.00 pp `[0.00, +16.00]` | +1.00 pp `[−4.00, +6.00]` | +0.0456 `[−0.0141, +0.1048]` | −13.6 `[−40.9, +18.8]` |
| `ja_intent58` | +1.72 pp `[−15.52, +18.97]` | +8.62 pp `[−8.62, +25.86]` | +0.0399 `[−0.1153, +0.1954]` | **−54.8** `[−139.6, −26.8]` |
| `verify9` | +11.11 pp `[0.00, +33.33]` | +11.11 pp `[0.00, +33.33]` | +0.1111 `[0.0000, +0.2889]` | −2.6 `[−97.4, +111.8]` |
| `q20` | +5.00 pp `[−15.00, +25.00]` | +10.00 pp `[−10.00, +30.00]` | +0.0600 `[−0.1250, +0.2450]` | −32.3 `[−70.1, +71.3]` |

*(For `146q × 3`, the latency column reports the paired median difference, and
the Hit@1 lower CI bound is exact `0.00` under integer resampling — raw float
`7.60e-19` is floating-point residue. For the five secondary suites, the latency
column reports the difference of suite medians.)*

## Two-Sided Paired Statistics (`verify.py --exp-rigor`, unadjusted exploratory)

| Suite (`RustXNG − Exa`) | Metric | Estimate | 95% CI | Paired t p | Perm p | Wilcoxon p | Nominal Verdict |
|---|---|---:|---:|---:|---:|---:|---|
| `146q × 3` (`n=146`) | Hit@1 | +9.82 pp | `[+0.08, +19.55] pp` | 0.0481 | 0.0518 | 0.0378 | split / borderline |
| | Hit@5 | **+7.99 pp** | `[+0.94, +15.04] pp` | **0.0267** | **0.0312** | **0.0413** | nominal lead |
| | MRR@10 | **+0.0907** | `[+0.0122, +0.1692]` | **0.0239** | **0.0240** | **0.0214** | nominal lead |
| | Latency (ms)* | **−47.91** | `[−62.91, −32.91]` | **3.15e-09** | **0.0002** | **4.70e-14** | nominally faster |
| `heldout60` (`n=60`) | Hit@1 / Hit@5 / MRR | +8.33 pp / +1.67 pp / +0.0597 | — | 0.0581 / 0.6585 / 0.1229 | 0.1204 / 1.0000 / 0.1390 | 0.0588 / 0.6547 / 0.1366 | inconclusive |
| | Latency (ms) | −12.49 | `[−41.67, +16.70]` | 0.3953 | 0.4031 | 0.0221 | split |
| `q100` (`n=100`) | Hit@1 | +8.00 pp | `[+0.18, +15.82] pp` | 0.0449 | 0.0750 | 0.0455 | split |
| | Hit@5 / MRR | +1.00 pp / +0.0456 | — | 0.7075 / 0.1284 | 1.0000 / 0.1252 | 0.7055 / 0.1299 | inconclusive |
| | Latency (ms) | +16.89 | `[−23.62, +57.40]` | 0.4101 | 0.4091 | 0.6401 | inconclusive |
| `ja_intent58` (`n=58`) | Hit@1 / Hit@5 / MRR | +1.72 pp / +8.62 pp / +0.0399 | — | 0.8493 / 0.3215 / 0.6239 | 1.0000 / 0.4139 / 0.6235 | 0.8474 / 0.3173 / 0.6039 | inconclusive |
| | Latency (ms) | **−89.81** | `[−125.7, −53.89]` | **5.65e-06** | **0.0002** | **3.27e-05** | nominally faster |
| `verify9` (`n=9`) | Hit@1 / Hit@5 / MRR | +11.11 pp / +11.11 pp / +0.1111 | — | 0.3466 / 0.3466 / 0.2466 | 1.0000 / 1.0000 / 0.5000 | 1.0000 / 1.0000 / 0.5000 | inconclusive |
| `q20` (`n=20`) | Hit@1 / Hit@5 / MRR | +5.00 pp / +10.00 pp / +0.0600 | — | 0.6663 / 0.3299 / 0.5374 | 1.0000 / 0.6237 / 0.6261 | 0.6547 / 0.3173 / 0.5236 | inconclusive |

*\*For `146q × 3`, the paired latency estimator is the mean of per-query median differences.*

## Provenance & Forensics

- **Artifacts & SHA-256 digests**:
  - Candidate archive [`observations.json.gz`](observations.json.gz): `b4f97188e572a80d41ac357faf2beb2cf4cf4e69503c3d4ace23fa632ab69311` (6,731 cleaned URLs across 685 rows; 239 URLs stripped of query/fragment parameters during packing).
  - Live Exa baseline [`exa-baseline.json.gz`](exa-baseline.json.gz): `06c523c5d982c7a9b8a7048d5cb658a4e79f9ba09fbc0ce5c7964c227a238551` (685 HTTP 200 calls).
  - Embedded documentation catalog (`data/doc-catalog.tsv.gz`, 124,985 rows): `3c6264462385589ff92bf003bdd111da012b1c9b5202df3a438ec76d0551e184`.
  - Configuration (`settings.keyless-local.toml`): `297d45dd6bdcdfc7e58933470b58e1a1ba4b54aab8670d1b21f3b7029795d499`.
  - Measured binary (`--release --locked --features native-kernels`, captured prior to rebasing onto `v1.10.3` web UI / i18n / cookie / index-charset fixes; search, ranking, aggregation, and catalog sources are identical): `de75746c23d5073be303634b0f98a2196109e15ab99020ffce0f39451d4306b7`.
- **`146q × 3` forensics**:
  - Calls `>490 ms`: **28** (slowest **804.30 ms**).
  - Local-only top-5 attribution: **68 / 400** first matching top-5 URLs attributed solely to local sources (`doc catalog`, `resolver`, `local_index`); **43 / 400** with no nonlocal matching URL anywhere in the top 5.
  - Corroborated `cited link` used on 1 distinct query (`v3-gen-ja-06`).
  - Keenable events: **9** `Repeated titles` rejections, **0** `Timeout` events.
  - Wikipedia unresponsive events: **428 / 438** (**324** `Timeout`, **103** `Suspended: Too many requests`, **1** `Too many requests`).
- **Capture gaps vs `exa-baseline.json.gz`**:
  - `q20`: `14:57:24Z` vs `01:23:26Z` (13h33m58s)
  - `heldout60`: `14:57:53Z` vs `01:25:50Z` (13h32m03s)
  - `verify9`: `14:57:58Z` vs `01:26:13Z` (13h31m44s)
  - `ja_intent58`: `14:58:25Z` vs `01:32:42Z` (13h25m43s)
  - `q100`: `14:59:19Z` vs `01:36:45Z` (13h22m34s)
  - `146q` orders 17 / 41 / 89: `15:00:28Z` / `15:01:37Z` / `15:02:42Z` vs `01:10:51Z` / `01:16:44Z` / `01:22:37Z` (13h49m38s / 13h44m53s / 13h40m05s).

## Caveats & Limitations

1. **Exploratory / non-blind status**: All six benchmark suites were inspected
   during ranking and catalog development, and the 685 observations cover 367
   distinct normalized query strings (`q20` is a subset of `q100`; `ho-42`
   appears in `q20`/`q100`; `ja-mdn-array` appears in `verify9`/`q100`; two
   `q100` and two `verify9` queries match `146q` by normalized text). P-values
   are unadjusted across comparisons and do not establish confirmatory
   superiority on unseen queries.
2. **Non-simultaneous baseline**: Live Exa reference rows were captured
   13h22m–13h50m earlier on the same day. Upstream web/API behavior can drift
   across hours.
3. **Transport & pacing asymmetry**: RustXNG ran over local loopback HTTP
   (`127.0.0.1:18899`) with `0.10 s` spacing, whereas the Exa baseline opened a
   remote HTTPS connection per query with `2.0 s` spacing.
4. **Remaining category gaps & empty row**: Within `146q × 3`, Exa still leads
   `intent_prose` (Hit@1 75.0% vs 58.3%, Hit@5 100.0% vs 91.7%, MRR 0.8588 vs
   0.7361) and `nontech_general` Hit@5/MRR (91.7% vs 86.1%, 0.8750 vs 0.8611).
   In `q100`, `en-bert` returned 0 results (`482.0 ms`, coinciding with `arxiv`
   Timeout, `keenable` Repeated titles, and `wikipedia` Timeout).

## Reproduction

```bash
python3 bench/results/v2-keyless-2027-01-02/verify.py
python3 bench/results/v2-keyless-2027-01-02/verify.py --exp-rigor
python3 -m unittest discover -s bench/results/v2-keyless-2027-01-02 -p 'test_*.py'
```
