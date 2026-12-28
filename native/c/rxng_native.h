#ifndef RXNG_NATIVE_H
#define RXNG_NATIVE_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* Runtime CPU feature probe for AVX2+FMA dispatch. */
int c_cpu_has_avx2_fma(void);

/* Vector and RRF scoring kernels (x86_64 AVX2+FMA ASM and C11). */
float c_dot_f32(const float *a, const float *b, size_t n);
float c_norm2_f32(const float *a, size_t n);
void c_dot_batch_f32(const float *store, const float *query, size_t dim,
                     size_t count, float *out);
void c_score_accum_f32(const uint32_t *ids, const float *weights, size_t n,
                       float *scores, size_t scores_len);
void c_rrf_score_batch_f64(const uint32_t *ranks, const double *weights,
                           const double *mults, double k, size_t n, double *out);
void rxng_rrf_score_batch_f64(const uint32_t *ranks, const double *weights,
                              const double *mults, double k, size_t n, double *out);

#if defined(__x86_64__) && defined(__linux__)
float asm_dot_f32(const float *a, const float *b, size_t n);
float asm_norm2_f32(const float *a, size_t n);
void asm_dot_batch_f32(const float *store, const float *query, size_t dim,
                       size_t count, float *out);
void asm_rrf_score_batch_f64(const uint32_t *ranks, const double *weights,
                             const double *mults, double k, size_t n, double *out);
#endif

#ifdef __cplusplus
}
#endif

#endif /* RXNG_NATIVE_H */
