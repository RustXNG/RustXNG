#ifndef RXNG_HTTP_MULTI_H
#define RXNG_HTTP_MULTI_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct rxng_http_pool rxng_http_pool_t;

typedef enum rxng_http_identity {
    RXNG_ID_API = 0,     /* Honest identifiable User-Agent for public APIs */
    RXNG_ID_CHROME = 1,  /* Chrome browser header + TLS profile */
    RXNG_ID_FIREFOX = 2, /* Firefox browser header + TLS profile */
    RXNG_ID_SAFARI = 3,  /* Safari browser header + TLS profile */
} rxng_http_identity_t;

typedef enum rxng_http_err {
    RXNG_HTTP_OK = 0,
    RXNG_HTTP_TIMEOUT = 1,
    RXNG_HTTP_CANCELLED = 2,
    RXNG_HTTP_TOO_LARGE = 3,
    RXNG_HTTP_NETWORK = 4,
    RXNG_HTTP_SSRF_BLOCKED = 5,
    RXNG_HTTP_INVALID_REQ = 6,
} rxng_http_err_t;

typedef struct rxng_http_req {
    uint32_t tag;                  /* Caller-assigned request identifier */
    const char *url;
    const char *method;            /* NULL or "GET", or "POST" / "HEAD" */
    const char *post_body;         /* Optional POST payload */
    size_t post_body_len;
    const char *referer;           /* Optional Referer (also sets Sec-Fetch-Site) */
    const char *accept_language;   /* Optional Accept-Language */
    const char *cookie;            /* Optional Cookie header */
    const char *extra_headers;     /* Optional '\n'-separated "Name: Value" lines */
    const char *proxy_url;         /* Optional proxy URL */
    rxng_http_identity_t identity;
    uint32_t timeout_ms;           /* Per-request timeout */
    uint32_t max_body_bytes;       /* 0 => default 2 MiB */
    uint8_t follow_redirects;      /* 1 = follow (SSRF-checked), 0 = capture Location */
    uint8_t use_http2;             /* 1 = allow HTTP/2, 0 = HTTP/1.1 */
} rxng_http_req_t;

typedef struct rxng_http_resp {
    uint32_t tag;
    rxng_http_err_t err;
    int32_t status_code;           /* HTTP status code (0 on transport error) */
    uint32_t elapsed_ms;
    uint32_t retry_after_secs;     /* Parsed Retry-After if present, else 0 */
    uint8_t *body;                 /* Owned by caller until rxng_http_resp_free */
    size_t body_len;
    char *effective_url;           /* Final URL or Location header when !follow */
    char *location;                /* Raw Location header if any */
    char *set_cookies;             /* NULL or '\n'-separated raw Set-Cookie values (<= 64 KiB excl. NUL); cleared on cross-origin redirect and any err != OK; zeroed on free */
    char *error_detail;            /* Short error description on err != OK */
} rxng_http_resp_t;

/* Callback invoked on the curl_multi event-loop thread as each request finishes.
 * Return value:
 *   -1 => keep waiting until normal deadlines
 *    0 => cancel all remaining in-flight requests IMMEDIATELY
 *   >0 => arm/tighten early-stop deadline to `now + return_ms` (if earlier than current) */
typedef int32_t (*rxng_http_on_done_fn)(const rxng_http_resp_t *resp, void *user_ctx);

/* Creates a reusable connection pool (call once per process / server). */
rxng_http_pool_t *rxng_http_pool_new(uint32_t max_idle_handles);
void rxng_http_pool_free(rxng_http_pool_t *pool);

/* Executes `count` requests concurrently on a single curl_multi event loop.
 * `out_resps` must have length `count`; each slot receives its response in index order.
 * If `on_done` is non-NULL, it is called as each transfer completes and can arm
 * sub-millisecond early-stop cancellation of slower transfers. */
int rxng_http_exec_batch(
    rxng_http_pool_t *pool,
    const rxng_http_req_t *reqs,
    size_t count,
    uint32_t batch_deadline_ms,
    rxng_http_on_done_fn on_done,
    void *user_ctx,
    rxng_http_resp_t *out_resps);

/* Convenience single-request call reusing the warm connection pool. */
int rxng_http_exec_one(
    rxng_http_pool_t *pool,
    const rxng_http_req_t *req,
    rxng_http_resp_t *out_resp);

/* Frees heap buffers inside a response struct (zeroes set_cookies before free). */
void rxng_http_resp_free(rxng_http_resp_t *resp);

#ifdef __cplusplus
}
#endif

#endif /* RXNG_HTTP_MULTI_H */
