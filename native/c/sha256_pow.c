#include "rxng_native.h"

#include <stddef.h>
#include <stdint.h>
#include <string.h>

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
    uint8_t digits[20];
    size_t digits_len = 0;
    format_u64(start_nonce, digits, &digits_len);
    uint64_t nonce = start_nonce;
    for (uint64_t iter = 0; iter < max_iters; ++iter) {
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
        if (iter + 1 < max_iters) {
            ++nonce;
            if (nonce == 0) {
                digits[0] = '0';
                digits_len = 1;
            } else {
                increment_decimal(digits, &digits_len);
            }
        }
    }
    return 0;
}
