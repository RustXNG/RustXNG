//! Single-harness 4-language benchmark comparing Rust, C, x86_64 ASM, and Blood 0.0.22.
//! Build and run with `make bench` in `bench/polyglot-kernels/`.

#[cfg(target_arch = "x86_64")]
use std::arch::x86_64::*;
use std::hint::black_box;
use std::time::Instant;

unsafe extern "C" {
    fn c_dot_f32_avx2_fma(a: *const f32, b: *const f32, n: usize) -> f32;
    fn c_norm2_f32_avx2_fma(a: *const f32, n: usize) -> f32;
    fn asm_dot_f32_avx2_fma(a: *const f32, b: *const f32, n: usize) -> f32;
    fn asm_norm2_f32_avx2_fma(a: *const f32, n: usize) -> f32;
    fn blood_dot_f32(a_ptr: *const f32, a_len: usize, b_ptr: *const f32, b_len: usize) -> f32;
    fn blood_dot_batch_f32(
        store_ptr: *const f32,
        store_len: usize,
        query_ptr: *const f32,
        query_len: usize,
        dim: usize,
        count: usize,
        out_ptr: *mut f32,
        out_len: usize,
    ) -> usize;
    fn c_dot_batch_f32_avx2_fma(store: *const f32, query: *const f32, dim: usize, count: usize, out: *mut f32);
    fn blood_norm2_f32(a_ptr: *const f32, a_len: usize) -> f32;
}

fn rust_dot_scalar(a: &[f32], b: &[f32]) -> f32 {
    let (a_chunks, a_rem) = a.as_chunks::<8>();
    let (b_chunks, b_rem) = b.as_chunks::<8>();
    let mut acc = [0.0f32; 8];
    for (x, y) in a_chunks.iter().zip(b_chunks.iter()) {
        for i in 0..8 {
            acc[i] += x[i] * y[i];
        }
    }
    let mut sum = acc.into_iter().sum::<f32>();
    for (x, y) in a_rem.iter().zip(b_rem.iter()) {
        sum += x * y;
    }
    sum
}

fn rust_norm2_scalar(a: &[f32]) -> f32 {
    let (a_chunks, a_rem) = a.as_chunks::<8>();
    let mut acc = [0.0f32; 8];
    for x in a_chunks {
        for i in 0..8 {
            acc[i] += x[i] * x[i];
        }
    }
    let mut sum = acc.into_iter().sum::<f32>();
    for x in a_rem {
        sum += x * x;
    }
    sum
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn rust_dot_avx2(a: &[f32], b: &[f32]) -> f32 {
    let mut i = 0;
    unsafe {
        let mut acc = _mm256_setzero_ps();
        while i + 8 <= a.len() {
            let va = _mm256_loadu_ps(a.as_ptr().add(i));
            let vb = _mm256_loadu_ps(b.as_ptr().add(i));
            acc = _mm256_add_ps(acc, _mm256_mul_ps(va, vb));
            i += 8;
        }
        let mut lanes = [0.0f32; 8];
        _mm256_storeu_ps(lanes.as_mut_ptr(), acc);
        let mut sum = lanes.into_iter().sum::<f32>();
        while i < a.len() {
            sum += a[i] * b[i];
            i += 1;
        }
        sum
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn rust_dot_avx2_fma(a: &[f32], b: &[f32]) -> f32 {
    let n = a.len();
    let mut i = 0;
    unsafe {
        let mut acc0 = _mm256_setzero_ps();
        let mut acc1 = _mm256_setzero_ps();
        let mut acc2 = _mm256_setzero_ps();
        let mut acc3 = _mm256_setzero_ps();
        while i + 32 <= n {
            acc0 = _mm256_fmadd_ps(_mm256_loadu_ps(a.as_ptr().add(i)), _mm256_loadu_ps(b.as_ptr().add(i)), acc0);
            acc1 = _mm256_fmadd_ps(_mm256_loadu_ps(a.as_ptr().add(i + 8)), _mm256_loadu_ps(b.as_ptr().add(i + 8)), acc1);
            acc2 = _mm256_fmadd_ps(_mm256_loadu_ps(a.as_ptr().add(i + 16)), _mm256_loadu_ps(b.as_ptr().add(i + 16)), acc2);
            acc3 = _mm256_fmadd_ps(_mm256_loadu_ps(a.as_ptr().add(i + 24)), _mm256_loadu_ps(b.as_ptr().add(i + 24)), acc3);
            i += 32;
        }
        while i + 8 <= n {
            acc0 = _mm256_fmadd_ps(_mm256_loadu_ps(a.as_ptr().add(i)), _mm256_loadu_ps(b.as_ptr().add(i)), acc0);
            i += 8;
        }
        acc0 = _mm256_add_ps(_mm256_add_ps(acc0, acc1), _mm256_add_ps(acc2, acc3));
        let hi = _mm256_extractf128_ps(acc0, 1);
        let lo = _mm256_castps256_ps128(acc0);
        let s = _mm_add_ps(lo, hi);
        let s = _mm_add_ps(s, _mm_movehl_ps(s, s));
        let s = _mm_add_ss(s, _mm_shuffle_ps(s, s, 1));
        let mut sum = _mm_cvtss_f32(s);
        while i < n {
            sum += a[i] * b[i];
            i += 1;
        }
        sum
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn rust_norm2_avx2_fma(a: &[f32]) -> f32 {
    let n = a.len();
    let mut i = 0;
    unsafe {
        let mut acc0 = _mm256_setzero_ps();
        let mut acc1 = _mm256_setzero_ps();
        let mut acc2 = _mm256_setzero_ps();
        let mut acc3 = _mm256_setzero_ps();
        while i + 32 <= n {
            let v0 = _mm256_loadu_ps(a.as_ptr().add(i));
            let v1 = _mm256_loadu_ps(a.as_ptr().add(i + 8));
            let v2 = _mm256_loadu_ps(a.as_ptr().add(i + 16));
            let v3 = _mm256_loadu_ps(a.as_ptr().add(i + 24));
            acc0 = _mm256_fmadd_ps(v0, v0, acc0);
            acc1 = _mm256_fmadd_ps(v1, v1, acc1);
            acc2 = _mm256_fmadd_ps(v2, v2, acc2);
            acc3 = _mm256_fmadd_ps(v3, v3, acc3);
            i += 32;
        }
        while i + 8 <= n {
            let v = _mm256_loadu_ps(a.as_ptr().add(i));
            acc0 = _mm256_fmadd_ps(v, v, acc0);
            i += 8;
        }
        acc0 = _mm256_add_ps(_mm256_add_ps(acc0, acc1), _mm256_add_ps(acc2, acc3));
        let hi = _mm256_extractf128_ps(acc0, 1);
        let lo = _mm256_castps256_ps128(acc0);
        let s = _mm_add_ps(lo, hi);
        let s = _mm_add_ps(s, _mm_movehl_ps(s, s));
        let s = _mm_add_ss(s, _mm_shuffle_ps(s, s, 1));
        let mut sum = _mm_cvtss_f32(s);
        while i < n {
            sum += a[i] * a[i];
            i += 1;
        }
        sum
    }
}

fn fill_vectors(count: usize, dim: usize) -> (Vec<f32>, Vec<f32>) {
    let mut store = Vec::with_capacity(count * dim);
    let mut query = Vec::with_capacity(dim);
    let mut x: u32 = 0x1234_5678;
    let mut next = || {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        ((x as f64 / u32::MAX as f64) * 2.0 - 1.0) as f32 / (dim as f32).sqrt()
    };
    for _ in 0..dim {
        query.push(next());
    }
    for _ in 0..count * dim {
        store.push(next());
    }
    (store, query)
}

fn median(mut samples: Vec<f64>) -> f64 {
    samples.sort_by(|a, b| a.total_cmp(b));
    samples[samples.len() / 2]
}

fn check_equiv() {
    for len in 0..=100 {
        let a: Vec<f32> = (0..len).map(|i| ((i * 7 + 3) % 19) as f32 * 0.125 - 1.0).collect();
        let b: Vec<f32> = (0..len).map(|i| ((i * 11 + 5) % 17) as f32 * 0.125 - 1.0).collect();
        let ref_d = rust_dot_scalar(&a, &b);
        let ref_n = rust_norm2_scalar(&a);
        let avx2_d = unsafe { rust_dot_avx2(&a, &b) };
        let fma_d = unsafe { rust_dot_avx2_fma(&a, &b) };
        let c_d = unsafe { c_dot_f32_avx2_fma(a.as_ptr(), b.as_ptr(), len) };
        let asm_d = unsafe { asm_dot_f32_avx2_fma(a.as_ptr(), b.as_ptr(), len) };
        let blood_d = unsafe { blood_dot_f32(a.as_ptr(), len, b.as_ptr(), len) };
        let fma_n = unsafe { rust_norm2_avx2_fma(&a) };
        let c_n = unsafe { c_norm2_f32_avx2_fma(a.as_ptr(), len) };
        let asm_n = unsafe { asm_norm2_f32_avx2_fma(a.as_ptr(), len) };
        let blood_n = unsafe { blood_norm2_f32(a.as_ptr(), len) };
        assert_eq!(ref_d.to_bits(), avx2_d.to_bits(), "avx2 non-FMA bit-exact failed at len={len}");
        for (name, got, want) in [
            ("rust_fma_dot", fma_d, ref_d),
            ("c_dot", c_d, ref_d),
            ("asm_dot", asm_d, ref_d),
            ("blood_dot", blood_d, ref_d),
            ("rust_fma_norm2", fma_n, ref_n),
            ("c_norm2", c_n, ref_n),
            ("asm_norm2", asm_n, ref_n),
            ("blood_norm2", blood_n, ref_n),
        ] {
            assert!((got - want).abs() <= 1e-4, "{name} mismatch at len={len}: got={got} want={want}");
        }
    }
    println!("Equivalence OK across lengths 0..=100 (all 4 languages + bit-exact AVX2 non-FMA).");
}

fn bench_dot_suite(label: &str, count: usize, dim: usize, rounds: usize) {
    let (store, query) = fill_vectors(count, dim);
    let bytes = (count * dim * 4) as f64;
    let mut times: [Vec<f64>; 6] = std::array::from_fn(|_| Vec::with_capacity(rounds));
    let names = [
        "Rust scalar (8-lane)",
        "Rust AVX2 (rustxng)",
        "Rust AVX2+FMA (4x8)",
        "C11 AVX2+FMA (4x8)",
        "ASM x86_64 AVX2+FMA",
        "Blood 0.0.22 f32x8 FMA",
    ];
    let run_one = |idx: usize| -> f32 {
        let mut acc = 0.0f32;
        for row in store.chunks_exact(dim) {
            acc += match idx {
                0 => rust_dot_scalar(row, &query),
                1 => unsafe { rust_dot_avx2(row, &query) },
                2 => unsafe { rust_dot_avx2_fma(row, &query) },
                3 => unsafe { c_dot_f32_avx2_fma(row.as_ptr(), query.as_ptr(), dim) },
                4 => unsafe { asm_dot_f32_avx2_fma(row.as_ptr(), query.as_ptr(), dim) },
                _ => unsafe { blood_dot_f32(row.as_ptr(), dim, query.as_ptr(), dim) },
            };
        }
        black_box(acc)
    };
    // Warm up every implementation once before timing.
    for idx in 0..6 {
        black_box(run_one(idx));
    }
    for _ in 0..rounds {
        for idx in 0..6 {
            let t0 = Instant::now();
            black_box(run_one(idx));
            times[idx].push(t0.elapsed().as_secs_f64() * 1000.0);
        }
    }
    println!("\n=== {label} (dot, {count} x {dim}, {rounds} rounds, bytes={:.1} MB) ===", bytes / (1024.0 * 1024.0));
    let base = median(times[0].clone());
    for (idx, name) in names.iter().enumerate() {
        let ms = median(times[idx].clone());
        let gbps = (bytes / 1e9) / (ms / 1000.0);
        println!("  {name:<24} {:8.3} ms | {:6.2} GB/s | {:5.2}x vs scalar", ms, gbps, base / ms);
    }
}

fn bench_norm_suite(label: &str, count: usize, dim: usize, rounds: usize) {
    let (store, _) = fill_vectors(count, dim);
    let bytes = (count * dim * 4) as f64;
    let mut times: [Vec<f64>; 5] = std::array::from_fn(|_| Vec::with_capacity(rounds));
    let names = [
        "Rust scalar (8-lane)",
        "Rust AVX2+FMA (4x8)",
        "C11 AVX2+FMA (4x8)",
        "ASM x86_64 AVX2+FMA",
        "Blood 0.0.22 f32x8 FMA",
    ];
    let run_one = |idx: usize| -> f32 {
        let mut acc = 0.0f32;
        for row in store.chunks_exact(dim) {
            acc += match idx {
                0 => rust_norm2_scalar(row),
                1 => unsafe { rust_norm2_avx2_fma(row) },
                2 => unsafe { c_norm2_f32_avx2_fma(row.as_ptr(), dim) },
                3 => unsafe { asm_norm2_f32_avx2_fma(row.as_ptr(), dim) },
                _ => unsafe { blood_norm2_f32(row.as_ptr(), dim) },
            };
        }
        black_box(acc)
    };
    for idx in 0..5 {
        black_box(run_one(idx));
    }
    for _ in 0..rounds {
        for idx in 0..5 {
            let t0 = Instant::now();
            black_box(run_one(idx));
            times[idx].push(t0.elapsed().as_secs_f64() * 1000.0);
        }
    }
    println!("\n=== {label} (norm2, {count} x {dim}, {rounds} rounds, bytes={:.1} MB) ===", bytes / (1024.0 * 1024.0));
    let base = median(times[0].clone());
    for (idx, name) in names.iter().enumerate() {
        let ms = median(times[idx].clone());
        let gbps = (bytes / 1e9) / (ms / 1000.0);
        println!("  {name:<24} {:8.3} ms | {:6.2} GB/s | {:5.2}x vs scalar", ms, gbps, base / ms);
    }
}

fn bench_batch_suite(label: &str, count: usize, dim: usize, rounds: usize) {
    let (store, query) = fill_vectors(count, dim);
    let mut out = vec![0.0f32; count];
    let bytes = (count * dim * 4) as f64;
    let mut times: [Vec<f64>; 4] = std::array::from_fn(|_| Vec::with_capacity(rounds));
    let names = [
        "Rust AVX2+FMA batch",
        "C11 AVX2+FMA batch",
        "ASM x86_64 AVX2+FMA batch",
        "Blood 0.0.22 f32x8 batch",
    ];
    let run_one = |idx: usize, out: &mut [f32]| {
        match idx {
            0 => {
                for (dst, row) in out.iter_mut().zip(store.chunks_exact(dim)) {
                    *dst = unsafe { rust_dot_avx2_fma(row, &query) };
                }
            }
            1 => unsafe {
                c_dot_batch_f32_avx2_fma(store.as_ptr(), query.as_ptr(), dim, count, out.as_mut_ptr());
            },
            2 => {
                for (dst, row) in out.iter_mut().zip(store.chunks_exact(dim)) {
                    *dst = unsafe { asm_dot_f32_avx2_fma(row.as_ptr(), query.as_ptr(), dim) };
                }
            }
            _ => {
                let done = unsafe {
                    blood_dot_batch_f32(
                        store.as_ptr(),
                        store.len(),
                        query.as_ptr(),
                        query.len(),
                        dim,
                        count,
                        out.as_mut_ptr(),
                        out.len(),
                    )
                };
                assert_eq!(done, count, "blood_dot_batch_f32 truncated");
            }
        }
        black_box(out[0] + out[count - 1]);
    };
    for idx in 0..4 {
        run_one(idx, &mut out);
    }
    for _ in 0..rounds {
        for idx in 0..4 {
            let t0 = Instant::now();
            run_one(idx, &mut out);
            times[idx].push(t0.elapsed().as_secs_f64() * 1000.0);
        }
    }
    println!("\n=== {label} BATCHED (1 boundary call, {count} x {dim}, {rounds} rounds, bytes={:.1} MB) ===", bytes / (1024.0 * 1024.0));
    let base = median(times[0].clone());
    for (idx, name) in names.iter().enumerate() {
        let ms = median(times[idx].clone());
        let gbps = (bytes / 1e9) / (ms / 1000.0);
        println!("  {name:<26} {:8.3} ms | {:6.2} GB/s | {:5.2}x vs Rust FMA", ms, gbps, base / ms);
    }
}

fn main() {
    assert!(is_x86_feature_detected!("avx2") && is_x86_feature_detected!("fma"), "AVX2+FMA required");
    check_equiv();
    bench_dot_suite("L3-resident", 1_024, 768, 30);
    bench_dot_suite("DRAM-bound", 100_000, 768, 15);
    bench_batch_suite("L3-resident", 1_024, 768, 30);
    bench_batch_suite("DRAM-bound", 100_000, 768, 15);
    bench_norm_suite("L3-resident", 1_024, 768, 30);
    bench_norm_suite("DRAM-bound", 100_000, 768, 15);
}
