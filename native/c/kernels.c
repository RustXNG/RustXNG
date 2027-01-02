/* AVX2+FMA kernels for the optional `native-kernels` feature (x86_64 Linux),
 * plus aarch64 AT_HWCAP runtime probes for the NEON/CRC32 ASM kernels.
 * Accumulation order matches the Rust and ASM kernels bit-for-bit; tail
 * products multiply and add in separate statements so the compiler cannot
 * contract them into a fused multiply-add. */

#include "rxng_native.h"
#if defined(__x86_64__) && defined(__linux__)
#include <cpuid.h>
#include <immintrin.h>
#include <stdatomic.h>

/* Horizontal sum of four accumulators in the same lane order as the Rust kernel. */
static float reduce4(__m256 acc0, __m256 acc1, __m256 acc2, __m256 acc3) {
    __m256 lanes =
        _mm256_add_ps(_mm256_add_ps(acc0, acc1), _mm256_add_ps(acc2, acc3));
    __m128 halves =
        _mm_add_ps(_mm256_castps256_ps128(lanes), _mm256_extractf128_ps(lanes, 1));
    __m128 pairs = _mm_add_ps(halves, _mm_movehl_ps(halves, halves));
    return _mm_cvtss_f32(_mm_add_ss(pairs, _mm_shuffle_ps(pairs, pairs, 1)));
}

float c_dot_f32(const float *a, const float *b, size_t n) {
    __m256 acc0 = _mm256_setzero_ps();
    __m256 acc1 = _mm256_setzero_ps();
    __m256 acc2 = _mm256_setzero_ps();
    __m256 acc3 = _mm256_setzero_ps();

    size_t i = 0;
    for (; i + 32 <= n; i += 32) {
        acc0 = _mm256_fmadd_ps(_mm256_loadu_ps(a + i), _mm256_loadu_ps(b + i), acc0);
        acc1 = _mm256_fmadd_ps(_mm256_loadu_ps(a + i + 8), _mm256_loadu_ps(b + i + 8), acc1);
        acc2 = _mm256_fmadd_ps(_mm256_loadu_ps(a + i + 16), _mm256_loadu_ps(b + i + 16), acc2);
        acc3 = _mm256_fmadd_ps(_mm256_loadu_ps(a + i + 24), _mm256_loadu_ps(b + i + 24), acc3);
    }
    for (; i + 8 <= n; i += 8) {
        acc0 = _mm256_fmadd_ps(_mm256_loadu_ps(a + i), _mm256_loadu_ps(b + i), acc0);
    }

    float sum = reduce4(acc0, acc1, acc2, acc3);
    for (; i < n; ++i) {
        float product = a[i] * b[i];
        sum += product;
    }
    return sum;
}

float c_norm2_f32(const float *a, size_t n) {
    __m256 acc0 = _mm256_setzero_ps();
    __m256 acc1 = _mm256_setzero_ps();
    __m256 acc2 = _mm256_setzero_ps();
    __m256 acc3 = _mm256_setzero_ps();

    size_t i = 0;
    for (; i + 32 <= n; i += 32) {
        __m256 v0 = _mm256_loadu_ps(a + i);
        __m256 v1 = _mm256_loadu_ps(a + i + 8);
        __m256 v2 = _mm256_loadu_ps(a + i + 16);
        __m256 v3 = _mm256_loadu_ps(a + i + 24);
        acc0 = _mm256_fmadd_ps(v0, v0, acc0);
        acc1 = _mm256_fmadd_ps(v1, v1, acc1);
        acc2 = _mm256_fmadd_ps(v2, v2, acc2);
        acc3 = _mm256_fmadd_ps(v3, v3, acc3);
    }
    for (; i + 8 <= n; i += 8) {
        __m256 v = _mm256_loadu_ps(a + i);
        acc0 = _mm256_fmadd_ps(v, v, acc0);
    }

    float sum = reduce4(acc0, acc1, acc2, acc3);
    for (; i < n; ++i) {
        float value = a[i];
        float product = value * value;
        sum += product;
    }
    return sum;
}

#else
float c_dot_f32(const float *a, const float *b, size_t n) {
    float sum = 0.0f;
    for (size_t i = 0; i < n; ++i) {
        sum += a[i] * b[i];
    }
    return sum;
}

float c_norm2_f32(const float *a, size_t n) {
    return c_dot_f32(a, a, n);
}
#endif

int32_t c_dot_i8(const int8_t *a, const int8_t *b, size_t n) {
    /* Match SIMD wraparound even for inputs larger than the store limit. */
    uint32_t sum = 0;
    size_t i = 0;
#if defined(__x86_64__) && defined(__linux__)
    __m256i acc = _mm256_setzero_si256();
    for (; n - i >= 16; i += 16) {
        __m256i x = _mm256_cvtepi8_epi16(_mm_loadu_si128((const __m128i *)(a + i)));
        __m256i y = _mm256_cvtepi8_epi16(_mm_loadu_si128((const __m128i *)(b + i)));
        acc = _mm256_add_epi32(acc, _mm256_madd_epi16(x, y));
    }
    __m128i lanes = _mm_add_epi32(_mm256_castsi256_si128(acc),
                                  _mm256_extracti128_si256(acc, 1));
    lanes = _mm_add_epi32(lanes, _mm_srli_si128(lanes, 8));
    lanes = _mm_add_epi32(lanes, _mm_srli_si128(lanes, 4));
    sum = (uint32_t)_mm_cvtsi128_si32(lanes);
#endif
    for (; i < n; ++i) {
        sum += (uint32_t)((int32_t)a[i] * b[i]);
    }
    return (int32_t)sum;
}

void c_dot_batch_i8(const int8_t *store, const float *scales, const int8_t *query,
                    float query_scale, size_t dim, size_t count, float *out) {
    for (size_t r = 0; r < count; ++r) {
        int32_t dot = dim ? c_dot_i8(store + r * dim, query, dim) : 0;
        out[r] = (float)dot * (scales[r] * query_scale);
    }
}

void c_dot_batch_f32(const float *store, const float *query, size_t dim,
                     size_t count, float *out) {
    for (size_t r = 0; r < count; ++r) {
        out[r] = c_dot_f32(store + r * dim, query, dim);
    }
}

/* Adds weights[i] to scores[ids[i]]; ids outside [0, scores_len) are skipped. */
void c_score_accum_f32(const uint32_t *ids, const float *weights, size_t n,
                       float *scores, size_t scores_len) {
    for (size_t i = 0; i < n; ++i) {
        size_t id = ids[i];
        if (id < scores_len) {
            scores[id] += weights[i];
        }
    }
}

#if defined(__x86_64__) && defined(__linux__)
/* The existing vector kernels require -mavx2 -mfma for this translation unit. */
#define BASELINE __attribute__((target("no-sse3,no-avx,no-avx2,no-fma")))

BASELINE int c_cpu_has_avx2_fma(void) {
    /* BMI1 is required too: the text SIMD kernels rely on tzcntl. */
    return __builtin_cpu_supports("avx2") && __builtin_cpu_supports("fma") &&
           __builtin_cpu_supports("bmi");
}

BASELINE int c_cpu_has_shani(void) {
    static atomic_int cached = -1;
    int supported = atomic_load_explicit(&cached, memory_order_relaxed);
    if (supported < 0) {
        unsigned a, b, c, d;
        supported = __builtin_cpu_supports("ssse3") &&
                    __get_cpuid_count(7, 0, &a, &b, &c, &d) && (b & bit_SHA);
        atomic_store_explicit(&cached, supported, memory_order_relaxed);
    }
    return supported;
}

BASELINE int c_cpu_has_sse42_popcnt(void) {
    static atomic_int cached = -1;
    int supported = atomic_load_explicit(&cached, memory_order_relaxed);
    if (supported < 0) {
        unsigned a, b, c, d;
        supported = __get_cpuid(1, &a, &b, &c, &d) &&
                    (c & bit_SSE4_2) && (c & bit_POPCNT);
        atomic_store_explicit(&cached, supported, memory_order_relaxed);
    }
    return supported;
}

#elif defined(__aarch64__) && defined(__linux__)
#define BASELINE
#include <stdatomic.h>
#include <sys/auxv.h>

/* Kernel uapi AT_HWCAP bits; libc headers usually define these. */
#ifndef HWCAP_ASIMD
#define HWCAP_ASIMD (1 << 1)
#endif
#ifndef HWCAP_SHA2
#define HWCAP_SHA2 (1 << 6)
#endif
#ifndef HWCAP_CRC32
#define HWCAP_CRC32 (1 << 7)
#endif

/* The x86-named probes gate their aarch64 equivalents: ASIMD fmla,
 * the SHA2 crypto extension, and CRC32 (popcount is base armv8-a). */
BASELINE int c_cpu_has_avx2_fma(void) {
    static atomic_int cached = -1;
    int supported = atomic_load_explicit(&cached, memory_order_relaxed);
    if (supported < 0) {
        supported = (getauxval(AT_HWCAP) & HWCAP_ASIMD) != 0;
        atomic_store_explicit(&cached, supported, memory_order_relaxed);
    }
    return supported;
}

BASELINE int c_cpu_has_shani(void) {
    static atomic_int cached = -1;
    int supported = atomic_load_explicit(&cached, memory_order_relaxed);
    if (supported < 0) {
        supported = (getauxval(AT_HWCAP) & HWCAP_SHA2) != 0;
        atomic_store_explicit(&cached, supported, memory_order_relaxed);
    }
    return supported;
}

BASELINE int c_cpu_has_sse42_popcnt(void) {
    static atomic_int cached = -1;
    int supported = atomic_load_explicit(&cached, memory_order_relaxed);
    if (supported < 0) {
        supported = (getauxval(AT_HWCAP) & HWCAP_CRC32) != 0;
        atomic_store_explicit(&cached, supported, memory_order_relaxed);
    }
    return supported;
}
#else
#define BASELINE
int c_cpu_has_avx2_fma(void) { return 0; }
int c_cpu_has_shani(void) { return 0; }
int c_cpu_has_sse42_popcnt(void) { return 0; }
#endif

BASELINE void c_rrf_score_batch_f64(const uint32_t *ranks, const double *weights,
                                    const double *mults, double k, size_t n, double *out) {
    for (size_t i = 0; i < n; ++i) {
        out[i] = (weights[i] / (k + (double)ranks[i])) * mults[i];
    }
}

BASELINE void rxng_rrf_score_batch_f64(const uint32_t *ranks, const double *weights,
                                       const double *mults, double k, size_t n, double *out) {
#if defined(__x86_64__) && defined(__linux__)
    if (c_cpu_has_avx2_fma()) {
        asm_rrf_score_batch_f64(ranks, weights, mults, k, n, out);
        return;
    }
#elif defined(__aarch64__) && defined(__linux__)
    if (c_cpu_has_avx2_fma()) {
        asm_rrf_score_batch_f64(ranks, weights, mults, k, n, out);
        return;
    }
#endif
    c_rrf_score_batch_f64(ranks, weights, mults, k, n, out);
}

BASELINE void rxng_rank_fuse_batch_f64(const double *base, const double *authority,
                                       const double *bonus, const double *decay,
                                       size_t n, double *out) {
#if defined(__x86_64__) && defined(__linux__)
    if (c_cpu_has_avx2_fma()) {
        asm_rank_fuse_batch_f64(base, authority, bonus, decay, n, out);
        return;
    }
#elif defined(__aarch64__) && defined(__linux__)
    if (c_cpu_has_avx2_fma()) {
        asm_rank_fuse_batch_f64(base, authority, bonus, decay, n, out);
        return;
    }
#endif
    for (size_t i = 0; i < n; ++i) {
        out[i] = (base[i] * authority[i] + bonus[i]) * decay[i];
    }
}
