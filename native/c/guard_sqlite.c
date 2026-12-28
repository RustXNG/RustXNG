/* Cross-process engine guard on SQLite WAL: atomic slot reservation
 * (BEGIN IMMEDIATE), sliding-window quota, refusal cooldowns, sessions,
 * and TTL caches. A single connection is shared and serialized by mu. */

#define _POSIX_C_SOURCE 200809L

#include "guard_sqlite.h"

#include <dlfcn.h>
#include <errno.h>
#include <pthread.h>
#include <sqlite3.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <unistd.h>

#include <limits.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

/* SQLite is resolved on first use so the object keeps no -lsqlite3 link dep:
 * a static SQLite (e.g. from another crate) must not be the only provider.
 * Field types are taken from sqlite3.h so no prototype can drift. */
#define SQ_FN(field) __typeof__(sqlite3_##field) *field

struct sqlite3_api {
    SQ_FN(open_v2);
    SQ_FN(close);
    SQ_FN(exec);
    SQ_FN(free);
    SQ_FN(changes);
    SQ_FN(prepare_v2);
    SQ_FN(finalize);
    SQ_FN(step);
    SQ_FN(bind_text);
    SQ_FN(bind_int64);
    SQ_FN(bind_blob);
    SQ_FN(bind_zeroblob);
    SQ_FN(column_int64);
    SQ_FN(column_text);
    SQ_FN(column_blob);
    SQ_FN(column_bytes);
};

#undef SQ_FN

static struct sqlite3_api sq_api;
static int sq_loaded; /* 1 once every symbol above resolved */
static pthread_once_t sq_once = PTHREAD_ONCE_INIT;

static void load_sqlite3(void) {
#ifdef __APPLE__
    static const char *const LIB_NAMES[] = {"libsqlite3.dylib"};
#else
    static const char *const LIB_NAMES[] = {"libsqlite3.so.0", "libsqlite3.so"};
#endif
    void *lib = NULL;
    for (size_t i = 0; i < sizeof(LIB_NAMES) / sizeof(LIB_NAMES[0]) && !lib; ++i)
        lib = dlopen(LIB_NAMES[i], RTLD_LAZY);
    if (!lib) return;

    struct sqlite3_api api;
    memset(&api, 0, sizeof(api));
#define LOAD_SQLITE_SYM(field) do { \
    void *sym_ = dlsym(lib, "sqlite3_" #field); \
    if (!sym_) \
        goto fail; \
    memcpy(&api.field, &sym_, sizeof(sym_)); \
} while (0)
    LOAD_SQLITE_SYM(open_v2);
    LOAD_SQLITE_SYM(close);
    LOAD_SQLITE_SYM(exec);
    LOAD_SQLITE_SYM(free);
    LOAD_SQLITE_SYM(changes);
    LOAD_SQLITE_SYM(prepare_v2);
    LOAD_SQLITE_SYM(finalize);
    LOAD_SQLITE_SYM(step);
    LOAD_SQLITE_SYM(bind_text);
    LOAD_SQLITE_SYM(bind_int64);
    LOAD_SQLITE_SYM(bind_blob);
    LOAD_SQLITE_SYM(bind_zeroblob);
    LOAD_SQLITE_SYM(column_int64);
    LOAD_SQLITE_SYM(column_text);
    LOAD_SQLITE_SYM(column_blob);
    LOAD_SQLITE_SYM(column_bytes);
#undef LOAD_SQLITE_SYM

    sq_api = api;
    sq_loaded = 1;
    return;

fail:
    dlclose(lib);
}

/* Call sites below keep the plain sqlite3_* spelling via these shims. */
#define sqlite3_open_v2 sq_api.open_v2
#define sqlite3_close sq_api.close
#define sqlite3_exec sq_api.exec
#define sqlite3_free sq_api.free
#define sqlite3_changes sq_api.changes
#define sqlite3_prepare_v2 sq_api.prepare_v2
#define sqlite3_finalize sq_api.finalize
#define sqlite3_step sq_api.step
#define sqlite3_bind_text sq_api.bind_text
#define sqlite3_bind_int64 sq_api.bind_int64
#define sqlite3_bind_blob sq_api.bind_blob
#define sqlite3_bind_zeroblob sq_api.bind_zeroblob
#define sqlite3_column_int64 sq_api.column_int64
#define sqlite3_column_text sq_api.column_text
#define sqlite3_column_blob sq_api.column_blob
#define sqlite3_column_bytes sq_api.column_bytes

struct rxng_guard {
    sqlite3 *db;
    pthread_mutex_t mu;
    uint32_t rng;    /* xorshift state, guarded by mu */
    uint32_t writes; /* put counter driving periodic cache pruning */
};

static const char SCHEMA_SQL[] =
    "CREATE TABLE IF NOT EXISTS engine_state("
    "engine TEXT PRIMARY KEY,"
    "next_allowed_ms INTEGER NOT NULL,"
    "cooldown_until_ms INTEGER NOT NULL,"
    "refusal_streak INTEGER NOT NULL,"
    "identity INTEGER NOT NULL,"
    "ewma_ms INTEGER NOT NULL);"
    "CREATE TABLE IF NOT EXISTS engine_hits("
    "engine TEXT NOT NULL,"
    "ts_ms INTEGER NOT NULL);"
    "CREATE INDEX IF NOT EXISTS engine_hits_engine_ts"
    " ON engine_hits(engine, ts_ms);"
    "CREATE TABLE IF NOT EXISTS engine_sessions("
    "engine TEXT NOT NULL,"
    "kind TEXT NOT NULL,"
    "value TEXT NOT NULL,"
    "expires_ms INTEGER NOT NULL,"
    "PRIMARY KEY(engine, kind));"
    "CREATE TABLE IF NOT EXISTS query_cache("
    "cache_key TEXT PRIMARY KEY,"
    "payload BLOB NOT NULL,"
    "expires_ms INTEGER NOT NULL);"
    "CREATE TABLE IF NOT EXISTS relay_cache("
    "relay_key TEXT PRIMARY KEY,"
    "url TEXT NOT NULL,"
    "expires_ms INTEGER NOT NULL);";

static int64_t now_ms(void) {
    struct timespec ts;
    clock_gettime(CLOCK_REALTIME, &ts);
    return (int64_t)ts.tv_sec * 1000 + ts.tv_nsec / 1000000;
}

static uint32_t clamp_u32(int64_t v) {
    if (v <= 0) return 0;
    if (v > (int64_t)UINT32_MAX) return UINT32_MAX;
    return (uint32_t)v;
}

static void wipe_mem(void *buf, size_t n) {
    volatile unsigned char *p = (volatile unsigned char *)buf;
    while (n--) *p++ = 0;
}

static int exec_sql(sqlite3 *db, const char *sql) {
    char *err = NULL;
    if (sqlite3_exec(db, sql, NULL, NULL, &err) != SQLITE_OK) {
        sqlite3_free(err);
        return -1;
    }
    return 0;
}

static sqlite3_stmt *prep(sqlite3 *db, const char *sql) {
    sqlite3_stmt *st = NULL;
    if (sqlite3_prepare_v2(db, sql, -1, &st, NULL) != SQLITE_OK) return NULL;
    return st;
}

/* mkdir -p for every directory component of db_path. */
static void mkdir_parents(const char *db_path) {
    char *tmp = malloc(strlen(db_path) + 1);
    if (!tmp) return;
    strcpy(tmp, db_path);
    for (char *p = tmp + 1; *p; ++p) {
        if (*p != '/') continue;
        *p = '\0';
        mkdir(tmp, 0755);
        *p = '/';
    }
    free(tmp);
}

/* Creates the default engine_state row if absent. */
static int ensure_state(sqlite3 *db, const char *engine) {
    int rc = -1;
    sqlite3_stmt *st = prep(db,
        "INSERT OR IGNORE INTO engine_state(engine, next_allowed_ms,"
        " cooldown_until_ms, refusal_streak, identity, ewma_ms)"
        " VALUES(?1, 0, 0, 0, 0, 0)");
    if (!st) return -1;
    if (sqlite3_bind_text(st, 1, engine, -1, SQLITE_TRANSIENT) == SQLITE_OK &&
        sqlite3_step(st) == SQLITE_DONE)
        rc = 0;
    sqlite3_finalize(st);
    return rc;
}

struct state_row {
    int64_t next_allowed_ms;
    int64_t cooldown_until_ms;
    int64_t refusal_streak;
    int64_t identity;
    int64_t ewma_ms;
};

static int load_state(sqlite3 *db, const char *engine, struct state_row *out) {
    memset(out, 0, sizeof(*out));
    sqlite3_stmt *st = prep(db,
        "SELECT next_allowed_ms, cooldown_until_ms, refusal_streak,"
        " identity, ewma_ms FROM engine_state WHERE engine=?1");
    if (!st) return -1;
    int rc = -1;
    if (sqlite3_bind_text(st, 1, engine, -1, SQLITE_TRANSIENT) == SQLITE_OK &&
        sqlite3_step(st) == SQLITE_ROW) {
        out->next_allowed_ms = sqlite3_column_int64(st, 0);
        out->cooldown_until_ms = sqlite3_column_int64(st, 1);
        out->refusal_streak = sqlite3_column_int64(st, 2);
        out->identity = sqlite3_column_int64(st, 3);
        out->ewma_ms = sqlite3_column_int64(st, 4);
        rc = 0;
    }
    sqlite3_finalize(st);
    return rc;
}

static int hits_since(sqlite3 *db, const char *engine, int64_t cutoff, int64_t *out) {
    sqlite3_stmt *st = prep(db,
        "SELECT COUNT(*) FROM engine_hits WHERE engine=?1 AND ts_ms>=?2");
    if (!st) return -1;
    int rc = -1;
    if (sqlite3_bind_text(st, 1, engine, -1, SQLITE_TRANSIENT) == SQLITE_OK &&
        sqlite3_bind_int64(st, 2, cutoff) == SQLITE_OK &&
        sqlite3_step(st) == SQLITE_ROW) {
        *out = sqlite3_column_int64(st, 0);
        rc = 0;
    }
    sqlite3_finalize(st);
    return rc;
}

static int oldest_hit_since(sqlite3 *db, const char *engine, int64_t cutoff, int64_t *out) {
    sqlite3_stmt *st = prep(db,
        "SELECT MIN(ts_ms) FROM engine_hits WHERE engine=?1 AND ts_ms>=?2");
    if (!st) return -1;
    int rc = -1;
    if (sqlite3_bind_text(st, 1, engine, -1, SQLITE_TRANSIENT) == SQLITE_OK &&
        sqlite3_bind_int64(st, 2, cutoff) == SQLITE_OK &&
        sqlite3_step(st) == SQLITE_ROW) {
        *out = sqlite3_column_int64(st, 0);
        rc = 0;
    }
    sqlite3_finalize(st);
    return rc;
}

rxng_guard_t *rxng_guard_open(const char *db_path) {
    if (!db_path || !*db_path) return NULL;
    if (pthread_once(&sq_once, load_sqlite3) != 0 || !sq_loaded) return NULL;
    rxng_guard_t *g = calloc(1, sizeof(*g));
    if (!g) return NULL;

    mkdir_parents(db_path);
    if (sqlite3_open_v2(db_path, &g->db,
                        SQLITE_OPEN_READWRITE | SQLITE_OPEN_CREATE |
                            SQLITE_OPEN_FULLMUTEX,
                        NULL) != SQLITE_OK)
        goto fail;

    if (exec_sql(g->db,
                 "PRAGMA journal_mode=WAL;"
                 "PRAGMA synchronous=NORMAL;"
                 "PRAGMA busy_timeout=2000;"
                 "PRAGMA cache_size=-256;"
                 "PRAGMA mmap_size=0;"
                 "PRAGMA temp_store=MEMORY;") != 0)
        goto fail;
    if (exec_sql(g->db, SCHEMA_SQL) != 0) goto fail;

    if (pthread_mutex_init(&g->mu, NULL) != 0) goto fail;

    /* Seed xorshift from the clock and pid; jitter must vary across runs. */
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    g->rng = (uint32_t)ts.tv_nsec ^ (uint32_t)getpid() ^ 0x9e3779b9u;
    if (!g->rng) g->rng = 0x12345678u;
    return g;

fail:
    sqlite3_close(g->db);
    free(g);
    return NULL;
}

void rxng_guard_close(rxng_guard_t *g) {
    if (!g) return;
    pthread_mutex_destroy(&g->mu);
    sqlite3_close(g->db);
    free(g);
}

void rxng_guard_free(void *ptr) {
    free(ptr);
}

rxng_reserve_result_t rxng_guard_reserve(
    rxng_guard_t *g, const char *engine, uint32_t min_spacing_ms,
    uint32_t window_secs, uint32_t window_max, uint32_t busy_window_secs,
    uint32_t max_wait_ms) {
    rxng_reserve_result_t res;
    memset(&res, 0, sizeof(res));
    res.status = RXNG_RESERVE_ERROR;
    if (!g || !engine) return res;

    struct state_row st;
    int64_t now = now_ms();
    int64_t busy_count = 0;

    pthread_mutex_lock(&g->mu);
    if (exec_sql(g->db, "BEGIN IMMEDIATE") != 0) goto out;
    if (ensure_state(g->db, engine) != 0 || load_state(g->db, engine, &st) != 0)
        goto rollback;

    if (st.cooldown_until_ms > now) {
        res.status = RXNG_RESERVE_COOLDOWN;
        res.retry_after_ms = clamp_u32(st.cooldown_until_ms - now);
        goto rollback;
    }

    /* Prune hits older than the widest window we still answer for. */
    uint32_t horizon_secs = window_secs;
    if (busy_window_secs > horizon_secs) horizon_secs = busy_window_secs;
    if (horizon_secs < 300) horizon_secs = 300;
    {
        sqlite3_stmt *ps = prep(g->db,
            "DELETE FROM engine_hits WHERE engine=?1 AND ts_ms<?2");
        if (!ps ||
            sqlite3_bind_text(ps, 1, engine, -1, SQLITE_TRANSIENT) != SQLITE_OK ||
            sqlite3_bind_int64(ps, 2, now - (int64_t)horizon_secs * 1000) != SQLITE_OK ||
            sqlite3_step(ps) != SQLITE_DONE) {
            if (ps) sqlite3_finalize(ps);
            goto rollback;
        }
        sqlite3_finalize(ps);
    }

    if (hits_since(g->db, engine,
                   now - (int64_t)busy_window_secs * 1000, &busy_count) != 0)
        goto rollback;
    res.busy_count = clamp_u32(busy_count);

    int64_t slot = now;
    if (window_secs > 0 && window_max > 0) {
        int64_t window_count = 0;
        int64_t window_ms = (int64_t)window_secs * 1000;
        if (hits_since(g->db, engine, now - window_ms, &window_count) != 0)
            goto rollback;
        if (window_count >= (int64_t)window_max) {
            int64_t oldest = 0;
            if (oldest_hit_since(g->db, engine, now - window_ms, &oldest) != 0)
                goto rollback;
            /* Book the next slot only after the oldest hit leaves the window. */
            int64_t window_wait = oldest + window_ms - now;
            if (window_wait > (int64_t)max_wait_ms) {
                res.status = RXNG_RESERVE_BUSY;
                res.retry_after_ms = clamp_u32(window_wait);
                goto rollback;
            }
            if (window_wait > 0 && oldest + window_ms > slot)
                slot = oldest + window_ms;
        }
    }
    if (st.next_allowed_ms > slot) slot = st.next_allowed_ms;

    if (slot - now > (int64_t)max_wait_ms) {
        res.status = RXNG_RESERVE_BUSY;
        res.wait_ms = clamp_u32(slot - now);
        goto rollback;
    }

    /* 0..30% deterministic-random jitter on top of the base spacing. */
    uint32_t rng = g->rng;
    rng ^= rng << 13;
    rng ^= rng >> 17;
    rng ^= rng << 5;
    g->rng = rng;
    uint32_t jitter =
        (uint32_t)((uint64_t)min_spacing_ms * (rng % 31) / 100);
    int64_t new_next = slot + (int64_t)min_spacing_ms + (int64_t)jitter;

    {
        sqlite3_stmt *us = prep(g->db,
            "UPDATE engine_state SET next_allowed_ms=?2 WHERE engine=?1");
        if (!us ||
            sqlite3_bind_text(us, 1, engine, -1, SQLITE_TRANSIENT) != SQLITE_OK ||
            sqlite3_bind_int64(us, 2, new_next) != SQLITE_OK ||
            sqlite3_step(us) != SQLITE_DONE) {
            if (us) sqlite3_finalize(us);
            goto rollback;
        }
        sqlite3_finalize(us);
    }
    {
        sqlite3_stmt *is = prep(g->db,
            "INSERT INTO engine_hits(engine, ts_ms) VALUES(?1, ?2)");
        if (!is ||
            sqlite3_bind_text(is, 1, engine, -1, SQLITE_TRANSIENT) != SQLITE_OK ||
            sqlite3_bind_int64(is, 2, slot) != SQLITE_OK ||
            sqlite3_step(is) != SQLITE_DONE) {
            if (is) sqlite3_finalize(is);
            goto rollback;
        }
        sqlite3_finalize(is);
    }
    if (exec_sql(g->db, "COMMIT") != 0) goto rollback;

    res.status = RXNG_RESERVE_OK;
    res.wait_ms = clamp_u32(slot - now);
    res.identity = clamp_u32(st.identity);
    goto out;

rollback:
    exec_sql(g->db, "ROLLBACK");
out:
    pthread_mutex_unlock(&g->mu);
    return res;
}

rxng_reserve_result_t rxng_guard_peek(rxng_guard_t *g, const char *engine,
                                       uint32_t busy_window_secs) {
    rxng_reserve_result_t res;
    memset(&res, 0, sizeof(res));
    res.status = RXNG_RESERVE_ERROR;
    if (!g || !engine) return res;

    struct state_row st;
    int64_t now = now_ms();
    int64_t busy_count = 0;

    pthread_mutex_lock(&g->mu);
    if (ensure_state(g->db, engine) == 0 &&
        load_state(g->db, engine, &st) == 0 &&
        hits_since(g->db, engine,
                   now - (int64_t)busy_window_secs * 1000,
                   &busy_count) == 0) {
        if (st.cooldown_until_ms > now) {
            res.status = RXNG_RESERVE_COOLDOWN;
            res.retry_after_ms = clamp_u32(st.cooldown_until_ms - now);
        } else {
            res.status = RXNG_RESERVE_OK;
        }
        res.identity = clamp_u32(st.identity);
        res.busy_count = clamp_u32(busy_count);
    }
    pthread_mutex_unlock(&g->mu);
    return res;
}

void rxng_guard_record_ok(rxng_guard_t *g, const char *engine, uint32_t identity) {
    if (!g || !engine) return;
    pthread_mutex_lock(&g->mu);
    if (ensure_state(g->db, engine) == 0) {
        sqlite3_stmt *st = prep(g->db,
            "UPDATE engine_state SET refusal_streak=0, identity=?2"
            " WHERE engine=?1");
        if (st &&
            sqlite3_bind_text(st, 1, engine, -1, SQLITE_TRANSIENT) == SQLITE_OK &&
            sqlite3_bind_int64(st, 2, (int64_t)identity) == SQLITE_OK)
            sqlite3_step(st);
        if (st) sqlite3_finalize(st);
    }
    pthread_mutex_unlock(&g->mu);
}

uint32_t rxng_guard_record_refusal(rxng_guard_t *g, const char *engine, int kind,
                                    uint32_t retry_after_secs) {
    if (!g || !engine) return 0;

    uint32_t cooldown = 0;
    int64_t now = now_ms();

    pthread_mutex_lock(&g->mu);
    if (exec_sql(g->db, "BEGIN IMMEDIATE") == 0) {
        struct state_row st;
        if (ensure_state(g->db, engine) == 0 &&
            load_state(g->db, engine, &st) == 0) {
            uint64_t streak = (uint64_t)st.refusal_streak + 1;
            uint64_t backoff;
            if (retry_after_secs > 0) {
                backoff = retry_after_secs < 30 ? 30 : retry_after_secs;
                if (backoff > 3600) backoff = 3600;
            } else if (kind == 1) {
                /* Transient 429s start at 30s so one blip cannot blind a batch. */
                uint64_t e = streak > 21 ? 21 : streak;
                backoff = 30ULL << (e - 1);
                if (backoff > 1800) backoff = 1800;
            } else if (kind == 2) {
                uint64_t e = streak > 21 ? 21 : streak;
                backoff = 180ULL << (e - 1);
                if (backoff > 3600) backoff = 3600;
            } else {
                backoff = 30;
            }
            cooldown = (uint32_t)backoff;

            sqlite3_stmt *us = prep(g->db,
                "UPDATE engine_state SET refusal_streak=?2, cooldown_until_ms=?3"
                " WHERE engine=?1");
            if (us &&
                sqlite3_bind_text(us, 1, engine, -1, SQLITE_TRANSIENT) == SQLITE_OK &&
                sqlite3_bind_int64(us, 2, (int64_t)streak) == SQLITE_OK &&
                sqlite3_bind_int64(us, 3, now + (int64_t)backoff * 1000) == SQLITE_OK &&
                sqlite3_step(us) == SQLITE_DONE) {
                sqlite3_finalize(us);
                /* A refusal invalidates all cached sessions for the engine. */
                sqlite3_stmt *ds = prep(g->db,
                    "DELETE FROM engine_sessions WHERE engine=?1");
                if (ds &&
                    sqlite3_bind_text(ds, 1, engine, -1, SQLITE_TRANSIENT) ==
                        SQLITE_OK)
                    sqlite3_step(ds);
                if (ds) sqlite3_finalize(ds);
            } else if (us) {
                sqlite3_finalize(us);
            }
        }
        exec_sql(g->db, "COMMIT");
    }
    pthread_mutex_unlock(&g->mu);
    return cooldown;
}

uint32_t rxng_guard_rotate_identity(rxng_guard_t *g, const char *engine,
                                     uint32_t refused_identity) {
    if (!g || !engine) return 0;
    uint32_t identity = 0;
    pthread_mutex_lock(&g->mu);
    if (ensure_state(g->db, engine) == 0) {
        sqlite3_stmt *st = prep(g->db,
            "UPDATE engine_state SET identity=(identity+1)%3"
            " WHERE engine=?1 AND identity=?2");
        int rotated = 0;
        if (st &&
            sqlite3_bind_text(st, 1, engine, -1, SQLITE_TRANSIENT) == SQLITE_OK &&
            sqlite3_bind_int64(st, 2, (int64_t)refused_identity) == SQLITE_OK &&
            sqlite3_step(st) == SQLITE_DONE)
            rotated = sqlite3_changes(g->db) > 0;
        if (st) sqlite3_finalize(st);

        if (rotated) {
            identity = (refused_identity + 1) % 3;
        } else {
            struct state_row srow;
            if (load_state(g->db, engine, &srow) == 0)
                identity = clamp_u32(srow.identity);
        }
    }
    pthread_mutex_unlock(&g->mu);
    return identity;
}

int rxng_guard_get_session(rxng_guard_t *g, const char *engine, const char *kind,
                           char *out_buf, size_t out_cap, size_t *out_len) {
    if (!g || !engine || !kind || !out_buf || out_cap == 0) return -1;
    int ret = 0;
    int64_t now = now_ms();
    pthread_mutex_lock(&g->mu);

    sqlite3_stmt *st = prep(g->db,
        "SELECT value, expires_ms FROM engine_sessions"
        " WHERE engine=?1 AND kind=?2");
    if (st &&
        sqlite3_bind_text(st, 1, engine, -1, SQLITE_TRANSIENT) == SQLITE_OK &&
        sqlite3_bind_text(st, 2, kind, -1, SQLITE_TRANSIENT) == SQLITE_OK &&
        sqlite3_step(st) == SQLITE_ROW) {
        if (sqlite3_column_int64(st, 1) > now) {
            const unsigned char *val = sqlite3_column_text(st, 0);
            size_t len = val ? strlen((const char *)val) : 0;
            char *tmp = malloc(len + 1);
            if (tmp) {
                if (val) memcpy(tmp, val, len);
                tmp[len] = '\0';
                size_t copy = len < out_cap - 1 ? len : out_cap - 1;
                memcpy(out_buf, tmp, copy);
                out_buf[copy] = '\0';
                if (out_len) *out_len = len;
                ret = 1;
                wipe_mem(tmp, len + 1);
                free(tmp);
            }
        } else {
            sqlite3_finalize(st);
            st = prep(g->db,
                "DELETE FROM engine_sessions WHERE engine=?1 AND kind=?2");
            if (st &&
                sqlite3_bind_text(st, 1, engine, -1, SQLITE_TRANSIENT) ==
                    SQLITE_OK &&
                sqlite3_bind_text(st, 2, kind, -1, SQLITE_TRANSIENT) == SQLITE_OK)
                sqlite3_step(st);
        }
    }
    if (st) sqlite3_finalize(st);
    pthread_mutex_unlock(&g->mu);
    return ret;
}

void rxng_guard_set_session(rxng_guard_t *g, const char *engine, const char *kind,
                            const char *value, size_t value_len, uint32_t ttl_secs) {
    if (!g || !engine || !kind || !value) return;
    if (value_len > INT_MAX) return;
    int64_t now = now_ms();
    pthread_mutex_lock(&g->mu);
    sqlite3_stmt *st = prep(g->db,
        "INSERT OR REPLACE INTO engine_sessions(engine, kind, value, expires_ms)"
        " VALUES(?1, ?2, ?3, ?4)");
    if (st &&
        sqlite3_bind_text(st, 1, engine, -1, SQLITE_TRANSIENT) == SQLITE_OK &&
        sqlite3_bind_text(st, 2, kind, -1, SQLITE_TRANSIENT) == SQLITE_OK &&
        sqlite3_bind_text(st, 3, value, (int)value_len, SQLITE_TRANSIENT) ==
            SQLITE_OK &&
        sqlite3_bind_int64(st, 4, now + (int64_t)ttl_secs * 1000) == SQLITE_OK)
        sqlite3_step(st);
    if (st) sqlite3_finalize(st);
    pthread_mutex_unlock(&g->mu);
}

void rxng_guard_forget_session(rxng_guard_t *g, const char *engine) {
    if (!g || !engine) return;
    pthread_mutex_lock(&g->mu);
    sqlite3_stmt *st = prep(g->db,
        "DELETE FROM engine_sessions WHERE engine=?1");
    if (st &&
        sqlite3_bind_text(st, 1, engine, -1, SQLITE_TRANSIENT) == SQLITE_OK)
        sqlite3_step(st);
    if (st) sqlite3_finalize(st);
    pthread_mutex_unlock(&g->mu);
}

/* Caller holds mu. Every 64th put purges expired cache rows. */
static void prune_if_due(rxng_guard_t *g, int64_t now) {
    if (++g->writes & 63) return;
    static const char *SQL[] = {
        "DELETE FROM query_cache WHERE expires_ms<=?1",
        "DELETE FROM relay_cache WHERE expires_ms<=?1",
    };
    for (size_t i = 0; i < sizeof(SQL) / sizeof(SQL[0]); ++i) {
        sqlite3_stmt *st = prep(g->db, SQL[i]);
        if (!st) continue;
        if (sqlite3_bind_int64(st, 1, now) == SQLITE_OK) sqlite3_step(st);
        sqlite3_finalize(st);
    }
}

int rxng_guard_cache_get(rxng_guard_t *g, const char *key,
                         uint8_t **out_payload, size_t *out_len) {
    if (!g || !key || !out_payload || !out_len) return 0;
    *out_payload = NULL;
    *out_len = 0;
    int ret = 0;
    int64_t now = now_ms();
    pthread_mutex_lock(&g->mu);

    sqlite3_stmt *st = prep(g->db,
        "SELECT payload, expires_ms FROM query_cache WHERE cache_key=?1");
    if (st &&
        sqlite3_bind_text(st, 1, key, -1, SQLITE_TRANSIENT) == SQLITE_OK &&
        sqlite3_step(st) == SQLITE_ROW) {
        if (sqlite3_column_int64(st, 1) > now) {
            const void *blob = sqlite3_column_blob(st, 0);
            size_t len = (size_t)sqlite3_column_bytes(st, 0);
            uint8_t *copy = malloc(len ? len : 1);
            if (copy) {
                if (len) memcpy(copy, blob, len);
                *out_payload = copy;
                *out_len = len;
                ret = 1;
            }
        } else {
            sqlite3_finalize(st);
            st = prep(g->db, "DELETE FROM query_cache WHERE cache_key=?1");
            if (st &&
                sqlite3_bind_text(st, 1, key, -1, SQLITE_TRANSIENT) == SQLITE_OK)
                sqlite3_step(st);
        }
    }
    if (st) sqlite3_finalize(st);
    pthread_mutex_unlock(&g->mu);
    return ret;
}

void rxng_guard_cache_put(rxng_guard_t *g, const char *key,
                          const uint8_t *payload, size_t payload_len,
                          uint32_t ttl_secs) {
    if (!g || !key || !payload) return;
    if (payload_len > INT_MAX) return;
    int64_t now = now_ms();
    pthread_mutex_lock(&g->mu);
    sqlite3_stmt *st = prep(g->db,
        "INSERT OR REPLACE INTO query_cache(cache_key, payload, expires_ms)"
        " VALUES(?1, ?2, ?3)");
    if (st &&
        sqlite3_bind_text(st, 1, key, -1, SQLITE_TRANSIENT) == SQLITE_OK) {
        if (payload_len > 0)
            sqlite3_bind_blob(st, 2, payload, (int)payload_len, SQLITE_TRANSIENT);
        else
            sqlite3_bind_zeroblob(st, 2, 0);
        if (sqlite3_bind_int64(st, 3, now + (int64_t)ttl_secs * 1000) == SQLITE_OK)
            sqlite3_step(st);
    }
    if (st) sqlite3_finalize(st);
    prune_if_due(g, now);
    pthread_mutex_unlock(&g->mu);
}

int rxng_guard_relay_get(rxng_guard_t *g, const char *key,
                         char *out_url, size_t out_cap, size_t *out_len) {
    if (!g || !key || !out_url || out_cap == 0) return -1;
    int ret = 0;
    int64_t now = now_ms();
    pthread_mutex_lock(&g->mu);

    sqlite3_stmt *st = prep(g->db,
        "SELECT url, expires_ms FROM relay_cache WHERE relay_key=?1");
    if (st &&
        sqlite3_bind_text(st, 1, key, -1, SQLITE_TRANSIENT) == SQLITE_OK &&
        sqlite3_step(st) == SQLITE_ROW) {
        if (sqlite3_column_int64(st, 1) > now) {
            const unsigned char *url = sqlite3_column_text(st, 0);
            size_t len = url ? strlen((const char *)url) : 0;
            char *tmp = malloc(len + 1);
            if (tmp) {
                if (url) memcpy(tmp, url, len);
                tmp[len] = '\0';
                size_t copy = len < out_cap - 1 ? len : out_cap - 1;
                memcpy(out_url, tmp, copy);
                out_url[copy] = '\0';
                if (out_len) *out_len = len;
                ret = 1;
                wipe_mem(tmp, len + 1);
                free(tmp);
            }
        } else {
            sqlite3_finalize(st);
            st = prep(g->db, "DELETE FROM relay_cache WHERE relay_key=?1");
            if (st &&
                sqlite3_bind_text(st, 1, key, -1, SQLITE_TRANSIENT) == SQLITE_OK)
                sqlite3_step(st);
        }
    }
    if (st) sqlite3_finalize(st);
    pthread_mutex_unlock(&g->mu);
    return ret;
}

void rxng_guard_relay_put(rxng_guard_t *g, const char *key,
                          const char *url, size_t url_len, uint32_t ttl_secs) {
    if (!g || !key || !url) return;
    if (url_len > INT_MAX) return;
    int64_t now = now_ms();
    pthread_mutex_lock(&g->mu);
    sqlite3_stmt *st = prep(g->db,
        "INSERT OR REPLACE INTO relay_cache(relay_key, url, expires_ms)"
        " VALUES(?1, ?2, ?3)");
    if (st &&
        sqlite3_bind_text(st, 1, key, -1, SQLITE_TRANSIENT) == SQLITE_OK &&
        sqlite3_bind_text(st, 2, url, (int)url_len, SQLITE_TRANSIENT) ==
            SQLITE_OK &&
        sqlite3_bind_int64(st, 3, now + (int64_t)ttl_secs * 1000) == SQLITE_OK)
        sqlite3_step(st);
    if (st) sqlite3_finalize(st);
    prune_if_due(g, now);
    pthread_mutex_unlock(&g->mu);
}

void rxng_guard_record_latency(rxng_guard_t *g, const char *engine, uint32_t elapsed_ms) {
    if (!g || !engine) return;
    pthread_mutex_lock(&g->mu);
    if (ensure_state(g->db, engine) == 0) {
        sqlite3_stmt *st = prep(g->db,
            "UPDATE engine_state SET ewma_ms="
            " CASE WHEN ewma_ms=0 THEN ?2 ELSE (ewma_ms*3 + ?2)/4 END"
            " WHERE engine=?1");
        if (st &&
            sqlite3_bind_text(st, 1, engine, -1, SQLITE_TRANSIENT) == SQLITE_OK &&
            sqlite3_bind_int64(st, 2, (int64_t)elapsed_ms) == SQLITE_OK)
            sqlite3_step(st);
        if (st) sqlite3_finalize(st);
    }
    pthread_mutex_unlock(&g->mu);
}

uint32_t rxng_guard_get_latency(rxng_guard_t *g, const char *engine) {
    if (!g || !engine) return 0;
    uint32_t latency = 0;
    pthread_mutex_lock(&g->mu);
    struct state_row st;
    if (load_state(g->db, engine, &st) == 0) latency = clamp_u32(st.ewma_ms);
    pthread_mutex_unlock(&g->mu);
    return latency;
}
