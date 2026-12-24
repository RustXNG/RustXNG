# Polyglot Vector Kernel Benchmark (Rust / C11 / x86_64 ASM)

Single-harness benchmark linking Rust (primary), C11, and x86_64 AVX2+FMA assembly into one binary via the C ABI to measure RustXNG's vector dot-product and squared L2-norm hot paths on real hardware.

This directory is excluded from the shipped `rustxng` crate (`Cargo.toml` excludes `bench/`) so `cargo install --locked`, MSRV 1.89, Windows/ARM64 builds, and `deny.toml` remain unaffected. For optional in-crate linking of C11 + x86_64 ASM kernels, build with `--features native-kernels`.

## Requirements

- Linux x86_64 with AVX2 + FMA
- `clang`, `rustc` (edition 2024), `taskset`

## Reproduce

```bash
make -C bench/polyglot-kernels bench
```

## Recorded idle-machine run (Ryzen 7 5700X, single core via `taskset -c 0`)

All implementations passed numerical equivalence across lengths `0..=100` (including exact bit-level equality between Rust scalar and Rust AVX2 non-FMA).

### Dot product, per-row call (`f32`)

| Implementation | L3 (1,024×768, 30 rounds) | GB/s | vs scalar | DRAM (100k×768, 15 rounds) | GB/s | vs scalar |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Rust scalar (8-lane) | 0.079 ms | 39.78 | 1.00× | 18.652 ms | 16.47 | 1.00× |
| Rust AVX2 (1 acc) | 0.060 ms | 52.30 | 1.31× | 16.678 ms | 18.42 | 1.12× |
| **Rust AVX2+FMA (4×8 unrolled)** | **0.039 ms** | **81.49** | **2.05×** | **15.363 ms** | **20.00** | **1.21×** |
| ASM x86_64 AVX2+FMA (4×8) | 0.039 ms | 81.03 | 2.04× | 15.746 ms | 19.51 | 1.18× |
| C11 AVX2+FMA (4×8) | 0.040 ms | 78.79 | 1.98× | 15.991 ms | 19.21 | 1.17× |

### Batched dot product, 1 boundary call (`f32`)

| Implementation | L3 (1,024×768, 30 rounds) | GB/s | vs Rust FMA | DRAM (100k×768, 15 rounds) | GB/s | vs Rust FMA |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| **ASM x86_64 AVX2+FMA batch** | **0.036 ms** | **87.14** | **1.03×** | 17.565 ms | 17.49 | 0.94× |
| **Rust AVX2+FMA batch** | 0.037 ms | 84.74 | 1.00× | **16.439 ms** | **18.69** | **1.00×** |
| C11 AVX2+FMA batch | 0.038 ms | 83.37 | 0.98× | 16.674 ms | 18.42 | 0.99× |

### Squared L2 norm (`f32`)

| Implementation | L3 (1,024×768, 30 rounds) | GB/s | vs scalar | DRAM (100k×768, 15 rounds) | GB/s | vs scalar |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Rust scalar (8-lane) | 0.066 ms | 47.97 | 1.00× | 18.521 ms | 16.59 | 1.00× |
| **ASM x86_64 AVX2+FMA (4×8)** | **0.033 ms** | **94.57** | **1.97×** | **15.231 ms** | **20.17** | **1.22×** |
| **Rust AVX2+FMA (4×8 unrolled)** | **0.033 ms** | **94.57** | **1.97×** | 15.388 ms | 19.96 | 1.20× |
| C11 AVX2+FMA (4×8) | 0.034 ms | 93.06 | 1.94× | 15.989 ms | 19.21 | 1.16× |

## Takeaway

- **4×8 unrolled AVX2+FMA beats the single-accumulator non-FMA kernel by 1.54× in L3 (0.060 → 0.039 ms) and 1.09× on DRAM-bound 100k×768 (16.678 → 15.363 ms).**
- Rust `core::arch`, C11, and hand-written x86_64 `.S` assembly all converge at the hardware roofline (~81–87 GB/s L3, ~19–20 GB/s DRAM); Rust remains the primary implementation, with optional C11/ASM kernels exposed via `--features native-kernels`.
- Untrusted input parsing (HTML, XML, JSON) stays in safe Rust; no in-process C parser is added.
