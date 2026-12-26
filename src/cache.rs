//! In-memory HTTP response cache, ported from `searx/cache.py`.
//!
//! Upstream configuration equivalents are `cache.ttl` (default 300 s) and
//! `cache.max_bytes` (default 8 MB); the cache is a bounded LRU with a TTL.

use std::collections::{BTreeMap, HashMap};
use std::hash::{BuildHasher, RandomState};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// Cached response payload (a clone of the parts engines look at).
///
/// Headers are shared: a hit clones the `Arc`, not every header pair.
#[derive(Debug, Clone)]
pub struct CachedResponse {
    pub status: u16,
    pub final_url: String,
    pub headers: Arc<BTreeMap<String, String>>,
    pub body: Arc<Vec<u8>>,
    /// `ETag` validator from the origin, kept for conditional revalidation.
    pub etag: Option<String>,
    /// `Last-Modified` validator from the origin, kept for revalidation.
    pub last_modified: Option<String>,
}

impl CachedResponse {
    /// Heap bytes this entry keeps alive, spare capacity included.
    fn cache_bytes(&self) -> usize {
        self.body.capacity()
            + self.final_url.capacity()
            + self.etag.as_ref().map_or(0, String::capacity)
            + self.last_modified.as_ref().map_or(0, String::capacity)
            + self
                .headers
                .iter()
                .map(|(name, value)| {
                    name.capacity() + value.capacity() + std::mem::size_of::<(String, String)>()
                })
                .sum::<usize>()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CacheStats {
    pub hit: u64,
    pub miss: u64,
    pub entries: usize,
    pub bytes: usize,
    pub error: u64,
}

type CacheKey = Arc<str>;

struct Entry {
    stored: Instant,
    touched: Instant,
    response: CachedResponse,
    size: usize,
    older: Option<CacheKey>,
    newer: Option<CacheKey>,
}

#[derive(Default)]
struct Inner {
    entries: HashMap<CacheKey, Entry>,
    oldest: Option<CacheKey>,
    newest: Option<CacheKey>,
    bytes: usize,
}

impl Inner {
    fn unlink(&mut self, older: Option<CacheKey>, newer: Option<CacheKey>) {
        if let Some(key) = &older {
            self.entries.get_mut(key).unwrap().newer = newer.clone();
        } else {
            self.oldest = newer.clone();
        }
        if let Some(key) = newer {
            self.entries.get_mut(&key).unwrap().older = older;
        } else {
            self.newest = older;
        }
    }

    fn link_newest(&mut self, key: &CacheKey) -> Option<CacheKey> {
        let previous = self.newest.replace(Arc::clone(key));
        if let Some(previous) = &previous {
            self.entries.get_mut(previous).unwrap().newer = Some(Arc::clone(key));
        } else {
            self.oldest = Some(Arc::clone(key));
        }
        previous
    }

    fn lookup(&mut self, key: &str, ttl: Option<Duration>) -> Option<CachedResponse> {
        let (stored_key, entry) = self.entries.get_key_value(key)?;
        if ttl.is_some_and(|ttl| entry.stored.elapsed() > ttl) {
            return None;
        }
        let response = entry.response.clone();
        if entry.newer.is_some() {
            let key = Arc::clone(stored_key);
            self.unlink(entry.older.clone(), entry.newer.clone());
            let older = self.link_newest(&key);
            let entry = self.entries.get_mut(&key).unwrap();
            entry.older = older;
            entry.newer = None;
        }
        self.entries.get_mut(key).unwrap().touched = Instant::now();
        Some(response)
    }

    fn remove(&mut self, key: &str) {
        if let Some(entry) = self.entries.remove(key) {
            self.unlink(entry.older, entry.newer);
            self.bytes -= entry.size;
        }
    }
}

const SHARDS: usize = 16;
const STALE_GRACE: Duration = Duration::from_secs(30);

pub(crate) enum Lookup {
    Fresh(CachedResponse),
    Stale(CachedResponse, Option<Instant>),
}

/// A TTL + LRU cache for engine responses.
pub struct ResponseCache {
    shards: Box<[Mutex<Inner>; SHARDS]>,
    hash: RandomState,
    used: AtomicUsize,
    ttl: Duration,
    max_bytes: usize,
    hit: AtomicU64,
    miss: AtomicU64,
    error: AtomicU64,
}

impl Default for ResponseCache {
    fn default() -> Self {
        Self::new(Duration::from_secs(300), 8 * 1024 * 1024)
    }
}

impl ResponseCache {
    pub fn new(ttl: Duration, max_bytes: usize) -> Self {
        Self {
            shards: Box::new(std::array::from_fn(|_| Mutex::default())),
            hash: RandomState::new(),
            used: AtomicUsize::new(0),
            ttl,
            max_bytes,
            hit: AtomicU64::new(0),
            miss: AtomicU64::new(0),
            error: AtomicU64::new(0),
        }
    }

    /// The cache key of a request: method + URL + body.
    pub fn key(method: &str, url: &str, body: &str) -> String {
        format!("{method} {url} {body}")
    }

    fn lock(&self, key: &str) -> std::sync::MutexGuard<'_, Inner> {
        self.shards[self.hash.hash_one(key) as usize % SHARDS]
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Return a fresh entry. An expired entry counts as a miss but stays
    /// stored so `get_with_stale` can revalidate it with the origin.
    pub fn get(&self, key: &str) -> Option<CachedResponse> {
        let response = self.lock(key).lookup(key, Some(self.ttl));
        let counter = if response.is_some() {
            &self.hit
        } else {
            &self.miss
        };
        counter.fetch_add(1, Ordering::Relaxed);
        response
    }

    /// Return the entry even when its TTL elapsed, for conditional
    /// revalidation. Counters stay untouched; callers decide how a stale
    /// lookup is counted.
    pub fn get_with_stale(&self, key: &str) -> Option<CachedResponse> {
        self.lock(key).lookup(key, None)
    }

    /// Extend the TTL of an existing entry after a 304 revalidation.
    /// Returns whether the entry was still stored.
    pub fn refresh(&self, key: &str) -> bool {
        let mut inner = self.lock(key);
        match inner.entries.get_mut(key) {
            Some(entry) => {
                entry.stored = Instant::now();
                true
            }
            None => false,
        }
    }

    pub fn set(&self, key: &str, response: CachedResponse) {
        let size = response.cache_bytes()
            + key.len()
            + std::mem::size_of::<Entry>()
            + std::mem::size_of::<CacheKey>();
        if size > self.max_bytes {
            self.error.fetch_add(1, Ordering::Relaxed);
            return;
        }
        let key: CacheKey = Arc::from(key);
        let mut inner = self.lock(&key);
        let previous = inner.bytes;
        inner.remove(&key);
        self.used
            .fetch_sub(previous - inner.bytes, Ordering::Relaxed);
        // Under pressure, prefer local eviction when this shard exceeds its share.
        loop {
            let used = self.used.load(Ordering::Relaxed);
            if used <= self.max_bytes - size {
                if self
                    .used
                    .compare_exchange_weak(used, used + size, Ordering::Relaxed, Ordering::Relaxed)
                    .is_ok()
                {
                    break;
                }
                continue;
            }
            if inner.bytes >= self.max_bytes.div_ceil(SHARDS).max(size)
                && self.max_bytes / SHARDS >= size
            {
                let oldest = inner.oldest.clone().unwrap();
                let before = inner.bytes;
                inner.remove(&oldest);
                self.used.fetch_sub(before - inner.bytes, Ordering::Relaxed);
            } else {
                drop(inner);
                self.insert_with_eviction(key, response, size);
                return;
            }
        }
        Self::insert(&mut inner, key, response, size);
    }

    fn insert_with_eviction(&self, key: CacheKey, response: CachedResponse, size: usize) {
        // Large entries may borrow space across shards. Always lock in index order.
        let mut shards = self
            .shards
            .each_ref()
            .map(|s| s.lock().unwrap_or_else(|p| p.into_inner()));
        let index = self.hash.hash_one(&key) as usize % SHARDS;
        shards[index].remove(&key);
        let mut used: usize = shards.iter().map(|s| s.bytes).sum();
        while used > self.max_bytes - size {
            let shard = shards
                .iter_mut()
                .filter(|s| s.oldest.is_some())
                .min_by_key(|s| s.entries[s.oldest.as_ref().unwrap()].touched)
                .unwrap();
            let oldest = shard.oldest.clone().unwrap();
            used -= shard.entries[&oldest].size;
            shard.remove(&oldest);
        }
        Self::insert(&mut shards[index], key, response, size);
        self.used.store(used + size, Ordering::Relaxed);
    }

    fn insert(inner: &mut Inner, key: CacheKey, response: CachedResponse, size: usize) {
        let older = inner.link_newest(&key);
        inner.bytes += size;
        inner.entries.insert(
            key,
            Entry {
                stored: Instant::now(),
                touched: Instant::now(),
                response,
                size,
                older,
                newer: None,
            },
        );
    }

    /// Drop every entry (used by tests and `/stats`).
    pub fn clear(&self) {
        for shard in self.shards.iter() {
            let mut inner = shard.lock().unwrap_or_else(|p| p.into_inner());
            self.used.fetch_sub(inner.bytes, Ordering::Relaxed);
            *inner = Inner::default();
        }
    }

    fn lookup(&self, key: &str) -> Option<Lookup> {
        let mut inner = self.lock(key);
        let stored = inner.entries.get(key)?.stored;
        let response = inner.lookup(key, None)?;
        if stored.elapsed() <= self.ttl {
            self.hit.fetch_add(1, Ordering::Relaxed);
            Some(Lookup::Fresh(response))
        } else {
            Some(Lookup::Stale(
                response,
                stored.checked_add(self.ttl.saturating_add(STALE_GRACE)),
            ))
        }
    }

    pub fn stats(&self) -> CacheStats {
        let entries = self
            .shards
            .iter()
            .map(|s| s.lock().unwrap_or_else(|p| p.into_inner()).entries.len())
            .sum();
        CacheStats {
            hit: self.hit.load(Ordering::Relaxed),
            miss: self.miss.load(Ordering::Relaxed),
            entries,
            bytes: self.used.load(Ordering::Relaxed),
            error: self.error.load(Ordering::Relaxed),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn response(body: &str) -> CachedResponse {
        CachedResponse {
            status: 200,
            final_url: "https://example.com/".into(),
            headers: Arc::new(BTreeMap::new()),
            body: std::sync::Arc::new(body.as_bytes().to_vec()),
            etag: None,
            last_modified: None,
        }
    }

    fn single_entry_bytes() -> usize {
        let cache = ResponseCache::default();
        cache.set("a", response("x"));
        cache.stats().bytes
    }

    #[test]
    fn concurrent_inserts_and_eviction_share_one_byte_budget() {
        let cache = ResponseCache::new(Duration::from_secs(60), 64 * 1024);
        std::thread::scope(|scope| {
            for worker in 0..8 {
                let cache = &cache;
                scope.spawn(move || {
                    for i in 0..500 {
                        let key = format!("{worker}-{i}");
                        cache.set(&key, response("concurrent"));
                        cache.get(&key);
                    }
                });
            }
        });
        let used: usize = cache.shards.iter().map(|s| s.lock().unwrap().bytes).sum();
        assert_eq!(used, cache.stats().bytes);
        assert!(used <= cache.max_bytes);
        assert!(
            cache
                .shards
                .iter()
                .all(|s| !s.lock().unwrap().entries.is_empty())
        );
    }

    #[test]
    fn stale_fallback_expires_before_validators_are_discarded() {
        let cache = ResponseCache::default();
        cache.set("k", response("ok"));
        assert!(matches!(cache.lookup("k"), Some(Lookup::Fresh(_))));
        cache.lock("k").entries.get_mut("k").unwrap().stored -= cache.ttl + Duration::from_secs(1);
        let Some(Lookup::Stale(_, Some(until))) = cache.lookup("k") else {
            panic!()
        };
        assert!(until > Instant::now());
        cache.lock("k").entries.get_mut("k").unwrap().stored -= STALE_GRACE;
        let Some(Lookup::Stale(_, Some(until))) = cache.lookup("k") else {
            panic!()
        };
        assert!(until < Instant::now());
    }

    #[test]
    fn stored_responses_are_returned() {
        let cache = ResponseCache::default();
        cache.set("GET https://example.com/ ", response("hello"));
        let cached = cache.get("GET https://example.com/ ").expect("cached");
        assert_eq!(cached.body.len(), 5);
        assert_eq!(cache.stats().hit, 1);
    }

    #[test]
    fn missing_keys_count_as_misses() {
        let cache = ResponseCache::default();
        assert!(cache.get("nope").is_none());
        assert_eq!(cache.stats().miss, 1);
    }

    #[test]
    fn expired_misses_do_not_promote_but_stale_lookups_do() {
        let ttl = Duration::from_secs(60);
        let cache = ResponseCache::new(ttl, 2 * single_entry_bytes());
        for key in ["a", "b"] {
            cache.set(key, response("x"));
            cache.lock(key).entries.get_mut(key).unwrap().stored -= ttl + Duration::from_secs(1);
        }
        assert!(cache.get("a").is_none());
        cache.set("c", response("x"));
        assert!(cache.get_with_stale("a").is_none());
        assert!(cache.get_with_stale("b").is_some());
        cache.set("d", response("x"));
        assert!(cache.get_with_stale("c").is_none());
        assert_eq!((cache.stats().hit, cache.stats().miss), (0, 1));
        assert!(cache.refresh("b"));
        assert!(cache.get("b").is_some());
    }

    #[test]
    fn the_cache_stays_within_its_size_budget() {
        let cache = ResponseCache::new(Duration::from_secs(60), 1024);
        for index in 0..50 {
            cache.set(&format!("key-{index}"), response(&"x".repeat(64)));
        }
        assert!(cache.stats().bytes <= 1024);
    }

    #[test]
    fn promotions_and_replacements_preserve_exact_eviction_order() {
        let budget = 4 * single_entry_bytes();
        let cache = ResponseCache::new(Duration::from_secs(60), budget);
        for key in ["a", "b", "c", "d"] {
            cache.set(key, response("x"));
        }
        for _ in 0..100 {
            for key in ["c", "a", "a"] {
                assert!(cache.get(key).is_some());
            }
        }
        cache.set("c", response("y"));
        for (key, evicted) in [("e", "b"), ("f", "d"), ("g", "a")] {
            cache.set(key, response("x"));
            assert!(cache.get(evicted).is_none());
            assert_eq!(cache.stats().entries, 4);
            assert_eq!(cache.stats().bytes, budget);
        }
        assert_eq!(cache.get("c").unwrap().body.as_slice(), b"y");
    }

    #[test]
    fn a_large_replacement_evicts_only_as_many_entries_as_needed() {
        let size = single_entry_bytes();
        let cache = ResponseCache::new(Duration::from_secs(60), 4 * size);
        for key in ["a", "b", "c", "d"] {
            cache.set(key, response("x"));
        }
        cache.set("d", response(&"x".repeat(2 * size + 1)));
        assert_eq!(cache.stats().bytes, 4 * size);
        assert_eq!(cache.stats().entries, 2);
        assert!(cache.get("c").is_some());
        assert!(cache.get("d").is_some());
        cache.clear();
        cache.set("e", response("x"));
        assert_eq!(cache.stats().bytes, size);
        assert!(cache.get("e").is_some());
    }

    #[test]
    fn unique_request_churn_keeps_only_active_locks() {
        let cache = Cache::default();
        let active = cache.request_lock("shared");
        for index in 0..10_000 {
            drop(cache.request_lock(&index.to_string()));
        }
        assert_eq!(cache.requests.lock().unwrap().len(), 1);
        let waiter = cache.request_lock("shared");
        assert!(Arc::ptr_eq(&active, &waiter));
        drop(active);
        assert!(Arc::ptr_eq(&waiter, &cache.request_lock("shared")));
        drop(waiter);
        assert!(cache.requests.lock().unwrap().is_empty());
    }

    #[test]
    fn oversized_responses_are_not_cached() {
        let cache = ResponseCache::new(Duration::from_secs(60), 16);
        cache.set("key", response(&"x".repeat(100)));
        assert!(cache.get("key").is_none());
    }

    #[test]
    fn expired_entries_are_kept_for_revalidation() {
        let cache = ResponseCache::new(Duration::from_millis(0), 1024);
        cache.set("key", response("x"));
        std::thread::sleep(Duration::from_millis(2));
        assert!(cache.get("key").is_none());
        let stale = cache.get_with_stale("key").expect("stale entry");
        assert_eq!(stale.body.as_slice(), b"x");
    }

    #[test]
    fn refresh_extends_the_ttl_of_an_entry() {
        let cache = ResponseCache::new(Duration::from_millis(200), 1024);
        cache.set("key", response("x"));
        std::thread::sleep(Duration::from_millis(250));
        assert!(cache.get("key").is_none());
        assert!(cache.refresh("key"));
        assert!(cache.get("key").is_some());
        assert!(!cache.refresh("missing"));
    }
}

/// A cache backend: in-process memory or an external Valkey / Redis server.
pub enum CacheBackend {
    Memory(ResponseCache),
    Valkey(ValkeyCache),
}

/// Cache facade used by the network layer and the HTTP handlers.
pub struct Cache {
    backend: CacheBackend,
    requests: Arc<RequestLocks>,
}

type RequestLocks = Mutex<HashMap<CacheKey, Weak<RequestLock>>>;

pub(crate) struct RequestLock {
    pub(crate) mutex: tokio::sync::Mutex<()>,
    cache_wait: Mutex<CacheWait>,
    key: CacheKey,
    requests: Arc<RequestLocks>,
}

impl Drop for RequestLock {
    fn drop(&mut self) {
        let mut requests = self
            .requests
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        // A new caller can replace the dead weak reference before this drop acquires the lock.
        if requests
            .get(&self.key)
            .is_some_and(|lock| std::ptr::eq(lock.as_ptr(), self))
        {
            requests.remove(&self.key);
        }
    }
}

#[derive(Default)]
struct CacheWait {
    elapsed: Duration,
    started: Option<tokio::time::Instant>,
}

impl RequestLock {
    fn wait_state(&self) -> std::sync::MutexGuard<'_, CacheWait> {
        self.cache_wait
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    pub(crate) fn cache_wait(&self) -> Duration {
        let wait = self.wait_state();
        wait.elapsed + wait.started.map_or(Duration::ZERO, |start| start.elapsed())
    }

    /// Tracks cache time while the caller holds this request's mutex.
    pub(crate) async fn track_cache_wait<T>(
        &self,
        operation: impl std::future::Future<Output = T>,
    ) -> T {
        struct Wait<'a>(&'a RequestLock);

        impl Drop for Wait<'_> {
            fn drop(&mut self) {
                let mut wait = self.0.wait_state();
                if let Some(start) = wait.started.take() {
                    wait.elapsed += start.elapsed();
                }
            }
        }

        self.wait_state().started = Some(tokio::time::Instant::now());
        let _wait = Wait(self);
        operation.await
    }
}

impl Default for Cache {
    fn default() -> Self {
        Self {
            backend: CacheBackend::Memory(ResponseCache::default()),
            requests: Arc::default(),
        }
    }
}

impl Cache {
    pub fn memory(ttl: Duration, max_bytes: usize) -> Self {
        Self {
            backend: CacheBackend::Memory(ResponseCache::new(ttl, max_bytes)),
            requests: Arc::default(),
        }
    }

    /// A Valkey / Redis backed cache (upstream valkey.url). The connection is
    /// opened on first use so the searcher can be built synchronously.
    pub fn valkey(url: &str, ttl: Duration) -> Self {
        Self {
            backend: CacheBackend::Valkey(ValkeyCache::new(url, ttl)),
            requests: Arc::default(),
        }
    }

    /// Coordinates concurrent misses until the last caller releases the lock.
    pub(crate) fn request_lock(&self, key: &str) -> Arc<RequestLock> {
        let mut requests = self
            .requests
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(lock) = requests.get(key).and_then(Weak::upgrade) {
            return lock;
        }
        let key: CacheKey = Arc::from(key);
        let lock = Arc::new(RequestLock {
            mutex: tokio::sync::Mutex::default(),
            cache_wait: Mutex::default(),
            key: Arc::clone(&key),
            requests: Arc::clone(&self.requests),
        });
        requests.insert(key, Arc::downgrade(&lock));
        lock
    }

    pub fn key(method: &str, url: &str, body: &str) -> String {
        ResponseCache::key(method, url, body)
    }

    /// Longest extra wait a caller behind a request lock may owe to the backend.
    pub(crate) fn request_cache_allowance(&self) -> Duration {
        match &self.backend {
            CacheBackend::Memory(_) => Duration::ZERO,
            // Two lookups and one write can run under the request lock.
            CacheBackend::Valkey(_) => CACHE_TIMEOUT * 3,
        }
    }

    pub async fn get(&self, key: &str) -> Option<CachedResponse> {
        match &self.backend {
            CacheBackend::Memory(cache) => cache.get(key),
            CacheBackend::Valkey(cache) => cache.get(key).await,
        }
    }

    pub(crate) fn while_refreshing(&self, key: &str) -> Option<CachedResponse> {
        let CacheBackend::Memory(cache) = &self.backend else {
            return None;
        };
        match cache.lookup(key)? {
            Lookup::Fresh(response) => Some(response),
            Lookup::Stale(response, Some(until)) if Instant::now() < until => Some(response),
            _ => None,
        }
    }

    pub(crate) async fn lookup(&self, key: &str) -> Option<Lookup> {
        match &self.backend {
            CacheBackend::Memory(cache) => cache.lookup(key),
            CacheBackend::Valkey(cache) => cache.get(key).await.map(Lookup::Fresh),
        }
    }

    pub async fn set(&self, key: &str, response: CachedResponse) {
        match &self.backend {
            CacheBackend::Memory(cache) => cache.set(key, response),
            CacheBackend::Valkey(cache) => cache.set(key, response).await,
        }
    }

    /// Like `get`, but an expired entry is also returned so its validators
    /// can be revalidated with a conditional request.
    pub async fn get_with_stale(&self, key: &str) -> Option<CachedResponse> {
        match &self.backend {
            CacheBackend::Memory(cache) => cache.get_with_stale(key),
            CacheBackend::Valkey(cache) => cache.get_with_stale(key).await,
        }
    }

    /// Extend the TTL of an existing entry after a 304 revalidation.
    /// Returns whether the entry was still stored.
    pub async fn refresh(&self, key: &str) -> bool {
        match &self.backend {
            CacheBackend::Memory(cache) => cache.refresh(key),
            CacheBackend::Valkey(cache) => cache.refresh(key).await,
        }
    }

    pub async fn clear(&self) {
        match &self.backend {
            CacheBackend::Memory(cache) => cache.clear(),
            CacheBackend::Valkey(cache) => cache.clear().await,
        }
    }

    pub fn stats(&self) -> CacheStats {
        match &self.backend {
            CacheBackend::Memory(cache) => cache.stats(),
            CacheBackend::Valkey(cache) => cache.stats(),
        }
    }
}

/// Namespace of the response-cache keys in Valkey / Redis.
///
/// Entries written before this prefix existed keep their own TTL and are not
/// shared with a namespaced instance.
const VALKEY_KEY_PREFIX: &str = "rustxng:cache:";

/// Longest wait for one backend exchange, connect included.
///
/// The cache is optional, so it gets its own budget instead of the caller's.
const CACHE_TIMEOUT: Duration = Duration::from_millis(250);

/// Consecutive failures after which the backend is skipped.
const BREAKER_THRESHOLD: u32 = 3;

/// How long an open breaker skips the backend before probing it again.
const BREAKER_COOLDOWN: Duration = Duration::from_secs(15);

/// Keeps a dead backend from costing every request a timeout.
#[derive(Default)]
struct Breaker {
    failures: u32,
    retry_at: Option<Instant>,
}

impl Breaker {
    fn is_open(&self, now: Instant) -> bool {
        self.retry_at.is_some_and(|retry_at| now < retry_at)
    }

    /// Whether to contact the backend; after a cooldown only one probe passes.
    fn admit(&mut self, now: Instant) -> bool {
        if self.is_open(now) {
            return false;
        }
        if self.retry_at.is_some() {
            self.retry_at = Some(now + BREAKER_COOLDOWN);
        }
        true
    }

    fn record(&mut self, succeeded: bool, now: Instant) {
        if succeeded {
            *self = Self::default();
            return;
        }
        self.failures = self.failures.saturating_add(1);
        if self.failures >= BREAKER_THRESHOLD {
            self.retry_at = Some(now + BREAKER_COOLDOWN);
        }
    }
}

/// Why a command produced no reply.
enum CommandError {
    /// The backend was not contacted: the breaker is open or it is busy.
    Skipped,
    Failed,
}

/// A cache stored in Valkey / Redis, like the upstream valkey cache backend.
pub struct ValkeyCache {
    url: String,
    connection: tokio::sync::Mutex<Option<ValkeyConnection>>,
    ttl: Duration,
    hit: AtomicU64,
    miss: AtomicU64,
    error: AtomicU64,
    breaker: Mutex<Breaker>,
}

impl ValkeyCache {
    pub fn new(url: &str, ttl: Duration) -> Self {
        Self {
            url: url.to_string(),
            connection: tokio::sync::Mutex::new(None),
            ttl,
            hit: AtomicU64::new(0),
            miss: AtomicU64::new(0),
            error: AtomicU64::new(0),
            breaker: Mutex::default(),
        }
    }

    fn breaker(&self) -> std::sync::MutexGuard<'_, Breaker> {
        self.breaker
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    async fn raw_command(&self, args: &[&str]) -> Result<ValkeyReply, CommandError> {
        if self.breaker().is_open(Instant::now()) {
            return Err(CommandError::Skipped);
        }
        // Waiting for the shared connection says nothing about backend health.
        let deadline = tokio::time::Instant::now() + CACHE_TIMEOUT;
        let Ok(mut pooled) = tokio::time::timeout_at(deadline, self.connection.lock()).await else {
            return Err(CommandError::Skipped);
        };
        if tokio::time::Instant::now() >= deadline || !self.breaker().admit(Instant::now()) {
            return Err(CommandError::Skipped);
        }
        let exchange = async {
            // Cancellation must discard the connection.
            let mut connection = match pooled.take() {
                Some(connection) => connection,
                None => ValkeyConnection::connect(&self.url).await?,
            };
            let response = connection.command(args).await?;
            *pooled = Some(connection);
            Ok::<_, String>(response)
        };
        let outcome = tokio::time::timeout_at(deadline, exchange)
            .await
            .unwrap_or_else(|_| Err("cache: timed out".into()));
        self.breaker().record(outcome.is_ok(), Instant::now());
        outcome.map_err(|error| {
            tracing::debug!(%error, "cache command failed");
            CommandError::Failed
        })
    }

    async fn command(&self, args: &[&str]) -> Result<Option<String>, CommandError> {
        Ok(flatten_reply(self.raw_command(args).await?))
    }

    /// Prefix of every key this backend owns. `clear` scans only this
    /// namespace, so a shared Valkey database keeps the entries of other
    /// applications and of older RustXNG versions intact.
    fn namespaced(key: &str) -> String {
        format!("{VALKEY_KEY_PREFIX}{key}")
    }

    pub async fn get(&self, key: &str) -> Option<CachedResponse> {
        let key = Self::namespaced(key);
        match self.command(&["GET", &key]).await {
            Ok(Some(payload)) => match decode_response(&payload) {
                Some(response) => {
                    self.hit.fetch_add(1, Ordering::Relaxed);
                    Some(response)
                }
                None => {
                    self.error.fetch_add(1, Ordering::Relaxed);
                    self.miss.fetch_add(1, Ordering::Relaxed);
                    None
                }
            },
            Ok(None) => {
                self.miss.fetch_add(1, Ordering::Relaxed);
                None
            }
            Err(failure) => {
                if matches!(failure, CommandError::Failed) {
                    self.error.fetch_add(1, Ordering::Relaxed);
                }
                self.miss.fetch_add(1, Ordering::Relaxed);
                None
            }
        }
    }

    pub async fn set(&self, key: &str, response: CachedResponse) {
        let Some(payload) = encode_response(&response) else {
            self.error.fetch_add(1, Ordering::Relaxed);
            return;
        };
        let ttl = self.ttl.as_secs().max(1).to_string();
        let key = Self::namespaced(key);
        if matches!(
            self.command(&["SET", &key, &payload, "EX", &ttl]).await,
            Err(CommandError::Failed)
        ) {
            self.error.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Return the entry even when its TTL elapsed. Valkey enforces the TTL
    /// server side and drops expired values, so this matches `get` without
    /// touching the hit/miss counters.
    pub async fn get_with_stale(&self, key: &str) -> Option<CachedResponse> {
        let key = Self::namespaced(key);
        match self.command(&["GET", &key]).await {
            Ok(Some(payload)) => decode_response(&payload),
            _ => None,
        }
    }

    /// Extend the TTL of an existing entry after a 304 revalidation.
    pub async fn refresh(&self, key: &str) -> bool {
        let ttl = self.ttl.as_secs().max(1).to_string();
        let key = Self::namespaced(key);
        matches!(
            self.command(&["EXPIRE", &key, &ttl]).await,
            Ok(Some(reply)) if reply == "1"
        )
    }

    /// Drop every entry of this namespace.
    ///
    /// Uses `SCAN` instead of `KEYS`: a large shared database must not be
    /// blocked server side by one administrative call.
    pub async fn clear(&self) {
        let pattern = format!("{VALKEY_KEY_PREFIX}*");
        let mut cursor = "0".to_string();
        loop {
            let reply = match self
                .raw_command(&["SCAN", &cursor, "MATCH", &pattern, "COUNT", "256"])
                .await
            {
                Ok(reply) => reply,
                Err(_) => return,
            };
            let ValkeyReply::Array(items) = reply else {
                return;
            };
            let mut items = items.into_iter();
            cursor = match items.next() {
                Some(ValkeyReply::Bulk(Some(value))) | Some(ValkeyReply::Simple(value)) => value,
                _ => return,
            };
            let keys: Vec<String> = match items.next() {
                Some(ValkeyReply::Array(keys)) => keys
                    .into_iter()
                    .filter_map(|item| match item {
                        ValkeyReply::Bulk(Some(value)) | ValkeyReply::Simple(value) => Some(value),
                        _ => None,
                    })
                    .collect(),
                _ => Vec::new(),
            };
            if !keys.is_empty() {
                let mut args = vec!["DEL"];
                args.extend(keys.iter().map(String::as_str));
                if self.raw_command(&args).await.is_err() {
                    return;
                }
            }
            if cursor == "0" {
                return;
            }
        }
    }

    pub fn stats(&self) -> CacheStats {
        CacheStats {
            hit: self.hit.load(Ordering::Relaxed),
            miss: self.miss.load(Ordering::Relaxed),
            // The namespace lives on a shared server whose entries expire and
            // are overwritten server side, so a client-side live count can only
            // drift; only the memory backend reports `entries` and `bytes`.
            entries: 0,
            bytes: 0,
            error: self.error.load(Ordering::Relaxed),
        }
    }
}

/// Encode a cached response as JSON with a base64 body.
fn encode_response(response: &CachedResponse) -> Option<String> {
    use base64::Engine as _;
    let document = serde_json::json!({
        "status": response.status,
        "final_url": response.final_url,
        "headers": response.headers.as_ref(),
        "body": base64::engine::general_purpose::STANDARD.encode(response.body.as_slice()),
        // Optional validators. Older payloads omit both keys and older
        // decoders ignore them, so the format stays compatible in both
        // directions.
        "etag": response.etag,
        "last_modified": response.last_modified,
    });
    serde_json::to_string(&document).ok()
}

/// Decode the payload written by encode_response.
fn decode_response(payload: &str) -> Option<CachedResponse> {
    use base64::Engine as _;
    let document: serde_json::Value = serde_json::from_str(payload).ok()?;
    let body = document.get("body").and_then(|value| value.as_str())?;
    let body = base64::engine::general_purpose::STANDARD
        .decode(body)
        .ok()?;
    let headers = document
        .get("headers")
        .and_then(|value| value.as_object())
        .map(|object| {
            object
                .iter()
                .filter_map(|(key, value)| {
                    value.as_str().map(|value| (key.clone(), value.to_string()))
                })
                .collect::<BTreeMap<String, String>>()
        })
        .unwrap_or_default();
    Some(CachedResponse {
        status: document.get("status").and_then(|value| value.as_u64())? as u16,
        final_url: document
            .get("final_url")
            .and_then(|value| value.as_str())
            .unwrap_or_default()
            .to_string(),
        headers: Arc::new(headers),
        body: std::sync::Arc::new(body),
        etag: document
            .get("etag")
            .and_then(|value| value.as_str())
            .map(str::to_string),
        last_modified: document
            .get("last_modified")
            .and_then(|value| value.as_str())
            .map(str::to_string),
    })
}

/// Upper bound on one RESP bulk argument this process reads.
///
/// A peer names the length in the header, so without a bound a single line
/// such as `$999999999999\r\n` makes the reader reserve that many bytes
/// before a payload ever arrives. Cached documents are capped well below this.
pub(crate) const MAX_BULK_LENGTH: usize = 64 * 1024 * 1024;

/// Upper bound on the RESP array nesting a reply may ask for.
pub(crate) const MAX_REPLY_DEPTH: usize = 8;

/// Upper bound on one RESP header line — the type byte, digits and CRLF
/// are all a header needs; a longer line is a peer trying to grow memory.
pub(crate) const MAX_LINE_LENGTH: usize = 16 * 1024;

/// Total bytes one reply may occupy on the wire across every nested bulk
/// and element: per-item caps alone let a `*N` array ask for N separate
/// 64 MiB bulks, so the reply as a whole is budgeted too.
pub(crate) const MAX_REPLY_TOTAL: usize = MAX_BULK_LENGTH;

/// One parsed RESP length or count header, checked against `limit`.
///
/// The header is untrusted: it is a decimal integer the peer chooses. A value
/// that does not parse, is negative, or is larger than `limit` fails the read
/// instead of being turned into an allocation.
pub(crate) fn bounded_resp_length(header: &str, limit: usize) -> Result<usize, String> {
    let value: i64 = header
        .parse()
        .map_err(|_| format!("resp: {header:?} is not a length"))?;
    if value < 0 {
        return Err(format!("resp: negative length {value}"));
    }
    let length = usize::try_from(value).map_err(|_| format!("resp: length {value} overflows"))?;
    if length > limit {
        return Err(format!(
            "resp: length {length} exceeds the {limit} byte limit"
        ));
    }
    Ok(length)
}

/// Encode a RESP array command from string arguments.
pub(crate) fn encode_resp_command(args: &[&str]) -> String {
    let mut request = format!("*{}\r\n", args.len());
    for argument in args {
        request.push_str(&format!("${}\r\n{}\r\n", argument.len(), argument));
    }
    request
}

/// Charge `cost` wire bytes against a reply budget, failing if exceeded.
pub(crate) fn charge_resp_budget(
    budget: &mut usize,
    cost: usize,
    label: &str,
) -> Result<(), String> {
    *budget = budget
        .checked_sub(cost)
        .ok_or_else(|| format!("{label}: reply larger than {MAX_REPLY_TOTAL} bytes"))?;
    Ok(())
}

/// Validate one RESP header line, charge it against `budget`, and split its marker and payload.
pub(crate) fn parse_resp_header_line<'a>(
    line: &'a str,
    budget: &mut usize,
    label: &str,
) -> Result<(char, &'a str), String> {
    if line.is_empty() {
        return Err(format!("{label}: connection closed"));
    }
    if !line.ends_with('\n') {
        return Err(format!(
            "{label}: header line longer than {MAX_LINE_LENGTH}"
        ));
    }
    charge_resp_budget(budget, line.len(), label)?;
    let mut chars = line.chars();
    let marker = chars.next().unwrap_or(' ');
    Ok((marker, chars.as_str().trim_end()))
}

/// A tiny RESP client over a Tokio stream.
struct ValkeyConnection {
    reader: tokio::io::BufReader<tokio::net::tcp::OwnedReadHalf>,
    writer: tokio::net::tcp::OwnedWriteHalf,
    /// Remaining wire bytes the reply being read may still claim; each
    /// command resets it so one runaway reply cannot exhaust memory.
    reply_budget: usize,
}

impl ValkeyConnection {
    async fn connect(url: &str) -> Result<Self, String> {
        let rest = url
            .strip_prefix("redis://")
            .or_else(|| url.strip_prefix("valkey://"))
            .ok_or_else(|| format!("unsupported cache url: {url}"))?;
        let (authority, database) = match rest.split_once('/') {
            Some((authority, database)) => (authority, database.parse::<i64>().unwrap_or(0)),
            None => (rest, 0),
        };
        let (host, port) = match authority.rsplit_once(':') {
            Some((host, port)) => (host.to_string(), port.parse::<u16>().unwrap_or(6379)),
            None => (authority.to_string(), 6379),
        };
        let stream = tokio::net::TcpStream::connect((host.as_str(), port))
            .await
            .map_err(|error| format!("cache: cannot connect to {host}:{port}: {error}"))?;
        let (reader, writer) = stream.into_split();
        let mut connection = Self {
            reader: tokio::io::BufReader::new(reader),
            writer,
            reply_budget: MAX_REPLY_TOTAL,
        };
        if database != 0 {
            let database = database.to_string();
            connection.command(&["SELECT", &database]).await?;
        }
        Ok(connection)
    }

    /// Run one command and return its raw reply.
    async fn command(&mut self, args: &[&str]) -> Result<ValkeyReply, String> {
        use tokio::io::AsyncWriteExt as _;
        let request = encode_resp_command(args);
        self.writer
            .write_all(request.as_bytes())
            .await
            .map_err(|error| error.to_string())?;
        self.writer
            .flush()
            .await
            .map_err(|error| error.to_string())?;
        self.reply_budget = MAX_REPLY_TOTAL;
        self.read_reply(0).await
    }

    /// Charge `cost` wire bytes against the current reply's budget.
    fn charge_reply(&mut self, cost: usize) -> Result<(), String> {
        charge_resp_budget(&mut self.reply_budget, cost, "cache")
    }

    fn read_reply(
        &mut self,
        depth: usize,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<ValkeyReply, String>> + Send + '_>>
    {
        Box::pin(self.read_reply_inner(depth))
    }

    async fn read_reply_inner(&mut self, depth: usize) -> Result<ValkeyReply, String> {
        use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _};
        if depth > MAX_REPLY_DEPTH {
            return Err(format!("resp: reply nested deeper than {MAX_REPLY_DEPTH}"));
        }
        let mut line = String::new();
        (&mut self.reader)
            .take(MAX_LINE_LENGTH as u64)
            .read_line(&mut line)
            .await
            .map_err(|error| error.to_string())?;
        let (marker, rest) = parse_resp_header_line(&line, &mut self.reply_budget, "cache")?;
        let rest = rest.to_string();
        Ok(match marker {
            '+' => ValkeyReply::Simple(rest),
            '-' => return Err(format!("cache: {rest}")),
            ':' => ValkeyReply::Integer(rest.parse().unwrap_or(0)),
            '$' => {
                let Some(length) = resp_bulk_length(&rest)? else {
                    return Ok(ValkeyReply::Nil);
                };
                self.charge_reply(length)?;
                let mut buffer = vec![0u8; length + 2];
                self.reader
                    .read_exact(&mut buffer)
                    .await
                    .map_err(|error| error.to_string())?;
                buffer.truncate(length);
                ValkeyReply::Bulk(Some(String::from_utf8_lossy(&buffer).to_string()))
            }
            '*' => {
                let count = resp_element_count(&rest)?;
                self.charge_reply(count)?;
                let mut items = Vec::new();
                for _ in 0..count {
                    items.push(self.read_reply(depth + 1).await?);
                }
                ValkeyReply::Array(items)
            }
            _ => ValkeyReply::Nil,
        })
    }
}

/// The byte length of one bulk reply, or `None` for the RESP nil bulk.
pub(crate) fn resp_bulk_length(header: &str) -> Result<Option<usize>, String> {
    if header.starts_with('-') {
        return Ok(None);
    }
    bounded_resp_length(header, MAX_BULK_LENGTH).map(Some)
}

/// The element count of one array reply header.
pub(crate) fn resp_element_count(header: &str) -> Result<usize, String> {
    // A negative count is the RESP nil array, which carries no elements.
    if header.starts_with('-') {
        return Ok(0);
    }
    // One element is at least three bytes on the wire, so the bulk limit also
    // caps how many elements a reply may claim.
    bounded_resp_length(header, MAX_BULK_LENGTH / 3)
}

enum ValkeyReply {
    Simple(String),
    Bulk(Option<String>),
    Integer(i64),
    Array(Vec<ValkeyReply>),
    Nil,
}

/// Collapse a reply to the textual form the cache treats as a value.
///
/// Multibulk replies (the `*` array form) join their scalar items with a
/// newline, which is what the key listing helpers expect.
fn flatten_reply(reply: ValkeyReply) -> Option<String> {
    match reply {
        ValkeyReply::Bulk(value) => value,
        ValkeyReply::Simple(value) => Some(value),
        ValkeyReply::Integer(value) => Some(value.to_string()),
        ValkeyReply::Nil => None,
        ValkeyReply::Array(items) => Some(
            items
                .into_iter()
                .filter_map(|item| match item {
                    ValkeyReply::Bulk(Some(value)) | ValkeyReply::Simple(value) => Some(value),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n"),
        ),
    }
}

#[cfg(test)]
mod valkey_tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};

    async fn read_command(reader: &mut tokio::io::BufReader<tokio::net::TcpStream>) -> Vec<String> {
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        let count: usize = line[1..].trim().parse().unwrap();
        let mut command = Vec::new();
        for _ in 0..count {
            line.clear();
            reader.read_line(&mut line).await.unwrap();
            let length: usize = line[1..].trim().parse().unwrap();
            let mut argument = vec![0; length + 2];
            reader.read_exact(&mut argument).await.unwrap();
            argument.truncate(length);
            command.push(String::from_utf8(argument).unwrap());
        }
        command
    }

    #[test]
    fn resp_lengths_are_bounded_before_anything_is_allocated() {
        assert_eq!(bounded_resp_length("12", 1024).unwrap(), 12);
        assert_eq!(bounded_resp_length("0", 1024).unwrap(), 0);
        // The reported abort: a header alone must not buy an allocation.
        assert!(bounded_resp_length("999999999999", 1024).is_err());
        assert!(bounded_resp_length("-5", 1024).is_err());
        assert!(bounded_resp_length("1e9", 1024).is_err());
        assert!(bounded_resp_length("", 1024).is_err());
        assert!(bounded_resp_length("9223372036854775808", usize::MAX).is_err());
    }

    #[tokio::test]
    async fn an_oversized_bulk_header_fails_the_read_instead_of_allocating() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("redis://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = tokio::io::BufReader::new(stream);
            assert_eq!(
                read_command(&mut stream).await,
                ["GET", "rustxng:cache:key"]
            );
            stream
                .get_mut()
                .write_all(
                    b"$999999999999
",
                )
                .await
                .unwrap();
            // The client must hang up instead of waiting for the payload.
            let mut rest = Vec::new();
            let _ = stream.read_to_end(&mut rest).await;
        });
        let cache = Cache::valkey(&url, Duration::from_secs(60));
        assert!(cache.get("key").await.is_none());
        server.await.unwrap();
        assert_eq!(cache.stats().error, 1);
    }

    #[tokio::test]
    async fn a_multibyte_reply_marker_does_not_panic() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("redis://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = tokio::io::BufReader::new(stream);
            assert_eq!(
                read_command(&mut stream).await,
                ["GET", "rustxng:cache:key"]
            );
            // U+05E0 is encoded as d7 a0; with LF this is the fuzz crash input.
            stream
                .get_mut()
                .write_all("\u{05e0}\n".as_bytes())
                .await
                .unwrap();
        });
        let cache = Cache::valkey(&url, Duration::from_secs(60));
        assert!(cache.get("key").await.is_none());
        server.await.unwrap();
        assert_eq!(cache.stats().miss, 1);
    }

    #[tokio::test]
    async fn a_deeply_nested_reply_fails_the_read() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("redis://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = tokio::io::BufReader::new(stream);
            assert_eq!(
                read_command(&mut stream).await,
                ["GET", "rustxng:cache:key"]
            );
            let mut nested = String::new();
            for _ in 0..MAX_REPLY_DEPTH + 2 {
                nested.push_str(
                    "*1
",
                );
            }
            stream.get_mut().write_all(nested.as_bytes()).await.unwrap();
            let mut rest = Vec::new();
            let _ = stream.read_to_end(&mut rest).await;
        });
        let cache = Cache::valkey(&url, Duration::from_secs(60));
        assert!(cache.get("key").await.is_none());
        server.await.unwrap();
        assert_eq!(cache.stats().error, 1);
    }

    #[tokio::test]
    async fn cancelled_commands_do_not_reuse_pending_replies() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("redis://{}", listener.local_addr().unwrap());
        let (requested, received) = tokio::sync::oneshot::channel();
        let (resume, cancelled) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut first = tokio::io::BufReader::new(stream);
            assert_eq!(
                read_command(&mut first).await,
                ["GET", "rustxng:cache:first"]
            );
            requested.send(()).unwrap();
            cancelled.await.unwrap();
            let payload =
                r#"{"status":200,"final_url":"https://first.invalid/","body":"Zmlyc3Q="}"#;
            let _ = first
                .get_mut()
                .write_all(format!("${}\r\n{payload}\r\n", payload.len()).as_bytes())
                .await;

            let (stream, _) = listener.accept().await.unwrap();
            let mut second = tokio::io::BufReader::new(stream);
            assert_eq!(
                read_command(&mut second).await,
                ["GET", "rustxng:cache:second"]
            );
            let payload =
                r#"{"status":200,"final_url":"https://second.invalid/","body":"c2Vjb25k"}"#;
            second
                .get_mut()
                .write_all(format!("${}\r\n{payload}\r\n", payload.len()).as_bytes())
                .await
                .unwrap();
        });
        let cache = std::sync::Arc::new(Cache::valkey(&url, Duration::from_secs(60)));
        let first_cache = std::sync::Arc::clone(&cache);
        let first = tokio::spawn(async move { first_cache.get("first").await });
        received.await.unwrap();
        first.abort();
        assert!(first.await.unwrap_err().is_cancelled());
        resume.send(()).unwrap();
        let response = tokio::time::timeout(Duration::from_secs(2), cache.get("second"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(response.body.as_slice(), b"second");
        assert_eq!(response.final_url, "https://second.invalid/");
        server.await.unwrap();
    }

    #[test]
    fn the_breaker_opens_after_repeated_failures_and_probes_once() {
        let start = Instant::now();
        let mut breaker = Breaker::default();
        for _ in 0..BREAKER_THRESHOLD - 1 {
            breaker.record(false, start);
        }
        assert!(breaker.admit(start), "below the threshold");
        breaker.record(false, start);
        assert!(!breaker.admit(start));
        let later = start + BREAKER_COOLDOWN;
        assert!(breaker.admit(later), "one probe after the cooldown");
        assert!(!breaker.admit(later), "only one probe at a time");
        breaker.record(true, later);
        assert!(breaker.admit(later));
    }

    #[tokio::test]
    async fn a_dead_backend_is_skipped_after_repeated_timeouts() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("redis://{}", listener.local_addr().unwrap());
        let cache = Cache::valkey(&url, Duration::from_secs(60));
        for _ in 0..BREAKER_THRESHOLD {
            assert!(cache.get("key").await.is_none());
        }
        let started = Instant::now();
        for _ in 0..20 {
            assert!(cache.get("key").await.is_none());
        }
        assert!(started.elapsed() < CACHE_TIMEOUT);
        assert_eq!(cache.stats().error, u64::from(BREAKER_THRESHOLD));
    }

    #[tokio::test]
    async fn connection_queue_and_exchange_share_one_command_deadline() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let cache = ValkeyCache::new(
            &format!("redis://{}", listener.local_addr().unwrap()),
            Duration::from_secs(60),
        );
        let guard = cache.connection.lock().await;
        let started = Instant::now();
        let (response, _) = tokio::join!(cache.get("queued"), async {
            tokio::time::sleep(Duration::from_millis(170)).await;
            drop(guard);
        });
        assert!(response.is_none());
        assert_eq!(cache.error.load(Ordering::Relaxed), 1);
        assert!(
            started.elapsed() < Duration::from_millis(365),
            "{:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn a_hung_cache_never_spends_the_fetch_budget() {
        use crate::engine::EngineRequest;
        use crate::network::Network;
        use axum::{Router, routing::get};

        let http = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", http.local_addr().unwrap());
        let http_server = tokio::spawn(async move {
            axum::serve(
                http,
                Router::new().route("/", get(|| async { "fresh response" })),
            )
            .await
            .unwrap();
        });
        let mut settings = crate::settings::Settings::defaults();
        let mut engine = crate::settings::EngineConfig::new("fixture", "mwmbl", "", &["general"]);
        engine.base_url = Some(url.clone());
        settings.engines = vec![engine];
        let network = Network::from_settings(&settings).unwrap();
        for stall_write in [false, true] {
            let redis = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let cache = Cache::valkey(
                &format!("redis://{}", redis.local_addr().unwrap()),
                Duration::from_secs(60),
            );
            let server = tokio::spawn(async move {
                let (stream, _) = redis.accept().await.unwrap();
                let mut stream = tokio::io::BufReader::new(stream);
                assert_eq!(read_command(&mut stream).await[0], "GET");
                if stall_write {
                    // Three lookups miss before the response is written back.
                    for _ in 0..2 {
                        stream.get_mut().write_all(b"$-1\r\n").await.unwrap();
                        assert_eq!(read_command(&mut stream).await[0], "GET");
                    }
                    stream.get_mut().write_all(b"$-1\r\n").await.unwrap();
                    assert_eq!(read_command(&mut stream).await[0], "SET");
                }
                std::future::pending::<()>().await;
            });
            // The fetch budget is shorter than one cache timeout.
            let response = tokio::time::timeout(
                Duration::from_secs(2),
                network.fetch(
                    EngineRequest::get(&url),
                    Duration::from_millis(100),
                    Some(&cache),
                    None,
                ),
            )
            .await;
            server.abort();
            assert_eq!(
                response.unwrap().unwrap().text(),
                "fresh response",
                "stall_write={stall_write}"
            );
        }
        http_server.abort();
    }

    #[test]
    fn responses_round_trip_through_the_valkey_payload() {
        let response = CachedResponse {
            status: 200,
            final_url: "https://example.test/".into(),
            headers: Arc::new(
                [("content-type".to_string(), "text/html".to_string())]
                    .into_iter()
                    .collect(),
            ),
            body: std::sync::Arc::new(b"hello".to_vec()),
            etag: Some("\"v1\"".into()),
            last_modified: Some("Thu, 01 Jan 2026 00:00:00 GMT".into()),
        };
        let payload = encode_response(&response).expect("encode");
        let decoded = decode_response(&payload).expect("decode");
        assert_eq!(decoded.status, 200);
        assert_eq!(decoded.final_url, "https://example.test/");
        assert_eq!(decoded.body.as_slice(), b"hello");
        assert_eq!(
            decoded.headers.get("content-type").map(String::as_str),
            Some("text/html")
        );
        assert_eq!(decoded.etag.as_deref(), Some("\"v1\""));
        assert_eq!(
            decoded.last_modified.as_deref(),
            Some("Thu, 01 Jan 2026 00:00:00 GMT")
        );
    }

    #[test]
    fn payloads_without_validators_decode_for_compatibility() {
        // A payload written before the validators were stored.
        let payload = r#"{"status":200,"final_url":"https://example.test/","body":"aGVsbG8="}"#;
        let decoded = decode_response(payload).expect("decode");
        assert_eq!(decoded.body.as_slice(), b"hello");
        assert!(decoded.etag.is_none());
        assert!(decoded.last_modified.is_none());
    }

    #[tokio::test]
    async fn valkey_get_with_stale_returns_the_entry_without_counting() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("redis://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = tokio::io::BufReader::new(stream);
            assert_eq!(
                read_command(&mut stream).await,
                ["GET", "rustxng:cache:key"]
            );
            let payload = r#"{"status":200,"final_url":"https://example.test/","body":"aGVsbG8=","etag":"\"v1\""}"#;
            stream
                .get_mut()
                .write_all(format!("${}\r\n{payload}\r\n", payload.len()).as_bytes())
                .await
                .unwrap();
        });
        let cache = Cache::valkey(&url, Duration::from_secs(60));
        let stale = cache.get_with_stale("key").await.expect("entry");
        assert_eq!(stale.body.as_slice(), b"hello");
        assert_eq!(stale.etag.as_deref(), Some("\"v1\""));
        assert_eq!(cache.stats().hit, 0);
        assert_eq!(cache.stats().miss, 0);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn clear_scans_the_whole_namespace_and_deletes_each_page() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("redis://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = tokio::io::BufReader::new(stream);
            // First page: the server returns a non-zero cursor, so the
            // client has to keep scanning.
            assert_eq!(
                read_command(&mut stream).await,
                ["SCAN", "0", "MATCH", "rustxng:cache:*", "COUNT", "256"]
            );
            stream
                .get_mut()
                .write_all(b"*2\r\n$1\r\n7\r\n*1\r\n$15\r\nrustxng:cache:a\r\n")
                .await
                .unwrap();
            assert_eq!(read_command(&mut stream).await, ["DEL", "rustxng:cache:a"]);
            stream.get_mut().write_all(b":1\r\n").await.unwrap();
            assert_eq!(
                read_command(&mut stream).await,
                ["SCAN", "7", "MATCH", "rustxng:cache:*", "COUNT", "256"]
            );
            stream
                .get_mut()
                .write_all(b"*2\r\n$1\r\n0\r\n*1\r\n$15\r\nrustxng:cache:b\r\n")
                .await
                .unwrap();
            assert_eq!(read_command(&mut stream).await, ["DEL", "rustxng:cache:b"]);
            stream.get_mut().write_all(b":1\r\n").await.unwrap();
        });
        let cache = Cache::valkey(&url, Duration::from_secs(60));
        tokio::time::timeout(Duration::from_secs(2), cache.clear())
            .await
            .expect("clear must finish once the cursor returns to zero");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn refresh_extends_the_valkey_ttl() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("redis://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = tokio::io::BufReader::new(stream);
            assert_eq!(
                read_command(&mut stream).await,
                ["EXPIRE", "rustxng:cache:key", "60"]
            );
            stream.get_mut().write_all(b":1\r\n").await.unwrap();
            assert_eq!(
                read_command(&mut stream).await,
                ["EXPIRE", "rustxng:cache:missing", "60"]
            );
            stream.get_mut().write_all(b":0\r\n").await.unwrap();
        });
        let cache = Cache::valkey(&url, Duration::from_secs(60));
        assert!(cache.refresh("key").await);
        assert!(!cache.refresh("missing").await);
        server.await.unwrap();
    }
}
