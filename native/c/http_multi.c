#define _POSIX_C_SOURCE 200809L

#include "http_multi.h"
#include "rxng_native.h"

#include <arpa/inet.h>
#if !defined(RXNG_FORCE_CURL_ABI_FALLBACK) && defined(__has_include)
#if __has_include(<curl/curl.h>)
#define RXNG_SYSTEM_CURL
#endif
#endif
#ifdef RXNG_SYSTEM_CURL
#define CURL_DISABLE_TYPECHECK
#include <curl/curl.h>
#else
#include "curl_abi_fallback.h"
#endif
#include <dlfcn.h>
#include <limits.h>
#include <netdb.h>
#include <pthread.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <strings.h>
#include <sys/socket.h>
#include <time.h>

/* curl.h declares the *_STR protocol options and CURLUE_NO_ZONEID as enum
 * constants, which #ifdef cannot see; alias them when the header has them. */
#if (!defined(RXNG_SYSTEM_CURL) || LIBCURL_VERSION_NUM >= 0x075500) && !defined(CURLOPT_PROTOCOLS_STR)
#define CURLOPT_PROTOCOLS_STR CURLOPT_PROTOCOLS_STR
#define CURLOPT_REDIR_PROTOCOLS_STR CURLOPT_REDIR_PROTOCOLS_STR
#endif
#if (!defined(RXNG_SYSTEM_CURL) || LIBCURL_VERSION_NUM >= 0x076500) && !defined(CURLUE_NO_ZONEID)
#define CURLUE_NO_ZONEID CURLUE_NO_ZONEID
#endif

enum {
    MAX_IDLE_HANDLES = 64,
    DEFAULT_IDLE_HANDLES = 24,
    DEFAULT_BODY_LIMIT = 2 * 1024 * 1024,
    INITIAL_BODY_CAPACITY = 32 * 1024,
    BODY_SLAB_CAPACITY = 4,
    BODY_SLAB_MAX_CAP = 64 * 1024,
    MAX_SET_COOKIE_BYTES = 64 * 1024,
    MAX_REDIRECTS = 5,
    MAX_POLL_MS = 50,
    /* Fixed cap so a newer dlopen'd runtime libcurl cannot index past the
     * share lock array. */
    MAX_SHARE_LOCKS = CURL_LOCK_DATA_LAST > 32 ? CURL_LOCK_DATA_LAST : 32,
};

struct rxng_http_pool {
    pthread_mutex_t idle_lock;
    pthread_mutex_t multi_lock;
    pthread_mutex_t slab_lock;
    pthread_mutex_t share_locks[MAX_SHARE_LOCKS];
    CURL *idle[MAX_IDLE_HANDLES];
    size_t idle_count;
    size_t idle_limit;
    uint8_t *slab_bufs[BODY_SLAB_CAPACITY];
    size_t slab_caps[BODY_SLAB_CAPACITY];
    size_t slab_count;
    CURLSH *share;
    CURLM *multi;
};

typedef struct {
    const char *user_agent;
    const char *accept;
    const char *tls13_ciphers;
    const char *tls12_ciphers;
} identity_profile_t;

#define TLS_AES128 "TLS_AES_128_GCM_SHA256"
#define TLS_AES256 ":TLS_AES_256_GCM_SHA384"
#define TLS_CHACHA ":TLS_CHACHA20_POLY1305_SHA256"
#define ECDHE_AES128 "ECDHE-ECDSA-AES128-GCM-SHA256:ECDHE-RSA-AES128-GCM-SHA256"
#define ECDHE_AES256 ":ECDHE-ECDSA-AES256-GCM-SHA384:ECDHE-RSA-AES256-GCM-SHA384"
#define ECDHE_CHACHA ":ECDHE-ECDSA-CHACHA20-POLY1305:ECDHE-RSA-CHACHA20-POLY1305"

static const identity_profile_t profiles[] = {
    [RXNG_ID_API] = {
        "rustxng/1.6 (+https://github.com/RustXNG/RustXNG)",
        "Accept: application/json, application/xml, text/xml, */*;q=0.8",
        NULL, NULL,
    },
    [RXNG_ID_CHROME] = {
        "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 "
        "(KHTML, like Gecko) Chrome/144.0.0.0 Safari/537.36",
        "Accept: text/html,application/xhtml+xml,application/xml;q=0.9,"
        "image/avif,image/webp,image/apng,*/*;q=0.8,"
        "application/signed-exchange;v=b3;q=0.7",
        TLS_AES128 TLS_AES256 TLS_CHACHA, ECDHE_AES128 ECDHE_AES256 ECDHE_CHACHA,
    },
    [RXNG_ID_FIREFOX] = {
        "Mozilla/5.0 (X11; Linux x86_64; rv:146.0) Gecko/20100101 Firefox/146.0",
        "Accept: text/html,application/xhtml+xml,application/xml;q=0.9,"
        "image/avif,image/webp,image/png,image/svg+xml,*/*;q=0.8",
        TLS_AES128 TLS_CHACHA TLS_AES256, ECDHE_AES128 ECDHE_CHACHA ECDHE_AES256,
    },
    [RXNG_ID_SAFARI] = {
        "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 "
        "(KHTML, like Gecko) Version/26.0 Safari/605.1.15",
        "Accept: text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
        TLS_AES128 TLS_AES256 TLS_CHACHA,
        "ECDHE-ECDSA-AES256-GCM-SHA384:ECDHE-ECDSA-AES128-GCM-SHA256:"
        "ECDHE-RSA-AES256-GCM-SHA384:ECDHE-RSA-AES128-GCM-SHA256" ECDHE_CHACHA,
    },
};

typedef enum { METHOD_GET, METHOD_POST, METHOD_HEAD } request_method_t;

typedef struct {
    const rxng_http_req_t *req;
    rxng_http_resp_t *resp;
    CURL *easy;
    CURLU *url;
    struct curl_slist *headers;
    struct curl_slist *connect_to;
    uint8_t *body;
    size_t body_len;
    size_t body_cap;
    size_t body_limit;
    size_t cookie_len;
    size_t cookie_cap;
    unsigned redirects;
    request_method_t method;
    bool forward_headers;
    bool receiving_headers;
    bool too_large;
    bool cookies_too_large;
    bool denied_address;
    bool tried_public_address;
    bool resolving_proxy_origin;
    bool attached;
    bool finished;
    char proxy_origin[INET6_ADDRSTRLEN + 16];
    char curl_error[CURL_ERROR_SIZE];
} transfer_t;

typedef struct {
    uint64_t start;
    uint64_t deadline;
    bool early_stop;
} batch_clock_t;

struct curl_api {
    CURLcode (*curl_global_init)(long flags);
    CURLSH *(*curl_share_init)(void);
    CURLM *(*curl_multi_init)(void);
    CURLMcode (*curl_multi_setopt)(CURLM *multi, CURLMoption option, ...);
    CURLMcode (*curl_multi_add_handle)(CURLM *multi, CURL *easy);
    CURLMcode (*curl_multi_remove_handle)(CURLM *multi, CURL *easy);
    CURLMcode (*curl_multi_perform)(CURLM *multi, int *running_handles);
    CURLMsg *(*curl_multi_info_read)(CURLM *multi, int *msgs_in_queue);
    CURLMcode (*curl_multi_poll)(CURLM *multi, struct curl_waitfd *extra_fds,
                                 unsigned int extra_nfds, int timeout_ms, int *numfds);
    CURLMcode (*curl_multi_cleanup)(CURLM *multi);
    const char *(*curl_multi_strerror)(CURLMcode code);
    CURL *(*curl_easy_init)(void);
    void (*curl_easy_cleanup)(CURL *easy);
    void (*curl_easy_reset)(CURL *easy);
    CURLcode (*curl_easy_setopt)(CURL *easy, CURLoption option, ...);
    CURLcode (*curl_easy_getinfo)(CURL *easy, CURLINFO info, ...);
    const char *(*curl_easy_strerror)(CURLcode code);
    CURLSHcode (*curl_share_setopt)(CURLSH *share, CURLSHoption option, ...);
    CURLSHcode (*curl_share_cleanup)(CURLSH *share);
    CURLU *(*curl_url)(void);
    CURLU *(*curl_url_dup)(CURLU *in);
    CURLUcode (*curl_url_set)(CURLU *handle, CURLUPart what, const char *part,
                              unsigned int flags);
    CURLUcode (*curl_url_get)(CURLU *handle, CURLUPart what, char **part,
                              unsigned int flags);
    void (*curl_url_cleanup)(CURLU *handle);
    void (*curl_free)(void *ptr);
    struct curl_slist *(*curl_slist_append)(struct curl_slist *list, const char *data);
    void (*curl_slist_free_all)(struct curl_slist *list);
};

static struct curl_api curl_api;
static void *curl_lib;
static bool curl_loaded;
static pthread_once_t curl_once = PTHREAD_ONCE_INIT;
static CURLcode curl_init_result;

static void ensure_curl_loaded(void)
{
#ifdef __APPLE__
    curl_lib = dlopen("libcurl.4.dylib", RTLD_LAZY);
    if (!curl_lib)
        curl_lib = dlopen("libcurl.dylib", RTLD_LAZY);
#else
    curl_lib = dlopen("libcurl.so.4", RTLD_LAZY);
    if (!curl_lib)
        curl_lib = dlopen("libcurl.so", RTLD_LAZY);
#endif
    if (!curl_lib)
        return;
#define LOAD_CURL_SYM(name) do { \
    void *sym_ = dlsym(curl_lib, #name); \
    if (!sym_) \
        goto fail; \
    memcpy(&curl_api.name, &sym_, sizeof(sym_)); \
} while (0)
    LOAD_CURL_SYM(curl_global_init);
    LOAD_CURL_SYM(curl_share_init);
    LOAD_CURL_SYM(curl_multi_init);
    LOAD_CURL_SYM(curl_multi_setopt);
    LOAD_CURL_SYM(curl_multi_add_handle);
    LOAD_CURL_SYM(curl_multi_remove_handle);
    LOAD_CURL_SYM(curl_multi_perform);
    LOAD_CURL_SYM(curl_multi_info_read);
    LOAD_CURL_SYM(curl_multi_poll);
    LOAD_CURL_SYM(curl_multi_cleanup);
    LOAD_CURL_SYM(curl_multi_strerror);
    LOAD_CURL_SYM(curl_easy_init);
    LOAD_CURL_SYM(curl_easy_cleanup);
    LOAD_CURL_SYM(curl_easy_reset);
    LOAD_CURL_SYM(curl_easy_setopt);
    LOAD_CURL_SYM(curl_easy_getinfo);
    LOAD_CURL_SYM(curl_easy_strerror);
    LOAD_CURL_SYM(curl_share_setopt);
    LOAD_CURL_SYM(curl_share_cleanup);
    LOAD_CURL_SYM(curl_url);
    LOAD_CURL_SYM(curl_url_dup);
    LOAD_CURL_SYM(curl_url_set);
    LOAD_CURL_SYM(curl_url_get);
    LOAD_CURL_SYM(curl_url_cleanup);
    LOAD_CURL_SYM(curl_free);
    LOAD_CURL_SYM(curl_slist_append);
    LOAD_CURL_SYM(curl_slist_free_all);
#undef LOAD_CURL_SYM
    curl_init_result = curl_api.curl_global_init(CURL_GLOBAL_DEFAULT);
    if (curl_init_result != CURLE_OK)
        goto fail;
    curl_loaded = true;
    return;

fail:
    dlclose(curl_lib);
    curl_lib = NULL;
}

static void lock_share(CURL *easy, curl_lock_data data, curl_lock_access access, void *ctx)
{
    (void)easy;
    (void)access;
    rxng_http_pool_t *pool = ctx;
    /* Unknown lock data from a newer runtime must never index past the array. */
    if ((unsigned)data < MAX_SHARE_LOCKS)
        pthread_mutex_lock(&pool->share_locks[data]);
}

static void unlock_share(CURL *easy, curl_lock_data data, void *ctx)
{
    (void)easy;
    rxng_http_pool_t *pool = ctx;
    if ((unsigned)data < MAX_SHARE_LOCKS)
        pthread_mutex_unlock(&pool->share_locks[data]);
}

static bool configure_multi(CURLM *multi)
{
    return curl_api.curl_multi_setopt(multi, CURLMOPT_PIPELINING,
                                      (long)CURLPIPE_MULTIPLEX) == CURLM_OK &&
           curl_api.curl_multi_setopt(multi, CURLMOPT_MAX_HOST_CONNECTIONS, 6L) == CURLM_OK &&
           curl_api.curl_multi_setopt(multi, CURLMOPT_MAX_TOTAL_CONNECTIONS, 32L) == CURLM_OK;
}

static uint8_t *slab_take(rxng_http_pool_t *pool, size_t *capacity)
{
    pthread_mutex_lock(&pool->slab_lock);
    uint8_t *buffer = NULL;
    if (pool->slab_count) {
        --pool->slab_count;
        buffer = pool->slab_bufs[pool->slab_count];
        *capacity = pool->slab_caps[pool->slab_count];
        pool->slab_bufs[pool->slab_count] = NULL;
        pool->slab_caps[pool->slab_count] = 0;
    }
    pthread_mutex_unlock(&pool->slab_lock);
    return buffer;
}

static void slab_return(rxng_http_pool_t *pool, uint8_t *buffer, size_t capacity)
{
    if (!buffer)
        return;
    if (capacity > BODY_SLAB_MAX_CAP) {
        free(buffer);
        return;
    }
    bool kept = false;
    pthread_mutex_lock(&pool->slab_lock);
    if (pool->slab_count < BODY_SLAB_CAPACITY) {
        pool->slab_bufs[pool->slab_count] = buffer;
        pool->slab_caps[pool->slab_count] = capacity;
        ++pool->slab_count;
        kept = true;
    }
    pthread_mutex_unlock(&pool->slab_lock);
    if (!kept)
        free(buffer);
}

rxng_http_pool_t *rxng_http_pool_new(uint32_t max_idle_handles)
{
    if (pthread_once(&curl_once, ensure_curl_loaded) != 0 || !curl_loaded ||
        curl_init_result != CURLE_OK)
        return NULL;

    rxng_http_pool_t *pool = calloc(1, sizeof(*pool));
    if (!pool)
        return NULL;
    size_t limit = max_idle_handles ? max_idle_handles : DEFAULT_IDLE_HANDLES;
    pool->idle_limit = limit < 4 ? 4 : limit > MAX_IDLE_HANDLES ? MAX_IDLE_HANDLES : limit;

    size_t locks = 0;
    if (pthread_mutex_init(&pool->idle_lock, NULL) != 0)
        goto fail_pool;
    if (pthread_mutex_init(&pool->multi_lock, NULL) != 0)
        goto fail_idle;
    if (pthread_mutex_init(&pool->slab_lock, NULL) != 0)
        goto fail_multi;
    for (; locks < MAX_SHARE_LOCKS; ++locks) {
        if (pthread_mutex_init(&pool->share_locks[locks], NULL) != 0)
            goto fail_share;
    }
    pool->share = curl_api.curl_share_init();
    pool->multi = curl_api.curl_multi_init();
    if (!pool->share || !pool->multi || !configure_multi(pool->multi) ||
        curl_api.curl_share_setopt(pool->share, CURLSHOPT_USERDATA, pool) != CURLSHE_OK ||
        curl_api.curl_share_setopt(pool->share, CURLSHOPT_LOCKFUNC, lock_share) != CURLSHE_OK ||
        curl_api.curl_share_setopt(pool->share, CURLSHOPT_UNLOCKFUNC, unlock_share) != CURLSHE_OK ||
        curl_api.curl_share_setopt(pool->share, CURLSHOPT_SHARE, CURL_LOCK_DATA_DNS) != CURLSHE_OK ||
        curl_api.curl_share_setopt(pool->share, CURLSHOPT_SHARE, CURL_LOCK_DATA_SSL_SESSION) != CURLSHE_OK ||
        curl_api.curl_share_setopt(pool->share, CURLSHOPT_SHARE, CURL_LOCK_DATA_CONNECT) != CURLSHE_OK)
        goto fail_share;
    return pool;

fail_share:
    if (pool->multi)
        curl_api.curl_multi_cleanup(pool->multi);
    if (pool->share)
        curl_api.curl_share_cleanup(pool->share);
    while (locks)
        pthread_mutex_destroy(&pool->share_locks[--locks]);
    pthread_mutex_destroy(&pool->slab_lock);
fail_multi:
    pthread_mutex_destroy(&pool->multi_lock);
fail_idle:
    pthread_mutex_destroy(&pool->idle_lock);
fail_pool:
    free(pool);
    return NULL;
}

void rxng_http_pool_free(rxng_http_pool_t *pool)
{
    if (!pool)
        return;
    for (size_t i = 0; i < pool->idle_count; ++i)
        curl_api.curl_easy_cleanup(pool->idle[i]);
    if (pool->multi)
        curl_api.curl_multi_cleanup(pool->multi);
    if (pool->share)
        curl_api.curl_share_cleanup(pool->share);
    for (size_t i = 0; i < pool->slab_count; ++i)
        free(pool->slab_bufs[i]);
    for (size_t i = 0; i < MAX_SHARE_LOCKS; ++i)
        pthread_mutex_destroy(&pool->share_locks[i]);
    pthread_mutex_destroy(&pool->slab_lock);
    pthread_mutex_destroy(&pool->multi_lock);
    pthread_mutex_destroy(&pool->idle_lock);
    free(pool);
}

static CURL *take_easy(rxng_http_pool_t *pool)
{
    pthread_mutex_lock(&pool->idle_lock);
    CURL *easy = pool->idle_count ? pool->idle[--pool->idle_count] : NULL;
    pthread_mutex_unlock(&pool->idle_lock);
    return easy ? easy : curl_api.curl_easy_init();
}

static void release_easy(rxng_http_pool_t *pool, CURL *easy, bool reusable)
{
    if (reusable && curl_api.curl_easy_setopt(easy, CURLOPT_SHARE, NULL) == CURLE_OK) {
        curl_api.curl_easy_reset(easy);
        pthread_mutex_lock(&pool->idle_lock);
        if (pool->idle_count < pool->idle_limit) {
            pool->idle[pool->idle_count++] = easy;
            easy = NULL;
        }
        pthread_mutex_unlock(&pool->idle_lock);
    }
    if (easy)
        curl_api.curl_easy_cleanup(easy);
}

static uint64_t monotonic_ms(void)
{
    struct timespec now;
    clock_gettime(CLOCK_MONOTONIC, &now);
    return (uint64_t)now.tv_sec * 1000 + (uint64_t)now.tv_nsec / 1000000;
}

static void zero_free(char *data, size_t len)
{
    if (data) {
        volatile unsigned char *bytes = (volatile unsigned char *)data;
        while (len)
            bytes[--len] = 0;
        free(data);
    }
}

void rxng_http_resp_free(rxng_http_resp_t *resp)
{
    if (!resp)
        return;
    free(resp->body);
    free(resp->effective_url);
    free(resp->location);
    if (resp->set_cookies)
        zero_free(resp->set_cookies, strlen(resp->set_cookies));
    free(resp->error_detail);
    memset(resp, 0, sizeof(*resp));
}

static bool public_ipv4(const unsigned char *ip)
{
    unsigned a = ip[0], b = ip[1], c = ip[2];
    return !(a == 0 || a == 10 || a == 127 || a >= 224 ||
             (a == 100 && b >= 64 && b < 128) ||
             (a == 169 && b == 254) ||
             (a == 172 && b >= 16 && b < 32) ||
             (a == 192 && (b == 168 || (b == 0 && (c == 0 || c == 2)) ||
                           (b == 88 && c == 99))) ||
             (a == 198 && (b == 18 || b == 19 || (b == 51 && c == 100))) ||
             (a == 203 && b == 0 && c == 113));
}

static bool public_ipv6(const struct in6_addr *address)
{
    static const unsigned char nat64_prefix[] = {0, 0x64, 0xff, 0x9b, 0, 0, 0, 0, 0, 0, 0, 0};
    const unsigned char *ip = address->s6_addr;
    if (IN6_IS_ADDR_V4MAPPED(address) || memcmp(ip, nat64_prefix, sizeof(nat64_prefix)) == 0)
        return public_ipv4(ip + 12);
    if (ip[0] == 0x20 && ip[1] == 0x02)
        return public_ipv4(ip + 2);
    return (ip[0] & 0xe0) == 0x20 &&
           !(ip[0] == 0x20 && ip[1] == 1 && (ip[2] < 2 || (ip[2] == 0x0d && ip[3] == 0xb8))) &&
           !(ip[0] == 0x3f && ip[1] == 0xff);
}

static bool public_address(const struct sockaddr *address, size_t len)
{
    if (address->sa_family == AF_INET && len >= sizeof(struct sockaddr_in)) {
        struct sockaddr_in ip;
        memcpy(&ip, address, sizeof(ip));
        return public_ipv4((const unsigned char *)&ip.sin_addr);
    }
    if (address->sa_family == AF_INET6 && len >= sizeof(struct sockaddr_in6)) {
        struct sockaddr_in6 ip;
        memcpy(&ip, address, sizeof(ip));
        return ip.sin6_scope_id == 0 && public_ipv6(&ip.sin6_addr);
    }
    return false;
}

static curl_socket_t open_socket(void *ctx, curlsocktype purpose, struct curl_sockaddr *address)
{
    transfer_t *transfer = ctx;
    if (purpose != CURLSOCKTYPE_IPCXN || !public_address(&address->addr, address->addrlen)) {
        transfer->denied_address = true;
        return CURL_SOCKET_BAD;
    }
    transfer->tried_public_address = true;
    if (transfer->resolving_proxy_origin) {
        char ip[INET6_ADDRSTRLEN];
        char port[6];
        if (!transfer->proxy_origin[0] &&
            getnameinfo(&address->addr, address->addrlen, ip, sizeof(ip), port, sizeof(port),
                        NI_NUMERICHOST | NI_NUMERICSERV) == 0) {
            const char *format = address->family == AF_INET6 ? "::[%s]:%s" : "::%s:%s";
            snprintf(transfer->proxy_origin, sizeof(transfer->proxy_origin), format, ip, port);
        }
        // Resolve on the multi loop without opening a direct connection.
        return CURL_SOCKET_BAD;
    }
    return socket(address->family, address->socktype, address->protocol);
}

static bool safe_url_string(const char *url)
{
    return url && rxng_is_safe_url(url, strlen(url));
}

static bool safe_parsed_url(CURLU *url)
{
    char *canonical = NULL;
    char *scheme = NULL;
    char *host = NULL;
    bool safe = curl_api.curl_url_get(url, CURLUPART_URL, &canonical, 0) == CURLUE_OK &&
                safe_url_string(canonical) &&
                curl_api.curl_url_get(url, CURLUPART_SCHEME, &scheme, 0) == CURLUE_OK &&
                (strcmp(scheme, "http") == 0 || strcmp(scheme, "https") == 0) &&
                curl_api.curl_url_get(url, CURLUPART_HOST, &host, 0) == CURLUE_OK;
    if (safe) {
        struct in_addr ipv4;
        struct in6_addr ipv6;
        size_t len = strlen(host);
        if (inet_pton(AF_INET, host, &ipv4) == 1) {
            safe = public_ipv4((const unsigned char *)&ipv4);
        } else if (len > 1 && host[0] == '[' && host[len - 1] == ']') {
            host[len - 1] = '\0';
            char *zone = NULL;
#ifdef CURLUE_NO_ZONEID
            safe = inet_pton(AF_INET6, host + 1, &ipv6) == 1 && public_ipv6(&ipv6) &&
                   curl_api.curl_url_get(url, CURLUPART_ZONEID, &zone, 0) == CURLUE_NO_ZONEID;
#else
            safe = inet_pton(AF_INET6, host + 1, &ipv6) == 1 && public_ipv6(&ipv6);
#endif
            curl_api.curl_free(zone);
        }
    }
    curl_api.curl_free(host);
    curl_api.curl_free(scheme);
    curl_api.curl_free(canonical);
    return safe;
}

static bool url_parts_match(CURLU *a, CURLU *b, CURLUPart part, unsigned flags)
{
    char *first = NULL;
    char *second = NULL;
    bool match = curl_api.curl_url_get(a, part, &first, flags) == CURLUE_OK &&
                 curl_api.curl_url_get(b, part, &second, flags) == CURLUE_OK &&
                 strcasecmp(first, second) == 0;
    curl_api.curl_free(first);
    curl_api.curl_free(second);
    return match;
}

static bool same_origin(CURLU *a, CURLU *b)
{
    return url_parts_match(a, b, CURLUPART_HOST, 0) &&
           url_parts_match(a, b, CURLUPART_SCHEME, 0) &&
           url_parts_match(a, b, CURLUPART_PORT, CURLU_DEFAULT_PORT);
}

static bool append_header(struct curl_slist **headers, const char *line)
{
    struct curl_slist *next = curl_api.curl_slist_append(*headers, line);
    if (!next)
        return false;
    *headers = next;
    return true;
}

static bool valid_header_value(const char *value, size_t len)
{
    for (size_t i = 0; i < len; ++i) {
        unsigned char byte = (unsigned char)value[i];
        if ((byte < ' ' && byte != '\t') || byte == 127)
            return false;
    }
    return true;
}

static bool valid_optional_header(const char *value)
{
    return !value || valid_header_value(value, strlen(value));
}

/* Proxy URLs must be http(s) with a non-empty host and no control characters. */
static bool valid_proxy_url(const char *proxy)
{
    size_t len = strlen(proxy);
    for (size_t i = 0; i < len; ++i) {
        unsigned char byte = (unsigned char)proxy[i];
        if (byte <= 0x20 || byte == 0x7F)
            return false;
    }
    bool https = len >= 8 && strncasecmp(proxy, "https://", 8) == 0;
    bool http = len >= 7 && strncasecmp(proxy, "http://", 7) == 0;
    if (!http && !https)
        return false;
    size_t host = https ? 8 : 7;
    size_t end = host;
    while (end < len && proxy[end] != '/' && proxy[end] != ':' &&
           proxy[end] != '?' && proxy[end] != '#')
        ++end;
    return end > host;
}

static CURLcode extra_headers(struct curl_slist **headers, const char *line)
{
    while (line && *line) {
        const char *newline = strchr(line, '\n');
        size_t len = newline ? (size_t)(newline - line) : strlen(line);
        if (len > 0 && line[len - 1] == '\r')
            --len;
        if (len) {
            const char *colon = memchr(line, ':', len);
            size_t name_len = colon ? (size_t)(colon - line) : 0;
            if (!name_len || strspn(line, "ABCDEFGHIJKLMNOPQRSTUVWXYZ"
                                     "abcdefghijklmnopqrstuvwxyz0123456789!#$%&'*+-.^_`|~") != name_len ||
                !valid_header_value(line, len))
                return CURLE_BAD_FUNCTION_ARGUMENT;
            char *header = strndup(line, len);
            bool appended = header && append_header(headers, header);
            free(header);
            if (!appended)
                return CURLE_OUT_OF_MEMORY;
        }
        line = newline ? newline + 1 : NULL;
    }
    return CURLE_OK;
}

static CURLcode make_headers(transfer_t *transfer, const identity_profile_t *profile)
{
    const rxng_http_req_t *req = transfer->req;
    struct curl_slist **headers = &transfer->headers;
    if (!append_header(headers, profile->accept))
        return CURLE_OUT_OF_MEMORY;

    if (req->identity != RXNG_ID_API) {
        const char *site = "Sec-Fetch-Site: none";
        if (req->referer && *req->referer) {
            CURLU *referer = curl_api.curl_url();
            if (!referer)
                return CURLE_OUT_OF_MEMORY;
            bool matches = curl_api.curl_url_set(referer, CURLUPART_URL, req->referer, 0) == CURLUE_OK &&
                           url_parts_match(transfer->url, referer, CURLUPART_HOST, 0);
            curl_api.curl_url_cleanup(referer);
            site = matches ? "Sec-Fetch-Site: same-origin" : "Sec-Fetch-Site: cross-site";
        }
        if (!append_header(headers, "Sec-Fetch-Dest: document") ||
            !append_header(headers, "Sec-Fetch-Mode: navigate") ||
            !append_header(headers, site))
            return CURLE_OUT_OF_MEMORY;
        if (req->identity != RXNG_ID_SAFARI &&
            (!append_header(headers, "Sec-Fetch-User: ?1") ||
             !append_header(headers, "Upgrade-Insecure-Requests: 1")))
            return CURLE_OUT_OF_MEMORY;
        if (req->identity == RXNG_ID_CHROME &&
            (!append_header(headers, "Sec-CH-UA: \"Not_A Brand\";v=\"99\", "
                                      "\"Chromium\";v=\"144\", \"Google Chrome\";v=\"144\"") ||
             !append_header(headers, "Sec-CH-UA-Mobile: ?0") ||
             !append_header(headers, "Sec-CH-UA-Platform: \"Linux\"")))
            return CURLE_OUT_OF_MEMORY;
    }
    if (req->accept_language && *req->accept_language) {
        const char prefix[] = "Accept-Language: ";
        size_t len = strlen(req->accept_language);
        if (len > SIZE_MAX - sizeof(prefix))
            return CURLE_OUT_OF_MEMORY;
        char *header = malloc(sizeof(prefix) + len);
        if (!header)
            return CURLE_OUT_OF_MEMORY;
        memcpy(header, prefix, sizeof(prefix) - 1);
        memcpy(header + sizeof(prefix) - 1, req->accept_language, len + 1);
        bool appended = append_header(headers, header);
        free(header);
        if (!appended)
            return CURLE_OUT_OF_MEMORY;
    }
    return transfer->forward_headers ? extra_headers(headers, req->extra_headers) : CURLE_OK;
}

static size_t grown_capacity(size_t capacity, size_t required, size_t limit)
{
    while (capacity < required)
        capacity = capacity > limit / 2 ? limit : capacity * 2;
    return capacity;
}

static size_t write_body(char *data, size_t size, size_t count, void *ctx)
{
    transfer_t *transfer = ctx;
    size_t len = size * count;
    if (len > transfer->body_limit - transfer->body_len) {
        transfer->too_large = true;
        curl_api.curl_easy_setopt(transfer->easy, CURLOPT_FORBID_REUSE, 1L);
        return 0;
    }
    size_t required = transfer->body_len + len;
    if (required > transfer->body_cap) {
        size_t starting = transfer->body_cap ? transfer->body_cap : INITIAL_BODY_CAPACITY;
        if (starting > transfer->body_limit)
            starting = transfer->body_limit;
        size_t capacity = grown_capacity(starting, required, transfer->body_limit);
        uint8_t *body = realloc(transfer->body, capacity);
        if (!body)
            return 0;
        transfer->body = body;
        transfer->body_cap = capacity;
    }
    if (len)
        memcpy(transfer->body + transfer->body_len, data, len);
    transfer->body_len = required;
    return len;
}

static uint32_t retry_after(const char *value, size_t len)
{
    uint32_t seconds = 0;
    for (size_t i = 0; i < len; ++i) {
        if (value[i] < '0' || value[i] > '9')
            return 0;
        uint32_t digit = (uint32_t)(value[i] - '0');
        if (seconds > (UINT32_MAX - digit) / 10)
            return 0;
        seconds = seconds * 10 + digit;
    }
    return seconds;
}

static void reset_cookies(transfer_t *transfer)
{
    zero_free(transfer->resp->set_cookies, transfer->cookie_len);
    transfer->resp->set_cookies = NULL;
    transfer->cookie_len = 0;
    transfer->cookie_cap = 0;
}

static bool append_cookie(transfer_t *transfer, const char *value, size_t len)
{
    if (!len)
        return true;
    size_t separator = transfer->cookie_len != 0;
    /* Guard separator first so cookie_len == MAX_SET_COOKIE_BYTES cannot underflow size_t. */
    if (separator > MAX_SET_COOKIE_BYTES - transfer->cookie_len ||
        len > MAX_SET_COOKIE_BYTES - transfer->cookie_len - separator) {
        transfer->cookies_too_large = true;
        curl_api.curl_easy_setopt(transfer->easy, CURLOPT_FORBID_REUSE, 1L);
        return false;
    }
    size_t required = transfer->cookie_len + separator + len + 1;
    char *cookies = transfer->resp->set_cookies;
    if (required > transfer->cookie_cap) {
        size_t starting = transfer->cookie_cap ? transfer->cookie_cap : 256;
        size_t capacity = grown_capacity(starting, required, MAX_SET_COOKIE_BYTES + 1);
        char *grown = malloc(capacity);
        if (!grown)
            return false;
        if (cookies) {
            memcpy(grown, cookies, transfer->cookie_len);
            zero_free(cookies, transfer->cookie_len);
        }
        cookies = grown;
        transfer->resp->set_cookies = grown;
        transfer->cookie_cap = capacity;
    }
    if (separator)
        cookies[transfer->cookie_len++] = '\n';
    memcpy(cookies + transfer->cookie_len, value, len);
    transfer->cookie_len += len;
    cookies[transfer->cookie_len] = '\0';
    return true;
}

static bool bad_connection_status(long status)
{
    return status == 429 || status == 403 || status == 202;
}

static size_t read_header(char *line, size_t size, size_t count, void *ctx)
{
    transfer_t *transfer = ctx;
    rxng_http_resp_t *resp = transfer->resp;
    size_t len = size * count;
    if (len >= 5 && memcmp(line, "HTTP/", 5) == 0) {
        free(resp->location);
        resp->location = NULL;
        resp->retry_after_secs = 0;
        transfer->receiving_headers = true;
        long status = 0;
        curl_api.curl_easy_getinfo(transfer->easy, CURLINFO_RESPONSE_CODE, &status);
        // The shared connection can outlive its easy handle.
        if (bad_connection_status(status))
            curl_api.curl_easy_setopt(transfer->easy, CURLOPT_FORBID_REUSE, 1L);
        return len;
    }
    if (!transfer->receiving_headers)
        return len;
    const char *end = line + len;
    while (end > line && (end[-1] == '\r' || end[-1] == '\n' ||
                          end[-1] == ' ' || end[-1] == '\t'))
        --end;
    if (end == line) {
        transfer->receiving_headers = false;
        return len;
    }
    const char *colon = memchr(line, ':', (size_t)(end - line));
    if (!colon)
        return len;
    size_t name_len = (size_t)(colon - line);
    const char *value = colon + 1;
    while (value < end && (*value == ' ' || *value == '\t'))
        ++value;
    size_t value_len = (size_t)(end - value);
    if (!valid_header_value(value, value_len))
        return len;
    if (name_len == 8 && strncasecmp(line, "Location", name_len) == 0) {
        char *location = strndup(value, value_len);
        if (!location)
            return 0;
        free(resp->location);
        resp->location = location;
    } else if (name_len == 11 && strncasecmp(line, "Retry-After", name_len) == 0) {
        resp->retry_after_secs = retry_after(value, value_len);
    } else if (name_len == 10 && strncasecmp(line, "Set-Cookie", name_len) == 0) {
        if (!append_cookie(transfer, value, value_len))
            return 0;
    }
    return len;
}

static void free_easy_options(transfer_t *transfer)
{
    curl_api.curl_slist_free_all(transfer->headers);
    curl_api.curl_slist_free_all(transfer->connect_to);
    transfer->headers = NULL;
    transfer->connect_to = NULL;
}

#ifdef CURL_HTTP_VERSION_3
static bool host_prefers_http3(CURLU *url)
{
    char *host = NULL;
    if (curl_api.curl_url_get(url, CURLUPART_HOST, &host, 0) != CURLUE_OK || !host)
        return false;
    bool h3 = strcasecmp(host, "search.brave.com") == 0 ||
              strcasecmp(host, "www.bing.com") == 0 ||
              strcasecmp(host, "www.google.com") == 0 ||
              strcasecmp(host, "news.google.com") == 0 ||
              strcasecmp(host, "crates.io") == 0 ||
              strcasecmp(host, "docs.rs") == 0 ||
              strcasecmp(host, "api.stackexchange.com") == 0;
    curl_api.curl_free(host);
    return h3;
}
#endif

static rxng_http_err_t prepare_hop(transfer_t *transfer, CURLSH *share,
                                  uint64_t start, const char **detail)
{
    const rxng_http_req_t *req = transfer->req;
    const identity_profile_t *profile = &profiles[req->identity];
    CURL *easy = transfer->easy;
    bool proxy = req->proxy_url && *req->proxy_url;
    transfer->resolving_proxy_origin = proxy && !transfer->proxy_origin[0];
    transfer->denied_address = false;
    transfer->tried_public_address = false;
    transfer->curl_error[0] = '\0';
    uint64_t timeout = req->timeout_ms;
    if (timeout) {
        uint64_t elapsed = monotonic_ms() - start;
        if (elapsed >= timeout) {
            *detail = "Request deadline exceeded";
            return RXNG_HTTP_TIMEOUT;
        }
        timeout -= elapsed;
        if (timeout > LONG_MAX)
            timeout = LONG_MAX;
    }

    CURLcode code;

#define SETOPT(option, value) do { \
    code = curl_api.curl_easy_setopt(easy, option, value); \
    if (code != CURLE_OK) \
        goto failed; \
} while (0)

    SETOPT(CURLOPT_ERRORBUFFER, transfer->curl_error);
    SETOPT(CURLOPT_SHARE, share);
    SETOPT(CURLOPT_CURLU, transfer->url);
    SETOPT(CURLOPT_NOSIGNAL, 1L);
    /* A runtime older than 7.85 only accepts protocol bitmasks. */
#ifdef CURLOPT_PROTOCOLS_STR
    if (curl_api.curl_easy_setopt(easy, CURLOPT_PROTOCOLS_STR, "http,https") != CURLE_OK ||
        curl_api.curl_easy_setopt(easy, CURLOPT_REDIR_PROTOCOLS_STR, "http,https") != CURLE_OK)
#endif
    {
#if defined(__GNUC__)
#pragma GCC diagnostic push
#pragma GCC diagnostic ignored "-Wdeprecated-declarations"
#endif
        SETOPT(CURLOPT_PROTOCOLS, (long)(CURLPROTO_HTTP | CURLPROTO_HTTPS));
        SETOPT(CURLOPT_REDIR_PROTOCOLS, (long)(CURLPROTO_HTTP | CURLPROTO_HTTPS));
#if defined(__GNUC__)
#pragma GCC diagnostic pop
#endif
    }
    SETOPT(CURLOPT_FOLLOWLOCATION, 0L);
    SETOPT(CURLOPT_TIMEOUT_MS, (long)timeout);
    SETOPT(CURLOPT_PRIVATE, transfer);
    if (transfer->resolving_proxy_origin || !proxy) {
        SETOPT(CURLOPT_PROXY, "");
        SETOPT(CURLOPT_OPENSOCKETFUNCTION, open_socket);
        SETOPT(CURLOPT_OPENSOCKETDATA, transfer);
    }
    if (transfer->resolving_proxy_origin) {
        SETOPT(CURLOPT_CONNECT_ONLY, 1L);
        SETOPT(CURLOPT_FRESH_CONNECT, 1L);
        return RXNG_HTTP_OK;
    }

    SETOPT(CURLOPT_TCP_NODELAY, 1L);
    (void)curl_api.curl_easy_setopt(easy, CURLOPT_TCP_FASTOPEN, 1L);
    SETOPT(CURLOPT_DNS_CACHE_TIMEOUT, 300L);
    SETOPT(CURLOPT_TCP_KEEPALIVE, 1L);
    SETOPT(CURLOPT_PIPEWAIT, 0L);
    if (timeout)
        SETOPT(CURLOPT_CONNECTTIMEOUT_MS, timeout < 2500 ? (long)timeout : 2500L);
    SETOPT(CURLOPT_BUFFERSIZE, 32768L);

    code = make_headers(transfer, profile);
    if (code != CURLE_OK)
        goto failed;
    if (req->use_http2 == 1) {
#ifdef CURL_HTTP_VERSION_3
        /* HTTP/3 is never attempted through a proxy tunnel; use it only on
         * known QUIC hosts to avoid Happy Eyeballs fallback stalls elsewhere. */
        if (proxy || !host_prefers_http3(transfer->url) ||
            curl_api.curl_easy_setopt(easy, CURLOPT_HTTP_VERSION,
                                      (long)CURL_HTTP_VERSION_3) != CURLE_OK)
#endif
            SETOPT(CURLOPT_HTTP_VERSION, (long)CURL_HTTP_VERSION_2TLS);
    } else {
        /* Startpage Anubis PoW difficulty 4 requires a plain HTTP/1.1 exchange. */
        SETOPT(CURLOPT_HTTP_VERSION, (long)CURL_HTTP_VERSION_1_1);
    }
    SETOPT(CURLOPT_ACCEPT_ENCODING, "");
    SETOPT(CURLOPT_USERAGENT, profile->user_agent);
    SETOPT(CURLOPT_HTTPHEADER, transfer->headers);
    if (profile->tls13_ciphers) {
        SETOPT(CURLOPT_TLS13_CIPHERS, profile->tls13_ciphers);
        SETOPT(CURLOPT_SSL_CIPHER_LIST, profile->tls12_ciphers);
    }
    if (proxy) {
        if (!append_header(&transfer->connect_to, transfer->proxy_origin)) {
            code = CURLE_OUT_OF_MEMORY;
            goto failed;
        }
        SETOPT(CURLOPT_PROXY, req->proxy_url);
        SETOPT(CURLOPT_NOPROXY, "");
        SETOPT(CURLOPT_CONNECT_TO, transfer->connect_to);
        SETOPT(CURLOPT_HTTPPROXYTUNNEL, 1L);
        SETOPT(CURLOPT_SUPPRESS_CONNECT_HEADERS, 1L);
    }
    if (transfer->forward_headers) {
        SETOPT(CURLOPT_REFERER, req->referer);
        SETOPT(CURLOPT_COOKIE, req->cookie);
    }
    if (transfer->method == METHOD_POST) {
        SETOPT(CURLOPT_POSTFIELDSIZE_LARGE, (curl_off_t)req->post_body_len);
        SETOPT(CURLOPT_POSTFIELDS, req->post_body ? req->post_body : "");
    } else if (transfer->method == METHOD_HEAD) {
        SETOPT(CURLOPT_NOBODY, 1L);
    }
    SETOPT(CURLOPT_WRITEFUNCTION, write_body);
    SETOPT(CURLOPT_WRITEDATA, transfer);
    SETOPT(CURLOPT_HEADERFUNCTION, read_header);
    SETOPT(CURLOPT_HEADERDATA, transfer);
#undef SETOPT

    return RXNG_HTTP_OK;

failed:
    *detail = curl_api.curl_easy_strerror(code);
    return code == CURLE_BAD_FUNCTION_ARGUMENT ? RXNG_HTTP_INVALID_REQ : RXNG_HTTP_NETWORK;
}

static rxng_http_err_t attach_transfer(CURLM *multi, CURLSH *share, transfer_t *transfer,
                                       uint64_t start, const char **detail)
{
    rxng_http_err_t err = prepare_hop(transfer, share, start, detail);
    if (err != RXNG_HTTP_OK)
        return err;
    CURLMcode code = curl_api.curl_multi_add_handle(multi, transfer->easy);
    if (code != CURLM_OK) {
        *detail = curl_api.curl_multi_strerror(code);
        return RXNG_HTTP_NETWORK;
    }
    transfer->attached = true;
    return RXNG_HTTP_OK;
}

static bool reset_transfer(CURLM *multi, transfer_t *transfer, const char **detail)
{
    CURLMcode code = curl_api.curl_multi_remove_handle(multi, transfer->easy);
    if (code != CURLM_OK) {
        *detail = curl_api.curl_multi_strerror(code);
        return false;
    }
    transfer->attached = false;
    curl_api.curl_easy_reset(transfer->easy);
    free_easy_options(transfer);
    return true;
}

static rxng_http_err_t start_transfer(rxng_http_pool_t *pool, CURLM *multi, CURLSH *share,
                                      transfer_t *transfer, uint64_t start, const char **detail)
{
    const rxng_http_req_t *req = transfer->req;
    if (!req->url || !*req->url ||
        req->identity < RXNG_ID_API || req->identity > RXNG_ID_SAFARI ||
        !valid_optional_header(req->referer) || !valid_optional_header(req->cookie) ||
        !valid_optional_header(req->accept_language)) {
        *detail = "Invalid HTTP request fields";
        return RXNG_HTTP_INVALID_REQ;
    }
    if (!req->method || strcmp(req->method, "GET") == 0) {
        transfer->method = METHOD_GET;
    } else if (strcmp(req->method, "HEAD") == 0) {
        transfer->method = METHOD_HEAD;
    } else if (strcmp(req->method, "POST") == 0 && req->post_body_len <= INT64_MAX &&
               (req->post_body || !req->post_body_len)) {
        transfer->method = METHOD_POST;
    } else {
        *detail = "Invalid HTTP method or POST payload";
        return RXNG_HTTP_INVALID_REQ;
    }
    if (req->proxy_url && *req->proxy_url && !valid_proxy_url(req->proxy_url)) {
        *detail = "Invalid proxy URL";
        return RXNG_HTTP_INVALID_REQ;
    }
    if (!safe_url_string(req->url)) {
        *detail = "Request URL rejected by the URL guard";
        return RXNG_HTTP_SSRF_BLOCKED;
    }
    transfer->url = curl_api.curl_url();
    if (!transfer->url) {
        *detail = "Could not allocate a URL handle";
        return RXNG_HTTP_NETWORK;
    }
    if (curl_api.curl_url_set(transfer->url, CURLUPART_URL, req->url, CURLU_DISALLOW_USER) != CURLUE_OK ||
        !safe_parsed_url(transfer->url)) {
        *detail = "Request URL rejected by the URL guard";
        return RXNG_HTTP_SSRF_BLOCKED;
    }
    transfer->easy = take_easy(pool);
    if (!transfer->easy) {
        *detail = "Could not allocate an HTTP handle";
        return RXNG_HTTP_NETWORK;
    }
    transfer->forward_headers = true;
    transfer->body_limit = req->max_body_bytes ? req->max_body_bytes : DEFAULT_BODY_LIMIT;
    size_t capacity = 0;
    uint8_t *buffer = slab_take(pool, &capacity);
    if (buffer) {
        transfer->body = buffer;
        transfer->body_cap = capacity;
    }
    return attach_transfer(multi, share, transfer, start, detail);
}

static bool redirect_status(long status)
{
    return status == 301 || status == 302 || status == 303 || status == 307 || status == 308;
}

static rxng_http_err_t follow_redirect(CURLM *multi, CURLSH *share, transfer_t *transfer,
                                       long status, uint64_t start, const char **detail)
{
    char *destination = NULL;
    curl_api.curl_easy_getinfo(transfer->easy, CURLINFO_REDIRECT_URL, &destination);
    CURLU *target = curl_api.curl_url_dup(transfer->url);
    if (!target) {
        *detail = "Could not allocate a redirect URL";
        return RXNG_HTTP_NETWORK;
    }
    const char *location = destination ? destination : transfer->resp->location;
    if ((destination && !safe_url_string(destination)) ||
        curl_api.curl_url_set(target, CURLUPART_URL, location, CURLU_DISALLOW_USER) != CURLUE_OK ||
        !safe_parsed_url(target)) {
        curl_api.curl_url_cleanup(target);
        *detail = "Redirect URL rejected by the URL guard";
        return RXNG_HTTP_SSRF_BLOCKED;
    }
    if (transfer->redirects == MAX_REDIRECTS) {
        curl_api.curl_url_cleanup(target);
        *detail = curl_api.curl_easy_strerror(CURLE_TOO_MANY_REDIRECTS);
        return RXNG_HTTP_NETWORK;
    }

    if (!reset_transfer(multi, transfer, detail)) {
        curl_api.curl_url_cleanup(target);
        return RXNG_HTTP_NETWORK;
    }
    if (!same_origin(transfer->url, target)) {
        /* Do not forward original headers or prior-origin cookies across origins. */
        transfer->forward_headers = false;
        reset_cookies(transfer);
    }
    curl_api.curl_url_cleanup(transfer->url);
    transfer->url = target;
    if (transfer->method == METHOD_POST && (status == 301 || status == 302 || status == 303))
        transfer->method = METHOD_GET;

    ++transfer->redirects;
    free(transfer->resp->location);
    transfer->resp->location = NULL;
    transfer->resp->retry_after_secs = 0;
    transfer->body_len = 0;
    transfer->receiving_headers = false;
    transfer->proxy_origin[0] = '\0';
    return attach_transfer(multi, share, transfer, start, detail);
}

static rxng_http_err_t transfer_result(transfer_t *transfer, CURLcode code, const char **detail)
{
    if (transfer->too_large) {
        *detail = "Response body exceeds its limit";
        return RXNG_HTTP_TOO_LARGE;
    }
    if (transfer->cookies_too_large) {
        *detail = "Response Set-Cookie headers exceed their limit";
        return RXNG_HTTP_TOO_LARGE;
    }
    if (code == CURLE_COULDNT_CONNECT && transfer->denied_address &&
        !transfer->tried_public_address) {
        *detail = "Host resolves to a non-public address";
        return RXNG_HTTP_SSRF_BLOCKED;
    }
    if (code != CURLE_OK) {
        *detail = transfer->curl_error[0] ? transfer->curl_error : curl_api.curl_easy_strerror(code);
        return code == CURLE_OPERATION_TIMEDOUT ? RXNG_HTTP_TIMEOUT : RXNG_HTTP_NETWORK;
    }
    char *effective = NULL;
    curl_api.curl_easy_getinfo(transfer->easy, CURLINFO_EFFECTIVE_URL, &effective);
    if (!safe_url_string(effective)) {
        *detail = "Effective URL rejected by the URL guard";
        return RXNG_HTTP_SSRF_BLOCKED;
    }
    return RXNG_HTTP_OK;
}

static void finish_transfer(rxng_http_pool_t *pool, CURLM *multi, transfer_t *transfer,
                            uint64_t start, rxng_http_err_t err, long status, const char *detail)
{
    rxng_http_resp_t *resp = transfer->resp;
    if (err == RXNG_HTTP_OK) {
        char *effective = NULL;
        curl_api.curl_easy_getinfo(transfer->easy, CURLINFO_EFFECTIVE_URL, &effective);
        if (transfer->req->follow_redirects != 1 && resp->location)
            effective = resp->location;
        resp->effective_url = effective ? strdup(effective) : strdup("");
        if (!resp->effective_url) {
            err = RXNG_HTTP_NETWORK;
            detail = "Could not copy the effective URL";
        } else {
            resp->status_code = (int32_t)status;
            if (transfer->body && transfer->body_len == 0) {
                slab_return(pool, transfer->body, transfer->body_cap);
                transfer->body = NULL;
                transfer->body_cap = 0;
            }
            resp->body = transfer->body;
            resp->body_len = transfer->body_len;
            transfer->body = NULL;
        }
    }
    if (err != RXNG_HTTP_OK)
        reset_cookies(transfer);
    resp->err = err;
    if (detail)
        resp->error_detail = strdup(detail);
    uint64_t elapsed = monotonic_ms() - start;
    resp->elapsed_ms = elapsed > UINT32_MAX ? UINT32_MAX : (uint32_t)elapsed;

    if (transfer->easy) {
        if (transfer->attached) {
            if (err != RXNG_HTTP_OK)
                curl_api.curl_easy_setopt(transfer->easy, CURLOPT_FORBID_REUSE, 1L);
            curl_api.curl_multi_remove_handle(multi, transfer->easy);
        }
        release_easy(pool, transfer->easy, err == RXNG_HTTP_OK && !bad_connection_status(status));
    }
    free_easy_options(transfer);
    if (transfer->url)
        curl_api.curl_url_cleanup(transfer->url);
    slab_return(pool, transfer->body, transfer->body_cap);
    transfer->body = NULL;
    transfer->body_cap = 0;
    transfer->finished = true;
}

static void notify_done(batch_clock_t *clock, rxng_http_on_done_fn on_done,
                        const rxng_http_resp_t *resp, void *user_ctx)
{
    if (!on_done)
        return;
    int32_t wait_ms = on_done(resp, user_ctx);
    if (wait_ms >= 0) {
        uint64_t now = monotonic_ms();
        uint64_t deadline = now + (uint32_t)wait_ms;
        if (deadline < clock->deadline) {
            clock->deadline = deadline;
            clock->early_stop = true;
        }
    }
}

int rxng_http_exec_batch(rxng_http_pool_t *pool, const rxng_http_req_t *reqs, size_t count,
                         uint32_t batch_deadline_ms, rxng_http_on_done_fn on_done,
                         void *user_ctx, rxng_http_resp_t *out_resps)
{
    if (!pool || (count && (!reqs || !out_resps)) || count > SIZE_MAX / sizeof(transfer_t))
        return -1;
    if (!count)
        return 0;

    batch_clock_t clock = {.start = monotonic_ms()};
    clock.deadline = batch_deadline_ms ? clock.start + batch_deadline_ms : UINT64_MAX;
    transfer_t *transfers = calloc(count, sizeof(*transfers));
    if (!transfers) {
        for (size_t i = 0; i < count; ++i) {
            out_resps[i] = (rxng_http_resp_t){.tag = reqs[i].tag, .err = RXNG_HTTP_NETWORK};
        }
        return -1;
    }
    for (size_t i = 0; i < count; ++i) {
        out_resps[i] = (rxng_http_resp_t){.tag = reqs[i].tag};
        transfers[i].req = &reqs[i];
        transfers[i].resp = &out_resps[i];
    }

    // libcurl cannot share connections between concurrent multi loops.
    bool warm = pthread_mutex_trylock(&pool->multi_lock) == 0;
    CURLM *multi = warm ? pool->multi : curl_api.curl_multi_init();
    if (!warm && multi && !configure_multi(multi)) {
        curl_api.curl_multi_cleanup(multi);
        multi = NULL;
    }
    CURLSH *share = warm ? pool->share : NULL;
    const char *detail = multi ? NULL : "Could not allocate an HTTP event loop";
    int result = multi ? 0 : -1;
    size_t pending = 0;
    for (size_t i = 0; multi && i < count && monotonic_ms() < clock.deadline; ++i) {
        const char *failure = NULL;
        rxng_http_err_t err = start_transfer(pool, multi, share, &transfers[i], clock.start, &failure);
        if (err == RXNG_HTTP_OK) {
            ++pending;
        } else {
            finish_transfer(pool, multi, &transfers[i], clock.start, err, 0, failure);
            notify_done(&clock, on_done, &out_resps[i], user_ctx);
        }
    }

    while (pending && monotonic_ms() < clock.deadline) {
        int running;
        CURLMcode code = curl_api.curl_multi_perform(multi, &running);
        if (code != CURLM_OK) {
            detail = curl_api.curl_multi_strerror(code);
            result = -1;
            break;
        }
        CURLMsg *message;
        int queued;
        bool resubmitted = false;
        while (monotonic_ms() < clock.deadline && (message = curl_api.curl_multi_info_read(multi, &queued))) {
            if (message->msg != CURLMSG_DONE)
                continue;
            char *private_data = NULL;
            curl_api.curl_easy_getinfo(message->easy_handle, CURLINFO_PRIVATE, &private_data);
            transfer_t *transfer = (transfer_t *)private_data;
            const char *failure = NULL;
            CURLcode transfer_code = message->data.result;
            long status = 0;
            curl_api.curl_easy_getinfo(transfer->easy, CURLINFO_RESPONSE_CODE, &status);
            rxng_http_err_t err;
            if (transfer->resolving_proxy_origin && transfer->proxy_origin[0] &&
                transfer_code == CURLE_COULDNT_CONNECT) {
                err = reset_transfer(multi, transfer, &failure)
                    ? attach_transfer(multi, share, transfer, clock.start, &failure)
                    : RXNG_HTTP_NETWORK;
                if (err == RXNG_HTTP_OK) {
                    resubmitted = true;
                    continue;
                }
            } else {
                err = transfer_result(transfer, transfer_code, &failure);
                if (err == RXNG_HTTP_OK && transfer->req->follow_redirects == 1 &&
                    redirect_status(status) && transfer->resp->location && *transfer->resp->location) {
                    err = follow_redirect(multi, share, transfer, status, clock.start, &failure);
                    if (err == RXNG_HTTP_OK) {
                        resubmitted = true;
                        continue;
                    }
                }
            }
            finish_transfer(pool, multi, transfer, clock.start, err, status, failure);
            --pending;
            notify_done(&clock, on_done, transfer->resp, user_ctx);
        }
        uint64_t now = monotonic_ms();
        if (!pending || now >= clock.deadline)
            break;
        if (resubmitted)
            continue;
        uint64_t remaining = clock.deadline - now;
        int wait_ms = remaining < MAX_POLL_MS ? (int)remaining : MAX_POLL_MS;
        code = curl_api.curl_multi_poll(multi, NULL, 0, wait_ms, NULL);
        if (code != CURLM_OK) {
            detail = curl_api.curl_multi_strerror(code);
            result = -1;
            break;
        }
    }

    rxng_http_err_t unfinished = result != 0 ? RXNG_HTTP_NETWORK :
                                 clock.early_stop ? RXNG_HTTP_CANCELLED : RXNG_HTTP_TIMEOUT;
    if (!detail)
        detail = clock.early_stop ? "Batch stopped by the completion callback" : "Batch deadline exceeded";
    for (size_t i = 0; i < count; ++i) {
        if (!transfers[i].finished)
            finish_transfer(pool, multi, &transfers[i], clock.start, unfinished, 0, detail);
    }
    if (warm)
        pthread_mutex_unlock(&pool->multi_lock);
    else if (multi)
        curl_api.curl_multi_cleanup(multi);
    free(transfers);
    return result;
}

int rxng_http_exec_one(rxng_http_pool_t *pool, const rxng_http_req_t *req, rxng_http_resp_t *out_resp)
{
    return rxng_http_exec_batch(pool, req, 1, 0, NULL, NULL, out_resp);
}
