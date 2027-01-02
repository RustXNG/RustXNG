#ifndef RXNG_NATIVE_H
#define RXNG_NATIVE_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* Runtime CPU feature probes (cached after first call). */
int c_cpu_has_avx2_fma(void);
int c_cpu_has_shani(void);
int c_cpu_has_sse42_popcnt(void);

/* Vector and RRF scoring kernels (x86_64 AVX2+FMA ASM and C11). */
float c_dot_f32(const float *a, const float *b, size_t n);
int32_t c_dot_i8(const int8_t *a, const int8_t *b, size_t n);
void c_dot_batch_i8(const int8_t *store, const float *scales, const int8_t *query,
                    float query_scale, size_t dim, size_t count, float *out);
float c_norm2_f32(const float *a, size_t n);
void c_dot_batch_f32(const float *store, const float *query, size_t dim,
                     size_t count, float *out);
void c_score_accum_f32(const uint32_t *ids, const float *weights, size_t n,
                       float *scores, size_t scores_len);
void c_rrf_score_batch_f64(const uint32_t *ranks, const double *weights,
                           const double *mults, double k, size_t n, double *out);

#if defined(__x86_64__) && defined(__linux__)
int32_t asm_dot_i8(const int8_t *a, const int8_t *b, size_t n);
void asm_dot_batch_i8(const int8_t *store, const float *scales, const int8_t *query,
                      float query_scale, size_t dim, size_t count, float *out);
float asm_dot_f32(const float *a, const float *b, size_t n);
float asm_norm2_f32(const float *a, size_t n);
void asm_dot_batch_f32(const float *store, const float *query, size_t dim,
                       size_t count, float *out);
void asm_rrf_score_batch_f64(const uint32_t *ranks, const double *weights,
                             const double *mults, double k, size_t n, double *out);
void asm_rank_fuse_batch_f64(const double *base, const double *authority,
                             const double *bonus, const double *decay,
                             size_t n, double *out);

/* x86_64 AVX2+BMI2+SSE4.2+POPCNT text, HTML scan, hashing, and fingerprint ASM kernels.
 * asm_ascii_lower and asm_collapse_ws require src == dst or fully disjoint buffers. */
void asm_ascii_lower(const uint8_t *src, uint8_t *dst, size_t len);
size_t asm_collapse_ws(const uint8_t *src, size_t len, uint8_t *dst);
size_t asm_html_scan_structural(const uint8_t *buf, size_t len, size_t pos);
ptrdiff_t asm_memmem_ci(const uint8_t *hay, size_t hay_len,
                        const uint8_t *needle_lower, size_t needle_len);
uint64_t asm_url_hash64(const uint8_t *data, size_t len);
uint64_t asm_crc32c_hash64(const uint8_t *data, size_t len);
uint32_t asm_simhash_hamming_256(const uint64_t a[4], const uint64_t b[4]);

/* x86_64 SHA-NI hardware SHA-256 block compression and PoW inner loop. */
void asm_sha256_block_shani(uint32_t state[8], const uint8_t block[64]);
/* Scans single-block SHA-256 PoW nonces on SHA-NI hardware. block holds
 * the fully padded final block with the current decimal nonce digits at
 * [digit_start, digit_end_idx); digits are incremented in place, so the
 * caller must slice ranges so the digit width never rolls over within a
 * call. Requires 0 <= difficulty <= 64 and digit_start < digit_end_idx <= 64.
 * Returns 1 on a hit and fills out_iter (iteration index) and out_state
 * (digest words), else 0. */
int asm_sha256_pow_scan_shani(const uint32_t midstate[8], uint8_t block[64],
                              size_t digit_start, size_t digit_end_idx,
                              uint32_t difficulty, uint64_t max_iters,
                              uint64_t *out_iter, uint32_t out_state[8]);
#elif defined(__aarch64__) && defined(__linux__)
/* aarch64 NEON (ASIMD) vector, RRF, and rank-fuse ASM kernels. */
int32_t asm_dot_i8(const int8_t *a, const int8_t *b, size_t n);
void asm_dot_batch_i8(const int8_t *store, const float *scales, const int8_t *query,
                      float query_scale, size_t dim, size_t count, float *out);
float asm_dot_f32(const float *a, const float *b, size_t n);
float asm_norm2_f32(const float *a, size_t n);
void asm_dot_batch_f32(const float *store, const float *query, size_t dim,
                       size_t count, float *out);
void asm_rrf_score_batch_f64(const uint32_t *ranks, const double *weights,
                             const double *mults, double k, size_t n, double *out);
void asm_rank_fuse_batch_f64(const double *base, const double *authority,
                             const double *bonus, const double *decay,
                             size_t n, double *out);

/* aarch64 NEON+CRC32+POPCNT text and hashing ASM kernels.
 * asm_ascii_lower requires src == dst or fully disjoint buffers. */
void asm_ascii_lower(const uint8_t *src, uint8_t *dst, size_t len);
uint64_t asm_crc32c_hash64(const uint8_t *data, size_t len);
uint32_t asm_simhash_hamming_256(const uint64_t a[4], const uint64_t b[4]);
#endif

/* Dispatched wrappers (auto-select AVX2/SHA-NI ASM or portable C11 fallback). */
void rxng_ascii_lower(const uint8_t *src, uint8_t *dst, size_t len);
size_t rxng_collapse_ws(const uint8_t *src, size_t len, uint8_t *dst);
size_t rxng_html_scan_structural(const uint8_t *buf, size_t len, size_t pos);
ptrdiff_t rxng_memmem_ci(const uint8_t *hay, size_t hay_len,
                         const uint8_t *needle_lower, size_t needle_len);
uint64_t rxng_url_hash64(const uint8_t *data, size_t len);
uint64_t rxng_hash64_fast(const uint8_t *data, size_t len);
uint32_t rxng_simhash_hamming_256(const uint64_t a[4], const uint64_t b[4]);
double rxng_jaccard_u64(const uint64_t *a, size_t a_len, const uint64_t *b, size_t b_len);
uint32_t rxng_term_hits_mask(const uint8_t *hay, size_t hay_len,
                             const uint8_t *const *needles_lower,
                             const size_t *needle_lens, size_t count);
void rxng_rrf_score_batch_f64(const uint32_t *ranks, const double *weights,
                              const double *mults, double k, size_t n, double *out);
void rxng_rank_fuse_batch_f64(const double *base, const double *authority,
                              const double *bonus, const double *decay,
                              size_t n, double *out);

/* Single-pass HTML cleaning, entity decoding, URL canonicalization, date parsing. */
size_t rxng_decode_entities(const uint8_t *src, size_t len, uint8_t *dst, size_t dst_cap);
size_t rxng_html_to_text(const uint8_t *src, size_t len, uint8_t *dst, size_t dst_cap);
int rxng_is_safe_url(const char *url, size_t len);
int rxng_url_normalize(const char *raw, size_t raw_len,
                       char *out_url, size_t url_cap, size_t *out_url_len,
                       char *out_dedup, size_t dedup_cap, size_t *out_dedup_len,
                       char *out_domain, size_t domain_cap, size_t *out_domain_len,
                       uint64_t *out_hash);
int rxng_date_normalize(const char *raw, size_t len, int64_t now_sec,
                        char out_iso[32], size_t *out_iso_len);
int rxng_date_take_leading(const char *snippet, size_t len, int64_t now_sec,
                           char out_iso[16], size_t *out_rest_offset);
int rxng_date_from_url(const char *url, size_t len, char out_iso[16]);

/* Hardware-accelerated SHA-256 Proof-of-Work solver (Anubis / leading hex zeros). */
int rxng_sha256_pow_solve(const uint8_t *prefix, size_t prefix_len,
                          uint32_t difficulty, uint64_t start_nonce,
                          uint64_t max_iters, uint64_t *out_nonce,
                          char out_hex[65]);

#ifdef __cplusplus
}
#endif

#endif /* RXNG_NATIVE_H */
