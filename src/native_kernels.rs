//! Optional C11 + x86_64 AVX2+FMA kernels, linked by the `native-kernels` feature.
//!
//! The default build stays pure safe Rust. With the feature on, `build.rs`
//! compiles `native/c/kernels.c` and `native/asm/kernels_avx2_fma.S` (x86_64
//! Linux only) into a static library, and this module wraps every entry point
//! with slice-length and bounds validation plus a runtime AVX2+FMA check that
//! falls back to plain Rust.

mod ffi {
    unsafe extern "C" {
        pub(crate) fn c_dot_f32(a: *const f32, b: *const f32, n: usize) -> f32;
        pub(crate) fn c_norm2_f32(a: *const f32, n: usize) -> f32;
        pub(crate) fn c_dot_batch_f32(
            store: *const f32,
            query: *const f32,
            dim: usize,
            count: usize,
            out: *mut f32,
        );
        pub(crate) fn c_score_accum_f32(
            ids: *const u32,
            weights: *const f32,
            n: usize,
            scores: *mut f32,
            scores_len: usize,
        );
        pub(crate) fn asm_dot_f32(a: *const f32, b: *const f32, n: usize) -> f32;
        pub(crate) fn asm_norm2_f32(a: *const f32, n: usize) -> f32;
        pub(crate) fn asm_dot_batch_f32(
            store: *const f32,
            query: *const f32,
            dim: usize,
            count: usize,
            out: *mut f32,
        );
    }
}

/// True when the CPU supports the linked AVX2+FMA kernels.
pub fn avx2_fma_available() -> bool {
    is_x86_feature_detected!("avx2") && is_x86_feature_detected!("fma")
}

/// Sequential reference dot product; also the fallback without AVX2+FMA.
fn scalar_dot(left: &[f32], right: &[f32]) -> f32 {
    left.iter().zip(right).map(|(a, b)| a * b).sum()
}

/// Panics when the slices cannot hold the `dim * count` batch geometry.
fn check_batch(store: &[f32], query: &[f32], dim: usize, count: usize, out: &[f32]) {
    let needed = dim
        .checked_mul(count)
        .expect("dim * count overflows the address space");
    assert!(
        store.len() >= needed,
        "store holds {} floats, batch needs dim * count = {needed}",
        store.len()
    );
    assert!(
        query.len() >= dim,
        "query holds {} floats, dim is {dim}",
        query.len()
    );
    assert!(
        out.len() >= count,
        "out holds {} floats, count is {count}",
        out.len()
    );
}

/// Dot product over the shorter slice via the C11 kernel.
pub fn c_dot_f32(left: &[f32], right: &[f32]) -> f32 {
    let len = left.len().min(right.len());
    if !avx2_fma_available() {
        return scalar_dot(&left[..len], &right[..len]);
    }
    // SAFETY: both pointers stay valid for `len` floats and the kernel reads only those.
    unsafe { ffi::c_dot_f32(left.as_ptr(), right.as_ptr(), len) }
}

/// Squared L2 norm via the C11 kernel.
pub fn c_norm2_f32(values: &[f32]) -> f32 {
    if !avx2_fma_available() {
        return scalar_dot(values, values);
    }
    // SAFETY: the pointer stays valid for `values.len()` floats.
    unsafe { ffi::c_norm2_f32(values.as_ptr(), values.len()) }
}

/// Dot product over the shorter slice via the AVX2+FMA ASM kernel.
pub fn asm_dot_f32(left: &[f32], right: &[f32]) -> f32 {
    let len = left.len().min(right.len());
    if !avx2_fma_available() {
        return scalar_dot(&left[..len], &right[..len]);
    }
    // SAFETY: both pointers stay valid for `len` floats and the kernel reads only those.
    unsafe { ffi::asm_dot_f32(left.as_ptr(), right.as_ptr(), len) }
}

/// Squared L2 norm via the AVX2+FMA ASM kernel.
pub fn asm_norm2_f32(values: &[f32]) -> f32 {
    if !avx2_fma_available() {
        return scalar_dot(values, values);
    }
    // SAFETY: the pointer stays valid for `values.len()` floats.
    unsafe { ffi::asm_norm2_f32(values.as_ptr(), values.len()) }
}

/// Batched dots of `count` rows of `dim` floats against `query`, via C11.
///
/// Panics when `store`, `query` or `out` cannot hold the batch geometry.
pub fn c_dot_batch_f32(store: &[f32], query: &[f32], dim: usize, count: usize, out: &mut [f32]) {
    check_batch(store, query, dim, count, out);
    if dim == 0 {
        out[..count].fill(0.0);
        return;
    }
    if !avx2_fma_available() {
        for (dst, row) in out[..count].iter_mut().zip(store.chunks_exact(dim)) {
            *dst = scalar_dot(row, &query[..dim]);
        }
        return;
    }
    // SAFETY: check_batch validated every length for exactly this geometry.
    unsafe { ffi::c_dot_batch_f32(store.as_ptr(), query.as_ptr(), dim, count, out.as_mut_ptr()) }
}

/// Batched dots of `count` rows of `dim` floats against `query`, via ASM.
///
/// Panics when `store`, `query` or `out` cannot hold the batch geometry.
pub fn asm_dot_batch_f32(store: &[f32], query: &[f32], dim: usize, count: usize, out: &mut [f32]) {
    check_batch(store, query, dim, count, out);
    if dim == 0 {
        out[..count].fill(0.0);
        return;
    }
    if !avx2_fma_available() {
        for (dst, row) in out[..count].iter_mut().zip(store.chunks_exact(dim)) {
            *dst = scalar_dot(row, &query[..dim]);
        }
        return;
    }
    // SAFETY: check_batch validated every length for exactly this geometry.
    unsafe { ffi::asm_dot_batch_f32(store.as_ptr(), query.as_ptr(), dim, count, out.as_mut_ptr()) }
}

/// Adds `weights[i]` into `scores[ids[i]]`, skipping ids outside `scores`.
pub fn c_score_accum_f32(ids: &[u32], weights: &[f32], scores: &mut [f32]) {
    let len = ids.len().min(weights.len());
    if !avx2_fma_available() {
        for (id, weight) in ids[..len].iter().zip(&weights[..len]) {
            if (*id as usize) < scores.len() {
                scores[*id as usize] += *weight;
            }
        }
        return;
    }
    // SAFETY: pointers stay valid for `len` elements and the kernel bounds-checks every id.
    unsafe {
        ffi::c_score_accum_f32(
            ids.as_ptr(),
            weights.as_ptr(),
            len,
            scores.as_mut_ptr(),
            scores.len(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Same xorshift sampler as the vector tests.
    fn sample(seed: &mut u32) -> f32 {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 17;
        *seed ^= *seed << 5;
        *seed as f32 / u32::MAX as f32 * 2.0 - 1.0
    }

    fn assert_close(got: f32, want: f32, len: usize) {
        assert!(
            (got - want).abs() <= 1e-4_f32.max(1e-5 * want.abs()),
            "len={len}: {got} != {want}"
        );
    }

    #[test]
    fn kernels_agree_across_short_lengths() {
        if !avx2_fma_available() {
            return;
        }
        let mut seed = 0x1234_5678_u32;
        for len in 0..=100 {
            let a: Vec<_> = (0..len).map(|_| sample(&mut seed)).collect();
            let b: Vec<_> = (0..len).map(|_| sample(&mut seed)).collect();
            let want = scalar_dot(&a, &b);
            assert_close(c_dot_f32(&a, &b), want, len);
            assert_close(asm_dot_f32(&a, &b), want, len);
            let want_norm = scalar_dot(&a, &a);
            assert_close(c_norm2_f32(&a), want_norm, len);
            assert_close(asm_norm2_f32(&a), want_norm, len);
        }
    }

    #[test]
    fn kernels_agree_on_768_dim_vectors() {
        if !avx2_fma_available() {
            return;
        }
        let mut seed = 0xDEAD_BEEF_u32;
        for _ in 0..16 {
            let a: Vec<_> = (0..768).map(|_| sample(&mut seed)).collect();
            let b: Vec<_> = (0..768).map(|_| sample(&mut seed)).collect();
            let want = scalar_dot(&a, &b);
            assert_close(c_dot_f32(&a, &b), want, 768);
            assert_close(asm_dot_f32(&a, &b), want, 768);
            let want_norm = scalar_dot(&a, &a);
            assert_close(c_norm2_f32(&a), want_norm, 768);
            assert_close(asm_norm2_f32(&a), want_norm, 768);
        }
    }

    #[test]
    fn batch_kernels_match_per_row_dots() {
        if !avx2_fma_available() {
            return;
        }
        let mut seed = 0x0BAD_C0DE_u32;
        for (rows, dim) in [(0, 768), (1, 1), (3, 8), (5, 31), (17, 768)] {
            let store: Vec<_> = (0..rows * dim).map(|_| sample(&mut seed)).collect();
            let query: Vec<_> = (0..dim).map(|_| sample(&mut seed)).collect();
            let mut c_out = vec![0.0_f32; rows];
            let mut asm_out = vec![0.0_f32; rows];
            c_dot_batch_f32(&store, &query, dim, rows, &mut c_out);
            asm_dot_batch_f32(&store, &query, dim, rows, &mut asm_out);
            for row in 0..rows {
                let want = scalar_dot(&store[row * dim..], &query);
                assert_close(c_out[row], want, dim);
                assert_close(asm_out[row], want, dim);
            }
        }
    }

    #[test]
    fn batch_writes_only_the_requested_rows() {
        if !avx2_fma_available() {
            return;
        }
        let store = [1.0_f32; 24];
        let query = [0.5_f32; 8];
        let mut out = [f32::NAN; 5];
        asm_dot_batch_f32(&store, &query, 8, 3, &mut out);
        assert_eq!(&out[..3], &[4.0; 3]);
        assert!(out[3].is_nan() && out[4].is_nan());
        let mut c_out = [f32::NAN; 5];
        c_dot_batch_f32(&store, &query, 8, 3, &mut c_out);
        assert_eq!(&c_out[..3], &[4.0; 3]);
        assert!(c_out[3].is_nan() && c_out[4].is_nan());
    }

    #[test]
    fn score_accum_skips_out_of_range_ids() {
        if !avx2_fma_available() {
            return;
        }
        let mut seed = 0xC0FF_EE00_u32;
        let ids = [0_u32, 3, 4, u32::MAX, 2, 0, 3, 5, 1];
        let weights: Vec<_> = (0..ids.len()).map(|_| sample(&mut seed)).collect();
        let mut got = vec![1.0_f32; 4];
        c_score_accum_f32(&ids, &weights, &mut got);
        let mut want = vec![1.0_f32; 4];
        for (id, weight) in ids.iter().zip(&weights) {
            if (*id as usize) < want.len() {
                want[*id as usize] += *weight;
            }
        }
        assert_eq!(got, want);

        // Every id out of range for an empty score table: nothing is written.
        let mut none = Vec::<f32>::new();
        c_score_accum_f32(&[7, u32::MAX], &[1.0, 2.0], &mut none);
        assert!(none.is_empty());

        // Empty inputs stay a no-op.
        let mut untouched = [5.0_f32];
        c_score_accum_f32(&[], &[], &mut untouched);
        assert_eq!(untouched, [5.0]);
    }

    #[test]
    fn score_accum_matches_dense_random_ids() {
        if !avx2_fma_available() {
            return;
        }
        let mut seed = 0x5EED_1234_u32;
        let scores_len = 64_usize;
        let ids: Vec<u32> = (0..768)
            .map(|_| {
                ((sample(&mut seed) + 1.0) * 0.5 * scores_len as f32) as u32 % scores_len as u32
            })
            .collect();
        let weights: Vec<_> = (0..768).map(|_| sample(&mut seed)).collect();
        let mut got = vec![0.0_f32; scores_len];
        c_score_accum_f32(&ids, &weights, &mut got);
        let mut want = vec![0.0_f32; scores_len];
        for (id, weight) in ids.iter().zip(&weights) {
            want[*id as usize] += *weight;
        }
        assert_eq!(got, want);
    }

    #[test]
    fn zero_lengths_are_safe() {
        if !avx2_fma_available() {
            return;
        }
        let empty: [f32; 0] = [];
        assert_eq!(c_dot_f32(&empty, &empty).to_bits(), 0.0_f32.to_bits());
        assert_eq!(asm_dot_f32(&empty, &empty).to_bits(), 0.0_f32.to_bits());
        assert_eq!(c_norm2_f32(&empty).to_bits(), 0.0_f32.to_bits());
        assert_eq!(asm_norm2_f32(&empty).to_bits(), 0.0_f32.to_bits());
        let mut out: [f32; 0] = [];
        c_dot_batch_f32(&[], &[1.0], 0, 0, &mut out);
        asm_dot_batch_f32(&[], &[1.0], 0, 0, &mut out);
        let store: [f32; 0] = [];
        let query = [2.0_f32; 8];
        let mut zeros = [f32::NAN; 3];
        c_dot_batch_f32(&store, &query, 0, 3, &mut zeros);
        assert_eq!(zeros, [0.0; 3]);
        let mut asm_zeros = [f32::NAN; 3];
        asm_dot_batch_f32(&store, &query, 0, 3, &mut asm_zeros);
        assert_eq!(asm_zeros, [0.0; 3]);
    }

    #[test]
    fn dot_uses_the_shorter_length() {
        if !avx2_fma_available() {
            return;
        }
        let a = vec![1.0_f32; 10];
        let b = vec![0.5_f32; 4];
        assert_eq!(c_dot_f32(&a, &b), 2.0);
        assert_eq!(asm_dot_f32(&a, &b), 2.0);
        assert_eq!(c_dot_f32(&b, &a), 2.0);
        assert_eq!(asm_dot_f32(&b, &a), 2.0);
    }
}
