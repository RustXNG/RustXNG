# Documentation catalog, 2026-12-23

Standard profile without a local index, one run per file, 1.1 s between questions.
`before` is v1.3.0 plus the commits up to `ea8fef5`; `after` adds the documentation catalog.

| Set | Run | hit@1 | hit@5 | MRR@10 |
| --- | --- | ---: | ---: | ---: |
| 100 questions | before | 44 | 56 | 0.498 |
| 100 questions | after | 59 | 69 | 0.636 |
| 60 held-out questions | before | 14 | 26 | 0.321 |
| 60 held-out questions | after | 24 | 37 | 0.494 |

- Scores use `bench/quality-questions-100-2026-12.json` and `bench/quality-heldout-60.json`. The
  per-row ranks inside the `before` files were computed with the older references.
- An earlier `after` run of the 100 questions scored 45 / 54 / 0.492 because Wikipedia answered 429
  and was paused for five minutes. `q100-after.json` was measured after the pacing change;
  `heldout60-after.json` was measured before it and was not repeated.
- The held-out set was fixed before the catalog was built. The catalog's sources and ranking were
  not adjusted to its individual misses.
