//! Optional C11 and assembly kernels for x86_64 and AArch64 Linux.

mod ffi {
    unsafe extern "C" {
        pub(crate) fn c_dot_i8(a: *const i8, b: *const i8, n: usize) -> i32;
        pub(crate) fn asm_dot_i8(a: *const i8, b: *const i8, n: usize) -> i32;
        pub(crate) fn c_dot_batch_i8(
            store: *const i8,
            scales: *const f32,
            query: *const i8,
            query_scale: f32,
            dim: usize,
            count: usize,
            out: *mut f32,
        );
        pub(crate) fn asm_dot_batch_i8(
            store: *const i8,
            scales: *const f32,
            query: *const i8,
            query_scale: f32,
            dim: usize,
            count: usize,
            out: *mut f32,
        );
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
        pub(crate) fn rxng_rrf_score_batch_f64(
            ranks: *const u32,
            weights: *const f64,
            mults: *const f64,
            k: f64,
            n: usize,
            out: *mut f64,
        );
        pub(crate) fn rxng_html_to_text(
            src: *const u8,
            len: usize,
            dst: *mut u8,
            dst_cap: usize,
        ) -> usize;
        pub(crate) fn rxng_memmem_ci(
            hay: *const u8,
            hay_len: usize,
            needle_lower: *const u8,
            needle_len: usize,
        ) -> isize;
        pub(crate) fn rxng_url_hash64(data: *const u8, len: usize) -> u64;
        pub(crate) fn rxng_hash64_fast(data: *const u8, len: usize) -> u64;
        pub(crate) fn rxng_simhash_hamming_256(a: *const u64, b: *const u64) -> u32;
        pub(crate) fn rxng_jaccard_u64(
            a: *const u64,
            a_len: usize,
            b: *const u64,
            b_len: usize,
        ) -> f64;
        pub(crate) fn rxng_rank_fuse_batch_f64(
            base: *const f64,
            authority: *const f64,
            bonus: *const f64,
            decay: *const f64,
            n: usize,
            out: *mut f64,
        );
        pub(crate) fn rxng_term_hits_mask(
            hay: *const u8,
            hay_len: usize,
            needles_lower: *const *const u8,
            needle_lens: *const usize,
            count: usize,
        ) -> u32;
        pub(crate) fn rxng_sha256_pow_solve(
            prefix: *const u8,
            prefix_len: usize,
            difficulty: u32,
            start_nonce: u64,
            max_iters: u64,
            out_nonce: *mut u64,
            out_hex: *mut std::ffi::c_char,
        ) -> std::ffi::c_int;
    }
}

#[cfg(test)]
thread_local! {
    static FORCE_SCALAR: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Checks for AVX2 and FMA on x86_64 or NEON on AArch64.
pub fn avx2_fma_available() -> bool {
    #[cfg(test)]
    if FORCE_SCALAR.get() {
        return false;
    }
    #[cfg(target_arch = "x86_64")]
    {
        is_x86_feature_detected!("avx2") && is_x86_feature_detected!("fma")
    }
    #[cfg(target_arch = "aarch64")]
    {
        std::arch::is_aarch64_feature_detected!("neon")
    }
}

/// Sequential reference dot product; also the fallback without AVX2+FMA.
fn scalar_dot(left: &[f32], right: &[f32]) -> f32 {
    left.iter().zip(right).map(|(a, b)| a * b).sum()
}

fn valid_batch<T>(store: &[T], query: &[T], dim: usize, count: usize, out: &[f32]) -> bool {
    dim <= query.len()
        && count <= out.len()
        && dim.checked_mul(count).is_some_and(|n| n <= store.len())
}

fn scalar_dot_i8(left: &[i8], right: &[i8]) -> i32 {
    left.iter().zip(right).fold(0_i32, |sum, (&x, &y)| {
        sum.wrapping_add(i32::from(x) * i32::from(y))
    })
}

/// Computes the signed dot over the shorter slice, wrapping at 32 bits.
pub fn c_dot_i8(left: &[i8], right: &[i8]) -> i32 {
    if !avx2_fma_available() {
        return scalar_dot_i8(left, right);
    }
    let len = left.len().min(right.len());
    // SAFETY: Both inputs contain at least len bytes and SIMD is available.
    unsafe { ffi::c_dot_i8(left.as_ptr(), right.as_ptr(), len) }
}

/// Computes the signed dot over the shorter slice, wrapping at 32 bits.
pub fn asm_dot_i8(left: &[i8], right: &[i8]) -> i32 {
    if !avx2_fma_available() {
        return scalar_dot_i8(left, right);
    }
    let len = left.len().min(right.len());
    // SAFETY: Both inputs contain at least len bytes and SIMD is available.
    unsafe { ffi::asm_dot_i8(left.as_ptr(), right.as_ptr(), len) }
}

type BatchI8 = unsafe extern "C" fn(*const i8, *const f32, *const i8, f32, usize, usize, *mut f32);

fn dot_batch_i8(
    kernel: BatchI8,
    store: &[i8],
    scales: &[f32],
    query: &[i8],
    query_scale: f32,
    (dim, count): (usize, usize),
    out: &mut [f32],
) {
    if count > scales.len() || !valid_batch(store, query, dim, count, out) {
        return;
    }
    if !avx2_fma_available() {
        for r in 0..count {
            let dot = scalar_dot_i8(&store[r * dim..(r + 1) * dim], &query[..dim]);
            out[r] = dot as f32 * (scales[r] * query_scale);
        }
        return;
    }
    // SAFETY: SIMD is available and all four slices cover the checked geometry.
    unsafe {
        kernel(
            store.as_ptr(),
            scales.as_ptr(),
            query.as_ptr(),
            query_scale,
            dim,
            count,
            out.as_mut_ptr(),
        )
    }
}

/// Scores scaled rows via C11, leaving output untouched on invalid bounds.
pub fn c_dot_batch_i8(
    store: &[i8],
    scales: &[f32],
    query: &[i8],
    query_scale: f32,
    dim: usize,
    count: usize,
    out: &mut [f32],
) {
    dot_batch_i8(
        ffi::c_dot_batch_i8,
        store,
        scales,
        query,
        query_scale,
        (dim, count),
        out,
    )
}

/// Scores scaled rows via assembly, leaving output untouched on invalid bounds.
pub fn asm_dot_batch_i8(
    store: &[i8],
    scales: &[f32],
    query: &[i8],
    query_scale: f32,
    dim: usize,
    count: usize,
    out: &mut [f32],
) {
    dot_batch_i8(
        ffi::asm_dot_batch_i8,
        store,
        scales,
        query,
        query_scale,
        (dim, count),
        out,
    )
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

/// Leaves output untouched if the requested batch exceeds any slice.
pub fn c_dot_batch_f32(store: &[f32], query: &[f32], dim: usize, count: usize, out: &mut [f32]) {
    if !valid_batch(store, query, dim, count, out) {
        return;
    }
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
    // SAFETY: valid_batch validated every length for exactly this geometry.
    unsafe { ffi::c_dot_batch_f32(store.as_ptr(), query.as_ptr(), dim, count, out.as_mut_ptr()) }
}

/// Leaves output untouched if the requested batch exceeds any slice.
pub fn asm_dot_batch_f32(store: &[f32], query: &[f32], dim: usize, count: usize, out: &mut [f32]) {
    if !valid_batch(store, query, dim, count, out) {
        return;
    }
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
    // SAFETY: valid_batch validated every length for exactly this geometry.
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

/// Computes `out[i] = (weights[i] / (k + ranks[i])) * mults[i]` via AVX2 ASM or C11 fallback.
pub fn rrf_score_batch_f64(ranks: &[u32], weights: &[f64], mults: &[f64], k: f64, out: &mut [f64]) {
    let n = ranks
        .len()
        .min(weights.len())
        .min(mults.len())
        .min(out.len());
    if n == 0 {
        return;
    }
    #[cfg(test)]
    if FORCE_SCALAR.get() {
        for i in 0..n {
            out[i] = (weights[i] / (k + ranks[i] as f64)) * mults[i];
        }
        return;
    }
    // SAFETY: all four slices have at least `n` elements.
    unsafe {
        ffi::rxng_rrf_score_batch_f64(
            ranks.as_ptr(),
            weights.as_ptr(),
            mults.as_ptr(),
            k,
            n,
            out.as_mut_ptr(),
        );
    }
}

/// Strips HTML tags, decodes entities, and collapses whitespace in one SIMD-accelerated pass.
pub fn html_to_text(html: &str, max_bytes: usize) -> String {
    if html.is_empty() || max_bytes == 0 {
        return String::new();
    }
    let cap = html.len().min(max_bytes) + 16;
    let mut buf = vec![0u8; cap];
    // SAFETY: `html` and `buf` are valid for their respective lengths.
    let n = unsafe { ffi::rxng_html_to_text(html.as_ptr(), html.len(), buf.as_mut_ptr(), cap) };
    buf.truncate(n.min(max_bytes));
    while !buf.is_empty() && std::str::from_utf8(&buf).is_err() {
        buf.pop();
    }
    String::from_utf8(buf).unwrap_or_default()
}

/// Case-insensitive substring search via AVX2 ASM (needle must be ASCII-lowercased).
pub fn memmem_ci(hay: &[u8], needle_lower: &[u8]) -> Option<usize> {
    if needle_lower.is_empty() {
        return Some(0);
    }
    if needle_lower.len() > hay.len() {
        return None;
    }
    // SAFETY: both slices are valid for their lengths.
    let pos = unsafe {
        ffi::rxng_memmem_ci(
            hay.as_ptr(),
            hay.len(),
            needle_lower.as_ptr(),
            needle_lower.len(),
        )
    };
    (pos >= 0).then_some(pos as usize)
}

/// Fast 64-bit canonical URL hash using x86_64 128-bit multiply mixing.
pub fn url_hash64(data: &[u8]) -> u64 {
    // SAFETY: `data` is valid for `data.len()` bytes.
    unsafe { ffi::rxng_url_hash64(data.as_ptr(), data.len()) }
}

#[cfg(test)]
fn forced_scalar() -> bool {
    FORCE_SCALAR.get()
}

#[cfg(not(test))]
fn forced_scalar() -> bool {
    false
}

/// In-process 64-bit map-key hash using CRC32C when SSE4.2 is present.
///
/// Values depend on the CPU and structured inputs can collide, so never persist
/// them or treat equal hashes as equal keys.
pub fn hash64_fast(data: &[u8]) -> u64 {
    if forced_scalar() {
        return url_hash64(data);
    }
    // SAFETY: `data` is valid for `data.len()` bytes.
    unsafe { ffi::rxng_hash64_fast(data.as_ptr(), data.len()) }
}

/// Number of differing bits between two 256-bit fingerprints.
pub fn simhash_hamming_256(a: &[u64; 4], b: &[u64; 4]) -> u32 {
    if forced_scalar() {
        return a.iter().zip(b).map(|(x, y)| (x ^ y).count_ones()).sum();
    }
    // SAFETY: both arrays hold the four words the kernel reads.
    unsafe { ffi::rxng_simhash_hamming_256(a.as_ptr(), b.as_ptr()) }
}

/// Jaccard similarity of two ascending slices as sets; 0.0 when both are empty.
pub fn jaccard_u64(a: &[u64], b: &[u64]) -> f64 {
    if forced_scalar() {
        let left: std::collections::BTreeSet<_> = a.iter().collect();
        let right: std::collections::BTreeSet<_> = b.iter().collect();
        let union = left.union(&right).count();
        return if union == 0 {
            0.0
        } else {
            left.intersection(&right).count() as f64 / union as f64
        };
    }
    // SAFETY: each pointer is valid for its own length.
    unsafe { ffi::rxng_jaccard_u64(a.as_ptr(), a.len(), b.as_ptr(), b.len()) }
}

/// Writes `fma(base, authority, bonus) * decay` over the shortest slice.
pub fn rank_fuse_batch_f64(
    base: &[f64],
    authority: &[f64],
    bonus: &[f64],
    decay: &[f64],
    out: &mut [f64],
) {
    let n = base
        .len()
        .min(authority.len())
        .min(bonus.len())
        .min(decay.len())
        .min(out.len());
    // The C fallback rounds twice; `mul_add` keeps every CPU bit-exact with the ASM.
    if !avx2_fma_available() {
        for i in 0..n {
            out[i] = base[i].mul_add(authority[i], bonus[i]) * decay[i];
        }
        return;
    }
    // SAFETY: all five slices have at least `n` elements.
    unsafe {
        ffi::rxng_rank_fuse_batch_f64(
            base.as_ptr(),
            authority.as_ptr(),
            bonus.as_ptr(),
            decay.as_ptr(),
            n,
            out.as_mut_ptr(),
        );
    }
}

/// Bit `i` is set when ASCII-lowercased `needles_lower[i]` occurs in `hay`.
///
/// Matching ignores ASCII case in `hay`. Empty needles never match, and needles
/// past the 32nd are ignored.
pub fn term_hits_mask(hay: &[u8], needles_lower: &[&[u8]]) -> u32 {
    let count = needles_lower.len().min(32);
    if forced_scalar() {
        return needles_lower[..count]
            .iter()
            .enumerate()
            .filter(|(_, needle)| {
                !needle.is_empty()
                    && hay.windows(needle.len()).any(|window| {
                        window
                            .iter()
                            .zip(needle.iter())
                            .all(|(h, n)| h.to_ascii_lowercase() == *n)
                    })
            })
            .fold(0, |mask, (i, _)| mask | 1 << i);
    }
    let mut pointers = [std::ptr::null::<u8>(); 32];
    let mut lengths = [0usize; 32];
    for (i, needle) in needles_lower[..count].iter().enumerate() {
        pointers[i] = needle.as_ptr();
        lengths[i] = needle.len();
    }
    // SAFETY: the first `count` entries borrow live slices with matching lengths.
    unsafe {
        ffi::rxng_term_hits_mask(
            hay.as_ptr(),
            hay.len(),
            pointers.as_ptr(),
            lengths.as_ptr(),
            count,
        )
    }
}

/// Solves a SHA-256 leading-hex-zero Proof-of-Work challenge using SHA-NI ASM when available.
pub fn sha256_pow_solve(
    prefix: &[u8],
    difficulty: u32,
    start_nonce: u64,
    max_iters: u64,
) -> Option<(u64, String)> {
    let mut nonce = 0u64;
    let mut hex = [0u8; 65];
    // SAFETY: `prefix`, `nonce`, and `hex` (65 bytes) satisfy the C ABI contract.
    let ok = unsafe {
        ffi::rxng_sha256_pow_solve(
            prefix.as_ptr(),
            prefix.len(),
            difficulty,
            start_nonce,
            max_iters,
            &mut nonce,
            hex.as_mut_ptr() as *mut std::ffi::c_char,
        )
    };
    if ok != 1 {
        return None;
    }
    let nul = hex.iter().position(|&b| b == 0).unwrap_or(64);
    Some((nonce, String::from_utf8_lossy(&hex[..nul]).into_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signed_dots_match_scalar_across_tails_and_extremes() {
        for n in [0, 1, 7, 15, 16, 17, 31, 32, 33, 384, 1024, 65_536, 131_073] {
            let a: Vec<i8> = (0..n).map(|x| (x * 43 + 128) as i8).collect();
            let b: Vec<i8> = (0..=n).map(|x| (x * 71 + 127) as i8).collect();
            let min = vec![i8::MIN; n];
            let max = vec![i8::MAX; n];
            for (x, y) in [(&a, &b), (&b, &a), (&min, &min), (&min, &max), (&max, &max)] {
                let want = x
                    .iter()
                    .zip(y)
                    .map(|(&l, &r)| i64::from(l) * i64::from(r))
                    .sum::<i64>() as i32;
                for dot in [c_dot_i8, asm_dot_i8] {
                    assert_eq!(both_paths(|| dot(x, y)), (want, want), "n={n}");
                }
            }
        }
    }

    #[test]
    fn signed_batches_match_scaled_dots_bit_for_bit() {
        let scales = [0.013_f32, 0.19, 0.07, 0.051];
        let query_scale = 0.0071_f32;
        for dim in [0, 1, 7, 15, 16, 17, 31, 32, 33, 384, 1024, 65_536] {
            let mut store = vec![i8::MIN; dim * scales.len()];
            store[dim..2 * dim].fill(i8::MAX);
            for (i, x) in store[2 * dim..].iter_mut().enumerate() {
                *x = (i * 43 + 128) as i8;
            }
            let query = vec![i8::MIN; dim + 1];
            for count in [0, 1, 3, 4] {
                let mut expected = [99.0_f32; 5];
                for r in 0..count {
                    let dot = scalar_dot_i8(&store[r * dim..(r + 1) * dim], &query);
                    expected[r] = dot as f32 * (scales[r] * query_scale);
                }
                for kernel in [c_dot_batch_i8, asm_dot_batch_i8] {
                    let (scalar, native) = both_paths(|| {
                        let mut out = [99.0; 5];
                        kernel(&store, &scales, &query, query_scale, dim, count, &mut out);
                        out.map(f32::to_bits)
                    });
                    assert_eq!(scalar, expected.map(f32::to_bits), "dim={dim}");
                    assert_eq!(native, scalar, "dim={dim}, count={count}");
                }
            }
        }
    }

    #[test]
    fn invalid_signed_batches_preserve_output() {
        for kernel in [c_dot_batch_i8, asm_dot_batch_i8] {
            for (bytes, scales, query, dim, count) in [
                (7, 2, 4, 4, 2),
                (8, 1, 4, 4, 2),
                (8, 2, 3, 4, 2),
                (12, 3, 4, 4, 3),
                (8, 2, 4, usize::MAX, 2),
                (8, 2, 4, 2, usize::MAX),
                (0, 1, 0, 0, 2),
            ] {
                let result = both_paths(|| {
                    let mut out = [9.0; 2];
                    kernel(
                        &[1; 12][..bytes],
                        &[1.0; 3][..scales],
                        &[1; 4][..query],
                        1.0,
                        dim,
                        count,
                        &mut out,
                    );
                    out
                });
                assert_eq!(result, ([9.0; 2], [9.0; 2]));
            }
        }
    }

    #[test]
    fn invalid_batches_leave_output_untouched() {
        for kernel in [c_dot_batch_f32, asm_dot_batch_f32] {
            for (len, dim, rows) in [
                (7, 4, 2),
                (12, 6, 2),
                (12, 4, 3),
                (1, usize::MAX, 2),
                (1, 2, usize::MAX),
            ] {
                let mut out = [9.0; 2];
                kernel(&[1.0; 12][..len], &[1.0; 4], dim, rows, &mut out);
                assert_eq!(out, [9.0; 2]);
            }
        }
    }

    #[test]
    fn forced_scalar_and_native_paths_agree_on_tails_and_top_k() {
        for scalar in [false, true] {
            FORCE_SCALAR.set(scalar);
            if scalar {
                assert!(!avx2_fma_available());
            }
            for dim in 1..=65 {
                let query = vec![0.25; dim];
                let rows = 37;
                let store: Vec<f32> = (0..rows)
                    .flat_map(|i| std::iter::repeat_n(((i * 17) % rows) as f32, dim))
                    .collect();
                let reference: Vec<_> = store
                    .chunks_exact(dim)
                    .map(|r| scalar_dot(r, &query))
                    .collect();
                let top = |scores: &[f32]| {
                    let mut indices: Vec<_> = (0..scores.len()).collect();
                    indices.sort_by(|&a, &b| scores[b].total_cmp(&scores[a]));
                    indices.truncate(10);
                    indices
                };
                for kernel in [c_dot_batch_f32, asm_dot_batch_f32] {
                    let mut scores = vec![f32::NAN; rows];
                    kernel(&store, &query, dim, rows, &mut scores);
                    assert_eq!(scores, reference);
                    assert_eq!(top(&scores), top(&reference));
                }
            }
            for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
                for index in [0, 8, 32, 34] {
                    let mut row = [1.0; 35];
                    row[index] = bad;
                    let ones = [1.0; 35];
                    for dot in [c_dot_f32, asm_dot_f32] {
                        let actual = dot(&row, &ones);
                        assert!(actual == bad || (bad.is_nan() && actual.is_nan()));
                    }
                    for norm in [c_norm2_f32, asm_norm2_f32] {
                        assert!(!norm(&row).is_finite());
                    }
                    for batch in [c_dot_batch_f32, asm_dot_batch_f32] {
                        let mut scores = [0.0; 1];
                        batch(&row, &ones, 35, 1, &mut scores);
                        assert!(scores[0] == bad || (bad.is_nan() && scores[0].is_nan()));
                    }
                }
            }
            let mut scores = [0.0; 2];
            c_score_accum_f32(&[0, 1, 3], &[1., 2.], &mut scores);
            assert_eq!(scores, [1., 2.]);
            FORCE_SCALAR.set(false);
        }
    }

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
        let a = vec![1.0_f32; 10];
        let b = vec![0.5_f32; 4];
        assert_eq!(c_dot_f32(&a, &b), 2.0);
        assert_eq!(asm_dot_f32(&a, &b), 2.0);
        assert_eq!(c_dot_f32(&b, &a), 2.0);
        assert_eq!(asm_dot_f32(&b, &a), 2.0);
    }

    #[test]
    fn rrf_dispatch_matches_scalar_for_unsigned_ranks_and_partial_batches() {
        let ranks = [0, 1, u32::MAX, 1 << 31, 42, 2, 7, 3, u32::MAX];
        let weights = [0.85, 1.0, 1.15, 0.9, f64::NAN, f64::INFINITY, 2.0, 0.0, 0.5];
        for n in 0..=ranks.len() {
            let mut reference = [42.0; 10];
            let mut actual = reference;
            FORCE_SCALAR.set(true);
            rrf_score_batch_f64(&ranks, &weights[..n], &[1.5; 9], 6.25, &mut reference);
            FORCE_SCALAR.set(false);
            rrf_score_batch_f64(&ranks, &weights[..n], &[1.5; 9], 6.25, &mut actual);
            for (x, y) in actual.into_iter().zip(reference) {
                assert!(x.to_bits() == y.to_bits() || x.is_nan() && y.is_nan());
            }
        }
    }

    /// Runs `kernel` on the scalar fallback, then on the dispatched path.
    fn both_paths<T>(mut kernel: impl FnMut() -> T) -> (T, T) {
        FORCE_SCALAR.set(true);
        let scalar = kernel();
        FORCE_SCALAR.set(false);
        (scalar, kernel())
    }

    fn words(seed: &mut u32, len: usize, modulus: u64) -> Vec<u64> {
        (0..len)
            .map(|_| {
                sample(seed);
                u64::from(*seed) % modulus
            })
            .collect()
    }

    #[test]
    fn hash64_fast_is_stable_across_alignments_and_tails() {
        let data: Vec<u8> = (0..=255).collect();
        for len in 0..=100 {
            let slice = &data[1..1 + len];
            let (scalar, native) = both_paths(|| hash64_fast(slice));
            assert_eq!(scalar, url_hash64(slice));
            let mut shifted = vec![0u8; 3];
            shifted.extend_from_slice(slice);
            assert_eq!(native, hash64_fast(&shifted[3..]), "len={len}");
        }
        let distinct: std::collections::HashSet<_> =
            (0..=200).map(|len| hash64_fast(&data[..len])).collect();
        assert_eq!(distinct.len(), 201);
        assert_ne!(
            hash64_fast(b"AAAAAAAABBBBBBBBCCCCCCCC"),
            hash64_fast(b"BBBBBBBBAAAAAAAACCCCCCCC")
        );
    }

    #[test]
    fn simhash_hamming_matches_scalar() {
        let mut seed = 0x51A5_0001_u32;
        for _ in 0..64 {
            let mut fingerprint = || {
                let v = words(&mut seed, 8, u64::MAX);
                std::array::from_fn::<u64, 4, _>(|i| v[i] << 32 | v[i + 4])
            };
            let (a, b) = (fingerprint(), fingerprint());
            let (scalar, native) = both_paths(|| simhash_hamming_256(&a, &b));
            assert_eq!(scalar, native);
        }
        assert_eq!(simhash_hamming_256(&[0; 4], &[u64::MAX; 4]), 256);
        assert_eq!(simhash_hamming_256(&[7; 4], &[7; 4]), 0);
    }

    #[test]
    fn jaccard_matches_scalar_with_duplicates_and_empty_sides() {
        let mut seed = 0x1ACC_A4D0_u32;
        for (a_len, b_len) in [(0, 0), (0, 5), (5, 0), (1, 1), (7, 31), (64, 64), (200, 3)] {
            let mut a = words(&mut seed, a_len, 48);
            let mut b = words(&mut seed, b_len, 48);
            a.sort_unstable();
            b.sort_unstable();
            let (scalar, native) = both_paths(|| jaccard_u64(&a, &b));
            assert_eq!(scalar.to_bits(), native.to_bits(), "{a:?} {b:?}");
        }
        assert_eq!(jaccard_u64(&[1, 1, 2, u64::MAX], &[2, 3, u64::MAX]), 0.5);
    }

    #[test]
    fn rank_fuse_is_bit_exact_across_paths_and_tails() {
        let mut seed = 0xF05E_0001_u32;
        let mut column = || -> Vec<f64> { (0..37).map(|_| f64::from(sample(&mut seed))).collect() };
        let (base, authority, bonus, decay) = (column(), column(), column(), column());
        for n in 0..=base.len() {
            let (scalar, native) = both_paths(|| {
                let mut out = [42.0_f64; 38];
                rank_fuse_batch_f64(&base[..n], &authority, &bonus, &decay, &mut out);
                out.map(f64::to_bits)
            });
            assert_eq!(scalar, native, "n={n}");
            assert!(native[n..].iter().all(|&bits| bits == 42.0_f64.to_bits()));
        }
        let mut out = [0.0];
        rank_fuse_batch_f64(&[2.0], &[3.0], &[1.0], &[0.5], &mut out);
        assert_eq!(out, [3.5]);
    }

    #[test]
    fn term_hits_mask_matches_scalar() {
        let hay = "Async RUST runtime: Tokio と非同期ランタイム, padded past one vector width";
        let needles: &[&[u8]] = &[
            b"rust",
            b"tokio",
            b"",
            b"async-std",
            "非同期".as_bytes(),
            b"width",
            b"a",
        ];
        for start in 0..hay.len() {
            let tail = &hay.as_bytes()[start..];
            let (scalar, native) = both_paths(|| term_hits_mask(tail, needles));
            assert_eq!(scalar, native, "start={start}");
        }
        assert_eq!(term_hits_mask(hay.as_bytes(), needles), 0b111_0011);
        assert_eq!(term_hits_mask(b"", needles), 0);
        // Only the first 32 needles get a bit.
        let many = vec![b"a".as_slice(); 40];
        let (scalar, native) = both_paths(|| term_hits_mask(b"a", &many));
        assert_eq!((scalar, native), (u32::MAX, u32::MAX));
    }

    #[test]
    fn extended_asm_c11_kernels_verify_against_reference() {
        let ranks = [1u32, 2, 5, 10, 3, 7, 12];
        let weights = [1.0, 0.5, 0.25, 1.0, 1.0, 0.5, 0.25];
        let mults = [2.0, 1.5, 1.0, 0.5, 1.5, 1.0, 1.2];
        let mut out = [0.0f64; 7];
        rrf_score_batch_f64(&ranks, &weights, &mults, 6.0, &mut out);
        for i in 0..ranks.len() {
            let expected = (weights[i] / (6.0 + ranks[i] as f64)) * mults[i];
            assert!((out[i] - expected).abs() < 1e-12);
        }

        let cleaned = html_to_text(
            "<div>Hello <b>Rust &amp; ASM</b><script>bad()</script>   世界!</div>",
            256,
        );
        assert_eq!(cleaned, "Hello Rust & ASM 世界!");

        assert_eq!(memmem_ci(b"Hello RustXNG World", b"rustxng"), Some(6));
        assert_eq!(memmem_ci(b"Hello World", b"missing"), None);
        assert_eq!(url_hash64(b"example.com/a"), url_hash64(b"example.com/a"));
        assert_ne!(url_hash64(b"example.com/a"), url_hash64(b"example.com/b"));

        let (nonce, hex) = sha256_pow_solve(b"rustxng-test-challenge", 3, 0, 200_000).unwrap();
        assert!(hex.starts_with("000"), "hex={hex} nonce={nonce}");
        assert_eq!(hex.len(), 64);
    }
}
