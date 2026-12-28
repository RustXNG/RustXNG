/* Hardware-limit microbenchmarks for the native C11/ASM kernels (x86_64 Linux).
 *
 * cc -O3 -std=c11 -march=native -Wall -Wextra -Werror -Inative/c \
 *   -Wl,--wrap=c_cpu_has_avx2_fma,--wrap=c_cpu_has_sse42_popcnt,--wrap=c_cpu_has_shani \
 *   bench/hw_limit_bench.c native/c/{kernels,text_url,sha256_pow}.c \
 *   native/asm/{kernels_avx2_fma,text_simd,sha256_pow}.S -lpthread
 *
 * "asm" rows call the kernels directly; "c-fallback" rows call the rxng_
 * dispatchers with the CPU probes forced off through --wrap (skipped when
 * built without it). C rows use the same -march=native flags as the harness. */
#define _GNU_SOURCE

#include "rxng_native.h"

#if !defined(__x86_64__) || !defined(__linux__)
#error "hw_limit_bench requires x86_64 Linux"
#endif

#include <linux/perf_event.h>
#include <pthread.h>
#include <sched.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>
#include <x86intrin.h>

/* Exported by the C sources but not declared in the public header. */
uint64_t c_url_hash64(const uint8_t *data, size_t len);
void c_sha256_block(uint32_t state[8], const uint8_t block[64]);

#define SEEDS 3
#define SAMPLES 9
#define TOTAL (SEEDS * SAMPLES)
#define TARGET_SAMPLE_NS 2000000.0
#define VEC_N 4096
#define TEXT_N 16384
#define URL_N 64
#define SET_N 128
#define VARIANTS 64
#define STREAMS 5
#define MAX_THREADS 256
#define POW_CHUNK 4096u
/* Below the solver's own threading threshold, so 1-core rows stay 1-core. */
#define POW_RATE_ITERS 200000u
#define SCAN_ITERS 4096u

/* --- SIMD probe override ------------------------------------------------- */

static int g_simd = 1;

extern int __real_c_cpu_has_avx2_fma(void) __attribute__((weak));
extern int __real_c_cpu_has_sse42_popcnt(void) __attribute__((weak));
extern int __real_c_cpu_has_shani(void) __attribute__((weak));
int __wrap_c_cpu_has_avx2_fma(void);
int __wrap_c_cpu_has_sse42_popcnt(void);
int __wrap_c_cpu_has_shani(void);

int __wrap_c_cpu_has_avx2_fma(void) { return g_simd && __real_c_cpu_has_avx2_fma(); }
int __wrap_c_cpu_has_sse42_popcnt(void) { return g_simd && __real_c_cpu_has_sse42_popcnt(); }
int __wrap_c_cpu_has_shani(void) { return g_simd && __real_c_cpu_has_shani(); }

static int wrap_active(void) {
    return __real_c_cpu_has_avx2_fma && __real_c_cpu_has_sse42_popcnt &&
           __real_c_cpu_has_shani;
}

/* --- Data ---------------------------------------------------------------- */

static float g_a[VEC_N], g_b[VEC_N];
static uint32_t g_ranks[VEC_N];
static double g_s[STREAMS][VEC_N];
static uint8_t g_mixed[TEXT_N], g_prose[TEXT_N], g_heavy[TEXT_N], g_html[TEXT_N], g_plain[TEXT_N];
static uint8_t g_dst[TEXT_N + 64];
static uint8_t g_url[VARIANTS][URL_N];
static uint64_t g_fp[VARIANTS][4];
static uint64_t g_set_a[SET_N], g_set_b[SET_N];
static uint8_t g_block[VARIANTS][64];
static const uint8_t NEEDLE[] = "rxng-needle";
#define NEEDLE_LEN (sizeof(NEEDLE) - 1)
#define NEEDLE_AT (TEXT_N * 9 / 10)
static uint8_t g_hit[TEXT_N];
static char g_prefix[96];
static size_t g_prefix_len;

static uint64_t g_rng;

static uint64_t rnd(void) {
    g_rng ^= g_rng << 13;
    g_rng ^= g_rng >> 7;
    g_rng ^= g_rng << 17;
    return g_rng;
}

static void fill_words(uint8_t *dst, size_t len, int heavy_ws) {
    static const char *const words[] = {"the",    "Search",  "engine", "ranks",  "Results",
                                        "with",   "weights", "and",    "Tokio",  "runtime",
                                        "kernel", "of",      "Linux",  "memory", "a"};
    static const char ws[] = " \t\n\r  ";
    size_t i = 0;
    while (i < len) {
        const char *w = words[rnd() % (sizeof(words) / sizeof(words[0]))];
        while (*w && i < len) {
            dst[i++] = (uint8_t)*w++;
        }
        size_t gap = heavy_ws ? 2 + rnd() % 14 : 1;
        while (gap-- && i < len) {
            dst[i++] = heavy_ws ? (uint8_t)ws[rnd() % (sizeof(ws) - 1)] : ' ';
        }
    }
}

static void fill_html(uint8_t *dst, size_t len) {
    static const char *const frags[] = {
        "<div class=\"result\">", "<a href='https://docs.example.org/std/'>",
        "Async runtime reference",  "</a>",
        "<p>",                      "Fast &amp; small metasearch kernels for agents ",
        "</p>\n    ",               "<span data-id=\"42\">2026-04-12</span>",
        "</div>\n"};
    size_t i = 0;
    while (i < len) {
        const char *f = frags[rnd() % (sizeof(frags) / sizeof(frags[0]))];
        while (*f && i < len) {
            dst[i++] = (uint8_t)*f++;
        }
    }
}

static int cmp_u64(const void *x, const void *y) {
    uint64_t a = *(const uint64_t *)x, b = *(const uint64_t *)y;
    return (a > b) - (a < b);
}

static void setup(uint64_t seed) {
    g_rng = 0x9e3779b97f4a7c15ULL * (seed + 1);
    for (size_t i = 0; i < VEC_N; ++i) {
        g_a[i] = (float)(rnd() % 2000001) / 1000000.0f - 1.0f;
        g_b[i] = (float)(rnd() % 2000001) / 1000000.0f - 1.0f;
        g_ranks[i] = (uint32_t)(1 + rnd() % 1000);
        for (int s = 0; s < STREAMS - 1; ++s) {
            g_s[s][i] = 0.5 + (double)(rnd() % 1000000) / 1000000.0;
        }
    }
    fill_words(g_prose, TEXT_N, 0);
    fill_words(g_heavy, TEXT_N, 1);
    fill_html(g_html, TEXT_N);
    fill_words(g_plain, TEXT_N, 0);
    for (size_t i = 0; i < TEXT_N; ++i) {
        g_mixed[i] = (uint8_t)(32 + rnd() % 95);
    }
    memcpy(g_hit, g_html, TEXT_N);
    memcpy(g_hit + NEEDLE_AT, "RxNg-NeEdLe", NEEDLE_LEN);
    for (int v = 0; v < VARIANTS; ++v) {
        for (int i = 0; i < URL_N; ++i) {
            g_url[v][i] = (uint8_t)('a' + rnd() % 26);
        }
        for (int i = 0; i < 4; ++i) {
            g_fp[v][i] = rnd();
        }
        for (int i = 0; i < 64; ++i) {
            g_block[v][i] = (uint8_t)rnd();
        }
    }
    for (int i = 0; i < SET_N; ++i) {
        g_set_a[i] = rnd();
        g_set_b[i] = (i & 1) ? g_set_a[i] : rnd();
    }
    qsort(g_set_a, SET_N, sizeof(uint64_t), cmp_u64);
    qsort(g_set_b, SET_N, sizeof(uint64_t), cmp_u64);
    int n = snprintf(g_prefix, sizeof(g_prefix), "rxng-bench:%016llx:",
                     (unsigned long long)rnd());
    g_prefix_len = (size_t)n;
}

/* --- Kernel bodies ------------------------------------------------------- */

static volatile uint64_t g_sink_u;
static volatile double g_sink_f;

/* Forces the kernel to be re-executed and its memory output to be kept. */
#define CLOBBER(p) __asm__ volatile("" : : "r"(p) : "memory")

#define BENCH(name, ...)                                     \
    static __attribute__((noinline)) void name(size_t reps) { \
        for (size_t r = 0; r < reps; ++r) {                  \
            __VA_ARGS__;                                     \
        }                                                    \
    }

BENCH(b_dot_asm, CLOBBER(g_a); g_sink_f = asm_dot_f32(g_a, g_b, VEC_N))
BENCH(b_dot_c, CLOBBER(g_a); g_sink_f = c_dot_f32(g_a, g_b, VEC_N))
BENCH(b_norm_asm, CLOBBER(g_a); g_sink_f = asm_norm2_f32(g_a, VEC_N))
BENCH(b_norm_c, CLOBBER(g_a); g_sink_f = c_norm2_f32(g_a, VEC_N))
BENCH(b_rrf_asm, asm_rrf_score_batch_f64(g_ranks, g_s[0], g_s[1], 60.0, VEC_N, g_s[4]);
      CLOBBER(g_s[4]))
BENCH(b_rrf_c, c_rrf_score_batch_f64(g_ranks, g_s[0], g_s[1], 60.0, VEC_N, g_s[4]);
      CLOBBER(g_s[4]))
BENCH(b_fuse, rxng_rank_fuse_batch_f64(g_s[0], g_s[1], g_s[2], g_s[3], VEC_N, g_s[4]);
      CLOBBER(g_s[4]))

/* Mirrors the portable loop inside rxng_rank_fuse_batch_f64, which is not exported. */
static __attribute__((noinline, target("no-sse3,no-avx,no-avx2,no-fma"))) void
ref_rank_fuse(const double *base, const double *authority, const double *bonus,
              const double *decay, size_t n, double *out) {
    for (size_t i = 0; i < n; ++i) {
        out[i] = (base[i] * authority[i] + bonus[i]) * decay[i];
    }
}

BENCH(b_fuse_ref, ref_rank_fuse(g_s[0], g_s[1], g_s[2], g_s[3], VEC_N, g_s[4]); CLOBBER(g_s[4]))

BENCH(b_lower_asm, asm_ascii_lower(g_mixed, g_dst, TEXT_N); CLOBBER(g_dst))
BENCH(b_lower_c, rxng_ascii_lower(g_mixed, g_dst, TEXT_N); CLOBBER(g_dst))
BENCH(b_ws_prose_asm, g_sink_u = asm_collapse_ws(g_prose, TEXT_N, g_dst); CLOBBER(g_dst))
BENCH(b_ws_prose_c, g_sink_u = rxng_collapse_ws(g_prose, TEXT_N, g_dst); CLOBBER(g_dst))
BENCH(b_ws_heavy_asm, g_sink_u = asm_collapse_ws(g_heavy, TEXT_N, g_dst); CLOBBER(g_dst))
BENCH(b_ws_heavy_c, g_sink_u = rxng_collapse_ws(g_heavy, TEXT_N, g_dst); CLOBBER(g_dst))

typedef size_t (*scan_fn)(const uint8_t *, size_t, size_t);

static inline __attribute__((always_inline)) size_t scan_all(scan_fn scan, const uint8_t *buf) {
    size_t hits = 0;
    for (size_t p = scan(buf, TEXT_N, 0); p < TEXT_N; p = scan(buf, TEXT_N, p + 1)) {
        ++hits;
    }
    return hits;
}

BENCH(b_scan_miss_asm, CLOBBER(g_plain); g_sink_u = scan_all(asm_html_scan_structural, g_plain))
BENCH(b_scan_miss_c, CLOBBER(g_plain); g_sink_u = scan_all(rxng_html_scan_structural, g_plain))
BENCH(b_scan_html_asm, CLOBBER(g_html); g_sink_u = scan_all(asm_html_scan_structural, g_html))
BENCH(b_scan_html_c, CLOBBER(g_html); g_sink_u = scan_all(rxng_html_scan_structural, g_html))
BENCH(b_find_miss_asm, CLOBBER(g_html);
      g_sink_u = (uint64_t)asm_memmem_ci(g_html, TEXT_N, NEEDLE, NEEDLE_LEN))
BENCH(b_find_miss_c, CLOBBER(g_html);
      g_sink_u = (uint64_t)rxng_memmem_ci(g_html, TEXT_N, NEEDLE, NEEDLE_LEN))
BENCH(b_find_hit_asm, CLOBBER(g_hit);
      g_sink_u = (uint64_t)asm_memmem_ci(g_hit, TEXT_N, NEEDLE, NEEDLE_LEN))
BENCH(b_find_hit_c, CLOBBER(g_hit);
      g_sink_u = (uint64_t)rxng_memmem_ci(g_hit, TEXT_N, NEEDLE, NEEDLE_LEN))

BENCH(b_crc_big, CLOBBER(g_mixed); g_sink_u = asm_crc32c_hash64(g_mixed, TEXT_N))
BENCH(b_crc_url, g_sink_u = asm_crc32c_hash64(g_url[r % VARIANTS], URL_N))
BENCH(b_crc_url_disp, g_sink_u = rxng_hash64_fast(g_url[r % VARIANTS], URL_N))
BENCH(b_urlh_asm_big, CLOBBER(g_mixed); g_sink_u = asm_url_hash64(g_mixed, TEXT_N))
BENCH(b_urlh_c_big, CLOBBER(g_mixed); g_sink_u = c_url_hash64(g_mixed, TEXT_N))
BENCH(b_urlh_asm, g_sink_u = asm_url_hash64(g_url[r % VARIANTS], URL_N))
BENCH(b_urlh_c, g_sink_u = c_url_hash64(g_url[r % VARIANTS], URL_N))

BENCH(b_hamming_asm, g_sink_u = asm_simhash_hamming_256(g_fp[r % VARIANTS],
                                                        g_fp[(r + 1) % VARIANTS]))
BENCH(b_hamming_disp, g_sink_u = rxng_simhash_hamming_256(g_fp[r % VARIANTS],
                                                          g_fp[(r + 1) % VARIANTS]))
BENCH(b_jaccard, CLOBBER(g_set_a); g_sink_f = rxng_jaccard_u64(g_set_a, SET_N, g_set_b, SET_N))

/* One op scans SCAN_ITERS nonces of a fixed width; difficulty 16 never hits. */
static uint32_t g_scan_mid[8];
static uint8_t g_scan_block[64];

static __attribute__((noinline)) void b_pow_scan(size_t reps) {
    static const char first[] = "1000000000000000";
    const size_t digits = sizeof(first) - 1, at = 40;
    for (size_t r = 0; r < reps; ++r) {
        uint64_t iter = 0;
        uint32_t state[8];
        memcpy(g_scan_block + at, first, digits);
        g_scan_block[at + digits] = 0x80;
        g_scan_block[62] = (uint8_t)(((at + digits) * 8) >> 8);
        g_scan_block[63] = (uint8_t)((at + digits) * 8);
        g_sink_u = (uint64_t)asm_sha256_pow_scan_shani(g_scan_mid, g_scan_block, at, at + digits,
                                                       16, SCAN_ITERS, &iter, state);
    }
}

static uint32_t g_sha_state[8];
BENCH(b_sha_asm, asm_sha256_block_shani(g_sha_state, g_block[r % VARIANTS]); CLOBBER(g_sha_state))
BENCH(b_sha_c, c_sha256_block(g_sha_state, g_block[r % VARIANTS]); CLOBBER(g_sha_state))

/* --- Proof of work ------------------------------------------------------- */

typedef struct {
    uint32_t difficulty;
    atomic_uint_fast64_t next_chunk;
    atomic_uint_fast64_t hashes;
    atomic_uint_fast64_t nonce;
    atomic_int found;
    uint64_t chunk_limit;
    char hex[65]; /* Written once, by the worker that sets found. */
} pow_job_t;

static cpu_set_t g_all_cpus;
static int g_threads = 1;

static void *pow_worker(void *arg) {
    pow_job_t *job = arg;
    uint64_t nonce;
    char hex[65];
    while (!atomic_load_explicit(&job->found, memory_order_relaxed)) {
        uint64_t chunk = atomic_fetch_add(&job->next_chunk, 1);
        if (chunk >= job->chunk_limit) {
            break;
        }
        uint64_t start = chunk * POW_CHUNK;
        int rc = rxng_sha256_pow_solve((const uint8_t *)g_prefix, g_prefix_len, job->difficulty,
                                       start, POW_CHUNK, &nonce, hex);
        if (rc == 1) {
            /* Never count a nonce outside the chunk as work done. */
            uint64_t used = nonce - start < POW_CHUNK ? nonce - start + 1 : POW_CHUNK;
            atomic_fetch_add(&job->hashes, used);
            if (atomic_exchange(&job->found, 1) == 0) {
                atomic_store(&job->nonce, nonce);
                memcpy(job->hex, hex, sizeof(job->hex));
            }
        } else {
            atomic_fetch_add(&job->hashes, POW_CHUNK);
        }
    }
    return NULL;
}

/* Returns the number of hashes computed; difficulty 64 never matches. */
static uint64_t pow_parallel(uint32_t difficulty, uint64_t chunk_limit, uint64_t *nonce,
                             char out_hex[65]) {
    pow_job_t job = {.difficulty = difficulty, .chunk_limit = chunk_limit};
    pthread_t tid[MAX_THREADS];
    pthread_attr_t attr;
    pthread_attr_init(&attr);
    /* Workers must not inherit the single-core pin of the caller. */
    pthread_attr_setaffinity_np(&attr, sizeof(g_all_cpus), &g_all_cpus);
    int started = 0;
    while (started < g_threads && pthread_create(&tid[started], &attr, pow_worker, &job) == 0) {
        ++started;
    }
    for (int i = 0; i < started; ++i) {
        pthread_join(tid[i], NULL);
    }
    pthread_attr_destroy(&attr);
    if (started == 0) {
        fprintf(stderr, "error: cannot create PoW worker threads\n");
        exit(1);
    }
    *nonce = atomic_load(&job.nonce);
    memcpy(out_hex, job.hex, sizeof(job.hex));
    return atomic_load(&job.hashes);
}

/* --- Timing -------------------------------------------------------------- */

static int g_perf_fd = -1;

static void perf_open(void) {
    struct perf_event_attr a;
    memset(&a, 0, sizeof(a));
    a.size = sizeof(a);
    a.type = PERF_TYPE_HARDWARE;
    a.config = PERF_COUNT_HW_CPU_CYCLES;
    a.exclude_kernel = 1;
    a.exclude_hv = 1;
    g_perf_fd = (int)syscall(SYS_perf_event_open, &a, 0, -1, -1, 0);
}

static uint64_t core_cycles(void) {
    uint64_t v = 0;
    if (g_perf_fd >= 0 && read(g_perf_fd, &v, sizeof(v)) != (ssize_t)sizeof(v)) {
        v = 0;
    }
    return v;
}

static double now_ns(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC_RAW, &ts);
    return (double)ts.tv_sec * 1e9 + (double)ts.tv_nsec;
}

static uint64_t tsc(void) {
    unsigned aux;
    _mm_lfence();
    uint64_t t = __rdtscp(&aux);
    _mm_lfence();
    return t;
}

typedef struct {
    double ns, tsc, core;
} sample_t;

typedef struct {
    double median, min, max, iqr;
} stat_t;

static int cmp_f64(const void *x, const void *y) {
    double a = *(const double *)x, b = *(const double *)y;
    return (a > b) - (a < b);
}

static double quantile(const double *sorted, int n, double q) {
    double pos = q * (n - 1);
    int lo = (int)pos;
    int hi = lo + 1 < n ? lo + 1 : lo;
    return sorted[lo] + (pos - lo) * (sorted[hi] - sorted[lo]);
}

static stat_t summarize(const double *v, int n) {
    double s[TOTAL];
    memcpy(s, v, (size_t)n * sizeof(double));
    qsort(s, (size_t)n, sizeof(double), cmp_f64);
    return (stat_t){quantile(s, n, 0.5), s[0], s[n - 1],
                    quantile(s, n, 0.75) - quantile(s, n, 0.25)};
}

typedef struct {
    const char *kernel;
    const char *impl;
    void (*fn)(size_t);
    int simd;
    double bytes;       /* Bytes touched per op; 0 suppresses throughput. */
    double flops;       /* Floating-point operations per op. */
    double items;       /* Elements per op, for ns/item. */
    const char *item;
} case_t;

#define F32_BYTES (VEC_N * sizeof(float))
#define RRF_BYTES (VEC_N * (sizeof(uint32_t) + 3 * sizeof(double)))
#define FUSE_BYTES (VEC_N * STREAMS * sizeof(double))
#define HIT_BYTES (NEEDLE_AT + NEEDLE_LEN)

static const case_t CASES[] = {
    {"dot_f32 4096", "asm", b_dot_asm, 1, 2 * F32_BYTES, 2 * VEC_N, VEC_N, "elt"},
    {"dot_f32 4096", "c-avx2", b_dot_c, 1, 2 * F32_BYTES, 2 * VEC_N, VEC_N, "elt"},
    {"norm2_f32 4096", "asm", b_norm_asm, 1, F32_BYTES, 2 * VEC_N, VEC_N, "elt"},
    {"norm2_f32 4096", "c-avx2", b_norm_c, 1, F32_BYTES, 2 * VEC_N, VEC_N, "elt"},
    {"rrf_f64 4096", "asm", b_rrf_asm, 1, RRF_BYTES, 0, VEC_N, "rank"},
    {"rrf_f64 4096", "c-scalar", b_rrf_c, 1, RRF_BYTES, 0, VEC_N, "rank"},
    {"rank_fuse 4096x5", "asm", b_fuse, 1, FUSE_BYTES, 0, VEC_N, "elt"},
    {"rank_fuse 4096x5", "ref-scalar", b_fuse_ref, 1, FUSE_BYTES, 0, VEC_N, "elt"},
    {"ascii_lower 16K r+w", "asm", b_lower_asm, 1, 2 * TEXT_N, 0, 0, NULL},
    {"ascii_lower 16K r+w", "c-fallback", b_lower_c, 0, 2 * TEXT_N, 0, 0, NULL},
    {"collapse_ws prose", "asm", b_ws_prose_asm, 1, TEXT_N, 0, 0, NULL},
    {"collapse_ws prose", "c-fallback", b_ws_prose_c, 0, TEXT_N, 0, 0, NULL},
    {"collapse_ws heavy", "asm", b_ws_heavy_asm, 1, TEXT_N, 0, 0, NULL},
    {"collapse_ws heavy", "c-fallback", b_ws_heavy_c, 0, TEXT_N, 0, 0, NULL},
    {"html_scan miss", "asm", b_scan_miss_asm, 1, TEXT_N, 0, 0, NULL},
    {"html_scan miss", "c-fallback", b_scan_miss_c, 0, TEXT_N, 0, 0, NULL},
    {"html_scan html", "asm", b_scan_html_asm, 1, TEXT_N, 0, 0, NULL},
    {"html_scan html", "c-fallback", b_scan_html_c, 0, TEXT_N, 0, 0, NULL},
    {"memmem_ci miss", "asm", b_find_miss_asm, 1, TEXT_N, 0, 0, NULL},
    {"memmem_ci miss", "c-fallback", b_find_miss_c, 0, TEXT_N, 0, 0, NULL},
    {"memmem_ci hit@90%", "asm", b_find_hit_asm, 1, HIT_BYTES, 0, 0, NULL},
    {"memmem_ci hit@90%", "c-fallback", b_find_hit_c, 0, HIT_BYTES, 0, 0, NULL},
    {"hash64_fast 16K", "asm-crc32c", b_crc_big, 1, TEXT_N, 0, 0, NULL},
    {"hash64_fast 64B", "asm-crc32c", b_crc_url, 1, URL_N, 0, 0, NULL},
    {"hash64_fast 64B", "dispatch", b_crc_url_disp, 1, URL_N, 0, 0, NULL},
    {"url_hash64 16K", "asm", b_urlh_asm_big, 1, TEXT_N, 0, 0, NULL},
    {"url_hash64 16K", "c-scalar", b_urlh_c_big, 1, TEXT_N, 0, 0, NULL},
    {"url_hash64 64B", "asm", b_urlh_asm, 1, URL_N, 0, 0, NULL},
    {"url_hash64 64B", "c-scalar", b_urlh_c, 1, URL_N, 0, 0, NULL},
    {"simhash_hamming_256", "asm", b_hamming_asm, 1, 0, 0, 0, NULL},
    {"simhash_hamming_256", "dispatch", b_hamming_disp, 1, 0, 0, 0, NULL},
    {"simhash_hamming_256", "c-fallback", b_hamming_disp, 0, 0, 0, 0, NULL},
    {"jaccard_u64 128+128", "c", b_jaccard, 1, 0, 0, 0, NULL},
    {"pow_scan x4096", "asm-shani", b_pow_scan, 1, 0, 0, SCAN_ITERS, "hash"},
    {"sha256_block 64B", "asm-shani", b_sha_asm, 1, 64, 0, 0, NULL},
    {"sha256_block 64B", "c-scalar", b_sha_c, 1, 64, 0, 0, NULL},
};
#define NCASES (sizeof(CASES) / sizeof(CASES[0]))

typedef struct {
    sample_t s[TOTAL];
    int count;
} series_t;

static void measure(const case_t *c, series_t *out) {
    g_simd = c->simd;
    size_t reps = 1;
    for (;;) {
        double t0 = now_ns();
        c->fn(reps);
        double dt = now_ns() - t0;
        if (dt >= TARGET_SAMPLE_NS / 4) {
            reps = (size_t)((double)reps * TARGET_SAMPLE_NS / dt) + 1;
            break;
        }
        reps *= 4;
    }
    c->fn(reps);
    for (int i = 0; i < SAMPLES; ++i) {
        uint64_t p0 = core_cycles();
        double t0 = now_ns();
        uint64_t c0 = tsc();
        c->fn(reps);
        uint64_t c1 = tsc();
        double t1 = now_ns();
        uint64_t p1 = core_cycles();
        out->s[out->count++] = (sample_t){(t1 - t0) / (double)reps,
                                          (double)(c1 - c0) / (double)reps,
                                          (double)(p1 - p0) / (double)reps};
    }
    g_simd = 1;
}

/* --- Cross-checks -------------------------------------------------------- */

static int g_failures;

static void check(const char *what, int ok) {
    static const char *last;
    if (!ok) {
        if (last != what) {
            fprintf(stderr, "CHECK FAILED: %s\n", what);
            last = what;
        }
        ++g_failures;
    }
}

static int close_f64(const double *x, const double *y, size_t n) {
    for (size_t i = 0; i < n; ++i) {
        double d = x[i] - y[i];
        double m = x[i] < 0 ? -x[i] : x[i];
        if ((d < 0 ? -d : d) > 1e-12 * (m + 1e-300)) {
            return 0;
        }
    }
    return 1;
}

/* Re-hashes prefix+nonce with the scalar block function (single block only). */
static int pow_valid(uint64_t nonce, uint32_t difficulty, const char *hex) {
    uint32_t state[8] = {0x6a09e667u, 0xbb67ae85u, 0x3c6ef372u, 0xa54ff53au,
                         0x510e527fu, 0x9b05688cu, 0x1f83d9abu, 0x5be0cd19u};
    uint8_t block[64] = {0};
    char msg[128], got[65];
    int len = snprintf(msg, sizeof(msg), "%s%llu", g_prefix, (unsigned long long)nonce);
    if (len < 0 || len > 55) {
        return 0;
    }
    memcpy(block, msg, (size_t)len);
    block[len] = 0x80;
    block[62] = (uint8_t)((len * 8) >> 8);
    block[63] = (uint8_t)(len * 8);
    c_sha256_block(state, block);
    for (int i = 0; i < 8; ++i) {
        snprintf(got + 8 * i, 9, "%08x", state[i]);
    }
    for (uint32_t i = 0; i < difficulty; ++i) {
        if (got[i] != '0') {
            return 0;
        }
    }
    return strcmp(got, hex) == 0;
}

/* Both solver paths must find the same first nonce, and it must re-hash. */
static void check_pow(void) {
    for (uint32_t d = 1; d <= 4; ++d) {
        uint64_t n0 = 0, n1 = 0;
        char h0[65] = "", h1[65] = "";
        int r0 = rxng_sha256_pow_solve((const uint8_t *)g_prefix, g_prefix_len, d, 0, 2000000, &n0,
                                       h0);
        check("pow solve result verifies", r0 == 1 && pow_valid(n0, d, h0));
        if (wrap_active()) {
            g_simd = 0;
            int r1 = rxng_sha256_pow_solve((const uint8_t *)g_prefix, g_prefix_len, d, 0, 2000000,
                                           &n1, h1);
            g_simd = 1;
            check("pow solve shani == c", r0 == r1 && n0 == n1 && strcmp(h0, h1) == 0);
        }
    }
}

static void cross_check(void) {
    check_pow();
    static double x[VEC_N], y[VEC_N];
    static uint8_t ref[TEXT_N + 64];
    static const size_t lens[] = {0, 1, 7, 8, 31, 32, 33, 63, 64, 100, 1023, VEC_N};
    for (size_t k = 0; k < sizeof(lens) / sizeof(lens[0]); ++k) {
        size_t n = lens[k];
        float d0 = asm_dot_f32(g_a, g_b, n), d1 = c_dot_f32(g_a, g_b, n);
        float n0 = asm_norm2_f32(g_a, n), n1 = c_norm2_f32(g_a, n);
        check("dot_f32 asm == c (bits)", memcmp(&d0, &d1, sizeof(d0)) == 0);
        check("norm2_f32 asm == c (bits)", memcmp(&n0, &n1, sizeof(n0)) == 0);
        asm_rrf_score_batch_f64(g_ranks, g_s[0], g_s[1], 60.5, n, x);
        c_rrf_score_batch_f64(g_ranks, g_s[0], g_s[1], 60.5, n, y);
        check("rrf_f64 asm ~= c", close_f64(x, y, n));
        rxng_rank_fuse_batch_f64(g_s[0], g_s[1], g_s[2], g_s[3], n, x);
        ref_rank_fuse(g_s[0], g_s[1], g_s[2], g_s[3], n, y);
        check("rank_fuse asm ~= scalar", close_f64(x, y, n));
    }
    for (size_t k = 0; k < sizeof(lens) / sizeof(lens[0]); ++k) {
        size_t n = lens[k];
        check("url_hash64 asm == c", asm_url_hash64(g_mixed, n) == c_url_hash64(g_mixed, n));
    }
    uint32_t s0[8] = {1, 2, 3, 4, 5, 6, 7, 8}, s1[8];
    memcpy(s1, s0, sizeof(s0));
    asm_sha256_block_shani(s0, g_block[0]);
    c_sha256_block(s1, g_block[0]);
    check("sha256_block shani == c", memcmp(s0, s1, sizeof(s0)) == 0);
    check("memmem_ci miss", rxng_memmem_ci(g_html, TEXT_N, NEEDLE, NEEDLE_LEN) == -1);
    check("memmem_ci hit", rxng_memmem_ci(g_hit, TEXT_N, NEEDLE, NEEDLE_LEN) == NEEDLE_AT);
    if (!wrap_active()) {
        return;
    }
    const uint8_t *texts[] = {g_mixed, g_prose, g_heavy, g_html};
    for (int t = 0; t < 4; ++t) {
        const uint8_t *src = texts[t];
        rxng_ascii_lower(src, g_dst, TEXT_N);
        g_simd = 0;
        rxng_ascii_lower(src, ref, TEXT_N);
        g_simd = 1;
        check("ascii_lower asm == c", memcmp(g_dst, ref, TEXT_N) == 0);
        size_t a_len = rxng_collapse_ws(src, TEXT_N, g_dst);
        g_simd = 0;
        size_t c_len = rxng_collapse_ws(src, TEXT_N, ref);
        g_simd = 1;
        check("collapse_ws asm == c", a_len == c_len && memcmp(g_dst, ref, a_len) == 0);
        size_t hits = scan_all(rxng_html_scan_structural, src);
        g_simd = 0;
        size_t ref_hits = scan_all(rxng_html_scan_structural, src);
        g_simd = 1;
        check("html_scan asm == c", hits == ref_hits);
    }
    for (int v = 0; v < VARIANTS; ++v) {
        const uint64_t *a = g_fp[v], *b = g_fp[(v + 1) % VARIANTS];
        uint32_t h0 = rxng_simhash_hamming_256(a, b);
        g_simd = 0;
        uint32_t h1 = rxng_simhash_hamming_256(a, b);
        g_simd = 1;
        check("simhash_hamming asm == c", h0 == h1);
    }
}

/* --- PoW measurements ---------------------------------------------------- */

typedef enum {
    POW_ONE,     /* Solver on the pinned core. */
    POW_SOLVER,  /* Solver unpinned, so it may spawn its own workers. */
    POW_ALLCORE, /* Harness threads on every CPU. */
} pow_mode_t;

typedef struct {
    const char *name;
    int simd;
    pow_mode_t mode;
    uint32_t difficulty; /* 64 = fixed-work hashrate run. */
    uint64_t max_iters;  /* Solves mirror the engine's production budgets. */
} pow_case_t;

static const pow_case_t POWS[] = {
    {"pow hashrate 1-core", 1, POW_ONE, 64, POW_RATE_ITERS},
    {"pow hashrate 1-core c-fallback", 0, POW_ONE, 64, POW_RATE_ITERS},
    {"pow hashrate all-core", 1, POW_ALLCORE, 64, POW_RATE_ITERS},
    {"pow solve d4 solver 1-core", 1, POW_ONE, 4, 1000000},
    {"pow solve d5 solver", 1, POW_SOLVER, 5, 8000000},
    {"pow solve d6 solver", 1, POW_SOLVER, 6, 256000000},
    {"pow solve d6 all-core", 1, POW_ALLCORE, 6, 0},
};
#define NPOWS (sizeof(POWS) / sizeof(POWS[0]))

typedef struct {
    double ms[TOTAL], mhs[TOTAL];
    uint64_t nonce[SEEDS];
    int count, has_rate;
} pow_series_t;

static void set_affinity(const cpu_set_t *set) {
    if (sched_setaffinity(0, sizeof(*set), set) != 0) {
        fprintf(stderr, "warning: cannot change CPU affinity\n");
    }
}

static void measure_pow(const pow_case_t *c, int seed, const cpu_set_t *pin, pow_series_t *out) {
    g_simd = c->simd;
    for (int i = 0; i < SAMPLES; ++i) {
        uint64_t hashes = 0, nonce = 0;
        char hex[65] = "";
        if (c->mode == POW_SOLVER) {
            set_affinity(&g_all_cpus);
        }
        double t0 = now_ns();
        if (c->mode == POW_ALLCORE) {
            uint64_t chunks = c->difficulty == 64
                                  ? c->max_iters * (uint64_t)g_threads / POW_CHUNK
                                  : UINT64_MAX / POW_CHUNK;
            hashes = pow_parallel(c->difficulty, chunks, &nonce, hex);
        } else {
            int rc = rxng_sha256_pow_solve((const uint8_t *)g_prefix, g_prefix_len,
                                           c->difficulty, 0, c->max_iters, &nonce, hex);
            check("pow solve status", rc == (c->difficulty < 64));
            /* A threaded solve does not report how many hashes it tried. */
            hashes = c->difficulty == 64 ? c->max_iters
                     : c->mode == POW_ONE ? nonce + 1
                                          : 0;
        }
        double dt = now_ns() - t0;
        if (c->mode == POW_SOLVER) {
            set_affinity(pin);
        }
        if (c->difficulty < 64 && !pow_valid(nonce, c->difficulty, hex)) {
            check(c->name, 0);
            hashes = 0; /* A bogus nonce would turn into a bogus hash rate. */
        }
        out->has_rate = hashes != 0;
        out->ms[out->count] = dt / 1e6;
        out->mhs[out->count] = (double)hashes * 1e3 / dt;
        ++out->count;
        out->nonce[seed] = nonce;
    }
    g_simd = 1;
}

/* --- Reporting ----------------------------------------------------------- */

static void seed_medians(const series_t *s, double out[SEEDS]) {
    for (int k = 0; k < SEEDS; ++k) {
        double v[SAMPLES];
        for (int i = 0; i < SAMPLES; ++i) {
            v[i] = s->s[k * SAMPLES + i].ns;
        }
        out[k] = summarize(v, SAMPLES).median;
    }
}

int main(int argc, char **argv) {
    int json = 0;
    for (int i = 1; i < argc; ++i) {
        if (strcmp(argv[i], "--json") == 0) {
            json = 1;
        } else {
            fprintf(stderr, "usage: %s [--json]\n", argv[0]);
            return strcmp(argv[i], "--help") == 0 ? 0 : 2;
        }
    }
    if (!__builtin_cpu_supports("avx2") || !__builtin_cpu_supports("fma")) {
        fprintf(stderr, "error: AVX2+FMA is required\n");
        return 1;
    }
    if (!__builtin_cpu_supports("sha")) {
        fprintf(stderr, "error: SHA-NI is required\n");
        return 1;
    }
    /* With --json the table moves to stderr so stdout stays machine-readable. */
    FILE *tab = json ? stderr : stdout;

    CPU_ZERO(&g_all_cpus);
    if (sched_getaffinity(0, sizeof(g_all_cpus), &g_all_cpus) == 0) {
        g_threads = CPU_COUNT(&g_all_cpus);
    }
    if (g_threads > MAX_THREADS) {
        g_threads = MAX_THREADS;
    }
    cpu_set_t one;
    CPU_ZERO(&one);
    CPU_SET(0, &one);
    int pinned = sched_setaffinity(0, sizeof(one), &one) == 0;
    if (!pinned) {
        fprintf(stderr, "warning: cannot pin to CPU 0\n");
    }
    perf_open();

    double t0 = now_ns();
    uint64_t c0 = tsc();
    while (now_ns() - t0 < 1e8) {
    }
    double tsc_ghz = (double)(tsc() - c0) / (now_ns() - t0);
    double load[3] = {0, 0, 0};
    if (getloadavg(load, 3) != 3) {
        load[0] = -1;
    }

    static series_t series[NCASES];
    static pow_series_t pows[NPOWS];
    for (int seed = 0; seed < SEEDS; ++seed) {
        setup((uint64_t)seed);
        cross_check();
        memcpy(g_scan_mid, g_fp[0], sizeof(g_scan_mid));
        memcpy(g_scan_block, g_block[0], sizeof(g_scan_block));
        for (size_t i = 0; i < NCASES; ++i) {
            /* Alternate order so drift does not favor one implementation. */
            size_t j = (seed & 1) ? NCASES - 1 - i : i;
            if (CASES[j].simd || wrap_active()) {
                measure(&CASES[j], &series[j]);
            }
        }
        for (size_t i = 0; i < NPOWS; ++i) {
            if (POWS[i].simd || wrap_active()) {
                measure_pow(&POWS[i], seed, pinned ? &one : &g_all_cpus, &pows[i]);
            }
        }
    }

    fprintf(tab,
            "rxng hardware-limit bench: %d seeds x %d samples, pinned=%s, threads=%d, "
            "TSC %.3f GHz, core cycles %s, load1 %.2f\n",
            SEEDS, SAMPLES, pinned ? "cpu0" : "no", g_threads, tsc_ghz,
            g_perf_fd >= 0 ? "perf" : "unavailable", load[0]);
    if (!wrap_active()) {
        fprintf(tab, "note: built without --wrap; C fallback dispatch rows skipped\n");
    }
    fprintf(tab, "%-20s %-10s %11s %11s %6s %9s %9s %8s  %s\n", "kernel", "impl", "med ns/op",
            "min ns/op", "iqr%", "tsc c/op", "core c/op", "GiB/s", "derived");

    if (json) {
        printf("{\"seeds\":%d,\"samples_per_seed\":%d,\"pinned_cpu0\":%s,\"threads\":%d,"
               "\"tsc_ghz\":%.4f,\"load1\":%.2f,\"kernels\":[",
               SEEDS, SAMPLES, pinned ? "true" : "false", g_threads, tsc_ghz, load[0]);
    }
    const char *sep = "";
    for (size_t i = 0; i < NCASES; ++i) {
        const case_t *c = &CASES[i];
        const series_t *s = &series[i];
        if (s->count == 0) {
            continue;
        }
        double ns[TOTAL], tc[TOTAL], cc[TOTAL], sm[SEEDS];
        for (int k = 0; k < s->count; ++k) {
            ns[k] = s->s[k].ns;
            tc[k] = s->s[k].tsc;
            cc[k] = s->s[k].core;
        }
        stat_t t = summarize(ns, s->count);
        double tsc_med = summarize(tc, s->count).median;
        double core_med = g_perf_fd >= 0 ? summarize(cc, s->count).median : 0;
        double iqr = 100.0 * t.iqr / t.median;
        double gib = c->bytes > 0 ? c->bytes / t.median * 1e9 / (double)(1u << 30) : 0;
        double cyc = core_med > 0 ? core_med : tsc_med;
        char derived[160];
        int n = 0;
        derived[0] = '\0';
        if (c->flops > 0) {
            n += snprintf(derived + n, sizeof(derived) - (size_t)n, "%.1f GFLOP/s ",
                          c->flops / t.median);
        }
        if (c->items > 0) {
            n += snprintf(derived + n, sizeof(derived) - (size_t)n, "%.3f ns/%s ",
                          t.median / c->items, c->item);
        }
        if (c->bytes > 0) {
            snprintf(derived + n, sizeof(derived) - (size_t)n, "%.3f %s c/B", cyc / c->bytes,
                     core_med > 0 ? "core" : "tsc");
        }
        fprintf(tab, "%-20s %-10s %11.2f %11.2f %6.1f %9.1f %9.1f %8.2f  %s\n", c->kernel,
                c->impl, t.median, t.min, iqr, tsc_med, core_med, gib, derived);
        if (json) {
            seed_medians(s, sm);
            printf("%s{\"kernel\":\"%s\",\"impl\":\"%s\",\"samples\":%d,\"ns_median\":%.4f,"
                   "\"ns_min\":%.4f,\"ns_iqr\":%.4f,\"seed_medians_ns\":[%.4f,%.4f,%.4f],"
                   "\"tsc_cycles\":%.2f,\"core_cycles\":",
                   sep, c->kernel, c->impl, s->count, t.median, t.min, t.iqr, sm[0], sm[1], sm[2],
                   tsc_med);
            if (core_med > 0) {
                printf("%.2f", core_med);
            } else {
                printf("null");
            }
            printf(",\"bytes_per_op\":%.0f,\"gib_s\":%.3f}", c->bytes, gib);
            sep = ",";
        }
    }

    fprintf(tab, "\n%-32s %9s %9s %6s %9s %-24s %s\n", "proof-of-work", "med ms", "min ms",
            "iqr%", "med MH/s", "med ms per seed", "nonce per seed");
    if (json) {
        printf("],\"pow\":[");
    }
    sep = "";
    for (size_t i = 0; i < NPOWS; ++i) {
        const pow_case_t *c = &POWS[i];
        const pow_series_t *s = &pows[i];
        if (s->count == 0) {
            continue;
        }
        stat_t ms = summarize(s->ms, s->count);
        double mhs = s->has_rate ? summarize(s->mhs, s->count).median : 0;
        double sm[SEEDS];
        for (int k = 0; k < SEEDS; ++k) {
            sm[k] = summarize(s->ms + k * SAMPLES, SAMPLES).median;
        }
        char seeds[64], nonces[80] = "", rate[16] = "-";
        if (s->has_rate) {
            snprintf(rate, sizeof(rate), "%.2f", mhs);
        }
        snprintf(seeds, sizeof(seeds), "%.2f/%.2f/%.2f", sm[0], sm[1], sm[2]);
        if (c->difficulty < 64) {
            snprintf(nonces, sizeof(nonces), "%llu/%llu/%llu", (unsigned long long)s->nonce[0],
                     (unsigned long long)s->nonce[1], (unsigned long long)s->nonce[2]);
        }
        fprintf(tab, "%-32s %9.3f %9.3f %6.1f %9s %-24s %s\n", c->name, ms.median, ms.min,
                100.0 * ms.iqr / ms.median, rate, seeds, nonces);
        if (json) {
            printf("%s{\"name\":\"%s\",\"samples\":%d,\"ms_median\":%.4f,\"ms_min\":%.4f,"
                   "\"ms_iqr\":%.4f,\"seed_medians_ms\":[%.4f,%.4f,%.4f],\"mhs_median\":",
                   sep, c->name, s->count, ms.median, ms.min, ms.iqr, sm[0], sm[1], sm[2]);
            if (s->has_rate) {
                printf("%.3f}", mhs);
            } else {
                printf("null}");
            }
            sep = ",";
        }
    }
    fprintf(tab, "\ncross-checks: %s\n", g_failures ? "FAILED" : "ok");
    if (json) {
        printf("],\"cross_check_failures\":%d}\n", g_failures);
    }
    return g_failures ? 1 : 0;
}
