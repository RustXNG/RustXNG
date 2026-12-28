#include "rxng_native.h"

#include <stddef.h>
#include <stdint.h>
#include <string.h>

#define URL_MAX 8192

/* --- Portable kernels and dispatch --------------------------------------- */

static uint64_t load_le64(const uint8_t *p) {
    return (uint64_t)p[0] | ((uint64_t)p[1] << 8) | ((uint64_t)p[2] << 16) |
           ((uint64_t)p[3] << 24) | ((uint64_t)p[4] << 32) |
           ((uint64_t)p[5] << 40) | ((uint64_t)p[6] << 48) |
           ((uint64_t)p[7] << 56);
}

static uint64_t load_le32(const uint8_t *p) {
    return (uint64_t)p[0] | ((uint64_t)p[1] << 8) | ((uint64_t)p[2] << 16) |
           ((uint64_t)p[3] << 24);
}

static uint64_t mul_mix(uint64_t a, uint64_t b) {
    uint64_t a_lo = (uint32_t)a;
    uint64_t a_hi = a >> 32;
    uint64_t b_lo = (uint32_t)b;
    uint64_t b_hi = b >> 32;
    uint64_t p0 = a_lo * b_lo;
    uint64_t p1 = a_lo * b_hi;
    uint64_t p2 = a_hi * b_lo;
    uint64_t p3 = a_hi * b_hi;
    uint64_t mid = (p0 >> 32) + (uint32_t)p1 + (uint32_t)p2;
    uint64_t lo = (p0 & 0xffffffffULL) | (mid << 32);
    uint64_t hi = p3 + (p1 >> 32) + (p2 >> 32) + (mid >> 32);
    return lo ^ hi;
}

/* Must match asm_url_hash64 bit-for-bit on every architecture. */
uint64_t c_url_hash64(const uint8_t *data, size_t len) {
    const uint64_t secret1 = 0xe7037ed1a0b428dbULL;
    uint64_t a = 0xa0761d6478bd642fULL;
    uint64_t b = secret1;
    const uint8_t *p = data;
    size_t rem = len;
    while (rem >= 16) {
        a ^= load_le64(p);
        a = mul_mix(a, load_le64(p + 8) ^ secret1);
        p += 16;
        rem -= 16;
    }
    if (rem >= 8) {
        a ^= load_le64(p);
        b ^= load_le64(p + rem - 8);
    } else if (rem >= 4) {
        a ^= load_le32(p);
        b ^= load_le32(p + rem - 4);
    } else if (rem > 0) {
        uint64_t c = (uint64_t)p[0] << 8;
        uint64_t d = p[rem - 1];
        c |= p[rem >> 1];
        a ^= c;
        b ^= d;
    }
    a = mul_mix(a, b);
    b = 0x8ebc6af09c88c6e3ULL ^ (uint64_t)len;
    return mul_mix(a, b);
}

void rxng_ascii_lower(const uint8_t *src, uint8_t *dst, size_t len) {
#if defined(__x86_64__) && defined(__linux__)
    if (c_cpu_has_avx2_fma()) {
        asm_ascii_lower(src, dst, len);
        return;
    }
#endif
    for (size_t i = 0; i < len; ++i) {
        uint8_t c = src[i];
        dst[i] = (c >= 'A' && c <= 'Z') ? (uint8_t)(c + 32) : c;
    }
}

static size_t collapse_ws_scalar(const uint8_t *src, size_t len, uint8_t *dst) {
    size_t out = 0;
    int pending = 0;
    for (size_t i = 0; i < len; ++i) {
        uint8_t c = src[i];
        if (c > 32) {
            if (pending) {
                dst[out++] = ' ';
                pending = 0;
            }
            dst[out++] = c;
        } else if (c == 32 || (c >= 9 && c <= 13)) {
            if (out > 0) {
                pending = 1;
            }
        }
    }
    return out;
}

size_t rxng_collapse_ws(const uint8_t *src, size_t len, uint8_t *dst) {
#if defined(__x86_64__) && defined(__linux__)
    if (c_cpu_has_avx2_fma()) {
        return asm_collapse_ws(src, len, dst);
    }
#endif
    return collapse_ws_scalar(src, len, dst);
}

static size_t html_scan_structural_scalar(const uint8_t *buf, size_t len, size_t pos) {
    if (pos >= len) {
        return len;
    }
    for (size_t i = pos; i < len; ++i) {
        uint8_t c = buf[i];
        if (c == '<' || c == '>' || c == '&' || c == '"' || c == '\'') {
            return i;
        }
    }
    return len;
}

size_t rxng_html_scan_structural(const uint8_t *buf, size_t len, size_t pos) {
#if defined(__x86_64__) && defined(__linux__)
    if (c_cpu_has_avx2_fma()) {
        return asm_html_scan_structural(buf, len, pos);
    }
#endif
    return html_scan_structural_scalar(buf, len, pos);
}

static ptrdiff_t memmem_ci_scalar(const uint8_t *hay, size_t hay_len,
                                  const uint8_t *needle, size_t needle_len) {
    if (needle_len == 0) {
        return 0;
    }
    if (needle_len > hay_len) {
        return -1;
    }
    size_t limit = hay_len - needle_len;
    for (size_t i = 0; i <= limit; ++i) {
        size_t j = 0;
        while (j < needle_len) {
            uint8_t c = hay[i + j];
            if (c >= 'A' && c <= 'Z') {
                c = (uint8_t)(c + 32);
            }
            if (c != needle[j]) {
                break;
            }
            ++j;
        }
        if (j == needle_len) {
            return (ptrdiff_t)i;
        }
    }
    return -1;
}

ptrdiff_t rxng_memmem_ci(const uint8_t *hay, size_t hay_len,
                         const uint8_t *needle_lower, size_t needle_len) {
#if defined(__x86_64__) && defined(__linux__)
    if (c_cpu_has_avx2_fma()) {
        return asm_memmem_ci(hay, hay_len, needle_lower, needle_len);
    }
#endif
    return memmem_ci_scalar(hay, hay_len, needle_lower, needle_len);
}

uint64_t rxng_url_hash64(const uint8_t *data, size_t len) {
#if defined(__x86_64__) && defined(__linux__)
    return asm_url_hash64(data, len);
#else
    return c_url_hash64(data, len);
#endif
}

uint64_t rxng_hash64_fast(const uint8_t *data, size_t len) {
#if defined(__x86_64__) && defined(__linux__)
    if (c_cpu_has_sse42_popcnt()) {
        return asm_crc32c_hash64(data, len);
    }
#endif
    return rxng_url_hash64(data, len);
}

uint32_t rxng_simhash_hamming_256(const uint64_t a[4], const uint64_t b[4]) {
#if defined(__x86_64__) && defined(__linux__)
    if (c_cpu_has_sse42_popcnt()) {
        return asm_simhash_hamming_256(a, b);
    }
#endif
    uint32_t dist = 0;
    for (int i = 0; i < 4; ++i) {
        dist += (uint32_t)__builtin_popcountll(a[i] ^ b[i]);
    }
    return dist;
}

double rxng_jaccard_u64(const uint64_t *a, size_t a_len,
                       const uint64_t *b, size_t b_len) {
    size_t i = 0;
    size_t j = 0;
    size_t inter = 0;
    size_t uni = 0;
    while (i < a_len && j < b_len) {
        uint64_t v;
        if (a[i] < b[j]) {
            v = a[i];
            ++uni;
        } else if (a[i] > b[j]) {
            v = b[j];
            ++uni;
        } else {
            v = a[i];
            ++uni;
            ++inter;
        }
        while (i < a_len && a[i] == v) {
            ++i;
        }
        while (j < b_len && b[j] == v) {
            ++j;
        }
    }
    while (i < a_len) {
        uint64_t v = a[i];
        ++uni;
        while (i < a_len && a[i] == v) {
            ++i;
        }
    }
    while (j < b_len) {
        uint64_t v = b[j];
        ++uni;
        while (j < b_len && b[j] == v) {
            ++j;
        }
    }
    if (uni == 0) {
        return 0.0;
    }
    return (double)inter / (double)uni;
}

uint32_t rxng_term_hits_mask(const uint8_t *hay, size_t hay_len,
                             const uint8_t *const *needles_lower,
                             const size_t *needle_lens, size_t count) {
    if (count > 32) {
        count = 32;
    }
    uint32_t mask = 0;
    for (size_t i = 0; i < count; ++i) {
        const uint8_t *needle = needles_lower ? needles_lower[i] : NULL;
        size_t needle_len = needle_lens ? needle_lens[i] : 0;
        if (!needle || needle_len == 0 || !hay) {
            continue;
        }
        if (rxng_memmem_ci(hay, hay_len, needle, needle_len) >= 0) {
            mask |= 1u << i;
        }
    }
    return mask;
}

/* --- Entity and HTML text decoding --------------------------------------- */

static int ascii_is_ws(uint8_t c) {
    return c == ' ' || (c >= 9 && c <= 13);
}

static int ascii_is_alpha(uint8_t c) {
    return (c >= 'A' && c <= 'Z') || (c >= 'a' && c <= 'z');
}

static int ascii_is_digit(uint8_t c) {
    return c >= '0' && c <= '9';
}

static uint8_t ascii_lower_byte(uint8_t c) {
    return (c >= 'A' && c <= 'Z') ? (uint8_t)(c + 32) : c;
}

static size_t utf8_encode(uint32_t cp, uint8_t out[4]) {
    if (cp < 0x80) {
        out[0] = (uint8_t)cp;
        return 1;
    }
    if (cp < 0x800) {
        out[0] = (uint8_t)(0xC0 | (cp >> 6));
        out[1] = (uint8_t)(0x80 | (cp & 0x3F));
        return 2;
    }
    if (cp < 0x10000) {
        out[0] = (uint8_t)(0xE0 | (cp >> 12));
        out[1] = (uint8_t)(0x80 | ((cp >> 6) & 0x3F));
        out[2] = (uint8_t)(0x80 | (cp & 0x3F));
        return 3;
    }
    out[0] = (uint8_t)(0xF0 | (cp >> 18));
    out[1] = (uint8_t)(0x80 | ((cp >> 12) & 0x3F));
    out[2] = (uint8_t)(0x80 | ((cp >> 6) & 0x3F));
    out[3] = (uint8_t)(0x80 | (cp & 0x3F));
    return 4;
}

static size_t trim_incomplete_utf8(const uint8_t *buf, size_t len) {
    if (len == 0) {
        return 0;
    }
    size_t inspected = 0;
    size_t i = len;
    while (i > 0 && inspected < 4) {
        --i;
        ++inspected;
        uint8_t b = buf[i];
        if ((b & 0xC0) != 0x80) {
            size_t need;
            if (b < 0x80) {
                need = 1;
            } else if ((b & 0xE0) == 0xC0) {
                need = 2;
            } else if ((b & 0xF0) == 0xE0) {
                need = 3;
            } else if ((b & 0xF8) == 0xF0) {
                need = 4;
            } else {
                return i;
            }
            return (len - i < need) ? i : len;
        }
    }
    return len;
}

typedef struct {
    const char *text;
    size_t len;
    uint32_t cp;
} NamedEntity;

static const NamedEntity NAMED_ENTITIES[] = {
    {"&amp;", 5, '&'},       {"&lt;", 4, '<'},        {"&gt;", 4, '>'},
    {"&quot;", 6, '"'},      {"&apos;", 6, '\''},     {"&nbsp;", 6, ' '},
    {"&mdash;", 7, 0x2014},  {"&ndash;", 7, 0x2013},  {"&hellip;", 8, 0x2026},
    {"&rsquo;", 7, 0x2019},  {"&lsquo;", 7, 0x2018},  {"&rdquo;", 7, 0x201D},
    {"&ldquo;", 7, 0x201C},  {"&middot;", 8, 0x00B7}, {"&raquo;", 7, 0x00BB},
    {"&laquo;", 7, 0x00AB},  {"&copy;", 6, 0x00A9},   {"&reg;", 5, 0x00AE},
    {"&trade;", 7, 0x2122},  {"&yen;", 5, 0x00A5},
};

static int hex_value(uint8_t c) {
    if (c >= '0' && c <= '9') {
        return c - '0';
    }
    if (c >= 'a' && c <= 'f') {
        return c - 'a' + 10;
    }
    if (c >= 'A' && c <= 'F') {
        return c - 'A' + 10;
    }
    return -1;
}

/* Returns bytes consumed from s[0] == '&', or 0 when not a valid entity. */
static size_t decode_entity_at(const uint8_t *s, size_t len, uint32_t *out_cp) {
    if (len < 3 || s[0] != '&') {
        return 0;
    }
    if (s[1] == '#') {
        size_t i = 2;
        uint32_t value = 0;
        int digits = 0;
        if (i < len && (s[i] == 'x' || s[i] == 'X')) {
            ++i;
            while (i < len) {
                int d = hex_value(s[i]);
                if (d < 0) {
                    break;
                }
                if (++digits > 8) {
                    return 0;
                }
                if (value <= 0x10FFFFu) {
                    value = value * 16u + (uint32_t)d;
                    if (value > 0x10FFFFu) {
                        value = 0x110000u;
                    }
                }
                ++i;
            }
        } else {
            while (i < len && ascii_is_digit(s[i])) {
                if (++digits > 8) {
                    return 0;
                }
                if (value <= 0x10FFFFu) {
                    value = value * 10u + (uint32_t)(s[i] - '0');
                    if (value > 0x10FFFFu) {
                        value = 0x110000u;
                    }
                }
                ++i;
            }
        }
        if (digits == 0 || i >= len || s[i] != ';') {
            return 0;
        }
        if (value == 0 || value > 0x10FFFFu || (value >= 0xD800u && value <= 0xDFFFu)) {
            return 0;
        }
        *out_cp = value;
        return i + 1;
    }
    size_t count = sizeof(NAMED_ENTITIES) / sizeof(NAMED_ENTITIES[0]);
    for (size_t k = 0; k < count; ++k) {
        size_t n = NAMED_ENTITIES[k].len;
        if (len >= n && memcmp(s, NAMED_ENTITIES[k].text, n) == 0) {
            *out_cp = NAMED_ENTITIES[k].cp;
            return n;
        }
    }
    return 0;
}

size_t rxng_decode_entities(const uint8_t *src, size_t len, uint8_t *dst, size_t dst_cap) {
    if (!dst || dst_cap == 0 || !src || len == 0) {
        return 0;
    }
    size_t out = 0;
    size_t i = 0;
    int truncated = 0;
    while (i < len) {
        if (src[i] == '&') {
            uint32_t cp = 0;
            size_t used = decode_entity_at(src + i, len - i, &cp);
            if (used > 0) {
                uint8_t buf[4];
                size_t n = utf8_encode(cp, buf);
                if (out + n > dst_cap) {
                    truncated = 1;
                    break;
                }
                memcpy(dst + out, buf, n);
                out += n;
                i += used;
                continue;
            }
        }
        if (out >= dst_cap) {
            truncated = 1;
            break;
        }
        dst[out++] = src[i++];
    }
    if (truncated) {
        out = trim_incomplete_utf8(dst, out);
    }
    return out;
}

typedef struct {
    uint8_t *dst;
    size_t cap;
    size_t len;
    int pending_space;
    int full;
} TextSink;

static void sink_add_space(TextSink *s) {
    if (!s->full && s->len > 0) {
        s->pending_space = 1;
    }
}

static void sink_append_byte(TextSink *s, uint8_t c) {
    if (s->full) {
        return;
    }
    size_t need = 1 + ((s->pending_space && s->len > 0) ? 1 : 0);
    if (s->len + need > s->cap) {
        s->full = 1;
        return;
    }
    if (s->pending_space && s->len > 0) {
        s->dst[s->len++] = ' ';
    }
    s->pending_space = 0;
    s->dst[s->len++] = c;
    if (s->len >= s->cap) {
        s->full = 1;
    }
}

static void sink_append_text_byte(TextSink *s, uint8_t c) {
    if (s->full) {
        return;
    }
    if (c > 32) {
        sink_append_byte(s, c);
    } else if (c == 32 || (c >= 9 && c <= 13)) {
        if (s->len > 0) {
            s->pending_space = 1;
        }
    }
}

static void sink_append_cp(TextSink *s, uint32_t cp) {
    if (s->full) {
        return;
    }
    if (cp == ' ' || cp == '\t' || cp == '\n' || cp == '\r' || cp == '\f' || cp == '\v') {
        if (s->len > 0) {
            s->pending_space = 1;
        }
        return;
    }
    uint8_t buf[4];
    size_t n = utf8_encode(cp, buf);
    size_t need = n + ((s->pending_space && s->len > 0) ? 1 : 0);
    if (s->len + need > s->cap) {
        s->full = 1;
        return;
    }
    if (s->pending_space && s->len > 0) {
        s->dst[s->len++] = ' ';
    }
    s->pending_space = 0;
    memcpy(s->dst + s->len, buf, n);
    s->len += n;
    if (s->len >= s->cap) {
        s->full = 1;
    }
}

static int tag_name_eq(const uint8_t *name, size_t len, const char *lit) {
    size_t n = 0;
    while (lit[n] != '\0') {
        ++n;
    }
    if (len != n) {
        return 0;
    }
    for (size_t i = 0; i < len; ++i) {
        if (ascii_lower_byte(name[i]) != (uint8_t)lit[i]) {
            return 0;
        }
    }
    return 1;
}

static int is_block_tag(const uint8_t *name, size_t len) {
    static const char *const BLOCKS[] = {
        "p", "div", "br", "li", "h1", "h2", "h3", "h4", "h5", "h6",
        "td", "th", "tr", "table", "thead", "tbody", "tfoot",
        "ul", "ol", "dl", "dt", "dd", "blockquote", "section", "article",
        "header", "footer", "nav", "aside", "main", "pre", "hr",
        "figure", "figcaption",
    };
    size_t n = sizeof(BLOCKS) / sizeof(BLOCKS[0]);
    for (size_t i = 0; i < n; ++i) {
        if (tag_name_eq(name, len, BLOCKS[i])) {
            return 1;
        }
    }
    return 0;
}

static int is_raw_tag(const uint8_t *name, size_t len) {
    return tag_name_eq(name, len, "script") || tag_name_eq(name, len, "style") ||
           tag_name_eq(name, len, "noscript");
}

static int ci_starts_with(const uint8_t *s, size_t len, const char *prefix) {
    size_t n = 0;
    while (prefix[n] != '\0') {
        ++n;
    }
    if (len < n) {
        return 0;
    }
    for (size_t i = 0; i < n; ++i) {
        if (ascii_lower_byte(s[i]) != (uint8_t)prefix[i]) {
            return 0;
        }
    }
    return 1;
}

static size_t skip_raw_element(const uint8_t *src, size_t len, size_t from,
                               const uint8_t *name, size_t name_len) {
    size_t i = from;
    while (i < len) {
        if (src[i] != '<') {
            ++i;
            continue;
        }
        size_t p = i + 1;
        if (p < len && src[p] == '/') {
            ++p;
            while (p < len && ascii_is_ws(src[p])) {
                ++p;
            }
            if (p + name_len <= len) {
                int match = 1;
                for (size_t k = 0; k < name_len; ++k) {
                    if (ascii_lower_byte(src[p + k]) != ascii_lower_byte(name[k])) {
                        match = 0;
                        break;
                    }
                }
                if (match && (p + name_len == len || src[p + name_len] == '>' ||
                              ascii_is_ws(src[p + name_len]) || src[p + name_len] == '/')) {
                    size_t q = p + name_len;
                    while (q < len && src[q] != '>') {
                        ++q;
                    }
                    return (q < len) ? q + 1 : len;
                }
            }
        }
        ++i;
    }
    return len;
}

size_t rxng_html_to_text(const uint8_t *src, size_t len, uint8_t *dst, size_t dst_cap) {
    if (!dst || dst_cap == 0 || !src || len == 0) {
        return 0;
    }
    TextSink sink = {dst, dst_cap, 0, 0, 0};
    size_t i = 0;
    while (i < len && !sink.full) {
        size_t next = rxng_html_scan_structural(src, len, i);
        if (next > i) {
            for (size_t k = i; k < next && !sink.full; ++k) {
                sink_append_text_byte(&sink, src[k]);
            }
            i = next;
            if (sink.full) {
                break;
            }
            if (i >= len) {
                break;
            }
        }
        uint8_t c = src[i];
        if (c == '<') {
            if (i + 3 < len && src[i + 1] == '!' && src[i + 2] == '-' && src[i + 3] == '-') {
                size_t j = i + 4;
                while (j + 2 < len && !(src[j] == '-' && src[j + 1] == '-' && src[j + 2] == '>')) {
                    ++j;
                }
                i = (j + 2 < len) ? j + 3 : len;
                continue;
            }
            if (i + 1 < len && (src[i + 1] == '!' || src[i + 1] == '?')) {
                size_t j = i + 2;
                while (j < len && src[j] != '>') {
                    ++j;
                }
                i = (j < len) ? j + 1 : len;
                continue;
            }
            size_t p = i + 1;
            int closing = 0;
            if (p < len && src[p] == '/') {
                closing = 1;
                ++p;
            }
            while (p < len && ascii_is_ws(src[p])) {
                ++p;
            }
            if (p >= len || !ascii_is_alpha(src[p])) {
                sink_append_text_byte(&sink, '<');
                ++i;
                continue;
            }
            size_t name_start = p;
            while (p < len && (ascii_is_alpha(src[p]) || ascii_is_digit(src[p]) || src[p] == '-' ||
                               src[p] == ':')) {
                ++p;
            }
            size_t name_len = p - name_start;
            size_t q = p;
            uint8_t quote = 0;
            while (q < len) {
                uint8_t ch = src[q];
                if (quote) {
                    if (ch == quote) {
                        quote = 0;
                    }
                    ++q;
                    continue;
                }
                if (ch == '"' || ch == '\'') {
                    quote = ch;
                    ++q;
                    continue;
                }
                if (ch == '>') {
                    ++q;
                    break;
                }
                ++q;
            }
            const uint8_t *name = src + name_start;
            if (!closing && is_raw_tag(name, name_len)) {
                i = skip_raw_element(src, len, q, name, name_len);
                continue;
            }
            if (is_block_tag(name, name_len)) {
                sink_add_space(&sink);
            }
            i = q;
            continue;
        }
        if (c == '&') {
            uint32_t cp = 0;
            size_t used = decode_entity_at(src + i, len - i, &cp);
            if (used > 0) {
                sink_append_cp(&sink, cp);
                i += used;
                continue;
            }
            sink_append_text_byte(&sink, '&');
            ++i;
            continue;
        }
        sink_append_text_byte(&sink, c);
        ++i;
    }
    size_t out = sink.len;
    while (out > 0 && sink.dst[out - 1] == ' ') {
        --out;
    }
    out = trim_incomplete_utf8(sink.dst, out);
    return out;
}

/* --- URL safety, parsing, and normalization ------------------------------ */

typedef struct {
    int is_https;
    size_t auth_start;
    size_t auth_end;
    size_t path_start;
    size_t path_len;
    size_t query_start;
    size_t query_len;
    int has_query;
} UrlParts;

static int parse_http_parts(const char *url, size_t len, UrlParts *parts) {
    if (len < 7) {
        return 0;
    }
    if (len >= 8 && ascii_lower_byte((uint8_t)url[0]) == 'h' &&
        ascii_lower_byte((uint8_t)url[1]) == 't' &&
        ascii_lower_byte((uint8_t)url[2]) == 't' &&
        ascii_lower_byte((uint8_t)url[3]) == 'p' &&
        ascii_lower_byte((uint8_t)url[4]) == 's' && url[5] == ':' && url[6] == '/' &&
        url[7] == '/') {
        parts->is_https = 1;
        parts->auth_start = 8;
    } else if (ascii_lower_byte((uint8_t)url[0]) == 'h' &&
               ascii_lower_byte((uint8_t)url[1]) == 't' &&
               ascii_lower_byte((uint8_t)url[2]) == 't' &&
               ascii_lower_byte((uint8_t)url[3]) == 'p' && url[4] == ':' && url[5] == '/' &&
               url[6] == '/') {
        parts->is_https = 0;
        parts->auth_start = 7;
    } else {
        return 0;
    }
    size_t eff_len = len;
    for (size_t k = parts->auth_start; k < len; ++k) {
        if (url[k] == '#') {
            eff_len = k;
            break;
        }
    }
    size_t i = parts->auth_start;
    while (i < eff_len && url[i] != '/' && url[i] != '?') {
        ++i;
    }
    parts->auth_end = i;
    if (parts->auth_end == parts->auth_start) {
        return 0;
    }
    size_t qpos = eff_len;
    for (size_t k = parts->auth_end; k < eff_len; ++k) {
        if (url[k] == '?') {
            qpos = k;
            break;
        }
    }
    parts->path_start = parts->auth_end;
    parts->path_len = (qpos > parts->auth_end) ? (qpos - parts->auth_end) : 0;
    parts->has_query = qpos < eff_len;
    parts->query_start = parts->has_query ? qpos + 1 : eff_len;
    parts->query_len = parts->has_query ? (eff_len - parts->query_start) : 0;
    return 1;
}

static int split_authority(const char *url, size_t auth_start, size_t auth_end,
                           size_t *host_start, size_t *host_len, size_t *port_start,
                           size_t *port_len) {
    if (auth_end <= auth_start) {
        return 0;
    }
    for (size_t i = auth_start; i < auth_end; ++i) {
        if (url[i] == '@') {
            return 0;
        }
    }
    if (url[auth_start] == '[') {
        size_t close = auth_start + 1;
        while (close < auth_end && url[close] != ']') {
            ++close;
        }
        if (close >= auth_end || close == auth_start + 1) {
            return 0;
        }
        *host_start = auth_start;
        *host_len = close - auth_start + 1;
        size_t p = close + 1;
        if (p < auth_end) {
            if (url[p] != ':') {
                return 0;
            }
            ++p;
            if (p == auth_end) {
                return 0;
            }
            *port_start = p;
            *port_len = auth_end - p;
        } else {
            *port_start = auth_end;
            *port_len = 0;
        }
    } else {
        size_t colon = auth_end;
        for (size_t i = auth_start; i < auth_end; ++i) {
            if (url[i] == ':') {
                colon = i;
                break;
            }
        }
        if (colon == auth_start) {
            return 0;
        }
        *host_start = auth_start;
        *host_len = colon - auth_start;
        if (colon < auth_end) {
            *port_start = colon + 1;
            *port_len = auth_end - colon - 1;
            if (*port_len == 0) {
                return 0;
            }
        } else {
            *port_start = auth_end;
            *port_len = 0;
        }
    }
    for (size_t i = *port_start; i < *port_start + *port_len; ++i) {
        if (!ascii_is_digit((uint8_t)url[i])) {
            return 0;
        }
    }
    if (*port_len > 0) {
        unsigned port = 0;
        for (size_t i = 0; i < *port_len; ++i) {
            port = port * 10u + (unsigned)(url[*port_start + i] - '0');
            if (port > 65535u) {
                return 0;
            }
        }
    }
    return 1;
}

static int parse_ipv4_labels(const char *s, size_t len, uint8_t out[4]) {
    if (len == 0) {
        return 0;
    }
    size_t i = 0;
    for (int part = 0; part < 4; ++part) {
        int digits = 0;
        unsigned value = 0;
        while (i < len && ascii_is_digit((uint8_t)s[i])) {
            if (++digits > 3) {
                return 0;
            }
            value = value * 10u + (unsigned)(s[i] - '0');
            ++i;
        }
        if (digits == 0 || value > 255u) {
            return 0;
        }
        out[part] = (uint8_t)value;
        if (part < 3) {
            if (i >= len || s[i] != '.') {
                return 0;
            }
            ++i;
        }
    }
    return i == len;
}

static int parse_hex_group(const char *s, size_t len, size_t *pos, uint16_t *out) {
    size_t p = *pos;
    size_t start = p;
    unsigned value = 0;
    while (p < len && p - start < 4) {
        int d = hex_value((uint8_t)s[p]);
        if (d < 0) {
            break;
        }
        value = (value << 4) | (unsigned)d;
        ++p;
    }
    if (p == start) {
        return 0;
    }
    *pos = p;
    *out = (uint16_t)value;
    return 1;
}

/* Parses a colon-separated list of IPv6 groups; an embedded IPv4 tail counts as two. */
static int parse_ipv6_list(const char *s, size_t len, uint16_t *out, int *count) {
    size_t p = 0;
    int n = 0;
    if (len == 0) {
        *count = 0;
        return 1;
    }
    while (p < len) {
        if (n >= 8) {
            return 0;
        }
        size_t token_start = p;
        while (p < len && s[p] != ':') {
            ++p;
        }
        size_t token_len = p - token_start;
        if (token_len == 0) {
            return 0;
        }
        int has_dot = 0;
        for (size_t i = token_start; i < p; ++i) {
            if (s[i] == '.') {
                has_dot = 1;
                break;
            }
        }
        if (has_dot) {
            uint8_t v4[4];
            if (!parse_ipv4_labels(s + token_start, token_len, v4) || n + 2 > 8) {
                return 0;
            }
            out[n++] = (uint16_t)(((uint16_t)v4[0] << 8) | v4[1]);
            out[n++] = (uint16_t)(((uint16_t)v4[2] << 8) | v4[3]);
            if (p < len) {
                return 0;
            }
        } else {
            uint16_t group = 0;
            size_t q = token_start;
            if (!parse_hex_group(s, p, &q, &group) || q != p) {
                return 0;
            }
            out[n++] = group;
        }
        if (p < len) {
            if (s[p] != ':') {
                return 0;
            }
            ++p;
            if (p == len) {
                return 0;
            }
        }
    }
    *count = n;
    return 1;
}

static int parse_ipv6(const char *s, size_t len, uint16_t out[8]) {
    if (len == 0) {
        return 0;
    }
    size_t zone = len;
    for (size_t i = 0; i < len; ++i) {
        if (s[i] == '%') {
            zone = i;
            break;
        }
    }
    len = zone;
    if (len == 0) {
        return 0;
    }
    size_t dd = len;
    for (size_t i = 0; i + 1 < len; ++i) {
        if (s[i] == ':' && s[i + 1] == ':') {
            dd = i;
            break;
        }
    }
    if (dd == len) {
        uint16_t tmp[8];
        int n = 0;
        if (!parse_ipv6_list(s, len, tmp, &n) || n != 8) {
            return 0;
        }
        memcpy(out, tmp, sizeof(tmp));
        return 1;
    }
    for (size_t i = dd + 2; i + 1 < len; ++i) {
        if (s[i] == ':' && s[i + 1] == ':') {
            return 0;
        }
    }
    uint16_t head[8];
    uint16_t tail[8];
    int nh = 0;
    int nt = 0;
    if (dd > 0 && !parse_ipv6_list(s, dd, head, &nh)) {
        return 0;
    }
    size_t right_len = len - (dd + 2);
    if (right_len > 0 && !parse_ipv6_list(s + dd + 2, right_len, tail, &nt)) {
        return 0;
    }
    if (nh + nt >= 8) {
        return 0;
    }
    memset(out, 0, 8 * sizeof(uint16_t));
    for (int i = 0; i < nh; ++i) {
        out[i] = head[i];
    }
    for (int i = 0; i < nt; ++i) {
        out[8 - nt + i] = tail[i];
    }
    return 1;
}

static int ipv4_is_unsafe(uint8_t a, uint8_t b, uint8_t c, uint8_t d) {
    (void)d;
    return a == 0 || a == 10 || a == 127 || a >= 224 || (a == 100 && b >= 64 && b <= 127) ||
           (a == 169 && b == 254) || (a == 172 && b >= 16 && b <= 31) ||
           (a == 192 && b == 168) || (a == 192 && b == 0 && (c == 0 || c == 2)) ||
           (a == 192 && b == 88 && c == 99) || (a == 198 && (b == 18 || b == 19)) ||
           (a == 198 && b == 51 && c == 100) || (a == 203 && b == 0 && c == 113);
}

static int host_ends_with(const char *host, size_t len, const char *suffix) {
    size_t n = 0;
    while (suffix[n] != '\0') {
        ++n;
    }
    if (len < n) {
        return 0;
    }
    for (size_t i = 0; i < n; ++i) {
        if (host[len - n + i] != suffix[i]) {
            return 0;
        }
    }
    return 1;
}

static int host_is_unsafe(const char *url, size_t host_start, size_t host_len) {
    char host[256];
    int bracketed = 0;
    if (host_len >= sizeof(host)) {
        return 1;
    }
    if (host_len >= 2 && url[host_start] == '[' && url[host_start + host_len - 1] == ']') {
        bracketed = 1;
        ++host_start;
        host_len -= 2;
    }
    if (host_len == 0 || host_len >= sizeof(host)) {
        return 1;
    }
    for (size_t i = 0; i < host_len; ++i) {
        host[i] = (char)ascii_lower_byte((uint8_t)url[host_start + i]);
    }
    host[host_len] = '\0';
    if (bracketed) {
        uint16_t groups[8];
        if (!parse_ipv6(host, host_len, groups)) {
            return 1;
        }
        int all_zero = 1;
        for (int i = 0; i < 8; ++i) {
            if (groups[i] != 0) {
                all_zero = 0;
                break;
            }
        }
        if (all_zero) {
            return 1;
        }
        if (groups[0] == 0 && groups[1] == 0 && groups[2] == 0 && groups[3] == 0 &&
            groups[4] == 0 && groups[5] == 0 && groups[6] == 0 && groups[7] == 1) {
            return 1;
        }
        if ((groups[0] & 0xFE00u) == 0xFC00u) {
            return 1;
        }
        if ((groups[0] & 0xFFC0u) == 0xFE80u) {
            return 1;
        }
        if (groups[0] == 0 && groups[1] == 0 && groups[2] == 0 && groups[3] == 0 &&
            groups[4] == 0 && groups[5] == 0xFFFFu) {
            return 1;
        }
        /* Reject NAT64 (64:ff9b::/96) and 6to4 (2002::/16) IPv4-embedding prefixes. */
        if ((groups[0] == 0x0064u && groups[1] == 0xFF9Bu && groups[2] == 0 &&
             groups[3] == 0 && groups[4] == 0 && groups[5] == 0) ||
            groups[0] == 0x2002u) {
            return 1;
        }
        /* Reject Teredo (2001:0::/32) and documentation (2001:db8::/32),
         * matching the public_ipv6 guard in the HTTP layer. */
        if (groups[0] == 0x2001u &&
            (groups[1] == 0x0000u || groups[1] == 0x0db8u)) {
            return 1;
        }
        if (groups[0] == 0 && groups[1] == 0 && groups[2] == 0 && groups[3] == 0 &&
            groups[4] == 0 && groups[5] == 0) {
            uint8_t a = (uint8_t)(groups[6] >> 8);
            uint8_t b = (uint8_t)(groups[6] & 0xFFu);
            uint8_t c = (uint8_t)(groups[7] >> 8);
            uint8_t d = (uint8_t)(groups[7] & 0xFFu);
            if (ipv4_is_unsafe(a, b, c, d)) {
                return 1;
            }
        }
        return 0;
    }
    while (host_len > 0 && host[host_len - 1] == '.') {
        host[--host_len] = '\0';
    }
    if (host_len == 0) {
        return 1;
    }
    if (strcmp(host, "localhost") == 0 || host_ends_with(host, host_len, ".localhost") ||
        host_ends_with(host, host_len, ".local") || host_ends_with(host, host_len, ".internal")) {
        return 1;
    }
    /* Reject inet_aton hex/octal/shorthand IPv4 notations (e.g., 0x7f.0.0.1, 012.0.0.1). */
    int all_inet_aton_labels = 1;
    int has_octal_or_hex = 0;
    size_t lbl_start = 0;
    size_t last_lbl_start = 0;
    size_t last_lbl_len = 0;
    for (size_t i = 0; i <= host_len; ++i) {
        if (i == host_len || host[i] == '.') {
            size_t llen = i - lbl_start;
            if (llen == 0) {
                return 1;
            }
            last_lbl_start = lbl_start;
            last_lbl_len = llen;
            const char *lp = host + lbl_start;
            int lbl_num = 0;
            if (llen > 2 && lp[0] == '0' && lp[1] == 'x') {
                lbl_num = 1;
                for (size_t k = 2; k < llen; ++k) {
                    if (hex_value((uint8_t)lp[k]) < 0) {
                        lbl_num = 0;
                        break;
                    }
                }
                if (lbl_num) {
                    has_octal_or_hex = 1;
                }
            } else if (ascii_is_digit((uint8_t)lp[0])) {
                lbl_num = 1;
                for (size_t k = 0; k < llen; ++k) {
                    if (!ascii_is_digit((uint8_t)lp[k])) {
                        lbl_num = 0;
                        break;
                    }
                }
                if (lbl_num && llen > 1 && lp[0] == '0') {
                    has_octal_or_hex = 1;
                }
            }
            if (!lbl_num) {
                all_inet_aton_labels = 0;
            }
            lbl_start = i + 1;
        }
    }
    /* Trailing all-numeric TLD is invalid DNS and parsed by inet_aton. */
    int last_all_digits = last_lbl_len > 0;
    for (size_t k = 0; k < last_lbl_len; ++k) {
        if (!ascii_is_digit((uint8_t)host[last_lbl_start + k])) {
            last_all_digits = 0;
            break;
        }
    }
    if (all_inet_aton_labels && has_octal_or_hex) {
        return 1;
    }
    if (all_inet_aton_labels || last_all_digits) {
        uint8_t v4[4];
        if (has_octal_or_hex || !parse_ipv4_labels(host, host_len, v4)) {
            return 1;
        }
        if (ipv4_is_unsafe(v4[0], v4[1], v4[2], v4[3])) {
            return 1;
        }
    }
    return 0;
}

int rxng_is_safe_url(const char *url, size_t len) {
    if (!url || len == 0) {
        return 0;
    }
    for (size_t i = 0; i < len; ++i) {
        uint8_t c = (uint8_t)url[i];
        if (c <= 0x20 || c == 0x7F) {
            return 0;
        }
    }
    UrlParts parts;
    if (!parse_http_parts(url, len, &parts)) {
        return 0;
    }
    size_t host_start = 0, host_len = 0, port_start = 0, port_len = 0;
    if (!split_authority(url, parts.auth_start, parts.auth_end, &host_start, &host_len,
                         &port_start, &port_len)) {
        return 0;
    }
    (void)port_start;
    (void)port_len;
    return host_is_unsafe(url, host_start, host_len) ? 0 : 1;
}

static int ci_span_equals(const char *s, size_t len, const char *lit) {
    size_t n = 0;
    while (lit[n] != '\0') {
        ++n;
    }
    if (len != n) {
        return 0;
    }
    for (size_t i = 0; i < len; ++i) {
        if (ascii_lower_byte((uint8_t)s[i]) != (uint8_t)lit[i]) {
            return 0;
        }
    }
    return 1;
}

static int ci_span_prefix(const char *s, size_t len, const char *prefix) {
    size_t n = 0;
    while (prefix[n] != '\0') {
        ++n;
    }
    if (len < n) {
        return 0;
    }
    for (size_t i = 0; i < n; ++i) {
        if (ascii_lower_byte((uint8_t)s[i]) != (uint8_t)prefix[i]) {
            return 0;
        }
    }
    return 1;
}

static int canonicalize_arxiv(const char *url, size_t len, char *out, size_t cap,
                              size_t *out_len) {
    UrlParts parts;
    if (!parse_http_parts(url, len, &parts)) {
        return 0;
    }
    size_t host_start = 0, host_len = 0, port_start = 0, port_len = 0;
    if (!split_authority(url, parts.auth_start, parts.auth_end, &host_start, &host_len,
                         &port_start, &port_len)) {
        return 0;
    }
    (void)port_start;
    (void)port_len;
    const char *host = url + host_start;
    size_t id_start = 0;
    size_t id_end = 0;
    const char *path = url + parts.path_start;
    size_t path_len = parts.path_len;
    if (ci_span_equals(host, host_len, "arxiv.org") ||
        ci_span_equals(host, host_len, "www.arxiv.org") ||
        ci_span_equals(host, host_len, "export.arxiv.org")) {
        size_t prefix_len = 0;
        if (ci_span_prefix(path, path_len, "/abs/")) {
            prefix_len = 5;
        } else if (ci_span_prefix(path, path_len, "/pdf/")) {
            prefix_len = 5;
        } else if (ci_span_prefix(path, path_len, "/html/")) {
            prefix_len = 6;
        } else {
            return 0;
        }
        id_start = parts.path_start + prefix_len;
        id_end = parts.path_start + path_len;
    } else if (ci_span_equals(host, host_len, "doi.org") ||
               ci_span_equals(host, host_len, "www.doi.org") ||
               ci_span_equals(host, host_len, "dx.doi.org")) {
        const char *doi_prefix = "/10.48550/arxiv.";
        size_t prefix_len = 16;
        if (!ci_span_prefix(path, path_len, doi_prefix)) {
            return 0;
        }
        id_start = parts.path_start + prefix_len;
        id_end = parts.path_start + path_len;
    } else {
        return 0;
    }
    while (id_end > id_start && url[id_end - 1] == '/') {
        --id_end;
    }
    if (id_end - id_start >= 4 && ci_span_prefix(url + id_end - 4, 4, ".pdf")) {
        id_end -= 4;
    }
    if (id_end <= id_start) {
        return 0;
    }
    /* Modern IDs have no slash; old category IDs keep one. */
    for (size_t i = id_start; i < id_end; ++i) {
        if (url[i] == '/') {
            int modern = 0;
            for (size_t k = id_start; k < i; ++k) {
                if (url[k] == '.') {
                    modern = 1;
                    break;
                }
            }
            if (modern) {
                id_end = i;
            }
            break;
        }
    }
    while (id_end > id_start && url[id_end - 1] == '/') {
        --id_end;
    }
    if (id_end > id_start) {
        size_t vpos = id_end;
        for (size_t i = id_end; i > id_start; --i) {
            char c = url[i - 1];
            if (c == 'v' || c == 'V') {
                vpos = i - 1;
                break;
            }
        }
        if (vpos > id_start && vpos + 1 < id_end) {
            int all_digits = 1;
            for (size_t i = vpos + 1; i < id_end; ++i) {
                if (!ascii_is_digit((uint8_t)url[i])) {
                    all_digits = 0;
                    break;
                }
            }
            if (all_digits) {
                id_end = vpos;
            }
        }
    }
    if (id_end <= id_start) {
        return 0;
    }
    for (size_t i = id_start; i < id_end; ++i) {
        uint8_t c = (uint8_t)url[i];
        if (!(ascii_is_alpha(c) || ascii_is_digit(c) || c == '.' || c == '-' || c == '_' ||
              c == '/')) {
            return 0;
        }
    }
    static const char PREFIX[] = "https://arxiv.org/abs/";
    size_t prefix_len = sizeof(PREFIX) - 1;
    size_t id_len = id_end - id_start;
    if (prefix_len + id_len > cap) {
        return 0;
    }
    memcpy(out, PREFIX, prefix_len);
    memcpy(out + prefix_len, url + id_start, id_len);
    *out_len = prefix_len + id_len;
    return 1;
}

static size_t find_sub(const char *s, size_t len, const char *pat, size_t pat_len, size_t from) {
    if (pat_len == 0 || from >= len || pat_len > len - from) {
        return len;
    }
    size_t limit = len - pat_len;
    for (size_t i = from; i <= limit; ++i) {
        if (memcmp(s + i, pat, pat_len) == 0) {
            return i;
        }
    }
    return len;
}

static int percent_decode(const char *in, size_t len, char *out, size_t cap, size_t *out_len) {
    size_t o = 0;
    for (size_t i = 0; i < len;) {
        uint8_t c = (uint8_t)in[i];
        if (c == '%' && i + 2 < len) {
            int h1 = hex_value((uint8_t)in[i + 1]);
            int h2 = hex_value((uint8_t)in[i + 2]);
            if (h1 >= 0 && h2 >= 0) {
                c = (uint8_t)((h1 << 4) | h2);
                i += 3;
            } else {
                ++i;
            }
        } else {
            ++i;
        }
        if (o >= cap) {
            return 0;
        }
        out[o++] = (char)c;
    }
    *out_len = o;
    return 1;
}

static int base64url_decode(const char *in, size_t len, char *out, size_t cap, size_t *out_len) {
    unsigned val = 0;
    int bits = 0;
    size_t o = 0;
    for (size_t i = 0; i < len; ++i) {
        uint8_t c = (uint8_t)in[i];
        if (c == '=') {
            break;
        }
        int d;
        if (c >= 'A' && c <= 'Z') {
            d = c - 'A';
        } else if (c >= 'a' && c <= 'z') {
            d = c - 'a' + 26;
        } else if (c >= '0' && c <= '9') {
            d = c - '0' + 52;
        } else if (c == '-' || c == '+') {
            d = 62;
        } else if (c == '_' || c == '/') {
            d = 63;
        } else {
            return 0;
        }
        val = (val << 6) | (unsigned)d;
        bits += 6;
        while (bits >= 8) {
            bits -= 8;
            if (o >= cap) {
                return 0;
            }
            out[o++] = (char)((val >> bits) & 0xFFu);
        }
        if (bits > 0) {
            val &= (1u << bits) - 1u;
        } else {
            val = 0;
        }
    }
    *out_len = o;
    return 1;
}

static int extract_query_value(const char *url, size_t qstart, size_t qlen,
                               const char *name, size_t name_len, size_t *vstart,
                               size_t *vlen) {
    size_t i = qstart;
    size_t end = qstart + qlen;
    while (i < end) {
        size_t seg_end = i;
        while (seg_end < end && url[seg_end] != '&' && url[seg_end] != '#') {
            ++seg_end;
        }
        size_t key_end = i;
        while (key_end < seg_end && url[key_end] != '=') {
            ++key_end;
        }
        if (key_end - i == name_len && memcmp(url + i, name, name_len) == 0) {
            if (key_end < seg_end && url[key_end] == '=') {
                *vstart = key_end + 1;
                *vlen = seg_end - (key_end + 1);
            } else {
                *vstart = key_end;
                *vlen = 0;
            }
            return 1;
        }
        i = (seg_end < end) ? seg_end + 1 : end;
    }
    return 0;
}

static int unwrap_once(const char *in, size_t len, char *out, size_t cap, size_t *out_len,
                       int *changed) {
    *changed = 0;
    size_t idx = find_sub(in, len, "uddg=", 5, 0);
    if (idx < len) {
        size_t vstart = idx + 5;
        size_t vend = vstart;
        while (vend < len && in[vend] != '&' && in[vend] != '#') {
            ++vend;
        }
        if (percent_decode(in + vstart, vend - vstart, out, cap, out_len) && *out_len > 0) {
            *changed = 1;
            return 1;
        }
    }
    idx = find_sub(in, len, "/RU=", 4, 0);
    if (idx < len) {
        size_t start = idx + 4;
        size_t end = len;
        size_t rk = find_sub(in, len, "/RK", 3, start);
        size_t rs = find_sub(in, len, "/RS", 3, start);
        if (rk < end) {
            end = rk;
        }
        if (rs < end) {
            end = rs;
        }
        size_t http = find_sub(in, end, "http", 4, start);
        if (http < end && percent_decode(in + http, end - http, out, cap, out_len) &&
            *out_len > 0) {
            *changed = 1;
            return 1;
        }
    }
    UrlParts dummy;
    size_t marker = find_sub(in, len, "/url?", 5, 0);
    if (marker < len && parse_http_parts(in, len, &dummy)) {
        size_t vstart = 0;
        size_t vlen = 0;
        if (extract_query_value(in, dummy.query_start, dummy.query_len, "q", 1, &vstart,
                                &vlen) &&
            percent_decode(in + vstart, vlen, out, cap, out_len) && *out_len > 0) {
            *changed = 1;
            return 1;
        }
    }
    size_t bing = len;
    for (size_t i = 0; i + 7 <= len; ++i) {
        if (ascii_lower_byte((uint8_t)in[i]) == 'b' && ci_starts_with((const uint8_t *)in + i + 1,
                                                                       len - i - 1, "ing.com/ck/a")) {
            bing = i;
            break;
        }
    }
    if (bing == len) {
        size_t ck = find_sub(in, len, "/ck/a", 5, 0);
        if (ck < len) {
            bing = ck;
        }
    }
    if (bing < len && parse_http_parts(in, len, &dummy)) {
        size_t vstart = 0;
        size_t vlen = 0;
        if (extract_query_value(in, dummy.query_start, dummy.query_len, "u", 1, &vstart, &vlen) &&
            vlen > 2 && in[vstart] == 'a' && in[vstart + 1] == '1' &&
            base64url_decode(in + vstart + 2, vlen - 2, out, cap, out_len) && *out_len > 0) {
            *changed = 1;
            return 1;
        }
    }
    return 1;
}

static int tracking_key_is_removed(const char *key, size_t len) {
    char buf[128];
    size_t blen = 0;
    const char *use = key;
    size_t use_len = len;
    if (percent_decode(key, len, buf, sizeof(buf), &blen)) {
        use = buf;
        use_len = blen;
    }
    if (use_len >= 4 && ascii_lower_byte((uint8_t)use[0]) == 'u' &&
        ascii_lower_byte((uint8_t)use[1]) == 't' &&
        ascii_lower_byte((uint8_t)use[2]) == 'm' && use[3] == '_') {
        return 1;
    }
    static const char *const TRACKING[] = {
        "fbclid", "gclid", "yclid", "mc_cid", "mc_eid", "ref_src",
        "spm", "srsltid", "igshid", "si",
    };
    size_t n = sizeof(TRACKING) / sizeof(TRACKING[0]);
    for (size_t i = 0; i < n; ++i) {
        if (ci_span_equals(use, use_len, TRACKING[i])) {
            return 1;
        }
    }
    return 0;
}

static int copy_trim(const char *src, size_t len, size_t *out_s, size_t *out_e) {
    size_t s = 0;
    size_t e = len;
    while (s < e && ascii_is_ws((uint8_t)src[s])) {
        ++s;
    }
    while (e > s && ascii_is_ws((uint8_t)src[e - 1])) {
        --e;
    }
    *out_s = s;
    *out_e = e;
    return e > s;
}

int rxng_url_normalize(const char *raw, size_t raw_len,
                       char *out_url, size_t url_cap, size_t *out_url_len,
                       char *out_dedup, size_t dedup_cap, size_t *out_dedup_len,
                       char *out_domain, size_t domain_cap, size_t *out_domain_len,
                       uint64_t *out_hash) {
    if (!out_url || !out_url_len || !out_dedup || !out_dedup_len || !out_domain ||
        !out_domain_len || !out_hash) {
        return 0;
    }
    *out_url_len = 0;
    *out_dedup_len = 0;
    *out_domain_len = 0;
    *out_hash = 0;
    if (!raw || raw_len == 0) {
        return 0;
    }
    char cur[URL_MAX];
    char tmp[URL_MAX];
    char qclean[URL_MAX];
    size_t s = 0;
    size_t e = 0;
    if (!copy_trim(raw, raw_len, &s, &e) || e - s >= URL_MAX) {
        return 0;
    }
    size_t cur_len = e - s;
    memcpy(cur, raw + s, cur_len);

    int settled = 0;
    for (int iter = 0; iter < 8; ++iter) {
        if (!copy_trim(cur, cur_len, &s, &e)) {
            return 0;
        }
        if (s != 0 || e != cur_len) {
            memmove(cur, cur + s, e - s);
            cur_len = e - s;
        }
        if (cur_len >= 2 && cur[0] == '/' && cur[1] == '/') {
            if (cur_len + 6 >= URL_MAX) {
                return 0;
            }
            memcpy(tmp, "https:", 6);
            memcpy(tmp + 6, cur, cur_len);
            cur_len += 6;
            memcpy(cur, tmp, cur_len);
            continue;
        }
        int changed = 0;
        size_t tmp_len = 0;
        if (!unwrap_once(cur, cur_len, tmp, URL_MAX - 1, &tmp_len, &changed)) {
            return 0;
        }
        if (changed) {
            if (tmp_len >= URL_MAX) {
                return 0;
            }
            memcpy(cur, tmp, tmp_len);
            cur_len = tmp_len;
            continue;
        }
        settled = 1;
        break;
    }
    if (!settled) {
        return 0;
    }

    char canon[URL_MAX];
    size_t canon_len = 0;
    if (canonicalize_arxiv(cur, cur_len, canon, URL_MAX - 1, &canon_len)) {
        if (canon_len >= URL_MAX) {
            return 0;
        }
        memcpy(cur, canon, canon_len);
        cur_len = canon_len;
    }

    size_t frag = cur_len;
    for (size_t i = 0; i < cur_len; ++i) {
        if (cur[i] == '#') {
            frag = i;
            break;
        }
    }
    cur_len = frag;
    if (cur_len == 0) {
        return 0;
    }

    UrlParts parts;
    if (!parse_http_parts(cur, cur_len, &parts)) {
        return 0;
    }
    size_t qlen_clean = 0;
    if (parts.has_query && parts.query_len > 0) {
        size_t i = 0;
        while (i < parts.query_len) {
            size_t seg_start = i;
            while (i < parts.query_len && cur[parts.query_start + i] != '&') {
                ++i;
            }
            size_t seg_len = i - seg_start;
            if (i < parts.query_len) {
                ++i;
            }
            if (seg_len == 0) {
                continue;
            }
            const char *seg = cur + parts.query_start + seg_start;
            size_t key_len = 0;
            while (key_len < seg_len && seg[key_len] != '=') {
                ++key_len;
            }
            if (tracking_key_is_removed(seg, key_len)) {
                continue;
            }
            if (qlen_clean + (qlen_clean > 0 ? 1 : 0) + seg_len >= URL_MAX) {
                return 0;
            }
            if (qlen_clean > 0) {
                qclean[qlen_clean++] = '&';
            }
            memcpy(qclean + qlen_clean, seg, seg_len);
            qlen_clean += seg_len;
        }
    }

    size_t host_start = 0, host_len = 0, port_start = 0, port_len = 0;
    if (!split_authority(cur, parts.auth_start, parts.auth_end, &host_start, &host_len,
                         &port_start, &port_len)) {
        return 0;
    }
    if (host_len >= URL_MAX) {
        return 0;
    }
    char host_lower[URL_MAX];
    for (size_t i = 0; i < host_len; ++i) {
        host_lower[i] = (char)ascii_lower_byte((uint8_t)cur[host_start + i]);
    }
    host_lower[host_len] = '\0';

    size_t pos = 0;
    const char *scheme = parts.is_https ? "https://" : "http://";
    size_t scheme_len = parts.is_https ? 8 : 7;
    if (pos + scheme_len + host_len + 1 >= URL_MAX) {
        return 0;
    }
    memcpy(tmp + pos, scheme, scheme_len);
    pos += scheme_len;
    memcpy(tmp + pos, host_lower, host_len);
    pos += host_len;
    if (port_len > 0) {
        if (pos + 1 + port_len >= URL_MAX) {
            return 0;
        }
        tmp[pos++] = ':';
        memcpy(tmp + pos, cur + port_start, port_len);
        pos += port_len;
    }
    if (parts.path_len > 0) {
        if (pos + parts.path_len + qlen_clean + 2 >= URL_MAX) {
            return 0;
        }
        memcpy(tmp + pos, cur + parts.path_start, parts.path_len);
        pos += parts.path_len;
    } else if (qlen_clean > 0 && pos + 1 + qlen_clean + 1 >= URL_MAX) {
        return 0;
    }
    if (qlen_clean > 0) {
        tmp[pos++] = '?';
        memcpy(tmp + pos, qclean, qlen_clean);
        pos += qlen_clean;
    }
    size_t url_len = pos;
    if (!rxng_is_safe_url(tmp, url_len)) {
        return 0;
    }

    size_t domain_start = 0;
    if (host_len >= 4 && memcmp(host_lower, "www.", 4) == 0) {
        domain_start = 4;
    }
    size_t domain_len = host_len - domain_start;

    size_t dedup_host_start = 0;
    if (host_len >= 4 && memcmp(host_lower, "www.", 4) == 0) {
        dedup_host_start = 4;
    } else if (host_len >= 2 && memcmp(host_lower, "m.", 2) == 0) {
        dedup_host_start = 2;
    }
    size_t dedup_host_len = host_len - dedup_host_start;
    size_t path_len_dedup = parts.path_len;
    while (path_len_dedup > 0 && cur[parts.path_start + path_len_dedup - 1] == '/') {
        --path_len_dedup;
    }
    size_t dedup_len = dedup_host_len + path_len_dedup + (qlen_clean > 0 ? 1 + qlen_clean : 0);
    if (url_len > url_cap || domain_len > domain_cap || dedup_len > dedup_cap) {
        return 0;
    }
    /* Reuse canon storage for the dedup key before copying outputs. */
    char *dedup_buf = canon;
    size_t dp = 0;
    memcpy(dedup_buf + dp, host_lower + dedup_host_start, dedup_host_len);
    dp += dedup_host_len;
    if (path_len_dedup > 0) {
        memcpy(dedup_buf + dp, cur + parts.path_start, path_len_dedup);
        dp += path_len_dedup;
    }
    if (qlen_clean > 0) {
        dedup_buf[dp++] = '?';
        memcpy(dedup_buf + dp, qclean, qlen_clean);
        dp += qlen_clean;
    }
    memcpy(out_url, tmp, url_len);
    if (url_cap > url_len) {
        out_url[url_len] = '\0';
    }
    *out_url_len = url_len;
    memcpy(out_domain, host_lower + domain_start, domain_len);
    if (domain_cap > domain_len) {
        out_domain[domain_len] = '\0';
    }
    *out_domain_len = domain_len;
    memcpy(out_dedup, dedup_buf, dedup_len);
    if (dedup_cap > dedup_len) {
        out_dedup[dedup_len] = '\0';
    }
    *out_dedup_len = dedup_len;
    *out_hash = rxng_url_hash64((const uint8_t *)out_dedup, dedup_len);
    return 1;
}

/* --- Date parsing --------------------------------------------------------- */

static int is_leap_year(int y) {
    return (y % 4 == 0 && y % 100 != 0) || (y % 400 == 0);
}

static int days_in_month(int y, int m) {
    static const int DAYS[] = {31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31};
    if (m < 1 || m > 12) {
        return 0;
    }
    if (m == 2 && is_leap_year(y)) {
        return 29;
    }
    return DAYS[m - 1];
}

static int valid_ymd(int y, int m, int d) {
    if (y < 1 || y > 9999 || m < 1 || m > 12) {
        return 0;
    }
    return d >= 1 && d <= days_in_month(y, m);
}

static void format_ymd(char *out, size_t *out_len, int y, int m, int d) {
    out[0] = (char)('0' + (y / 1000) % 10);
    out[1] = (char)('0' + (y / 100) % 10);
    out[2] = (char)('0' + (y / 10) % 10);
    out[3] = (char)('0' + y % 10);
    out[4] = '-';
    out[5] = (char)('0' + (m / 10) % 10);
    out[6] = (char)('0' + m % 10);
    out[7] = '-';
    out[8] = (char)('0' + (d / 10) % 10);
    out[9] = (char)('0' + d % 10);
    out[10] = '\0';
    *out_len = 10;
}

static int64_t floor_div64(int64_t a, int64_t b) {
    int64_t q = a / b;
    int64_t r = a % b;
    if (r != 0 && ((r < 0) != (b < 0))) {
        --q;
    }
    return q;
}

static void civil_from_days(int64_t z, int *y, int *m, int *d) {
    z += 719468;
    int64_t era = floor_div64(z, 146097);
    uint32_t doe = (uint32_t)(z - era * 146097);
    uint32_t yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    int64_t yy = (int64_t)yoe + era * 400;
    uint32_t doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    uint32_t mp = (5 * doy + 2) / 153;
    uint32_t dd = doy - (153 * mp + 2) / 5 + 1;
    int mm = (int)mp + ((mp < 10) ? 3 : -9);
    yy += (mm <= 2);
    *y = (int)yy;
    *m = mm;
    *d = (int)dd;
}

static int parse_uint_range(const char *s, size_t len, size_t *pos, int min_digits,
                            int max_digits, int *out) {
    size_t p = *pos;
    int digits = 0;
    int value = 0;
    while (p < len && digits < max_digits && ascii_is_digit((uint8_t)s[p])) {
        value = value * 10 + (s[p] - '0');
        ++p;
        ++digits;
    }
    if (digits < min_digits) {
        return 0;
    }
    *pos = p;
    *out = value;
    return 1;
}

static int parse_uint_wide(const char *s, size_t len, size_t *pos, uint64_t *out) {
    size_t p = *pos;
    uint64_t value = 0;
    int digits = 0;
    while (p < len && ascii_is_digit((uint8_t)s[p])) {
        if (digits >= 10) {
            return 0;
        }
        value = value * 10 + (uint64_t)(s[p] - '0');
        ++p;
        ++digits;
    }
    if (digits == 0 || value > 1000000000ULL) {
        return 0;
    }
    *pos = p;
    *out = value;
    return 1;
}

static int month_name_value(const char *s, size_t len) {
    static const struct {
        const char *name;
        int month;
    } MONTHS[] = {
        {"january", 1}, {"jan", 1}, {"february", 2}, {"feb", 2}, {"march", 3},
        {"mar", 3}, {"april", 4}, {"apr", 4}, {"may", 5}, {"june", 6},
        {"jun", 6}, {"july", 7}, {"jul", 7}, {"august", 8}, {"aug", 8},
        {"september", 9}, {"sept", 9}, {"sep", 9}, {"october", 10}, {"oct", 10},
        {"november", 11}, {"nov", 11}, {"december", 12}, {"dec", 12},
    };
    size_t n = sizeof(MONTHS) / sizeof(MONTHS[0]);
    for (size_t i = 0; i < n; ++i) {
        if (ci_span_equals(s, len, MONTHS[i].name)) {
            return MONTHS[i].month;
        }
    }
    return 0;
}

static int weekday_is_valid(const char *s, size_t len) {
    static const char *const DAYS[] = {"mon", "tue", "wed", "thu", "fri", "sat", "sun"};
    for (size_t i = 0; i < sizeof(DAYS) / sizeof(DAYS[0]); ++i) {
        if (ci_span_equals(s, len, DAYS[i])) {
            return 1;
        }
    }
    return 0;
}

static void skip_ascii_ws(const char *s, size_t len, size_t *pos) {
    while (*pos < len && ascii_is_ws((uint8_t)s[*pos])) {
        ++*pos;
    }
}

static size_t match_utf8(const char *s, size_t len, size_t pos, const uint8_t *lit,
                         size_t lit_len) {
    if (pos + lit_len > len || memcmp(s + pos, lit, lit_len) != 0) {
        return 0;
    }
    return lit_len;
}

static int parse_hms(const char *s, size_t len, size_t *pos) {
    size_t p = *pos;
    int hour = 0, minute = 0, second = 0;
    if (!parse_uint_range(s, len, &p, 1, 2, &hour)) {
        return 0;
    }
    if (p >= len || s[p] != ':') {
        return 0;
    }
    ++p;
    if (!parse_uint_range(s, len, &p, 1, 2, &minute)) {
        return 0;
    }
    if (p < len && s[p] == ':') {
        ++p;
        if (!parse_uint_range(s, len, &p, 1, 2, &second)) {
            return 0;
        }
    }
    if (p < len && s[p] == '.') {
        size_t f0 = p + 1;
        size_t f = f0;
        while (f < len && ascii_is_digit((uint8_t)s[f])) {
            ++f;
        }
        if (f == f0) {
            return 0;
        }
        p = f;
    }
    if (hour > 23 || minute > 59 || second > 60) {
        return 0;
    }
    *pos = p;
    return 1;
}

static void parse_optional_tz(const char *s, size_t len, size_t *pos, int allow_space) {
    size_t base = *pos;
    size_t p = base;
    if (allow_space) {
        skip_ascii_ws(s, len, &p);
    }
    if (p < len && (s[p] == 'Z' || s[p] == 'z')) {
        *pos = p + 1;
        return;
    }
    if (p < len && (s[p] == '+' || s[p] == '-')) {
        size_t q = p + 1;
        size_t digits_start = q;
        while (q < len && ascii_is_digit((uint8_t)s[q]) && q - digits_start < 4) {
            ++q;
        }
        size_t digits = q - digits_start;
        if (digits == 2 && q < len && s[q] == ':') {
            ++q;
            size_t h = q;
            while (q < len && ascii_is_digit((uint8_t)s[q]) && q - h < 2) {
                ++q;
            }
            if (q - h == 2) {
                *pos = q;
                return;
            }
            *pos = base;
            return;
        }
        if (digits == 4) {
            *pos = q;
            return;
        }
        *pos = base;
        return;
    }
    if (p < len && ascii_is_alpha((uint8_t)s[p])) {
        size_t q = p;
        while (q < len && ascii_is_alpha((uint8_t)s[q])) {
            ++q;
        }
        size_t tlen = q - p;
        if ((tlen == 3 && (ci_span_equals(s + p, tlen, "gmt") ||
                           ci_span_equals(s + p, tlen, "utc"))) ||
            (tlen == 2 && ci_span_equals(s + p, tlen, "ut"))) {
            *pos = q;
            return;
        }
    }
    *pos = base;
}

static int try_space_time_suffix(const char *s, size_t len, size_t *pos) {
    size_t p = *pos;
    size_t start = p;
    while (p < len && (s[p] == ' ' || s[p] == '\t')) {
        ++p;
    }
    if (p == start || p >= len || !ascii_is_digit((uint8_t)s[p])) {
        return 0;
    }
    size_t q = p;
    if (!parse_hms(s, len, &q)) {
        return 0;
    }
    parse_optional_tz(s, len, &q, 1);
    *pos = q;
    return 1;
}

static int apply_relative(int64_t now_sec, uint64_t n, int unit, int *y, int *m, int *d) {
    if (unit == 2 || unit == 6) {
        int64_t days = floor_div64(now_sec, 86400);
        civil_from_days(days, y, m, d);
        if (unit == 6) {
            if (n == 0 || n > 100000ULL || (uint64_t)*y <= n) {
                return 0;
            }
            int ny = *y - (int)n;
            int nd = *d;
            int maxd = days_in_month(ny, *m);
            if (nd > maxd) {
                nd = maxd;
            }
            *y = ny;
            *d = nd;
        } else {
            int64_t total = (int64_t)*y * 12 + (*m - 1) - (int64_t)n;
            if (total < 12) {
                return 0;
            }
            int ny = (int)(total / 12);
            int nm = (int)(total % 12) + 1;
            int nd = *d;
            int maxd = days_in_month(ny, nm);
            if (nd > maxd) {
                nd = maxd;
            }
            *y = ny;
            *m = nm;
            *d = nd;
        }
        return valid_ymd(*y, *m, *d);
    }
    int64_t mult;
    if (unit == 0) {
        mult = 1;
    } else if (unit == 1) {
        mult = 60;
    } else if (unit == 3) {
        mult = 3600;
    } else if (unit == 4) {
        mult = 86400;
    } else {
        mult = 7 * 86400;
    }
    int64_t delta = (int64_t)n * mult;
    int64_t adjusted = now_sec - delta;
    int64_t days = floor_div64(adjusted, 86400);
    civil_from_days(days, y, m, d);
    return valid_ymd(*y, *m, *d);
}

static int parse_relative_en(const char *s, size_t len, int64_t now_sec, int *y, int *m,
                             int *d, size_t *consumed) {
    size_t p = 0;
    uint64_t n = 0;
    if (!parse_uint_wide(s, len, &p, &n)) {
        return 0;
    }
    skip_ascii_ws(s, len, &p);
    size_t unit_start = p;
    while (p < len && ascii_is_alpha((uint8_t)s[p])) {
        ++p;
    }
    size_t unit_len = p - unit_start;
    if (unit_len == 0) {
        return 0;
    }
    int unit = -1;
    if (ci_span_equals(s + unit_start, unit_len, "s") ||
        ci_span_equals(s + unit_start, unit_len, "sec") ||
        ci_span_equals(s + unit_start, unit_len, "secs") ||
        ci_span_equals(s + unit_start, unit_len, "second") ||
        ci_span_equals(s + unit_start, unit_len, "seconds")) {
        unit = 0;
    } else if (ci_span_equals(s + unit_start, unit_len, "m") ||
               ci_span_equals(s + unit_start, unit_len, "min") ||
               ci_span_equals(s + unit_start, unit_len, "mins") ||
               ci_span_equals(s + unit_start, unit_len, "minute") ||
               ci_span_equals(s + unit_start, unit_len, "minutes")) {
        unit = 1;
    } else if (ci_span_equals(s + unit_start, unit_len, "h") ||
               ci_span_equals(s + unit_start, unit_len, "hr") ||
               ci_span_equals(s + unit_start, unit_len, "hrs") ||
               ci_span_equals(s + unit_start, unit_len, "hour") ||
               ci_span_equals(s + unit_start, unit_len, "hours")) {
        unit = 3;
    } else if (ci_span_equals(s + unit_start, unit_len, "d") ||
               ci_span_equals(s + unit_start, unit_len, "day") ||
               ci_span_equals(s + unit_start, unit_len, "days")) {
        unit = 4;
    } else if (ci_span_equals(s + unit_start, unit_len, "w") ||
               ci_span_equals(s + unit_start, unit_len, "wk") ||
               ci_span_equals(s + unit_start, unit_len, "wks") ||
               ci_span_equals(s + unit_start, unit_len, "week") ||
               ci_span_equals(s + unit_start, unit_len, "weeks")) {
        unit = 5;
    } else if (ci_span_equals(s + unit_start, unit_len, "mo") ||
               ci_span_equals(s + unit_start, unit_len, "mos") ||
               ci_span_equals(s + unit_start, unit_len, "month") ||
               ci_span_equals(s + unit_start, unit_len, "months")) {
        unit = 2;
    } else if (ci_span_equals(s + unit_start, unit_len, "y") ||
               ci_span_equals(s + unit_start, unit_len, "yr") ||
               ci_span_equals(s + unit_start, unit_len, "yrs") ||
               ci_span_equals(s + unit_start, unit_len, "year") ||
               ci_span_equals(s + unit_start, unit_len, "years")) {
        unit = 6;
    }
    if (unit < 0) {
        return 0;
    }
    skip_ascii_ws(s, len, &p);
    if (p + 3 > len || !ci_span_equals(s + p, 3, "ago")) {
        return 0;
    }
    p += 3;
    if (p < len && ascii_is_alpha((uint8_t)s[p])) {
        return 0;
    }
    if (!apply_relative(now_sec, n, unit, y, m, d)) {
        return 0;
    }
    *consumed = p;
    return 1;
}

static int parse_relative_jp(const char *s, size_t len, int64_t now_sec, int *y, int *m,
                             int *d, size_t *consumed) {
    size_t p = 0;
    uint64_t n = 0;
    if (!parse_uint_wide(s, len, &p, &n)) {
        return 0;
    }
    skip_ascii_ws(s, len, &p);
    static const uint8_t U_SEC[] = {0xE7, 0xA7, 0x92};
    static const uint8_t U_MIN[] = {0xE5, 0x88, 0x86};
    static const uint8_t U_HOUR[] = {0xE6, 0x99, 0x82, 0xE9, 0x96, 0x93};
    static const uint8_t U_DAY[] = {0xE6, 0x97, 0xA5};
    static const uint8_t U_WEEK[] = {0xE9, 0x80, 0xB1, 0xE9, 0x96, 0x93};
    static const uint8_t U_WEEK1[] = {0xE9, 0x80, 0xB1};
    static const uint8_t U_MONTH_A[] = {0xE3, 0x81, 0x8B, 0xE6, 0x9C, 0x88};
    static const uint8_t U_MONTH_B[] = {0xE3, 0x83, 0xB6, 0xE6, 0x9C, 0x88};
    static const uint8_t U_MONTH_C[] = {0xE3, 0x82, 0xAB, 0xE6, 0x9C, 0x88};
    static const uint8_t U_MONTH_D[] = {0xE3, 0x83, 0xB5, 0xE6, 0x9C, 0x88};
    static const uint8_t U_MONTH_E[] = {0xE3, 0x82, 0xB1, 0xE6, 0x9C, 0x88};
    static const uint8_t U_YEAR[] = {0xE5, 0xB9, 0xB4};
    int unit = -1;
    size_t advance = 0;
    if ((advance = match_utf8(s, len, p, U_HOUR, sizeof(U_HOUR))) != 0) {
        unit = 3;
    } else if ((advance = match_utf8(s, len, p, U_WEEK, sizeof(U_WEEK))) != 0) {
        unit = 5;
    } else if ((advance = match_utf8(s, len, p, U_MONTH_A, sizeof(U_MONTH_A))) != 0 ||
               (advance = match_utf8(s, len, p, U_MONTH_B, sizeof(U_MONTH_B))) != 0 ||
               (advance = match_utf8(s, len, p, U_MONTH_C, sizeof(U_MONTH_C))) != 0 ||
               (advance = match_utf8(s, len, p, U_MONTH_D, sizeof(U_MONTH_D))) != 0 ||
               (advance = match_utf8(s, len, p, U_MONTH_E, sizeof(U_MONTH_E))) != 0) {
        unit = 2;
    } else if ((advance = match_utf8(s, len, p, U_WEEK1, sizeof(U_WEEK1))) != 0) {
        unit = 5;
    } else if ((advance = match_utf8(s, len, p, U_DAY, sizeof(U_DAY))) != 0) {
        unit = 4;
    } else if ((advance = match_utf8(s, len, p, U_MIN, sizeof(U_MIN))) != 0) {
        unit = 1;
    } else if ((advance = match_utf8(s, len, p, U_SEC, sizeof(U_SEC))) != 0) {
        unit = 0;
    } else if ((advance = match_utf8(s, len, p, U_YEAR, sizeof(U_YEAR))) != 0) {
        unit = 6;
    }
    if (unit < 0) {
        return 0;
    }
    p += advance;
    skip_ascii_ws(s, len, &p);
    static const uint8_t U_MAE[] = {0xE5, 0x89, 0x8D};
    size_t mae = match_utf8(s, len, p, U_MAE, sizeof(U_MAE));
    if (mae == 0) {
        return 0;
    }
    p += mae;
    if (!apply_relative(now_sec, n, unit, y, m, d)) {
        return 0;
    }
    *consumed = p;
    return 1;
}

static int try_jp_time_suffix(const char *s, size_t len, size_t *pos) {
    size_t p = *pos;
    size_t start = p;
    while (p < len && (s[p] == ' ' || s[p] == '\t')) {
        ++p;
    }
    if (p == start || p >= len || !ascii_is_digit((uint8_t)s[p])) {
        return 0;
    }
    size_t q = p;
    int hour = 0;
    int minute = 0;
    int second = 0;
    if (!parse_uint_range(s, len, &q, 1, 2, &hour)) {
        return 0;
    }
    static const uint8_t U_JI[] = {0xE6, 0x99, 0x82};
    static const uint8_t U_FUN[] = {0xE5, 0x88, 0x86};
    static const uint8_t U_BYO[] = {0xE7, 0xA7, 0x92};
    size_t n = match_utf8(s, len, q, U_JI, sizeof(U_JI));
    if (n == 0) {
        return 0;
    }
    q += n;
    if (q < len && ascii_is_digit((uint8_t)s[q])) {
        if (!parse_uint_range(s, len, &q, 1, 2, &minute)) {
            return 0;
        }
        n = match_utf8(s, len, q, U_FUN, sizeof(U_FUN));
        if (n == 0) {
            return 0;
        }
        q += n;
        if (q < len && ascii_is_digit((uint8_t)s[q])) {
            if (!parse_uint_range(s, len, &q, 1, 2, &second)) {
                return 0;
            }
            n = match_utf8(s, len, q, U_BYO, sizeof(U_BYO));
            if (n == 0) {
                return 0;
            }
            q += n;
        }
    }
    (void)second;
    *pos = q;
    return 1;
}

enum {
    DT_YMD = 0,
    DT_YEAR = 1,
    DT_ISO_PRESERVE = 2,
};

typedef struct {
    int y;
    int m;
    int d;
    size_t consumed;
    int kind;
} DateMatch;

static int parse_date_prefix(const char *s, size_t len, int64_t now_sec, DateMatch *out) {
    if (len == 0) {
        return 0;
    }
    size_t p = 0;
    int year4 = 0;
    if (parse_uint_range(s, len, &p, 4, 4, &year4) && p == 4 && p < len &&
        (s[p] == '-' || s[p] == '/' || s[p] == '.')) {
        char sep = s[p++];
        int mo = 0;
        int day = 0;
        if (parse_uint_range(s, len, &p, 1, 2, &mo) && p < len && s[p] == sep) {
            ++p;
            if (parse_uint_range(s, len, &p, 1, 2, &day) && valid_ymd(year4, mo, day)) {
                size_t consumed = p;
                int preserve = 0;
                if (sep == '-' && consumed < len && (s[consumed] == 'T' || s[consumed] == 't')) {
                    size_t q = consumed + 1;
                    if (parse_hms(s, len, &q)) {
                        parse_optional_tz(s, len, &q, 0);
                        consumed = q;
                        preserve = 1;
                    }
                }
                if (!preserve) {
                    size_t q = consumed;
                    if (try_space_time_suffix(s, len, &q)) {
                        consumed = q;
                        if (sep == '-') {
                            preserve = 1;
                        }
                    }
                }
                out->y = year4;
                out->m = mo;
                out->d = day;
                out->consumed = consumed;
                out->kind = preserve ? DT_ISO_PRESERVE : DT_YMD;
                return 1;
            }
        }
    }
    /* JP kanji date: YYYY年M月D日 */
    {
        size_t q = 0;
        int y = 0, mo = 0, d = 0;
        static const uint8_t U_NEN[] = {0xE5, 0xB9, 0xB4};
        static const uint8_t U_GATSU[] = {0xE6, 0x9C, 0x88};
        static const uint8_t U_NICHI[] = {0xE6, 0x97, 0xA5};
        if (parse_uint_range(s, len, &q, 4, 4, &y) &&
            match_utf8(s, len, q, U_NEN, sizeof(U_NEN)) != 0) {
            q += sizeof(U_NEN);
            if (parse_uint_range(s, len, &q, 1, 2, &mo) &&
                match_utf8(s, len, q, U_GATSU, sizeof(U_GATSU)) != 0) {
                q += sizeof(U_GATSU);
                if (parse_uint_range(s, len, &q, 1, 2, &d) &&
                    match_utf8(s, len, q, U_NICHI, sizeof(U_NICHI)) != 0) {
                    q += sizeof(U_NICHI);
                    if (valid_ymd(y, mo, d)) {
                        size_t consumed = q;
                        size_t t = consumed;
                        if (try_space_time_suffix(s, len, &t)) {
                            consumed = t;
                        } else if (try_jp_time_suffix(s, len, &t)) {
                            consumed = t;
                        }
                        out->y = y;
                        out->m = mo;
                        out->d = d;
                        out->consumed = consumed;
                        out->kind = DT_YMD;
                        return 1;
                    }
                }
            }
        }
    }
    {
        int y = 0, m = 0, d = 0;
        size_t consumed = 0;
        if (parse_relative_en(s, len, now_sec, &y, &m, &d, &consumed)) {
            out->y = y;
            out->m = m;
            out->d = d;
            out->consumed = consumed;
            out->kind = DT_YMD;
            return 1;
        }
        if (parse_relative_jp(s, len, now_sec, &y, &m, &d, &consumed)) {
            out->y = y;
            out->m = m;
            out->d = d;
            out->consumed = consumed;
            out->kind = DT_YMD;
            return 1;
        }
    }
    /* Month-first and weekday/day-first English names. */
    if (ascii_is_alpha((uint8_t)s[0])) {
        size_t p2 = 0;
        while (p2 < len && ascii_is_alpha((uint8_t)s[p2])) {
            ++p2;
        }
        size_t token_len = p2;
        if (weekday_is_valid(s, token_len)) {
            size_t q = p2;
            skip_ascii_ws(s, len, &q);
            if (q < len && s[q] == ',') {
                ++q;
            }
            skip_ascii_ws(s, len, &q);
            int day = 0;
            if (!parse_uint_range(s, len, &q, 1, 2, &day)) {
                return 0;
            }
            int had_space = q < len && ascii_is_ws((uint8_t)s[q]);
            skip_ascii_ws(s, len, &q);
            if (!had_space) {
                return 0;
            }
            size_t ms = q;
            while (q < len && ascii_is_alpha((uint8_t)s[q])) {
                ++q;
            }
            int mo = month_name_value(s + ms, q - ms);
            if (mo == 0) {
                return 0;
            }
            size_t before_ws = q;
            skip_ascii_ws(s, len, &q);
            if (q == before_ws) {
                return 0;
            }
            int y = 0;
            if (!parse_uint_range(s, len, &q, 4, 4, &y)) {
                return 0;
            }
            if (q < len && ascii_is_digit((uint8_t)s[q])) {
                return 0;
            }
            if (!valid_ymd(y, mo, day)) {
                return 0;
            }
            size_t consumed = q;
            size_t t = q;
            if (try_space_time_suffix(s, len, &t)) {
                consumed = t;
            }
            out->y = y;
            out->m = mo;
            out->d = day;
            out->consumed = consumed;
            out->kind = DT_YMD;
            return 1;
        }
        int mo = month_name_value(s, token_len);
        if (mo == 0) {
            return 0;
        }
        size_t q = p2;
        skip_ascii_ws(s, len, &q);
        int day = 0;
        if (!parse_uint_range(s, len, &q, 1, 2, &day)) {
            return 0;
        }
        if (q + 2 <= len) {
            char a = (char)ascii_lower_byte((uint8_t)s[q]);
            char b = (char)ascii_lower_byte((uint8_t)s[q + 1]);
            if ((a == 's' && b == 't') || (a == 'n' && b == 'd') || (a == 'r' && b == 'd') ||
                (a == 't' && b == 'h')) {
                q += 2;
            }
        }
        skip_ascii_ws(s, len, &q);
        if (q < len && s[q] == ',') {
            ++q;
            skip_ascii_ws(s, len, &q);
        }
        int y = 0;
        if (!parse_uint_range(s, len, &q, 4, 4, &y)) {
            return 0;
        }
        if (q < len && ascii_is_digit((uint8_t)s[q])) {
            return 0;
        }
        if (!valid_ymd(y, mo, day)) {
            return 0;
        }
        size_t consumed = q;
        size_t t = q;
        if (try_space_time_suffix(s, len, &t)) {
            consumed = t;
        }
        out->y = y;
        out->m = mo;
        out->d = day;
        out->consumed = consumed;
        out->kind = DT_YMD;
        return 1;
    }
    if (ascii_is_digit((uint8_t)s[0])) {
        size_t q = 0;
        int day = 0;
        if (parse_uint_range(s, len, &q, 1, 2, &day)) {
            size_t before_ws = q;
            skip_ascii_ws(s, len, &q);
            if (q > before_ws) {
                size_t ms = q;
                while (q < len && ascii_is_alpha((uint8_t)s[q])) {
                    ++q;
                }
                int mo = month_name_value(s + ms, q - ms);
                if (mo != 0) {
                    size_t before2 = q;
                    skip_ascii_ws(s, len, &q);
                    if (q > before2) {
                        int y = 0;
                        if (parse_uint_range(s, len, &q, 4, 4, &y)) {
                            if (!(q < len && ascii_is_digit((uint8_t)s[q])) &&
                                valid_ymd(y, mo, day)) {
                                size_t consumed = q;
                                size_t t = q;
                                if (try_space_time_suffix(s, len, &t)) {
                                    consumed = t;
                                }
                                out->y = y;
                                out->m = mo;
                                out->d = day;
                                out->consumed = consumed;
                                out->kind = DT_YMD;
                                return 1;
                            }
                        }
                    }
                }
            }
        }
    }
    if (len == 4) {
        int y = 0;
        size_t q = 0;
        if (parse_uint_range(s, len, &q, 4, 4, &y) && q == 4 && y >= 1970 && y <= 2100) {
            out->y = y;
            out->m = 1;
            out->d = 1;
            out->consumed = 4;
            out->kind = DT_YEAR;
            return 1;
        }
    }
    return 0;
}

int rxng_date_normalize(const char *raw, size_t len, int64_t now_sec,
                        char out_iso[32], size_t *out_iso_len) {
    if (!raw || !out_iso || !out_iso_len) {
        return 0;
    }
    *out_iso_len = 0;
    size_t s = 0;
    size_t e = 0;
    if (!copy_trim(raw, len, &s, &e)) {
        return 0;
    }
    const char *str = raw + s;
    size_t n = e - s;
    DateMatch match;
    if (!parse_date_prefix(str, n, now_sec, &match)) {
        return 0;
    }
    if (match.kind == DT_YEAR) {
        if (match.consumed != n) {
            return 0;
        }
        out_iso[0] = str[0];
        out_iso[1] = str[1];
        out_iso[2] = str[2];
        out_iso[3] = str[3];
        out_iso[4] = '\0';
        *out_iso_len = 4;
        return 1;
    }
    if (match.consumed != n) {
        return 0;
    }
    if (match.kind == DT_ISO_PRESERVE && n <= 31) {
        memcpy(out_iso, str, n);
        out_iso[n] = '\0';
        *out_iso_len = n;
        return 1;
    }
    if (!valid_ymd(match.y, match.m, match.d)) {
        return 0;
    }
    format_ymd(out_iso, out_iso_len, match.y, match.m, match.d);
    return 1;
}

int rxng_date_take_leading(const char *snippet, size_t len, int64_t now_sec,
                           char out_iso[16], size_t *out_rest_offset) {
    if (!snippet || !out_iso || !out_rest_offset) {
        return 0;
    }
    *out_rest_offset = 0;
    size_t start = 0;
    while (start < len && ascii_is_ws((uint8_t)snippet[start])) {
        ++start;
    }
    if (start >= len) {
        return 0;
    }
    DateMatch match;
    if (!parse_date_prefix(snippet + start, len - start, now_sec, &match)) {
        return 0;
    }
    if (match.kind == DT_YEAR) {
        return 0;
    }
    size_t pos = start + match.consumed;
    size_t sep_pos = pos;
    skip_ascii_ws(snippet, len, &sep_pos);
    size_t sep_len = 0;
    if (sep_pos < len) {
        if (snippet[sep_pos] == '-' || snippet[sep_pos] == '|') {
            sep_len = 1;
        } else if (sep_pos + 2 < len && snippet[sep_pos] == '.' && snippet[sep_pos + 1] == '.' &&
                   snippet[sep_pos + 2] == '.') {
            sep_len = 3;
        } else if (sep_pos + 2 < len && (uint8_t)snippet[sep_pos] == 0xE2 &&
                   (uint8_t)snippet[sep_pos + 1] == 0x80 &&
                   ((uint8_t)snippet[sep_pos + 2] == 0x94 ||
                    (uint8_t)snippet[sep_pos + 2] == 0x93 ||
                    (uint8_t)snippet[sep_pos + 2] == 0xA6)) {
            sep_len = 3;
        } else if (sep_pos + 1 < len && (uint8_t)snippet[sep_pos] == 0xC2 &&
                   (uint8_t)snippet[sep_pos + 1] == 0xB7) {
            sep_len = 2;
        }
    }
    if (sep_len == 0) {
        return 0;
    }
    size_t rest = sep_pos + sep_len;
    skip_ascii_ws(snippet, len, &rest);
    if (!valid_ymd(match.y, match.m, match.d)) {
        return 0;
    }
    size_t iso_len = 0;
    format_ymd(out_iso, &iso_len, match.y, match.m, match.d);
    *out_rest_offset = rest;
    return 1;
}

int rxng_date_from_url(const char *url, size_t len, char out_iso[16]) {
    if (!url || !out_iso || len == 0) {
        return 0;
    }
    size_t s = 0;
    size_t e = 0;
    if (!copy_trim(url, len, &s, &e)) {
        return 0;
    }
    const char *u = url + s;
    size_t n = e - s;
    size_t path_start = 0;
    size_t path_end = n;
    size_t auth_start = 0;
    size_t auth_end = 0;
    int have_auth = 0;
    for (size_t i = 0; i + 2 < n; ++i) {
        if (u[i] == ':' && u[i + 1] == '/' && u[i + 2] == '/') {
            auth_start = i + 3;
            auth_end = auth_start;
            while (auth_end < n && u[auth_end] != '/' && u[auth_end] != '?' &&
                   u[auth_end] != '#') {
                ++auth_end;
            }
            have_auth = 1;
            path_start = auth_end;
            break;
        }
    }
    if (have_auth) {
        while (path_start < n && u[path_start] != '/') {
            ++path_start;
        }
        if (path_start >= n) {
            return 0;
        }
        path_end = path_start;
        while (path_end < n && u[path_end] != '?' && u[path_end] != '#') {
            ++path_end;
        }
        size_t colon = auth_end;
        for (size_t i = auth_start; i < auth_end; ++i) {
            if (u[i] == ':') {
                colon = i;
                break;
            }
        }
        size_t host_len = colon - auth_start;
        const char *host = u + auth_start;
        int arxiv_host = ci_span_equals(host, host_len, "arxiv.org") ||
                         ci_span_equals(host, host_len, "www.arxiv.org") ||
                         ci_span_equals(host, host_len, "export.arxiv.org");
        if (arxiv_host) {
            const char *path = u + path_start;
            size_t p_len = path_end - path_start;
            size_t prefix = 0;
            if (ci_span_prefix(path, p_len, "/abs/")) {
                prefix = 5;
            } else if (ci_span_prefix(path, p_len, "/pdf/")) {
                prefix = 5;
            } else if (ci_span_prefix(path, p_len, "/html/")) {
                prefix = 6;
            }
            if (prefix > 0) {
                size_t id = path_start + prefix;
                if (id + 6 <= path_end && ascii_is_digit((uint8_t)u[id]) &&
                    ascii_is_digit((uint8_t)u[id + 1]) && ascii_is_digit((uint8_t)u[id + 2]) &&
                    ascii_is_digit((uint8_t)u[id + 3]) && u[id + 4] == '.') {
                    int month = (u[id + 2] - '0') * 10 + (u[id + 3] - '0');
                    size_t digits = 0;
                    for (size_t k = id + 5; k < path_end && ascii_is_digit((uint8_t)u[k]); ++k) {
                        ++digits;
                    }
                    if (month >= 1 && month <= 12 && digits >= 4) {
                        out_iso[0] = '2';
                        out_iso[1] = '0';
                        out_iso[2] = u[id];
                        out_iso[3] = u[id + 1];
                        out_iso[4] = '-';
                        out_iso[5] = u[id + 2];
                        out_iso[6] = u[id + 3];
                        out_iso[7] = '\0';
                        return 1;
                    }
                }
            }
        }
    } else {
        path_start = 0;
        path_end = n;
        while (path_end > path_start && (u[path_end - 1] == '?' || u[path_end - 1] == '#')) {
            --path_end;
        }
    }
    for (size_t i = path_start; i < path_end; ++i) {
        if (u[i] != '/') {
            continue;
        }
        size_t p = i + 1;
        if (p + 4 > path_end || !ascii_is_digit((uint8_t)u[p]) ||
            !ascii_is_digit((uint8_t)u[p + 1]) || !ascii_is_digit((uint8_t)u[p + 2]) ||
            !ascii_is_digit((uint8_t)u[p + 3])) {
            continue;
        }
        int y = (u[p] - '0') * 1000 + (u[p + 1] - '0') * 100 + (u[p + 2] - '0') * 10 +
                (u[p + 3] - '0');
        p += 4;
        if (p >= path_end || (u[p] != '/' && u[p] != '-')) {
            continue;
        }
        char sep = u[p++];
        int mo = 0;
        int d = 0;
        size_t save = p;
        if (!parse_uint_range(u, path_end, &p, 1, 2, &mo) || p >= path_end || u[p] != sep) {
            p = save;
            continue;
        }
        ++p;
        if (!parse_uint_range(u, path_end, &p, 1, 2, &d)) {
            p = save;
            continue;
        }
        if (p < path_end && u[p] != '/' && u[p] != '-' && u[p] != '_' && u[p] != '.') {
            p = save;
            continue;
        }
        if (y < 1995 || y > 2030 || mo < 1 || mo > 12 || d < 1 || d > 31) {
            p = save;
            continue;
        }
        out_iso[0] = (char)('0' + (y / 1000) % 10);
        out_iso[1] = (char)('0' + (y / 100) % 10);
        out_iso[2] = (char)('0' + (y / 10) % 10);
        out_iso[3] = (char)('0' + y % 10);
        out_iso[4] = '-';
        out_iso[5] = (char)('0' + (mo / 10) % 10);
        out_iso[6] = (char)('0' + mo % 10);
        out_iso[7] = '-';
        out_iso[8] = (char)('0' + (d / 10) % 10);
        out_iso[9] = (char)('0' + d % 10);
        out_iso[10] = '\0';
        return 1;
    }
    return 0;
}
