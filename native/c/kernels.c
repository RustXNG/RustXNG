/* AVX2+FMA kernels for the optional `native-kernels` feature (x86_64 Linux).
 * Accumulation order matches the Rust and ASM kernels bit-for-bit; tail
 * products multiply and add in separate statements so the compiler cannot
 * contract them into a fused multiply-add. */

#include <immintrin.h>
#include <stddef.h>
#include <stdint.h>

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
