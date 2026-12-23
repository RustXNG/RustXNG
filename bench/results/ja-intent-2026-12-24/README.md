# Japanese purpose questions, 2026-12-24

Questions describe a goal in Japanese without naming the page, for example "share one value between
several owners in Rust". Each has one accepted documentation page.

| Set | Questions | hit@1 | hit@5 | hit@10 | MRR@10 |
| --- | ---: | ---: | ---: | ---: | ---: |
| dev (used for tuning) | 30 | 63% | 90% | 90% | 0.739 |
| test (one run, never tuned) | 58 | 50% | 88% | 90% | 0.655 |

Before this change the documentation catalog alone answered 0 of the 30 dev questions.

## Setup

- `engines=local_index` on 19,826 pages from eight documentation sites: title and opening text, plus
  the opening of the official Japanese translation where one exists.
- Qwen3-Embedding-0.6B (Q8) and bge-reranker-v2-m3 (Q8) in llama.cpp on an RTX 3070.
- Median latency 189 ms on dev, one request at a time, release build. The test run used a debug build
  (349 ms); a repeat of dev gave identical ranks in both builds.

## Limits

- Pages were drawn from the documentation catalog with a fixed seed, so every answer comes from a
  cataloged site. The questions were written from the opening text of each page by the project itself.
- With 58 questions the 95% interval of hit@5 is about 77% to 94%.
- The page texts are not redistributed, so the index has to be rebuilt to repeat the run.
- The test set has now been measured once. Further tuning needs a new one.
