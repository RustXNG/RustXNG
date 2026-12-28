#if defined(__linux__)
/* Feature macros must precede every system header for pthread/sysconf. */
#define _POSIX_C_SOURCE 200809L
#endif

#include "rxng_native.h"

#include <stdatomic.h>
#include <stddef.h>
#include <stdint.h>
#include <string.h>

#if defined(__linux__)
#include <pthread.h>
#include <unistd.h>
#endif

static const uint32_t SHA_K[64] = {
    0x428a2f98u, 0x71374491u, 0xb5c0fbcfu, 0xe9b5dba5u, 0x3956c25bu, 0x59f111f1u,
    0x923f82a4u, 0xab1c5ed5u, 0xd807aa98u, 0x12835b01u, 0x243185beu, 0x550c7dc3u,
    0x72be5d74u, 0x80deb1feu, 0x9bdc06a7u, 0xc19bf174u, 0xe49b69c1u, 0xefbe4786u,
    0x0fc19dc6u, 0x240ca1ccu, 0x2de92c6fu, 0x4a7484aau, 0x5cb0a9dcu, 0x76f988dau,
    0x983e5152u, 0xa831c66du, 0xb00327c8u, 0xbf597fc7u, 0xc6e00bf3u, 0xd5a79147u,
    0x06ca6351u, 0x14292967u, 0x27b70a85u, 0x2e1b2138u, 0x4d2c6dfcu, 0x53380d13u,
    0x650a7354u, 0x766a0abbu, 0x81c2c92eu, 0x92722c85u, 0xa2bfe8a1u, 0xa81a664bu,
    0xc24b8b70u, 0xc76c51a3u, 0xd192e819u, 0xd6990624u, 0xf40e3585u, 0x106aa070u,
    0x19a4c116u, 0x1e376c08u, 0x2748774cu, 0x34b0bcb5u, 0x391c0cb3u, 0x4ed8aa4au,
    0x5b9cca4fu, 0x682e6ff3u, 0x748f82eeu, 0x78a5636fu, 0x84c87814u, 0x8cc70208u,
    0x90befffau, 0xa4506cebu, 0xbef9a3f7u, 0xc67178f2u,
};

static const uint32_t SHA_INIT[8] = {
    0x6a09e667u, 0xbb67ae85u, 0x3c6ef372u, 0xa54ff53au,
    0x510e527fu, 0x9b05688cu, 0x1f83d9abu, 0x5be0cd19u,
};

static uint32_t rotr32(uint32_t x, unsigned n) {
    return (x >> n) | (x << (32 - n));
}

void c_sha256_block(uint32_t state[8], const uint8_t block[64]) {
    uint32_t w[64];
    for (int i = 0; i < 16; ++i) {
        size_t p = (size_t)i * 4;
        w[i] = ((uint32_t)block[p] << 24) | ((uint32_t)block[p + 1] << 16) |
               ((uint32_t)block[p + 2] << 8) | (uint32_t)block[p + 3];
    }
    for (int i = 16; i < 64; ++i) {
        uint32_t s0 = rotr32(w[i - 15], 7) ^ rotr32(w[i - 15], 18) ^ (w[i - 15] >> 3);
        uint32_t s1 = rotr32(w[i - 2], 17) ^ rotr32(w[i - 2], 19) ^ (w[i - 2] >> 10);
        w[i] = w[i - 16] + s0 + w[i - 7] + s1;
    }
    uint32_t a = state[0];
    uint32_t b = state[1];
    uint32_t c = state[2];
    uint32_t d = state[3];
    uint32_t e = state[4];
    uint32_t f = state[5];
    uint32_t g = state[6];
    uint32_t h = state[7];
    for (int i = 0; i < 64; ++i) {
        uint32_t s1 = rotr32(e, 6) ^ rotr32(e, 11) ^ rotr32(e, 25);
        uint32_t ch = (e & f) ^ (~e & g);
        uint32_t t1 = h + s1 + ch + SHA_K[i] + w[i];
        uint32_t s0 = rotr32(a, 2) ^ rotr32(a, 13) ^ rotr32(a, 22);
        uint32_t maj = (a & b) ^ (a & c) ^ (b & c);
        uint32_t t2 = s0 + maj;
        h = g;
        g = f;
        f = e;
        e = d + t1;
        d = c;
        c = b;
        b = a;
        a = t1 + t2;
    }
    state[0] += a;
    state[1] += b;
    state[2] += c;
    state[3] += d;
    state[4] += e;
    state[5] += f;
    state[6] += g;
    state[7] += h;
}

static void store_be32(uint8_t out[4], uint32_t value) {
    out[0] = (uint8_t)(value >> 24);
    out[1] = (uint8_t)(value >> 16);
    out[2] = (uint8_t)(value >> 8);
    out[3] = (uint8_t)value;
}

void sha256_compute(const uint8_t *data, size_t len, uint8_t out[32]) {
    uint32_t state[8];
    memcpy(state, SHA_INIT, sizeof(state));
    size_t full = len / 64;
    for (size_t i = 0; i < full; ++i) {
        c_sha256_block(state, data + i * 64);
    }
    size_t rem = len % 64;
    uint8_t block[128];
    memset(block, 0, sizeof(block));
    if (rem > 0) {
        memcpy(block, data + full * 64, rem);
    }
    block[rem] = 0x80;
    size_t blocks = (rem <= 55) ? 1 : 2;
    uint64_t bitlen = (uint64_t)len * 8u;
    uint8_t len_be[8];
    for (int i = 0; i < 8; ++i) {
        len_be[i] = (uint8_t)(bitlen >> (56 - 8 * i));
    }
    if (blocks == 1) {
        memcpy(block + 56, len_be, 8);
    } else {
        memcpy(block + 120, len_be, 8);
    }
    c_sha256_block(state, block);
    if (blocks == 2) {
        c_sha256_block(state, block + 64);
    }
    for (int i = 0; i < 8; ++i) {
        store_be32(out + i * 4, state[i]);
    }
}

static void compress_block(uint32_t state[8], const uint8_t block[64], int use_shani) {
#if defined(__x86_64__) && defined(__linux__)
    if (use_shani) {
        asm_sha256_block_shani(state, block);
        return;
    }
#else
    (void)use_shani;
#endif
    c_sha256_block(state, block);
}

static void write_u64_be(uint8_t out[8], uint64_t value) {
    for (int i = 0; i < 8; ++i) {
        out[i] = (uint8_t)(value >> (56 - 8 * i));
    }
}

static void format_u64(uint64_t value, uint8_t out[20], size_t *out_len) {
    uint8_t tmp[20];
    size_t n = 0;
    do {
        tmp[n++] = (uint8_t)('0' + value % 10u);
        value /= 10u;
    } while (value != 0);
    for (size_t i = 0; i < n; ++i) {
        out[i] = tmp[n - 1 - i];
    }
    *out_len = n;
}

static void increment_decimal(uint8_t *digits, size_t *len) {
    for (size_t i = *len; i > 0; --i) {
        if (digits[i - 1] != '9') {
            digits[i - 1] = (uint8_t)(digits[i - 1] + 1);
            return;
        }
        digits[i - 1] = '0';
    }
    if (*len < 20) {
        memmove(digits + 1, digits, *len);
        digits[0] = '1';
        ++*len;
    } else {
        digits[0] = '0';
        *len = 1;
    }
}

static int digest_meets_difficulty(const uint32_t state[8], uint32_t difficulty) {
    uint32_t full = difficulty / 8;
    uint32_t rem = difficulty % 8;
    for (uint32_t i = 0; i < full; ++i) {
        if (state[i] != 0) {
            return 0;
        }
    }
    if (rem > 0 && (state[full] >> (32 - rem * 4)) != 0) {
        return 0;
    }
    return 1;
}

static void hex_encode_state(const uint32_t state[8], char out_hex[65]) {
    static const char HEX[] = "0123456789abcdef";
    for (int i = 0; i < 8; ++i) {
        uint32_t v = state[i];
        for (int j = 0; j < 8; ++j) {
            out_hex[i * 8 + j] = HEX[(v >> (28 - 4 * j)) & 0xFu];
        }
    }
    out_hex[64] = '\0';
}

/* Largest nonce with exactly digits_len decimal digits. */
static uint64_t pow_digit_cap(size_t digits_len) {
    if (digits_len >= 20) {
        return UINT64_MAX;
    }
    uint64_t cap = 1;
    for (size_t i = 0; i < digits_len; ++i) {
        cap *= 10u;
    }
    return cap - 1;
}

/* SHA-NI iterations between cooperative `found` checks. */
#define POW_SHANI_CHUNK 65536ULL
/* Generic-path iterations between cooperative `found` checks. */
#define POW_BURST 4096ULL

/* Scans [start_nonce, start_nonce + max_iters) (cyclically). tail holds the
 * rem trailing prefix bytes; midstate is the compressed prefix state. When
 * found is non-NULL the scan aborts early once it becomes nonzero. */
static int solve_range(const uint8_t *tail, size_t rem, size_t prefix_len,
                       const uint32_t midstate[8], uint32_t difficulty,
                       uint64_t start_nonce, uint64_t max_iters, int use_shani,
                       _Atomic int *found, uint64_t *out_nonce, char out_hex[65]) {
    uint8_t digits[20];
    size_t digits_len = 0;
    format_u64(start_nonce, digits, &digits_len);
    uint64_t nonce = start_nonce;
    uint64_t remaining = max_iters;
    while (remaining > 0) {
        if (found != NULL && atomic_load_explicit(found, memory_order_relaxed) != 0) {
            return 0;
        }
#if defined(__x86_64__) && defined(__linux__)
        /* Single-block digests with a fixed digit width run fully in SHA-NI. */
        if (use_shani && difficulty >= 1 && rem + digits_len <= 55) {
            uint64_t span = pow_digit_cap(digits_len) - nonce + 1;
            uint64_t chunk = remaining < span ? remaining : span;
            if (chunk > POW_SHANI_CHUNK) {
                chunk = POW_SHANI_CHUNK;
            }
            uint8_t block[64];
            uint32_t state[8];
            uint64_t hit_iter = 0;
            memset(block, 0, sizeof(block));
            if (rem > 0) {
                memcpy(block, tail, rem);
            }
            memcpy(block + rem, digits, digits_len);
            block[rem + digits_len] = 0x80;
            write_u64_be(block + 56, ((uint64_t)prefix_len + digits_len) * 8u);
            if (asm_sha256_pow_scan_shani(midstate, block, rem, rem + digits_len,
                                          difficulty, chunk, &hit_iter, state)) {
                *out_nonce = nonce + hit_iter;
                hex_encode_state(state, out_hex);
                return 1;
            }
            nonce += chunk;
            remaining -= chunk;
            if (remaining == 0) {
                break;
            }
            format_u64(nonce, digits, &digits_len);
            continue;
        }
#endif
        uint64_t burst = remaining < POW_BURST ? remaining : POW_BURST;
        for (uint64_t i = 0; i < burst; ++i) {
            size_t tail_len = rem + digits_len;
            uint32_t state[8];
            memcpy(state, midstate, sizeof(state));
            uint8_t buf[128];
            memset(buf, 0, sizeof(buf));
            if (rem > 0) {
                memcpy(buf, tail, rem);
            }
            memcpy(buf + rem, digits, digits_len);
            buf[tail_len] = 0x80;
            uint64_t bitlen = ((uint64_t)prefix_len + digits_len) * 8u;
            if (tail_len <= 55) {
                write_u64_be(buf + 56, bitlen);
                compress_block(state, buf, use_shani);
            } else {
                write_u64_be(buf + 120, bitlen);
                compress_block(state, buf, use_shani);
                compress_block(state, buf + 64, use_shani);
            }
            if (digest_meets_difficulty(state, difficulty)) {
                *out_nonce = nonce;
                hex_encode_state(state, out_hex);
                return 1;
            }
            ++nonce;
            if (nonce == 0) {
                digits[0] = '0';
                digits_len = 1;
            } else {
                increment_decimal(digits, &digits_len);
            }
        }
        remaining -= burst;
    }
    return 0;
}

#if defined(__linux__)
#define POW_MAX_WORKERS 16

typedef struct {
    const uint8_t *tail;
    size_t rem;
    size_t prefix_len;
    const uint32_t *midstate;
    uint32_t difficulty;
    int use_shani;
    uint64_t start_nonce;
    uint64_t max_iters;
    _Atomic int *found;
    uint64_t *out_nonce;
    char *out_hex;
} pow_worker_args;

static void *pow_worker(void *arg) {
    pow_worker_args *w = arg;
    uint64_t nonce = 0;
    char hex[65];
    if (solve_range(w->tail, w->rem, w->prefix_len, w->midstate, w->difficulty,
                    w->start_nonce, w->max_iters, w->use_shani, w->found,
                    &nonce, hex)) {
        int expected = 0;
        if (atomic_compare_exchange_strong_explicit(w->found, &expected, 1,
                                                    memory_order_acq_rel,
                                                    memory_order_acquire)) {
            *w->out_nonce = nonce;
            memcpy(w->out_hex, hex, 65);
        }
    }
    return NULL;
}
#endif

int rxng_sha256_pow_solve(const uint8_t *prefix, size_t prefix_len,
                          uint32_t difficulty, uint64_t start_nonce,
                          uint64_t max_iters, uint64_t *out_nonce,
                          char out_hex[65]) {
    if (difficulty > 64 || (prefix == NULL && prefix_len > 0) || out_nonce == NULL ||
        out_hex == NULL) {
        return -1;
    }
    if (max_iters == 0) {
        return 0;
    }
    int use_shani = 0;
#if defined(__x86_64__) && defined(__linux__)
    use_shani = c_cpu_has_shani();
#endif
    uint32_t midstate[8];
    memcpy(midstate, SHA_INIT, sizeof(midstate));
    size_t full_blocks = prefix_len / 64;
    for (size_t i = 0; i < full_blocks; ++i) {
        compress_block(midstate, prefix + i * 64, use_shani);
    }
    size_t rem = prefix_len % 64;
    uint8_t tail[64];
    if (rem > 0) {
        memcpy(tail, prefix + full_blocks * 64, rem);
    }
#if defined(__linux__)
    if (difficulty >= 5 && max_iters >= 262144ULL) {
        long ncpu = sysconf(_SC_NPROCESSORS_ONLN);
        if (ncpu > 1) {
            int workers = ncpu < POW_MAX_WORKERS ? (int)ncpu : POW_MAX_WORKERS;
            uint64_t slice = max_iters / (uint64_t)workers;
            uint64_t extra = max_iters % (uint64_t)workers;
            pow_worker_args args[POW_MAX_WORKERS];
            pthread_t threads[POW_MAX_WORKERS];
            int failed[POW_MAX_WORKERS] = {0};
            _Atomic int found;
            atomic_init(&found, 0);
            uint64_t next = start_nonce;
            int spawned = 0;
            for (int t = 0; t < workers; ++t) {
                uint64_t count = slice + ((uint64_t)t < extra ? 1u : 0u);
                args[t].tail = tail;
                args[t].rem = rem;
                args[t].prefix_len = prefix_len;
                args[t].midstate = midstate;
                args[t].difficulty = difficulty;
                args[t].use_shani = use_shani;
                args[t].start_nonce = next;
                args[t].max_iters = count;
                args[t].found = &found;
                args[t].out_nonce = out_nonce;
                args[t].out_hex = out_hex;
                next += count;
                if (t > 0) {
                    if (pthread_create(&threads[spawned], NULL, pow_worker,
                                       &args[t]) == 0) {
                        ++spawned;
                    } else {
                        failed[t] = 1;
                    }
                }
            }
            pow_worker(&args[0]);
            for (int t = 1; t < workers; ++t) {
                if (failed[t]) {
                    pow_worker(&args[t]);
                }
            }
            for (int i = 0; i < spawned; ++i) {
                pthread_join(threads[i], NULL);
            }
            return atomic_load_explicit(&found, memory_order_acquire) != 0 ? 1 : 0;
        }
    }
#endif
    return solve_range(tail, rem, prefix_len, midstate, difficulty, start_nonce,
                       max_iters, use_shani, NULL, out_nonce, out_hex);
}
