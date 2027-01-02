//! HTTP layer, ported from `searx/network/`.
//!
//! Handles host-specific User-Agents, timeouts, proxies, redirects, retries
//! and response caching.

use std::collections::{BTreeMap, HashMap};
use std::net::SocketAddr;
use std::sync::{Arc, OnceLock, RwLock};
use std::time::{Duration, Instant};

use hyper_util::client::proxy::matcher::Matcher;
use reqwest::dns::Resolve;
use reqwest::header::{HeaderMap, HeaderValue};
use sha2::{Digest, Sha256};
use tracing::debug;

use crate::cache::{Cache, CachedResponse, Lookup};
use crate::engine::{EngineRequest, EngineResponse, FailureKind, Method};
use crate::settings::Settings;

#[derive(Debug)]
pub(crate) enum CappedReadError {
    Transport(reqwest::Error),
    TooLarge,
}

/// Limits decoded bytes independently of the advertised content length.
pub(crate) async fn read_capped_body(
    response: &mut reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, CappedReadError> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(CappedReadError::Transport)? {
        if chunk.len() > max_bytes - body.len() {
            return Err(CappedReadError::TooLarge);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

#[derive(Debug, thiserror::Error)]
pub enum NetworkError {
    #[error("request timed out")]
    Timeout,
    #[error("response exceeds the {0} byte decoded body limit")]
    TooLarge(usize),
    #[error("http status {status}")]
    Status {
        status: u16,
        body: String,
        response: Box<EngineResponse>,
    },
    #[error("transport error: {0}")]
    Transport(String),
    #[error("request could not be built: {0}")]
    Build(String),
}

impl NetworkError {
    /// Map a network error onto the framework failure kinds.
    pub fn failure_kind(&self) -> FailureKind {
        match self {
            Self::Timeout => FailureKind::Timeout,
            Self::TooLarge(_) => FailureKind::Other,
            Self::Build(_) => FailureKind::Other,
            Self::Transport(_) => FailureKind::Other,
            Self::Status { status, body, .. } => classify_status(*status, body),
        }
    }
}

/// Classify an HTTP status (with a body excerpt) the way upstream does.
pub fn classify_status(status: u16, body: &str) -> FailureKind {
    let lowered = body.to_lowercase();
    let captcha = lowered.contains("captcha")
        || lowered.contains("anomaly")
        || lowered.contains("unusual traffic")
        || lowered.contains("are you a robot");
    match status {
        403 if captcha => FailureKind::Captcha,
        401..=403 => FailureKind::AccessDenied,
        429 => FailureKind::TooManyRequests,
        500..=599 => FailureKind::Http,
        _ => FailureKind::Http,
    }
}

enum FetchMode<'a> {
    Plain,
    Validated(&'a str),
    Media(usize),
}

type HostSlot = Arc<tokio::sync::Mutex<tokio::time::Instant>>;
type HostSlots = std::collections::HashMap<String, HostSlot>;

/// Hosts whose spacing is remembered; result URLs make the host set open-ended.
const MAX_HOST_SLOTS: usize = 4096;

/// Makes room for one more host without dropping a slot that is in use.
fn evict_host_slots(slots: &mut HostSlots, now: tokio::time::Instant) {
    if slots.len() < MAX_HOST_SLOTS {
        return;
    }
    slots.retain(|_, slot| {
        Arc::strong_count(slot) > 1 || !slot.try_lock().is_ok_and(|next| *next <= now)
    });
    while slots.len() >= MAX_HOST_SLOTS {
        let oldest = slots
            .iter()
            .filter(|(_, slot)| Arc::strong_count(slot) == 1)
            .filter_map(|(host, slot)| slot.try_lock().ok().map(|next| (*next, host)))
            .min_by_key(|(next, _)| *next)
            .map(|(_, host)| host.clone());
        // Only in-flight requests can push the map past the cap.
        let Some(host) = oldest else { break };
        slots.remove(&host);
    }
}

/// The HTTP client used by every engine.
pub struct Network {
    client: reqwest::Client,
    credentialed_client: OnceLock<Result<reqwest::Client, String>>,
    /// Direct-only client for third-party media; no engine host exemptions.
    media_client: OnceLock<Result<reqwest::Client, String>>,
    media_proxy_blocked: bool,
    /// Clients that always use one proxy. Direct requests never use these.
    proxied: std::sync::Mutex<std::collections::HashMap<ProxyKey, reqwest::Client>>,
    /// Settings kept so a proxied client can be rebuilt on demand.
    outgoing: crate::settings::Outgoing,
    resolver: Arc<dyn Resolve>,
    suffix: String,
    retries: u32,
    /// Fixed, honest User-Agent used when `identified_ua` is enabled.
    identified: Option<String>,
    /// The honest User-Agent sent to hosts that publish an API policy, even
    /// when the instance as a whole does not identify itself.
    api_agent: String,
    /// Minimum pause between two requests to one host.
    host_spacing: Duration,
    /// Per-domain exceptions to `host_spacing` (domain, pause).
    host_spacing_overrides: Vec<(String, Duration)>,
    /// Earliest start of the next request per host.
    host_slots: std::sync::Mutex<HostSlots>,
    /// Concurrent media reads (`fetch_image`).
    media_slots: Arc<tokio::sync::Semaphore>,
    /// Snapshot of reqwest's environment rules, including NO_PROXY.
    system_proxy: Arc<Matcher>,
    /// Hosts of the enabled engine endpoints (base_url and search_url).
    engine_hosts: Arc<std::collections::BTreeSet<String>>,
}

#[derive(Eq, Hash, PartialEq)]
enum ProxyKey {
    Configured(String),
    // The system matcher has at most one proxy per destination scheme.
    System(String),
}

fn proxy_destination(url: &reqwest::Url) -> Result<axum::http::Uri, NetworkError> {
    url[..url::Position::AfterPort]
        .parse()
        .map_err(|_| NetworkError::Build("invalid engine destination".into()))
}

/// Decoded body bytes accepted from one engine response.
///
/// An engine answer is parsed whole, so an unbounded body is operator-visible
/// memory: one hostile or compromised upstream could inflate the process by
/// the size of its reply. 8 MiB is far above any real search answer.
const ENGINE_MAX_BODY_BYTES: usize = 8 * 1024 * 1024;

/// Whether two URLs are the same origin (scheme, host, effective port).
fn is_same_origin(previous: Option<&reqwest::Url>, target: &reqwest::Url) -> bool {
    previous.is_some_and(|from| {
        from.scheme() == target.scheme()
            && from
                .host_str()
                .zip(target.host_str())
                .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b))
            && from.port_or_known_default() == target.port_or_known_default()
    })
}

/// Whether an engine redirect may follow from `previous` to `target`.
///
/// Same-origin hops are routine canonicalisation and keep a private endpoint
/// working. Everything else has to be public; a proxy hides the real
/// destination from the local resolver, and another configured engine is a
/// trusted destination but never a redirect target.
fn redirect_allowed(
    previous: Option<&reqwest::Url>,
    target: &reqwest::Url,
    through_proxy: bool,
    engine_hosts: &std::collections::BTreeSet<String>,
) -> bool {
    if is_same_origin(previous, target) {
        return true;
    }
    if through_proxy {
        return false;
    }
    let host = target
        .host_str()
        .map(|host| host.trim_end_matches('.').to_ascii_lowercase());
    if host.is_some_and(|host| engine_hosts.contains(&host)) {
        return false;
    }
    crate::fetch::is_fetchable(target)
}

/// How long a resolved DNS answer stays usable.
const DNS_CACHE_TTL: Duration = Duration::from_secs(300);

/// Upper bound on cached hostnames to keep memory predictable.
const DNS_CACHE_MAX_ENTRIES: usize = 512;

/// Expiry and addresses per lowercase hostname.
type DnsCacheMap = HashMap<String, (Instant, Arc<[SocketAddr]>)>;

/// Thread-safe, bounded TTL cache in front of DNS resolution.
pub struct CachedDnsResolver {
    cache: Arc<RwLock<DnsCacheMap>>,
    inner: Option<Arc<dyn Resolve>>,
}

impl CachedDnsResolver {
    pub fn new() -> Self {
        Self {
            cache: Arc::new(RwLock::new(HashMap::new())),
            inner: None,
        }
    }

    fn wrapping(inner: Arc<dyn Resolve>) -> Self {
        Self {
            cache: Arc::new(RwLock::new(HashMap::new())),
            inner: Some(inner),
        }
    }

    fn insert_into(cache: &RwLock<DnsCacheMap>, host: String, addresses: Arc<[SocketAddr]>) {
        let now = Instant::now();
        let expires_at = now + DNS_CACHE_TTL;
        let mut cache = cache.write().unwrap_or_else(|error| error.into_inner());
        if !cache.contains_key(&host) && cache.len() >= DNS_CACHE_MAX_ENTRIES {
            cache.retain(|_, (expires_at, _)| *expires_at > now);
            if cache.len() >= DNS_CACHE_MAX_ENTRIES {
                let oldest = cache
                    .iter()
                    .min_by_key(|(_, (expires_at, _))| *expires_at)
                    .map(|(host, _)| host.clone());
                if let Some(oldest) = oldest {
                    cache.remove(&oldest);
                }
            }
        }
        cache.insert(host, (expires_at, addresses));
    }

    #[cfg(test)]
    fn insert(&self, host: String, addresses: Arc<[SocketAddr]>) {
        Self::insert_into(&self.cache, host, addresses);
    }
}

impl Default for CachedDnsResolver {
    fn default() -> Self {
        Self::new()
    }
}

impl Resolve for CachedDnsResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_ascii_lowercase();
        let now = Instant::now();
        let cached = {
            let cache = self.cache.read().unwrap_or_else(|error| error.into_inner());
            cache.get(&host).and_then(|(expires_at, addresses)| {
                (*expires_at > now).then(|| Arc::clone(addresses))
            })
        };
        if let Some(addresses) = cached {
            return Box::pin(async move {
                let addresses = addresses.to_vec();
                Ok(Box::new(addresses.into_iter()) as reqwest::dns::Addrs)
            });
        }
        let inner = self.inner.clone();
        let cache = Arc::clone(&self.cache);
        Box::pin(async move {
            let addresses: Arc<[SocketAddr]> = match inner {
                Some(inner) => {
                    let answer = inner.resolve(name).await?;
                    answer.collect::<Vec<_>>().into()
                }
                None => tokio::net::lookup_host((host.as_str(), 0))
                    .await?
                    .collect::<Vec<_>>()
                    .into(),
            };
            // Concurrent misses may have filled the entry while this lookup ran.
            let now = Instant::now();
            let existing = {
                let cache = cache.read().unwrap_or_else(|error| error.into_inner());
                cache.get(&host).and_then(|(expires_at, cached)| {
                    (*expires_at > now).then(|| Arc::clone(cached))
                })
            };
            let addresses = existing.unwrap_or(addresses);
            CachedDnsResolver::insert_into(&cache, host, Arc::clone(&addresses));
            let addresses = addresses.to_vec();
            Ok(Box::new(addresses.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

/// The hosts of the engine endpoints the operator enabled.
///
/// Those names are trusted configuration: a self-hosted engine may answer
/// with a private address. Only enabled engines qualify, and only the host
/// is kept. The exemption is limited to initial engine requests and
/// same-origin engine redirects.
fn configured_engine_hosts(settings: &Settings) -> Vec<String> {
    let mut hosts: Vec<String> = Vec::new();
    for engine in settings.enabled_engines() {
        for template in [engine.base_url.as_deref(), engine.search_url.as_deref()]
            .into_iter()
            .flatten()
        {
            // A template holds placeholders such as {query}; replacing them
            // keeps the authority intact and lets one parse cover both shapes.
            let expanded = template
                .replace("{query}", "x")
                .replace("{pageno}", "1")
                .replace("{language}", "en")
                .replace("{locale}", "en")
                .replace("{time_range}", "")
                .replace("{safesearch}", "0");
            let Ok(url) = reqwest::Url::parse(&expanded) else {
                continue;
            };
            if let Some(host) = url.host_str() {
                let host = host.trim_end_matches('.').to_ascii_lowercase();
                if !host.is_empty() && !hosts.iter().any(|known| known == &host) {
                    hosts.push(host);
                }
            }
        }
    }
    hosts
}

fn credential_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    matches!(
        name.as_str(),
        "appid" | "app_id" | "authtoken" | "accesstoken"
    ) || name.split(['-', '_']).any(|part| {
        matches!(
            part,
            "auth"
                | "authorization"
                | "cookie"
                | "token"
                | "secret"
                | "password"
                | "key"
                | "apikey"
                | "signature"
                | "credential"
                | "credentials"
        )
    })
}

pub(crate) fn url_has_credentials(url: &reqwest::Url) -> bool {
    !url.username().is_empty()
        || url.password().is_some()
        || url.query_pairs().any(|(name, _)| credential_name(&name))
}

fn has_credentials(request: &EngineRequest, url: &reqwest::Url) -> bool {
    url_has_credentials(url)
        || !request.cookies.is_empty()
        || request
            .headers
            .iter()
            .any(|(name, value)| value.is_sensitive() || credential_name(name.as_str()))
        || request.form.iter().any(|(name, _)| credential_name(name))
        || request
            .json
            .as_ref()
            .and_then(serde_json::Value::as_object)
            .is_some_and(|fields| fields.keys().any(|name| credential_name(name)))
}

// Redirects reuse the original headers, including the User-Agent.
fn redirect_preserves_identity(
    identified: bool,
    previous: &[reqwest::Url],
    target: &reqwest::Url,
) -> bool {
    identified
        || !is_documented_api_host(target.as_str())
        || previous
            .first()
            .is_some_and(|url| is_documented_api_host(url.as_str()))
}

fn engine_redirect_policy(
    outgoing: &crate::settings::Outgoing,
    direct: Option<Arc<Matcher>>,
    engine_hosts: Arc<std::collections::BTreeSet<String>>,
    credentialed: bool,
) -> reqwest::redirect::Policy {
    let max_redirects = outgoing.max_redirects;
    let identified = outgoing.identified_ua;
    reqwest::redirect::Policy::custom(move |attempt| {
        if attempt.previous().len() >= max_redirects {
            return attempt.error("too many redirects");
        }
        if (credentialed || attempt.previous().iter().any(url_has_credentials))
            && !is_same_origin(attempt.previous().last(), attempt.url())
        {
            return attempt.error("credentialed requests require same-origin redirects");
        }
        if !redirect_preserves_identity(identified, attempt.previous(), attempt.url()) {
            return attempt.error("API redirect requires an identified User-Agent");
        }
        // A redirect must never switch from a NO_PROXY route to a
        // destination that requires a proxy on the direct client.
        let through_proxy = direct.as_ref().is_none_or(|matcher| {
            proxy_destination(attempt.url()).map_or(true, |dst| matcher.intercept(&dst).is_some())
        });
        if !redirect_allowed(
            attempt.previous().last(),
            attempt.url(),
            through_proxy,
            &engine_hosts,
        ) {
            return attempt.error("redirect target is not an allowed destination");
        }
        attempt.follow()
    })
}

/// Concurrent media reads allowed in one process.
///
/// Every media response is buffered in memory (up to 8 MiB for an image), so
/// an unbounded fan-out from `/image_proxy` is a memory and
/// upstream-load amplifier. Four keeps the worst case near 32 MiB.
const MAX_CONCURRENT_MEDIA: usize = 4;

fn configured_proxy(scheme: &str, address: &str) -> Result<reqwest::Proxy, NetworkError> {
    // reqwest accepts some URLs that its proxy matcher silently ignores.
    // A proxy-only client must never fall back to a direct connection.
    let address = if address.contains("://") {
        reqwest::Url::parse(address)
    } else {
        reqwest::Url::parse(&format!("http://{address}"))
    }
    .map_err(|_| NetworkError::Build("invalid proxy URL".into()))?;
    if Matcher::builder()
        .all(address.as_str())
        .build()
        .intercept(&axum::http::Uri::from_static("https://example.invalid/"))
        .is_none()
    {
        return Err(NetworkError::Build("unsupported proxy URL".into()));
    }
    match scheme.trim().to_ascii_lowercase().as_str() {
        "all" => reqwest::Proxy::all(address),
        "http" => reqwest::Proxy::http(address),
        "https" => reqwest::Proxy::https(address),
        other => {
            return Err(NetworkError::Build(format!(
                "unsupported proxy key {other:?}: use all, http or https"
            )));
        }
    }
    .map_err(|error| NetworkError::Build(error.to_string()))
}

/// When a fetch has to finish.
struct FetchDeadline {
    /// End of the fetch budget; time spent on the cache is credited back.
    at: tokio::time::Instant,
    /// The caller's own deadline, which no credit may move.
    limit: Option<tokio::time::Instant>,
}

impl FetchDeadline {
    fn new(timeout: Duration, limit: Option<tokio::time::Instant>) -> Self {
        let mut deadline = Self {
            at: tokio::time::Instant::now(),
            limit,
        };
        deadline.extend(timeout);
        deadline
    }

    fn extend(&mut self, credit: Duration) {
        self.at = self.capped(self.at + credit);
    }

    fn capped(&self, at: tokio::time::Instant) -> tokio::time::Instant {
        self.limit.map_or(at, |limit| at.min(limit))
    }

    /// Awaits a self-bounded cache operation without charging the fetch budget.
    ///
    /// `None` means the cache used up half the time left before the caller's
    /// deadline; the rest stays available to the origin.
    async fn cache<T>(&mut self, operation: impl std::future::Future<Output = T>) -> Option<T> {
        let started = tokio::time::Instant::now();
        let value = match self.limit {
            Some(limit) => {
                let share = limit.saturating_duration_since(started) / 2;
                tokio::time::timeout(share, operation).await.ok()
            }
            None => Some(operation.await),
        };
        self.extend(started.elapsed());
        value
    }
}

/// Build a client from the outgoing settings, optionally through another proxy.
fn build_client(
    outgoing: &crate::settings::Outgoing,
    extra_proxy: Option<reqwest::Proxy>,
    redirects: reqwest::redirect::Policy,
    resolver: Option<Arc<dyn Resolve>>,
) -> Result<reqwest::Client, NetworkError> {
    let mut builder = reqwest::Client::builder()
        .redirect(redirects)
        .referer(false)
        .timeout(Duration::from_secs_f64(
            outgoing.max_request_timeout.max(1.0),
        ))
        .connect_timeout(Duration::from_secs_f64(
            (outgoing.request_timeout / 2.0).clamp(1.0, 5.0),
        ))
        .pool_max_idle_per_host(
            outgoing
                .pool_maxsize
                .min(outgoing.pool_connections)
                .clamp(1, 16),
        )
        .pool_idle_timeout(
            Duration::try_from_secs_f64(outgoing.keepalive_expiry)
                .map_err(|_| NetworkError::Build("invalid outgoing.keepalive_expiry".into()))?,
        )
        .tcp_nodelay(true)
        .tcp_keepalive(Some(Duration::from_secs(30)))
        .http2_adaptive_window(true)
        .danger_accept_invalid_certs(!outgoing.verify)
        .user_agent(default_user_agent());
    if let Some(path) = &outgoing.ca_bundle {
        let pem = std::fs::read(path)
            .map_err(|e| NetworkError::Build(format!("cannot read CA bundle {path}: {e}")))?;
        let certificates = reqwest::Certificate::from_pem_bundle(&pem)
            .map_err(|e| NetworkError::Build(format!("invalid CA bundle: {e}")))?;
        if certificates.is_empty() {
            return Err(NetworkError::Build(
                "CA bundle contains no certificates".into(),
            ));
        }
        for certificate in certificates {
            builder = builder.add_root_certificate(certificate);
        }
    }
    if !outgoing.enable_http2 {
        builder = builder.http1_only();
    }
    if let Some(resolver) = resolver {
        // Engine proxy routing is handled by client_for. Validate every
        // configured route at startup, including those not used yet.
        for (scheme, address) in &outgoing.proxies {
            configured_proxy(scheme, address)?;
        }
        builder = builder
            .no_proxy()
            .dns_resolver(Arc::new(CachedDnsResolver::wrapping(resolver)));
    } else {
        // A later `.resolve()` override in reqwest still takes priority.
        builder = builder.dns_resolver(Arc::new(CachedDnsResolver::new()));
        if let Some(proxy) = extra_proxy {
            builder = builder.proxy(proxy);
        } else {
            for (scheme, address) in &outgoing.proxies {
                builder = builder.proxy(configured_proxy(scheme, address)?);
            }
        }
    }
    builder
        .build()
        .map_err(|error| NetworkError::Build(error.to_string()))
}

/// A normal (non-public-only) client for a trusted API endpoint.
/// It honours the outgoing proxy, TLS and CA settings, but never follows
/// redirects: the configured endpoint is fixed and a redirect must not make
/// the local process contact another destination.
pub(crate) fn api_client(
    outgoing: &crate::settings::Outgoing,
) -> Result<reqwest::Client, NetworkError> {
    build_client(outgoing, None, reqwest::redirect::Policy::none(), None)
}

impl Network {
    #[cfg(test)]
    pub(crate) fn with_test_media_client(mut self, client: reqwest::Client) -> Self {
        let cell = OnceLock::new();
        let _ = cell.set(Ok(client));
        self.media_client = cell;
        self.media_proxy_blocked = false;
        self
    }

    pub fn from_settings(settings: &Settings) -> Result<Self, NetworkError> {
        let outgoing = &settings.outgoing;
        let hosts = configured_engine_hosts(settings);
        let resolver = crate::fetch::validated_resolver(hosts.clone());
        let engine_hosts = Arc::new(hosts.into_iter().collect::<std::collections::BTreeSet<_>>());
        let system_proxy = Arc::new(Matcher::from_system());
        let client = build_client(
            outgoing,
            None,
            engine_redirect_policy(
                outgoing,
                outgoing.proxies.is_empty().then(|| system_proxy.clone()),
                engine_hosts.clone(),
                false,
            ),
            Some(resolver.clone()),
        )?;
        // Compute media proxy gate eagerly without constructing the media client at startup.
        let media_proxy_blocked = !outgoing.proxies.is_empty()
            || outgoing.using_tor_proxy
            || [
                "HTTP_PROXY",
                "HTTPS_PROXY",
                "ALL_PROXY",
                "http_proxy",
                "https_proxy",
                "all_proxy",
            ]
            .iter()
            .any(|name| {
                std::env::var(name)
                    .ok()
                    .is_some_and(|value| !value.trim().is_empty())
            });
        Ok(Self {
            client,
            credentialed_client: OnceLock::new(),
            system_proxy,
            engine_hosts,
            media_client: OnceLock::new(),
            media_proxy_blocked,
            proxied: std::sync::Mutex::new(std::collections::HashMap::new()),
            outgoing: outgoing.clone(),
            resolver,
            suffix: outgoing.useragent_suffix.clone(),
            retries: outgoing.retries,
            api_agent: identified_user_agent(&outgoing.contact),
            identified: outgoing
                .identified_ua
                .then(|| identified_user_agent(&outgoing.contact)),
            host_spacing: Duration::from_millis(outgoing.host_spacing_ms),
            host_spacing_overrides: outgoing
                .host_spacing_overrides
                .iter()
                .map(|(domain, millis)| {
                    (
                        domain.trim().trim_start_matches('.').to_lowercase(),
                        Duration::from_millis(*millis),
                    )
                })
                .collect(),
            host_slots: std::sync::Mutex::new(std::collections::HashMap::new()),
            media_slots: Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_MEDIA)),
        })
    }

    /// The pause between two requests to `host`: the most specific override
    /// (exact host or a parent domain), else the general spacing.
    fn spacing_for(&self, host: &str) -> Duration {
        self.host_spacing_overrides
            .iter()
            .filter(|(domain, _)| {
                host == domain
                    || host
                        .strip_suffix(domain.as_str())
                        .is_some_and(|rest| rest.ends_with('.'))
            })
            .max_by_key(|(domain, _)| domain.len())
            .map_or(self.host_spacing, |(_, spacing)| *spacing)
    }

    /// Reserve this host's next request slot and wait for it.
    ///
    /// Returns `Timeout` when the slot starts after the request's own budget,
    /// so a busy host is skipped instead of being asked early.
    async fn wait_for_host_slot(&self, url: &str, budget: Duration) -> Result<(), NetworkError> {
        if self.host_spacing.is_zero() && self.host_spacing_overrides.is_empty() {
            return Ok(());
        }
        let Some(host) = reqwest::Url::parse(url)
            .ok()
            .and_then(|parsed| parsed.host_str().map(str::to_lowercase))
        else {
            return Ok(());
        };
        let spacing = self.spacing_for(&host);
        if spacing.is_zero() {
            return Ok(());
        }
        let now = tokio::time::Instant::now();
        let deadline = now + budget;
        let slot = {
            let mut slots = self.host_slots.lock().unwrap_or_else(|p| p.into_inner());
            if !slots.contains_key(&host) {
                evict_host_slots(&mut slots, now);
            }
            Arc::clone(
                slots
                    .entry(host)
                    .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(now))),
            )
        };
        // Cancellation drops the queue position without reserving a future start.
        let mut next = tokio::time::timeout_at(deadline, slot.lock())
            .await
            .map_err(|_| NetworkError::Timeout)?;
        if *next >= deadline {
            return Err(NetworkError::Timeout);
        }
        if *next > tokio::time::Instant::now() {
            tokio::time::sleep_until(*next).await;
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return Err(NetworkError::Timeout);
        }
        *next = now + spacing;
        Ok(())
    }

    /// Pick the route before DNS. Only a client pinned to a single proxy
    /// may resolve a private proxy name. A direct request to that same name
    /// still uses the validating resolver.
    fn client_for(
        &self,
        url: &reqwest::Url,
        proxy: Option<&str>,
        credentialed: bool,
    ) -> Result<reqwest::Client, NetworkError> {
        let explicit = proxy
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .or_else(|| {
                self.outgoing.proxies.iter().find_map(|(scheme, address)| {
                    let scheme = scheme.trim();
                    (scheme.eq_ignore_ascii_case("all")
                        || scheme.eq_ignore_ascii_case(url.scheme()))
                    .then_some(address.as_str())
                })
            });
        if let Some(address) = explicit {
            return self.proxy_client(ProxyKey::Configured(address.into()), || {
                configured_proxy("all", address)
            });
        }
        if self.outgoing.proxies.is_empty() {
            if let Some(route) = self.system_proxy.intercept(&proxy_destination(url)?) {
                return self.proxy_client(ProxyKey::System(url.scheme().into()), || {
                    let proxy = configured_proxy("all", &route.uri().to_string())?;
                    Ok(if let Some(header) = route.basic_auth() {
                        proxy.custom_http_auth(header.clone())
                    } else if let Some((user, password)) = route.raw_auth() {
                        proxy.basic_auth(user, password)
                    } else {
                        proxy
                    })
                });
            }
        }
        if credentialed {
            self.credentialed_client()
        } else {
            Ok(self.client.clone())
        }
    }

    fn credentialed_client(&self) -> Result<reqwest::Client, NetworkError> {
        self.credentialed_client
            .get_or_init(|| {
                build_client(
                    &self.outgoing,
                    None,
                    engine_redirect_policy(
                        &self.outgoing,
                        self.outgoing
                            .proxies
                            .is_empty()
                            .then(|| self.system_proxy.clone()),
                        self.engine_hosts.clone(),
                        true,
                    ),
                    Some(self.resolver.clone()),
                )
                .map_err(|error| error.to_string())
            })
            .clone()
            .map_err(NetworkError::Build)
    }

    fn media_client(&self) -> Result<reqwest::Client, NetworkError> {
        self.media_client
            .get_or_init(|| {
                crate::fetch::public_client(&self.outgoing, &[]).map(|(client, _)| client)
            })
            .clone()
            .map_err(NetworkError::Build)
    }

    fn proxy_client(
        &self,
        key: ProxyKey,
        make_proxy: impl FnOnce() -> Result<reqwest::Proxy, NetworkError>,
    ) -> Result<reqwest::Client, NetworkError> {
        if let Ok(cache) = self.proxied.lock() {
            if let Some(client) = cache.get(&key) {
                return Ok(client.clone());
            }
        }
        let configured = make_proxy()?;
        let client = build_client(
            &self.outgoing,
            Some(configured),
            engine_redirect_policy(&self.outgoing, None, self.engine_hosts.clone(), false),
            None,
        )?;
        if let Ok(mut cache) = self.proxied.lock() {
            cache.insert(key, client.clone());
        }
        Ok(client)
    }

    /// Returns the default User-Agent for web engines.
    pub fn user_agent(&self) -> String {
        const DESKTOP: &str =
            "Mozilla/5.0 (X11; Linux x86_64; rv:136.0) Gecko/20100101 Firefox/136.0";
        if let Some(identified) = &self.identified {
            return identified.clone();
        }
        match self.suffix.trim() {
            "" => DESKTOP.to_string(),
            suffix => format!("{DESKTOP} {suffix}"),
        }
    }

    fn request_headers(&self, request: &EngineRequest) -> Result<HeaderMap, NetworkError> {
        let mut headers = HeaderMap::new();
        headers.insert(
            reqwest::header::ACCEPT,
            HeaderValue::from_static(
                "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
            ),
        );
        headers.insert(
            reqwest::header::ACCEPT_LANGUAGE,
            HeaderValue::from_static("en-US,en;q=0.7"),
        );
        headers.insert(
            reqwest::header::HeaderName::from_static("dnt"),
            HeaderValue::from_static("1"),
        );
        for (name, value) in &request.headers {
            headers.insert(name.clone(), value.clone());
        }
        // Engine overrides must never replace the identity required by API hosts.
        if is_documented_api_host(&request.url) {
            let value = HeaderValue::from_str(&self.api_agent)
                .map_err(|_| NetworkError::Build("invalid API User-Agent".into()))?;
            headers.insert(reqwest::header::USER_AGENT, value);
        } else if self.identified.is_some() || !headers.contains_key(reqwest::header::USER_AGENT) {
            let value = HeaderValue::from_str(&self.user_agent())
                .map_err(|_| NetworkError::Build("invalid web User-Agent".into()))?;
            headers.insert(reqwest::header::USER_AGENT, value);
        }
        Ok(headers)
    }

    /// Fetch a request, using the cache when one is given.
    pub async fn fetch(
        &self,
        request: EngineRequest,
        timeout: Duration,
        cache: Option<&Cache>,
        proxy: Option<&str>,
    ) -> Result<EngineResponse, NetworkError> {
        let deadline = FetchDeadline::new(timeout, None);
        self.fetch_inner(
            request,
            deadline,
            cache,
            proxy,
            FetchMode::Plain,
            |response, _| (response, true),
        )
        .await
    }

    /// Like [`Self::fetch`], but everything, cache included, ends by `limit`.
    #[cfg(test)]
    pub(crate) async fn fetch_before(
        &self,
        request: EngineRequest,
        timeout: Duration,
        limit: std::time::Instant,
        cache: Option<&Cache>,
        proxy: Option<&str>,
    ) -> Result<EngineResponse, NetworkError> {
        let deadline = FetchDeadline::new(timeout, Some(limit.into()));
        self.fetch_inner(
            request,
            deadline,
            cache,
            proxy,
            FetchMode::Plain,
            |response, _| (response, true),
        )
        .await
    }

    pub(crate) async fn fetch_validated<T>(
        &self,
        request: EngineRequest,
        timeout: Duration,
        limit: std::time::Instant,
        cache: Option<&Cache>,
        engine: &crate::engine::EngineHandle,
        validate: impl FnOnce(&EngineResponse) -> Result<T, FailureKind>,
    ) -> Result<(Result<T, FailureKind>, bool), NetworkError> {
        self.fetch_inner(
            request,
            FetchDeadline::new(timeout, Some(limit.into())),
            cache,
            engine.proxy(),
            FetchMode::Validated(engine.name()),
            |response, cached| {
                let result = validate(&response);
                let accepted = result.is_ok();
                ((result, cached), accepted)
            },
        )
        .await
    }

    /// Fetch an uncached image with a body limit.
    pub(crate) async fn fetch_image(
        &self,
        request: EngineRequest,
        timeout: Duration,
        max_bytes: usize,
    ) -> Result<EngineResponse, NetworkError> {
        let deadline = FetchDeadline::new(timeout, None);
        self.fetch_inner(
            request,
            deadline,
            None,
            None,
            FetchMode::Media(max_bytes),
            |response, _| (response, false),
        )
        .await
    }

    async fn fetch_inner<T>(
        &self,
        request: EngineRequest,
        mut deadline: FetchDeadline,
        cache: Option<&Cache>,
        proxy: Option<&str>,
        mode: FetchMode<'_>,
        finish: impl FnOnce(EngineResponse, bool) -> (T, bool),
    ) -> Result<T, NetworkError> {
        let max_bytes = match mode {
            FetchMode::Media(limit) => limit,
            _ => ENGINE_MAX_BODY_BYTES,
        };
        let url = reqwest::Url::parse(&request.url)
            .map_err(|error| NetworkError::Build(error.to_string()))?;
        let host = url.host_str().unwrap_or_default();
        let (client, media_slot) = if matches!(mode, FetchMode::Media(_)) {
            if self.media_proxy_blocked {
                return Err(NetworkError::Build(
                    "media reads require direct connections; configured proxies cannot validate destinations".into(),
                ));
            }
            if !crate::fetch::is_fetchable(&url) {
                return Err(NetworkError::Build(
                    "only public http(s) media can be fetched".into(),
                ));
            }
            // Bound the concurrent buffered bodies; the permit is released
            // when this request finishes or its deadline expires.
            let slot =
                tokio::time::timeout_at(deadline.at, self.media_slots.clone().acquire_owned())
                    .await
                    .map_err(|_| NetworkError::Timeout)?
                    .map_err(|_| NetworkError::Build("media fetch slots are closed".into()))?;
            (self.media_client()?, Some(slot))
        } else {
            let configured = self
                .engine_hosts
                .contains(&host.trim_end_matches('.').to_ascii_lowercase());
            if !matches!(url.scheme(), "http" | "https")
                || (!configured && !crate::fetch::is_fetchable(&url))
            {
                return Err(NetworkError::Build(
                    "engine destination is not allowed".into(),
                ));
            }
            (
                self.client_for(&url, proxy, has_credentials(&request, &url))?,
                None,
            )
        };
        let _media_slot = media_slot;
        let cache_key = cache
            .map(|_| request_cache_key(&request, proxy))
            .transpose()?
            .map(|key| match mode {
                FetchMode::Validated(engine) => format!("validated:{engine}:{key}"),
                _ => key,
            });
        // The fast path needs no request lock. On a miss, only one caller for
        // this cache and full request identity contacts the origin at a time.
        // Cache time is credited back: a slow cache must not fail an engine.
        let mut cache_request = cache.zip(cache_key.as_deref());
        if let Some((cache, key)) = cache_request {
            match deadline.cache(cache.get(key)).await {
                Some(Some(cached)) => return Ok(finish(cached_response(cached), true).0),
                Some(None) => {}
                // A stalled cache would only take more of the origin's time.
                None => cache_request = None,
            }
        }
        let request_lock = cache_request.map(|(cache, key)| cache.request_lock(key));
        let (_request_guard, mut stale, stale_until) = if let (Some((cache, key)), Some(lock)) =
            (cache_request, &request_lock)
        {
            let waiting_since = tokio::time::Instant::now();
            let cache_wait_before = lock.cache_wait();
            let allowance = cache.request_cache_allowance();
            let guard = match lock.mutex.try_lock() {
                Ok(guard) => guard,
                Err(_) => {
                    if request.method == Method::Get
                        && let Some(cached) = cache.while_refreshing(key)
                    {
                        return Ok(finish(cached_response(cached), true).0);
                    }
                    tokio::time::timeout_at(
                        deadline.capped(deadline.at + allowance),
                        lock.mutex.lock(),
                    )
                    .await
                    .map_err(|_| NetworkError::Timeout)?
                }
            };
            deadline.extend(
                lock.cache_wait()
                    .saturating_sub(cache_wait_before)
                    .min(waiting_since.elapsed())
                    .min(allowance),
            );
            if tokio::time::Instant::now() >= deadline.at {
                return Err(NetworkError::Timeout);
            }
            match deadline
                .cache(lock.track_cache_wait(cache.lookup(key)))
                .await
                .flatten()
            {
                Some(Lookup::Fresh(cached)) => return Ok(finish(cached_response(cached), true).0),
                Some(Lookup::Stale(cached, until)) => (Some(guard), Some(cached), until),
                None => (Some(guard), None, None),
            }
        } else {
            (None, None, None)
        };
        // Only GET requests are revalidated; POST results are refetched.
        let mut revalidation = if request.method == Method::Get {
            stale.as_ref().and_then(Revalidation::from_stale)
        } else {
            None
        };

        let mut attempt = 0;
        loop {
            attempt += 1;
            let remaining = deadline
                .at
                .saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return Err(NetworkError::Timeout);
            }
            let outcome = match tokio::time::timeout_at(
                deadline.at,
                self.send(
                    client.clone(),
                    &request,
                    remaining,
                    max_bytes,
                    revalidation.as_ref(),
                ),
            )
            .await
            {
                Ok(outcome) => outcome,
                Err(_) => Err(NetworkError::Timeout),
            };
            let fallback = || {
                request.method == Method::Get
                    && stale_until.is_some_and(|until| std::time::Instant::now() < until)
            };
            match outcome {
                Ok(response) => {
                    if response.status == 304 && revalidation.is_some() {
                        // The origin confirms the stale body is unchanged:
                        // extend its TTL and reuse it without a download.
                        if let Some(stale) = stale.take() {
                            if stale.final_url != response.final_url {
                                revalidation = None;
                                continue;
                            }
                            if let (Some((cache, key)), Some(lock)) = (cache_request, &request_lock)
                            {
                                deadline
                                    .cache(lock.track_cache_wait(cache.refresh(key)))
                                    .await;
                            }
                            debug!(%host, "304 not modified, reusing cached response");
                            return Ok(finish(cached_response(stale), false).0);
                        }
                    }
                    // Only retry idempotent GET requests on 502..=504 to avoid double-billing POST APIs.
                    let transient =
                        request.method == Method::Get && matches!(response.status, 502..=504);
                    if (response.status == 429 || transient) && attempt == 1 && self.retries > 0 {
                        let default = if transient { 250 } else { 700 };
                        let backoff = parse_retry_after(&response.headers)
                            .unwrap_or(Duration::from_millis(default));
                        if backoff
                            < deadline
                                .at
                                .saturating_duration_since(tokio::time::Instant::now())
                        {
                            drop(response);
                            tokio::time::sleep(backoff).await;
                            continue;
                        }
                    }
                    if transient
                        && fallback()
                        && let Some(stale) = stale.take()
                    {
                        return Ok(finish(cached_response(stale), true).0);
                    }
                    if response.status >= 400 {
                        return Err(NetworkError::Status {
                            status: response.status,
                            body: String::from_utf8_lossy(
                                &response.body[..response.body.len().min(4096)],
                            )
                            .to_string(),
                            response: Box::new(response),
                        });
                    }
                    let entry = (cache_request.is_some()
                        && response.status == 200
                        && !response.body.is_empty())
                    .then(|| CachedResponse {
                        status: response.status,
                        final_url: response.final_url.clone(),
                        headers: std::sync::Arc::new(response.headers.clone()),
                        body: std::sync::Arc::clone(&response.body),
                        etag: validator(&response.headers, "etag"),
                        last_modified: validator(&response.headers, "last-modified"),
                    });
                    // Only publish after the parser accepts this exact response.
                    let (result, accepted) = finish(response, false);
                    if accepted
                        && let (Some(entry), Some((cache, key)), Some(lock)) =
                            (entry, cache_request, &request_lock)
                    {
                        deadline
                            .cache(lock.track_cache_wait(cache.set(key, entry)))
                            .await;
                    }
                    return Ok(result);
                }
                Err(error) => {
                    let backoff = Duration::from_millis(250 * attempt as u64);
                    if matches!(error, NetworkError::Transport(_))
                        && attempt <= self.retries
                        && backoff
                            < deadline
                                .at
                                .saturating_duration_since(tokio::time::Instant::now())
                    {
                        tokio::time::sleep(backoff).await;
                        continue;
                    }
                    if matches!(error, NetworkError::Timeout | NetworkError::Transport(_))
                        && fallback()
                        && let Some(stale) = stale.take()
                    {
                        return Ok(finish(cached_response(stale), true).0);
                    }
                    return Err(error);
                }
            }
        }
    }

    async fn send(
        &self,
        client: reqwest::Client,
        request: &EngineRequest,
        timeout: Duration,
        max_bytes: usize,
        revalidation: Option<&Revalidation>,
    ) -> Result<EngineResponse, NetworkError> {
        let method = match request.method {
            Method::Get => reqwest::Method::GET,
            Method::Post => reqwest::Method::POST,
        };
        self.wait_for_host_slot(&request.url, timeout).await?;
        let mut headers = self.request_headers(request)?;
        if !request.cookies.is_empty() {
            let cookie = request
                .cookies
                .iter()
                .map(|(name, value)| format!("{name}={value}"))
                .collect::<Vec<_>>()
                .join("; ");
            if let Ok(value) = HeaderValue::from_str(&cookie) {
                headers.insert(reqwest::header::COOKIE, value);
            }
        }

        if let Some(revalidation) = revalidation {
            if let Some(etag) = &revalidation.etag {
                if let Ok(value) = HeaderValue::from_str(etag) {
                    headers.insert(reqwest::header::IF_NONE_MATCH, value);
                }
            }
            if let Some(last_modified) = &revalidation.last_modified {
                if let Ok(value) = HeaderValue::from_str(last_modified) {
                    headers.insert(reqwest::header::IF_MODIFIED_SINCE, value);
                }
            }
        }

        let mut builder = client.request(method, &request.url).headers(headers);
        if let Some(json) = &request.json {
            builder = builder.json(json);
        } else if request.method == Method::Post {
            builder = builder.form(&request.form);
        }

        let send = async {
            let mut response = builder.send().await.map_err(|error| {
                if error.is_timeout() {
                    NetworkError::Timeout
                } else {
                    NetworkError::Transport(error.without_url().to_string())
                }
            })?;
            let status = response.status().as_u16();
            let final_url = response.url().to_string();
            let mut headers = BTreeMap::new();
            for (name, value) in response.headers().iter() {
                if let Ok(value) = value.to_str() {
                    headers.insert(name.as_str().to_lowercase(), value.to_string());
                }
            }
            let body =
                read_capped_body(&mut response, max_bytes)
                    .await
                    .map_err(|error| match error {
                        CappedReadError::Transport(error) => {
                            NetworkError::Transport(error.without_url().to_string())
                        }
                        CappedReadError::TooLarge => NetworkError::TooLarge(max_bytes),
                    })?;
            Ok(EngineResponse {
                status,
                final_url,
                headers,
                body: std::sync::Arc::new(body),
            })
        };

        match tokio::time::timeout(timeout, send).await {
            Ok(result) => result,
            Err(_) => Err(NetworkError::Timeout),
        }
    }
}

fn cached_response(cached: CachedResponse) -> EngineResponse {
    EngineResponse {
        status: cached.status,
        final_url: cached.final_url,
        // The cache keeps another handle, so unwrapping only helps once the
        // entry was evicted; otherwise this is the one owned copy a hit pays.
        headers: std::sync::Arc::try_unwrap(cached.headers)
            .unwrap_or_else(|shared| (*shared).clone()),
        body: cached.body,
    }
}

/// Validators from a stale cache entry, sent as conditional GET headers.
struct Revalidation {
    etag: Option<String>,
    last_modified: Option<String>,
}

impl Revalidation {
    fn from_stale(stale: &CachedResponse) -> Option<Self> {
        let etag = stale.etag.clone().filter(|value| !value.is_empty());
        let last_modified = stale
            .last_modified
            .clone()
            .filter(|value| !value.is_empty());
        if etag.is_none() && last_modified.is_none() {
            None
        } else {
            Some(Self {
                etag,
                last_modified,
            })
        }
    }
}

/// A cache validator from a response header, when present and non-empty.
fn validator(headers: &BTreeMap<String, String>, name: &str) -> Option<String> {
    headers
        .get(name)
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn parse_http_date(value: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    let value = value.trim();
    if let Ok(date) = chrono::DateTime::parse_from_rfc2822(value) {
        return Some(date.with_timezone(&chrono::Utc));
    }
    [
        "%a, %d %b %Y %H:%M:%S GMT",
        "%A, %d-%b-%y %H:%M:%S GMT",
        "%a %b %e %H:%M:%S %Y",
    ]
    .into_iter()
    .find_map(|format| {
        chrono::NaiveDateTime::parse_from_str(value, format)
            .ok()
            .map(|date| date.and_utc())
    })
}

pub(crate) fn retry_after_delay(
    value: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> Option<Duration> {
    let value = value.trim();
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    Some(
        parse_http_date(value)?
            .signed_duration_since(now)
            .to_std()
            .unwrap_or_default(),
    )
}

fn parse_retry_after(headers: &BTreeMap<String, String>) -> Option<Duration> {
    retry_after_delay(headers.get("retry-after")?, chrono::Utc::now())
}

fn request_cache_key(request: &EngineRequest, proxy: Option<&str>) -> Result<String, NetworkError> {
    let mut headers: Vec<_> = request
        .headers
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_bytes()))
        .collect();
    headers.sort_by_key(|(name, _)| *name);
    let identity = serde_json::to_vec(&(
        request.method,
        &request.url,
        headers,
        &request.cookies,
        &request.form,
        &request.json,
        proxy.map(str::trim),
    ))
    .map_err(|error| NetworkError::Build(error.to_string()))?;
    Ok(crate::engine::util::hex_encode(&Sha256::digest(identity)))
}

/// Documented API hosts where RustXNG uses its identified User-Agent.
const DOCUMENTED_API_SUFFIXES: &[&str] = &[
    "wikipedia.org",
    "wikidata.org",
    "wikimedia.org",
    "wikibooks.org",
    "wikinews.org",
    "wikiquote.org",
    "wikisource.org",
    "wikiversity.org",
    "wikivoyage.org",
    "wiktionary.org",
    "api.github.com",
    "api.context.dev",
    "api.dblp.org",
    "api.perplexity.ai",
    "api.linkup.so",
    "api.deepseek.com",
    "api.exa.ai",
    "mcp.exa.ai",
    "api.search.brave.com",
    "api.search.tinyfish.ai",
    "crates.io",
    "pypi.org",
    "registry.npmjs.org",
    "api.npms.io",
    "api.crossref.org",
    "api.openalex.org",
    "api.semanticscholar.org",
    "api.stackexchange.com",
    "export.arxiv.org",
    "api.openverse.org",
    "api.openverse.engineering",
    "nominatim.openstreetmap.org",
    "photon.komoot.io",
    "api.open-meteo.com",
    "geocoding-api.open-meteo.com",
    "api.mwmbl.org",
    "api2.marginalia-search.com",
    "qiita.com",
    "zenn.dev",
    "hn.algolia.com",
    "www.ebi.ac.uk",
    "eutils.ncbi.nlm.nih.gov",
    "laws.e-gov.go.jp",
    "hex.pm",
    "rubygems.org",
];

/// Whether the URL points at a host with a published API policy.
pub fn is_documented_api_host(url: &str) -> bool {
    let Some(host) = reqwest::Url::parse(url)
        .ok()
        .and_then(|parsed| parsed.host_str().map(str::to_lowercase))
    else {
        return false;
    };
    let host = host.trim_end_matches('.');
    DOCUMENTED_API_SUFFIXES
        .iter()
        .any(|suffix| host == *suffix || host.ends_with(&format!(".{suffix}")))
}

/// The User-Agent of an instance that identifies itself (`identified_ua`).
pub fn identified_user_agent(contact: &str) -> String {
    let base = format!(
        "rustxng/{} (+https://github.com/RustXNG/RustXNG",
        env!("CARGO_PKG_VERSION")
    );
    match contact.trim() {
        "" => format!("{base})"),
        contact => format!("{base}; {contact})"),
    }
}

/// Returns the product identifier for clients without engine headers.
pub fn default_user_agent() -> String {
    format!("rustxng/{}", env!("CARGO_PKG_VERSION"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Bytes;
    use futures::StreamExt;
    use http_body_util::{BodyStream, Full, StreamBody};
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CountingResolver {
        calls: Arc<AtomicUsize>,
        answer: SocketAddr,
    }

    impl Resolve for CountingResolver {
        fn resolve(&self, _: reqwest::dns::Name) -> reqwest::dns::Resolving {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let answer = self.answer;
            Box::pin(async move { Ok(Box::new([answer].into_iter()) as reqwest::dns::Addrs) })
        }
    }

    fn counting_resolver(answer: SocketAddr) -> (Arc<AtomicUsize>, Arc<dyn Resolve>) {
        let calls = Arc::new(AtomicUsize::new(0));
        let resolver = Arc::new(CountingResolver {
            calls: Arc::clone(&calls),
            answer,
        });
        (calls, resolver)
    }

    #[tokio::test]
    async fn dns_cache_hits_case_insensitively() {
        let (calls, inner) = counting_resolver("203.0.113.7:0".parse().unwrap());
        let resolver = CachedDnsResolver::wrapping(inner);
        let upper: reqwest::dns::Name = "Example.COM".parse().unwrap();
        let lower: reqwest::dns::Name = "example.com".parse().unwrap();
        let first: Vec<_> = resolver.resolve(upper).await.unwrap().collect();
        let second: Vec<_> = resolver.resolve(lower).await.unwrap().collect();
        assert_eq!(first, second);
        assert_eq!(first, vec!["203.0.113.7:0".parse().unwrap()]);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(resolver.cache.read().unwrap().contains_key("example.com"));
    }

    #[tokio::test]
    async fn dns_cache_expires_entries() {
        let (calls, inner) = counting_resolver("203.0.113.8:0".parse().unwrap());
        let resolver = CachedDnsResolver::wrapping(inner);
        let expired: Arc<[SocketAddr]> = Arc::from(vec!["192.0.2.1:0".parse().unwrap()]);
        resolver.cache.write().unwrap().insert(
            "refresh.example".into(),
            (Instant::now() - Duration::from_secs(1), expired),
        );
        let name: reqwest::dns::Name = "refresh.example".parse().unwrap();
        let resolved: Vec<_> = resolver.resolve(name).await.unwrap().collect();
        assert_eq!(resolved, vec!["203.0.113.8:0".parse().unwrap()]);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let cache = resolver.cache.read().unwrap();
        assert!(cache["refresh.example"].0 > Instant::now());
    }

    #[test]
    fn dns_cache_capacity_stays_bounded() {
        let resolver = CachedDnsResolver::new();
        let address: Arc<[SocketAddr]> = Arc::from(vec!["203.0.113.9:0".parse().unwrap()]);
        let now = Instant::now();
        {
            let mut cache = resolver.cache.write().unwrap();
            for index in 0..DNS_CACHE_MAX_ENTRIES {
                cache.insert(
                    format!("host{index}.example"),
                    (now + DNS_CACHE_TTL, Arc::clone(&address)),
                );
            }
            assert_eq!(cache.len(), DNS_CACHE_MAX_ENTRIES);
        }
        resolver.insert("overflow.example".into(), Arc::clone(&address));
        let cache = resolver.cache.read().unwrap();
        assert_eq!(cache.len(), DNS_CACHE_MAX_ENTRIES);
        assert!(cache.contains_key("overflow.example"));
    }

    fn split_response() -> reqwest::Response {
        let first = BodyStream::new(Full::new(Bytes::from_static(b"abc")));
        let last = BodyStream::new(Full::new(Bytes::from_static(b"d")));
        let body = reqwest::Body::wrap(StreamBody::new(first.chain(last)));
        axum::http::Response::new(body).into()
    }

    #[tokio::test]
    async fn capped_read_accepts_exact_limit_across_chunks() {
        assert_eq!(
            read_capped_body(&mut split_response(), 4).await.unwrap(),
            b"abcd"
        );
    }

    #[tokio::test]
    async fn capped_read_rejects_one_extra_byte_in_a_later_chunk() {
        assert!(matches!(
            read_capped_body(&mut split_response(), 3).await,
            Err(CappedReadError::TooLarge)
        ));
    }

    #[tokio::test]
    async fn host_slots_stay_bounded_and_keep_slots_in_use() {
        let mut settings = Settings::defaults();
        settings.outgoing.host_spacing_ms = 60_000;
        let network = Network::from_settings(&settings).unwrap();
        let budget = Duration::from_secs(1);
        network
            .wait_for_host_slot("http://held.example/", budget)
            .await
            .unwrap();
        let held = Arc::clone(&network.host_slots.lock().unwrap()["held.example"]);
        for index in 0..MAX_HOST_SLOTS + 100 {
            network
                .wait_for_host_slot(&format!("http://h{index}.example/"), budget)
                .await
                .unwrap();
        }
        let slots = network.host_slots.lock().unwrap();
        assert_eq!(slots.len(), MAX_HOST_SLOTS);
        assert!(Arc::ptr_eq(&held, &slots["held.example"]));
        let newest = format!("h{}.example", MAX_HOST_SLOTS + 99);
        assert!(slots.contains_key(&newest));
    }

    #[test]
    fn expired_host_slots_are_pruned_together() {
        let now = tokio::time::Instant::now();
        let mut slots: HostSlots = (0..MAX_HOST_SLOTS)
            .map(|index| {
                let slot = Arc::new(tokio::sync::Mutex::new(now));
                (index.to_string(), slot)
            })
            .collect();
        let pending = Arc::new(tokio::sync::Mutex::new(now + Duration::from_secs(60)));
        slots.insert("0".into(), pending);
        evict_host_slots(&mut slots, now);
        assert_eq!(slots.keys().collect::<Vec<_>>(), ["0"]);
    }

    fn network_for_test_engine(url: &str) -> Network {
        let mut settings = Settings::defaults();
        let mut engine = crate::settings::EngineConfig::new("fixture", "mwmbl", "", &["general"]);
        engine.base_url = Some(url.into());
        settings.engines = vec![engine];
        Network::from_settings(&settings).unwrap()
    }

    #[tokio::test]
    async fn unrelated_valkey_failures_do_not_extend_an_origin_deadline() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let origin = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", origin.local_addr().unwrap());
        let network = network_for_test_engine(&url);
        let request = EngineRequest::get(&url);
        let key = request_cache_key(&request, None).unwrap();

        let redis = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let cache = Cache::valkey(
            &format!("redis://{}", redis.local_addr().unwrap()),
            Duration::from_secs(60),
        );
        let (missed, miss) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (stream, _) = redis.accept().await.unwrap();
            let mut reader = BufReader::new(stream);
            for _ in 0..5 {
                reader.read_until(b'\n', &mut Vec::new()).await.unwrap();
            }
            reader.get_mut().write_all(b"$-1\r\n").await.unwrap();
            missed.send(()).unwrap();
            std::future::pending::<()>().await;
        });

        let lock = cache.request_lock(&key);
        let guard = lock.mutex.lock().await;
        let (result, ()) = tokio::join!(
            network.fetch(request, Duration::from_millis(160), Some(&cache), None),
            async {
                miss.await.unwrap();
                tokio::time::sleep(Duration::from_millis(20)).await;
                assert!(cache.get("unrelated").await.is_none());
                assert_eq!(cache.stats().error, 1);
                drop(guard);
            },
        );
        server.abort();
        assert!(matches!(result, Err(NetworkError::Timeout)));
        assert_eq!(
            cache.stats().error,
            1,
            "the waiter must not start more cache commands"
        );
    }

    #[tokio::test]
    async fn a_stalled_cache_never_moves_the_callers_deadline() {
        let origin = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", origin.local_addr().unwrap());
        // Accepts and never answers, like the cache below.
        let stalled = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let cache_url = format!("redis://{}", stalled.local_addr().unwrap());
        let network = network_for_test_engine(&url);

        let cache = Cache::valkey(&cache_url, Duration::from_secs(60));
        let limit = Duration::from_millis(100);
        let started = std::time::Instant::now();
        let request = EngineRequest::get(&url);
        let result = network
            .fetch_before(
                request.clone(),
                Duration::from_secs(5),
                started + limit,
                Some(&cache),
                None,
            )
            .await;
        assert!(matches!(result, Err(NetworkError::Timeout)), "{result:?}");
        assert!(
            started.elapsed() < Duration::from_millis(600),
            "{:?}",
            started.elapsed()
        );

        // With an origin that answers, the cache leaves it enough time.
        let server = tokio::spawn(async move {
            let app = axum::Router::new().route("/", axum::routing::get(|| async { "fresh" }));
            axum::serve(origin, app).await.unwrap();
        });
        let cache = Cache::valkey(&cache_url, Duration::from_secs(60));
        let started = std::time::Instant::now();
        let response = network
            .fetch_before(
                request,
                Duration::from_secs(5),
                started + Duration::from_millis(400),
                Some(&cache),
                None,
            )
            .await;
        server.abort();
        assert_eq!(response.unwrap().text(), "fresh");
        assert!(started.elapsed() < Duration::from_millis(400));
    }

    #[test]
    fn authentication_fields_are_recognised_without_matching_search_filters() {
        let url = reqwest::Url::parse("https://example.com/search?author=rust").unwrap();
        assert!(!has_credentials(&EngineRequest::get(url.as_str()), &url));
        let authenticated = EngineRequest::get(url.as_str()).header("X-Auth-Token", "fixture");
        assert!(has_credentials(&authenticated, &url));

        let keyed = reqwest::Url::parse("https://example.com/search?api%5Fkey=fixture").unwrap();
        assert!(url_has_credentials(&keyed));
    }

    #[tokio::test]
    async fn invalid_engine_proxy_does_not_contact_origin() {
        use axum::Router;
        use std::sync::Arc;

        let calls = Arc::new(AtomicUsize::new(0));
        let requests = Arc::clone(&calls);
        let app = Router::new().fallback(move || {
            requests.fetch_add(1, Ordering::Relaxed);
            async { "origin" }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let network = network_for_test_engine(&url);

        let result = network
            .fetch(
                EngineRequest::get(url),
                Duration::from_secs(2),
                None,
                Some("http://[::1"),
            )
            .await;
        assert!(matches!(result, Err(NetworkError::Build(_))));
        assert!(matches!(
            network.client_for(
                &reqwest::Url::parse("http://example.invalid/").unwrap(),
                Some("ftp://localhost:9000"),
                false
            ),
            Err(NetworkError::Build(_))
        ));
        server.abort();
        assert_eq!(calls.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn engine_proxy_overrides_global_proxy() {
        use axum::Router;

        let mut proxies = Vec::new();
        let mut servers = Vec::new();
        for name in ["global", "engine"] {
            let app = Router::new().fallback(move || async move { name });
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            proxies.push(format!(
                "http://localhost:{}",
                listener.local_addr().unwrap().port()
            ));
            servers.push(tokio::spawn(async move {
                axum::serve(listener, app).await.unwrap()
            }));
        }
        let mut settings = Settings::defaults();
        settings
            .outgoing
            .proxies
            .insert("http".into(), proxies[0].clone());
        let network = Network::from_settings(&settings).unwrap();
        let mut responses = Vec::new();
        for proxy in [None, Some(proxies[1].as_str()), Some(proxies[1].as_str())] {
            responses.push(
                network
                    .fetch(
                        EngineRequest::get("http://example.invalid/"),
                        Duration::from_secs(2),
                        None,
                        proxy,
                    )
                    .await,
            );
        }
        for server in servers {
            server.abort();
        }
        let bodies: Vec<_> = responses
            .into_iter()
            .map(|response| response.unwrap().text().to_string())
            .collect();
        assert_eq!(bodies, ["global", "engine", "engine"]);
    }

    #[tokio::test]
    async fn system_proxy_is_trusted_only_for_proxied_requests() {
        use axum::Router;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let calls = Arc::new(AtomicUsize::new(0));
        let requests = calls.clone();
        let app = Router::new().fallback(move |headers: HeaderMap| async move {
            requests.fetch_add(1, Ordering::Relaxed);
            headers
                .get(reqwest::header::PROXY_AUTHORIZATION)
                .map(|v| v.to_str().unwrap().to_owned())
                .unwrap_or_default()
        });
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mut settings = Settings::defaults();
        settings.outgoing.retries = 0;
        let mut network = Network::from_settings(&settings).unwrap();
        // Inject the same rules as HTTP_PROXY and NO_PROXY without mutating
        // process-wide environment variables during concurrent tests.
        network.system_proxy = Arc::new(
            Matcher::builder()
                .http(format!("http://a:b@localhost:{port}"))
                .no("localhost")
                .build(),
        );
        let response = network
            .fetch(
                EngineRequest::get("http://example.invalid/"),
                Duration::from_secs(2),
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(response.text(), "Basic YTpi");
        let direct = network
            .fetch(
                EngineRequest::get(format!("http://localhost:{port}/")),
                Duration::from_secs(2),
                None,
                None,
            )
            .await;
        server.abort();
        assert!(matches!(direct, Err(NetworkError::Build(_))));
        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn cached_responses_respect_request_cookies_headers_and_forms() {
        use axum::{Router, routing::post};
        use std::sync::Arc;

        let calls = Arc::new(AtomicUsize::new(0));
        let requests = Arc::clone(&calls);
        let app = Router::new().route(
            "/",
            post(move |headers: HeaderMap, body: String| {
                requests.fetch_add(1, Ordering::Relaxed);
                async move {
                    format!(
                        "{}|{}|{}",
                        headers[reqwest::header::COOKIE].to_str().unwrap(),
                        headers[reqwest::header::ACCEPT_LANGUAGE].to_str().unwrap(),
                        body
                    )
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let network = network_for_test_engine(&url);
        let cache = Cache::default();

        for (safe, language, form, expected) in [
            ("off", "ja", vec![], "safesearch=off|ja|"),
            ("strict", "ja", vec![], "safesearch=strict|ja|"),
            ("strict", "en", vec![], "safesearch=strict|en|"),
            (
                "strict",
                "en",
                vec![("q", "cats&safe=0"), ("safe", "2")],
                "safesearch=strict|en|q=cats%26safe%3D0&safe=2",
            ),
            (
                "strict",
                "en",
                vec![("q", "cats"), ("safe", "0&safe=2")],
                "safesearch=strict|en|q=cats&safe=0%26safe%3D2",
            ),
        ] {
            let request = EngineRequest::post(&url)
                .cookie("safesearch", safe)
                .header("Accept-Language", language)
                .header("Accept", "text/plain")
                .form(
                    form.into_iter()
                        .map(|(key, value)| (key.into(), value.into()))
                        .collect(),
                );
            let response = network
                .fetch(request, Duration::from_secs(2), Some(&cache), None)
                .await
                .unwrap();
            assert_eq!(response.text(), expected);
        }
        let repeated = EngineRequest::post(&url)
            .header("Accept", "text/plain")
            .header("Accept-Language", "en")
            .cookie("safesearch", "strict");
        let response = network
            .fetch(repeated, Duration::from_secs(2), Some(&cache), None)
            .await
            .unwrap();
        assert_eq!(response.text(), "safesearch=strict|en|");
        assert_eq!(calls.load(Ordering::Relaxed), 5);
        server.abort();
    }

    /// (If-None-Match, If-Modified-Since) as seen by a test origin.
    type ConditionalHeaders = (Option<String>, Option<String>);

    /// Conditional request headers observed by a test origin.
    #[derive(Clone, Default)]
    struct Observed(std::sync::Arc<std::sync::Mutex<Vec<ConditionalHeaders>>>);

    impl Observed {
        fn record(&self, headers: &HeaderMap) {
            let value = |name: &str| {
                headers
                    .get(name)
                    .and_then(|value| value.to_str().ok())
                    .map(str::to_string)
            };
            self.0
                .lock()
                .unwrap()
                .push((value("if-none-match"), value("if-modified-since")));
        }

        fn at(&self, index: usize) -> ConditionalHeaders {
            self.0.lock().unwrap()[index].clone()
        }
    }

    #[tokio::test]
    async fn changed_redirect_target_is_refetched_without_stale_validators() {
        use axum::extract::Path;
        use axum::response::{IntoResponse, Redirect};
        use axum::{Router, routing::get};
        use std::sync::Arc;

        let redirects = Arc::new(AtomicUsize::new(0));
        let counter = redirects.clone();
        let observed = Observed::default();
        let seen = observed.clone();
        let app = Router::new()
            .route(
                "/feed",
                get(move || {
                    let first = counter.fetch_add(1, Ordering::SeqCst) == 0;
                    async move { Redirect::temporary(if first { "/old" } else { "/new" }) }
                }),
            )
            .route(
                "/{version}",
                get(move |Path(version): Path<String>, headers: HeaderMap| {
                    seen.record(&headers);
                    async move {
                        if headers.contains_key("if-none-match")
                            || headers.contains_key("if-modified-since")
                        {
                            axum::http::StatusCode::NOT_MODIFIED.into_response()
                        } else {
                            (
                                [
                                    ("etag", "\"shared\""),
                                    ("last-modified", "Thu, 01 Jan 2026 00:00:00 GMT"),
                                ],
                                version,
                            )
                                .into_response()
                        }
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let url = format!("{base}/feed");
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mut network = network_for_test_engine(&url);
        network.retries = 0;
        let cache = Cache::memory(Duration::from_millis(250), 8 * 1024 * 1024);
        let fetch = || {
            network.fetch(
                EngineRequest::get(&url),
                Duration::from_secs(2),
                Some(&cache),
                None,
            )
        };

        let first = fetch().await.unwrap();
        assert_eq!(first.text(), "old");
        assert_eq!(first.final_url, format!("{base}/old"));
        tokio::time::sleep(Duration::from_millis(400)).await;

        let second = fetch().await.unwrap();
        assert_eq!(second.text(), "new");
        assert_eq!(second.final_url, format!("{base}/new"));
        assert_eq!(observed.at(0), (None, None));
        assert_eq!(
            observed.at(1),
            (
                Some("\"shared\"".into()),
                Some("Thu, 01 Jan 2026 00:00:00 GMT".into())
            )
        );
        assert_eq!(observed.at(2), (None, None));
        assert_eq!(fetch().await.unwrap().text(), "new");
        assert_eq!(redirects.load(Ordering::SeqCst), 3);
        server.abort();
    }

    #[tokio::test]
    async fn not_modified_reuses_the_stale_body_and_extends_the_ttl() {
        use axum::response::IntoResponse;
        use axum::{Router, routing::get};
        use std::sync::Arc;

        let hits = Arc::new(AtomicUsize::new(0));
        let observed = Observed::default();
        let counter = Arc::clone(&hits);
        let seen = observed.clone();
        let app = Router::new().route(
            "/",
            get(move |headers: HeaderMap| {
                let counter = Arc::clone(&counter);
                let seen = seen.clone();
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    seen.record(&headers);
                    if headers.contains_key("if-none-match") {
                        axum::http::StatusCode::NOT_MODIFIED.into_response()
                    } else {
                        (
                            [
                                (axum::http::header::ETAG, "\"v1\""),
                                (
                                    axum::http::header::LAST_MODIFIED,
                                    "Thu, 01 Jan 2026 00:00:00 GMT",
                                ),
                            ],
                            "content-v1",
                        )
                            .into_response()
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let network = network_for_test_engine(&url);
        let cache = Cache::memory(Duration::from_millis(250), 8 * 1024 * 1024);

        let first = network
            .fetch(
                EngineRequest::get(&url),
                Duration::from_secs(2),
                Some(&cache),
                None,
            )
            .await
            .unwrap();
        assert_eq!(first.text(), "content-v1");
        assert_eq!(observed.at(0), (None, None));

        // Let the entry expire so the next fetch revalidates.
        tokio::time::sleep(Duration::from_millis(400)).await;
        let second = network
            .fetch(
                EngineRequest::get(&url),
                Duration::from_secs(2),
                Some(&cache),
                None,
            )
            .await
            .unwrap();
        assert_eq!(second.text(), "content-v1");
        assert_eq!(
            observed.at(1),
            (
                Some("\"v1\"".into()),
                Some("Thu, 01 Jan 2026 00:00:00 GMT".into())
            )
        );

        // The 304 extended the TTL, so this one is a plain cache hit.
        let third = network
            .fetch(
                EngineRequest::get(&url),
                Duration::from_secs(2),
                Some(&cache),
                None,
            )
            .await
            .unwrap();
        assert_eq!(third.text(), "content-v1");
        assert_eq!(hits.load(Ordering::SeqCst), 2);
        server.abort();
    }

    #[tokio::test]
    async fn entries_without_validators_are_refetched_in_full() {
        use axum::{Router, routing::get};
        use std::sync::Arc;

        let hits = Arc::new(AtomicUsize::new(0));
        let observed = Observed::default();
        let counter = Arc::clone(&hits);
        let seen = observed.clone();
        let app = Router::new().route(
            "/",
            get(move |headers: HeaderMap| {
                let counter = Arc::clone(&counter);
                let seen = seen.clone();
                async move {
                    let hit = counter.fetch_add(1, Ordering::SeqCst) + 1;
                    seen.record(&headers);
                    format!("content-v{hit}")
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let network = network_for_test_engine(&url);
        let cache = Cache::memory(Duration::from_millis(250), 8 * 1024 * 1024);

        let first = network
            .fetch(
                EngineRequest::get(&url),
                Duration::from_secs(2),
                Some(&cache),
                None,
            )
            .await
            .unwrap();
        assert_eq!(first.text(), "content-v1");
        assert_eq!(observed.at(0), (None, None));

        tokio::time::sleep(Duration::from_millis(400)).await;
        let second = network
            .fetch(
                EngineRequest::get(&url),
                Duration::from_secs(2),
                Some(&cache),
                None,
            )
            .await
            .unwrap();
        assert_eq!(second.text(), "content-v2");
        // Without validators there is nothing to revalidate with.
        assert_eq!(observed.at(1), (None, None));
        assert_eq!(hits.load(Ordering::SeqCst), 2);
        server.abort();
    }

    #[tokio::test]
    async fn last_modified_alone_sends_if_modified_since() {
        use axum::response::IntoResponse;
        use axum::{Router, routing::get};
        use std::sync::Arc;

        let hits = Arc::new(AtomicUsize::new(0));
        let observed = Observed::default();
        let counter = Arc::clone(&hits);
        let seen = observed.clone();
        let app = Router::new().route(
            "/",
            get(move |headers: HeaderMap| {
                let counter = Arc::clone(&counter);
                let seen = seen.clone();
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    seen.record(&headers);
                    if headers.contains_key("if-modified-since") {
                        axum::http::StatusCode::NOT_MODIFIED.into_response()
                    } else {
                        (
                            [(
                                axum::http::header::LAST_MODIFIED,
                                "Thu, 01 Jan 2026 00:00:00 GMT",
                            )],
                            "content-v1",
                        )
                            .into_response()
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let network = network_for_test_engine(&url);
        let cache = Cache::memory(Duration::from_millis(250), 8 * 1024 * 1024);

        let first = network
            .fetch(
                EngineRequest::get(&url),
                Duration::from_secs(2),
                Some(&cache),
                None,
            )
            .await
            .unwrap();
        assert_eq!(first.text(), "content-v1");

        tokio::time::sleep(Duration::from_millis(400)).await;
        let second = network
            .fetch(
                EngineRequest::get(&url),
                Duration::from_secs(2),
                Some(&cache),
                None,
            )
            .await
            .unwrap();
        assert_eq!(second.text(), "content-v1");
        assert_eq!(
            observed.at(1),
            (None, Some("Thu, 01 Jan 2026 00:00:00 GMT".into()))
        );
        assert_eq!(hits.load(Ordering::SeqCst), 2);
        server.abort();
    }

    #[tokio::test]
    async fn both_validators_are_sent_and_new_content_replaces_the_cache() {
        use axum::response::IntoResponse;
        use axum::{Router, routing::get};
        use std::sync::Arc;

        let hits = Arc::new(AtomicUsize::new(0));
        let observed = Observed::default();
        let counter = Arc::clone(&hits);
        let seen = observed.clone();
        let app = Router::new().route(
            "/",
            get(move |headers: HeaderMap| {
                let counter = Arc::clone(&counter);
                let seen = seen.clone();
                async move {
                    let hit = counter.fetch_add(1, Ordering::SeqCst) + 1;
                    seen.record(&headers);
                    let if_none_match = headers.get("if-none-match").and_then(|v| v.to_str().ok());
                    if if_none_match == Some("\"v2\"") {
                        axum::http::StatusCode::NOT_MODIFIED.into_response()
                    } else if hit == 1 {
                        (
                            [
                                (axum::http::header::ETAG, "\"v1\""),
                                (
                                    axum::http::header::LAST_MODIFIED,
                                    "Thu, 01 Jan 2026 00:00:00 GMT",
                                ),
                            ],
                            "content-v1",
                        )
                            .into_response()
                    } else {
                        (
                            [
                                (axum::http::header::ETAG, "\"v2\""),
                                (
                                    axum::http::header::LAST_MODIFIED,
                                    "Fri, 02 Jan 2026 00:00:00 GMT",
                                ),
                            ],
                            "content-v2",
                        )
                            .into_response()
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let network = network_for_test_engine(&url);
        let cache = Cache::memory(Duration::from_millis(250), 8 * 1024 * 1024);

        let first = network
            .fetch(
                EngineRequest::get(&url),
                Duration::from_secs(2),
                Some(&cache),
                None,
            )
            .await
            .unwrap();
        assert_eq!(first.text(), "content-v1");
        assert_eq!(observed.at(0), (None, None));

        tokio::time::sleep(Duration::from_millis(400)).await;
        let second = network
            .fetch(
                EngineRequest::get(&url),
                Duration::from_secs(2),
                Some(&cache),
                None,
            )
            .await
            .unwrap();
        // The content changed: both validators go out and the new body wins.
        assert_eq!(second.text(), "content-v2");
        assert_eq!(
            observed.at(1),
            (
                Some("\"v1\"".into()),
                Some("Thu, 01 Jan 2026 00:00:00 GMT".into())
            )
        );

        // The replacement kept its own validators for the next revalidation.
        tokio::time::sleep(Duration::from_millis(400)).await;
        let third = network
            .fetch(
                EngineRequest::get(&url),
                Duration::from_secs(2),
                Some(&cache),
                None,
            )
            .await
            .unwrap();
        assert_eq!(third.text(), "content-v2");
        assert_eq!(
            observed.at(2),
            (
                Some("\"v2\"".into()),
                Some("Fri, 02 Jan 2026 00:00:00 GMT".into())
            )
        );
        assert_eq!(hits.load(Ordering::SeqCst), 3);
        server.abort();
    }

    #[tokio::test]
    async fn a_fully_cleared_cache_fetches_without_conditional_headers() {
        use axum::response::IntoResponse;
        use axum::{Router, routing::get};
        use std::sync::Arc;

        let hits = Arc::new(AtomicUsize::new(0));
        let observed = Observed::default();
        let counter = Arc::clone(&hits);
        let seen = observed.clone();
        let app = Router::new().route(
            "/",
            get(move |headers: HeaderMap| {
                let counter = Arc::clone(&counter);
                let seen = seen.clone();
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    seen.record(&headers);
                    ([(axum::http::header::ETAG, "\"v1\"")], "content-v1").into_response()
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let network = network_for_test_engine(&url);
        let cache = Cache::memory(Duration::from_millis(250), 8 * 1024 * 1024);

        let first = network
            .fetch(
                EngineRequest::get(&url),
                Duration::from_secs(2),
                Some(&cache),
                None,
            )
            .await
            .unwrap();
        assert_eq!(first.text(), "content-v1");
        assert_eq!(observed.at(0), (None, None));

        // Nothing is left to revalidate after the entry is gone: the fetch
        // behaves exactly like the pre-conditional-GET path.
        cache.clear().await;
        let second = network
            .fetch(
                EngineRequest::get(&url),
                Duration::from_secs(2),
                Some(&cache),
                None,
            )
            .await
            .unwrap();
        assert_eq!(second.text(), "content-v1");
        assert_eq!(observed.at(1), (None, None));
        assert_eq!(hits.load(Ordering::SeqCst), 2);
        server.abort();
    }

    #[test]
    fn invalid_ca_bundle_fails_instead_of_disabling_verification() {
        let mut outgoing = crate::settings::Outgoing::default();
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), b"not a certificate").unwrap();
        outgoing.ca_bundle = Some(file.path().to_string_lossy().into_owned());
        assert!(build_client(&outgoing, None, reqwest::redirect::Policy::none(), None).is_err());
        outgoing.ca_bundle = Some("/nonexistent/rustxng-ca.pem".into());
        assert!(build_client(&outgoing, None, reqwest::redirect::Policy::none(), None).is_err());
        assert!(outgoing.verify);
    }

    /// The media budget is a fixed number of slots, and every attempt must
    /// give its slot back even when the fetch fails or times out.
    #[tokio::test]
    async fn media_fetches_release_their_slot() {
        let network = Network::from_settings(&crate::settings::Settings::defaults()).unwrap();
        assert_eq!(
            network.media_slots.available_permits(),
            MAX_CONCURRENT_MEDIA,
            "the media budget must start full"
        );
        for _ in 0..(MAX_CONCURRENT_MEDIA + 2) {
            let request = EngineRequest::get("https://media.invalid/x.png");
            let outcome = network
                .fetch_image(request, Duration::from_millis(50), 1024)
                .await;
            assert!(outcome.is_err(), "an unresolvable host cannot succeed");
            assert_eq!(
                network.media_slots.available_permits(),
                MAX_CONCURRENT_MEDIA,
                "a failed media read must not leak its slot"
            );
        }
    }

    /// Only `MAX_CONCURRENT_MEDIA` media reads can run at once.
    #[tokio::test]
    async fn media_reads_are_bounded_by_the_slot_count() {
        let network = Network::from_settings(&crate::settings::Settings::defaults()).unwrap();
        let mut held = Vec::new();
        for _ in 0..MAX_CONCURRENT_MEDIA {
            held.push(
                network
                    .media_slots
                    .clone()
                    .try_acquire_owned()
                    .expect("the budget starts full"),
            );
        }
        assert!(
            network.media_slots.clone().try_acquire_owned().is_err(),
            "the budget must not grow past MAX_CONCURRENT_MEDIA"
        );
    }

    #[test]
    fn proxy_keys_select_the_scheme_they_name() {
        let mut outgoing = crate::settings::Outgoing::default();
        outgoing
            .proxies
            .insert("https".into(), "socks5h://127.0.0.1:9050".into());
        assert!(
            build_client(&outgoing, None, reqwest::redirect::Policy::none(), None).is_ok(),
            "an https-only route must build"
        );

        outgoing.proxies.clear();
        outgoing
            .proxies
            .insert("fpt".into(), "socks5h://127.0.0.1:9050".into());
        // A typo used to be accepted silently and then applied to every
        // scheme, which changed the egress route without any signal.
        let error = match build_client(&outgoing, None, reqwest::redirect::Policy::none(), None) {
            Ok(_) => panic!("an unknown proxy key is a configuration error"),
            Err(error) => error,
        };
        assert!(
            error.to_string().contains("unsupported proxy key"),
            "{error}"
        );
    }

    #[test]
    fn the_default_user_agent_is_honest_and_never_imitates_a_browser() {
        let network = network_with(|_| {});
        let first = network.user_agent();
        assert_eq!(first, network.user_agent());
        assert!(first.starts_with("rustxng/"), "{first}");
        assert!(!first.contains("Mozilla"), "{first}");
    }

    #[test]
    fn redirects_cannot_forward_a_desktop_agent_to_an_api() {
        let web = reqwest::Url::parse("https://example.org/").unwrap();
        let api = reqwest::Url::parse("https://pypi.org/pypi/demo/json").unwrap();
        assert!(!redirect_preserves_identity(
            false,
            std::slice::from_ref(&web),
            &api
        ));
        assert!(redirect_preserves_identity(
            true,
            std::slice::from_ref(&web),
            &api
        ));
        assert!(redirect_preserves_identity(
            false,
            std::slice::from_ref(&web),
            &web
        ));
        assert!(redirect_preserves_identity(
            false,
            &[api.clone(), web],
            &api
        ));
    }

    #[test]
    fn invalid_user_agent_configuration_fails_closed() {
        let web = EngineRequest::get("https://www.bing.com/search");
        let api = EngineRequest::get("https://pypi.org/pypi/demo/json");
        let network = network_with(|outgoing| {
            outgoing.identified_ua = false;
            outgoing.useragent_suffix = "extra\r\nInjected: value".into();
            outgoing.contact = "address\nInjected: value".into();
        });
        for request in [web, api] {
            assert!(matches!(
                network.request_headers(&request),
                Err(NetworkError::Build(_))
            ));
        }
    }

    #[test]
    fn desktop_agent_applies_only_to_web_requests() {
        let desktop = "Mozilla/5.0 (X11; Linux x86_64; rv:136.0) Gecko/20100101 Firefox/136.0";
        assert_eq!(
            network_with(|o| o.identified_ua = false).user_agent(),
            desktop
        );
        let network = network_with(|outgoing| {
            outgoing.identified_ua = false;
            outgoing.useragent_suffix = "(extra)".into();
            outgoing.contact = "ops@example.org".into();
        });
        let web = EngineRequest::get("https://www.bing.com/search");
        assert_eq!(
            network.request_headers(&web).unwrap()["user-agent"],
            format!("{desktop} (extra)")
        );
        for host in DOCUMENTED_API_SUFFIXES {
            let api =
                EngineRequest::get(format!("https://{host}/")).header("User-Agent", "override");
            assert_eq!(
                network.request_headers(&api).unwrap()["user-agent"],
                identified_user_agent("ops@example.org")
            );
        }
    }

    #[tokio::test]
    async fn media_does_not_inherit_private_engine_endpoints() {
        use axum::{Router, routing::get};
        use std::sync::Arc;
        let hits = Arc::new(AtomicUsize::new(0));
        let counter = hits.clone();
        let app = Router::new().route(
            "/",
            get(move || {
                counter.fetch_add(1, Ordering::SeqCst);
                async { "engine" }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mut settings = Settings::defaults();
        let mut engine = crate::settings::EngineConfig::new("private", "mwmbl", "", &["general"]);
        engine.base_url = Some(url.clone());
        settings.engines = vec![engine];
        let network = Network::from_settings(&settings).unwrap();
        let unconfigured = Network::from_settings(&Settings::defaults()).unwrap();
        assert!(matches!(
            unconfigured
                .fetch(EngineRequest::get(&url), Duration::from_secs(2), None, None)
                .await,
            Err(NetworkError::Build(_))
        ));
        assert!(matches!(
            network
                .fetch_image(EngineRequest::get(&url), Duration::from_secs(2), 32)
                .await,
            Err(NetworkError::Build(_))
        ));
        assert_eq!(hits.load(Ordering::SeqCst), 0);
        assert_eq!(
            network
                .fetch(EngineRequest::get(&url), Duration::from_secs(2), None, None)
                .await
                .unwrap()
                .text(),
            "engine"
        );
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        server.abort();
    }

    #[tokio::test]
    async fn media_redirects_cannot_contact_private_targets() {
        use axum::{Router, routing::get};
        use std::sync::Arc;
        let hits = Arc::new(AtomicUsize::new(0));
        let counter = hits.clone();
        let target = Router::new().fallback(move || {
            counter.fetch_add(1, Ordering::SeqCst);
            async { "private" }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_port = listener.local_addr().unwrap().port();
        let private_server =
            tokio::spawn(async move { axum::serve(listener, target).await.unwrap() });
        let app = Router::new()
            .route(
                "/literal",
                get(move || async move {
                    axum::response::Redirect::temporary(&format!("http://127.0.0.1:{target_port}/"))
                }),
            )
            .route(
                "/name",
                get(move || async move {
                    axum::response::Redirect::temporary(&format!("http://localhost:{target_port}/"))
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = crate::fetch::public_client(
            &crate::settings::Outgoing::default(),
            &[("example.com".into(), address)],
        )
        .unwrap()
        .0;
        let mut network = Network::from_settings(&Settings::defaults())
            .unwrap()
            .with_test_media_client(client);
        network.retries = 0;
        for path in ["literal", "name"] {
            let url = format!("http://example.com:{}/{path}", address.port());
            assert!(
                network
                    .fetch_image(EngineRequest::get(url), Duration::from_secs(2), 32)
                    .await
                    .is_err()
            );
        }
        assert_eq!(hits.load(Ordering::SeqCst), 0);
        server.abort();
        private_server.abort();
    }

    #[tokio::test]
    async fn media_size_limit_stops_before_end_of_stream() {
        use axum::{Router, body::Body, routing::get};
        use futures::StreamExt;
        let app = Router::new().route(
            "/",
            get(|| async {
                Body::from_stream(
                    futures::stream::once(async {
                        Ok::<_, std::convert::Infallible>(vec![b'x'; 33])
                    })
                    .chain(futures::stream::pending()),
                )
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = crate::fetch::public_client(
            &crate::settings::Outgoing::default(),
            &[("example.com".into(), address)],
        )
        .unwrap()
        .0;
        let network = Network::from_settings(&Settings::defaults())
            .unwrap()
            .with_test_media_client(client);
        let result = tokio::time::timeout(
            Duration::from_secs(2),
            network.fetch_image(
                EngineRequest::get(format!("http://example.com:{}/", address.port())),
                Duration::from_secs(8),
                32,
            ),
        )
        .await
        .expect("must reject without waiting for EOF");
        assert!(matches!(result, Err(NetworkError::TooLarge(32))));
        server.abort();
    }

    #[tokio::test]
    async fn image_limits_apply_to_decoded_bytes_and_accept_the_exact_limit() {
        use axum::{Router, routing::get};
        use std::sync::Arc;

        let requests = Arc::new(AtomicUsize::new(0));
        let counter = requests.clone();
        let app = Router::new()
            .route(
                "/exact",
                get(|| async {
                    (
                        [(reqwest::header::CONTENT_TYPE, "image/png")],
                        vec![b'x'; 32],
                    )
                }),
            )
            .route(
                "/compressed",
                get(move || {
                    counter.fetch_add(1, Ordering::SeqCst);
                    async {
                        // Compressed 33 bytes; decoded limit is 32.
                        (
                            [
                                (reqwest::header::CONTENT_TYPE, "image/png"),
                                (reqwest::header::CONTENT_ENCODING, "gzip"),
                            ],
                            vec![
                                31, 139, 8, 0, 0, 0, 0, 0, 2, 3, 171, 168, 32, 0, 0, 172, 211, 191,
                                111, 33, 0, 0, 0,
                            ],
                        )
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = crate::fetch::public_client(
            &crate::settings::Outgoing::default(),
            &[("example.com".into(), address)],
        )
        .unwrap()
        .0;
        let mut network = Network::from_settings(&Settings::defaults())
            .unwrap()
            .with_test_media_client(client);
        network.retries = 2;
        let response = network
            .fetch_image(
                EngineRequest::get(format!("http://example.com:{}/exact", address.port())),
                Duration::from_secs(2),
                32,
            )
            .await
            .unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(response.header("content-type"), Some("image/png"));
        assert_eq!(response.body.as_slice(), [b'x'; 32]);
        let error = network
            .fetch_image(
                EngineRequest::get(format!("http://example.com:{}/compressed", address.port())),
                Duration::from_secs(2),
                32,
            )
            .await
            .unwrap_err();
        assert!(matches!(error, NetworkError::TooLarge(32)), "{error}");
        assert_eq!(requests.load(Ordering::SeqCst), 1);
        server.abort();
    }

    #[test]
    fn captcha_pages_are_recognised() {
        assert_eq!(
            classify_status(403, "please solve the captcha"),
            FailureKind::Captcha
        );
        assert_eq!(classify_status(403, "denied"), FailureKind::AccessDenied);
        assert_eq!(classify_status(429, ""), FailureKind::TooManyRequests);
        assert_eq!(classify_status(500, ""), FailureKind::Http);
    }

    fn network_with(configure: impl FnOnce(&mut crate::settings::Outgoing)) -> Network {
        let mut settings = Settings::default();
        configure(&mut settings.outgoing);
        Network::from_settings(&settings).expect("network")
    }

    #[test]
    fn documented_api_hosts_are_recognised_exactly() {
        assert!(is_documented_api_host(
            "https://en.wikipedia.org/w/api.php?x=1"
        ));
        assert!(is_documented_api_host("https://crates.io/api/v1/crates"));
        assert!(is_documented_api_host(
            "https://pypi.org./pypi/requests/json"
        ));
        assert!(is_documented_api_host(
            "https://api.github.com/search/repositories"
        ));
        assert!(is_documented_api_host(
            "https://api2.marginalia-search.com/search"
        ));
        assert!(is_documented_api_host("https://qiita.com/api/v2/items"));
        assert!(is_documented_api_host("https://zenn.dev/api/search"));
        assert!(is_documented_api_host("https://photon.komoot.io/api/"));
        assert!(is_documented_api_host("https://api.perplexity.ai/search"));
        assert!(is_documented_api_host("https://api.linkup.so/v1/search"));
        assert!(is_documented_api_host("https://api.deepseek.com/"));
        assert!(is_documented_api_host("https://api.exa.ai/search"));
        assert!(is_documented_api_host(
            "https://api.search.brave.com/res/v1/web/search"
        ));
        assert!(!is_documented_api_host("https://api.exa.ai.example.org/"));
        assert!(!is_documented_api_host("https://github.com/search"));
        assert!(!is_documented_api_host("https://evilcrates.io/"));
        assert!(!is_documented_api_host("https://www.bing.com/search"));
    }

    #[test]
    fn an_identified_instance_always_sends_the_same_honest_user_agent() {
        let network = network_with(|outgoing| {
            outgoing.identified_ua = true;
            outgoing.contact = "ops@example.org".into();
        });
        let first = network.user_agent();
        assert_eq!(first, network.user_agent());
        assert!(first.starts_with("rustxng/"), "{first}");
        assert!(first.contains("ops@example.org"));
        assert!(!first.contains("Mozilla"));
        // The unconfigured default identifies itself too.
        assert!(network_with(|_| {}).user_agent().starts_with("rustxng/"));
    }

    #[test]
    fn a_domain_can_have_its_own_spacing() {
        let network = network_with(|outgoing| {
            outgoing.host_spacing_ms = 1100;
            outgoing
                .host_spacing_overrides
                .insert("wikipedia.org".into(), 200);
            outgoing
                .host_spacing_overrides
                .insert("ja.wikipedia.org".into(), 0);
        });
        assert_eq!(
            network.spacing_for("en.wikipedia.org"),
            Duration::from_millis(200)
        );
        assert_eq!(network.spacing_for("ja.wikipedia.org"), Duration::ZERO);
        assert_eq!(
            network.spacing_for("crates.io"),
            Duration::from_millis(1100)
        );
        assert_eq!(
            network.spacing_for("notwikipedia.org"),
            Duration::from_millis(1100)
        );
    }

    #[tokio::test]
    async fn requests_to_one_host_are_spaced_and_a_busy_host_is_skipped() {
        let network = network_with(|outgoing| outgoing.host_spacing_ms = 200);
        let budget = Duration::from_secs(5);
        let started = std::time::Instant::now();
        network
            .wait_for_host_slot("https://api.example.org/a", budget)
            .await
            .unwrap();
        // A different host does not wait.
        network
            .wait_for_host_slot("https://other.example.org/a", budget)
            .await
            .unwrap();
        assert!(started.elapsed() < Duration::from_millis(100));
        network
            .wait_for_host_slot("https://api.example.org/b", budget)
            .await
            .unwrap();
        assert!(started.elapsed() >= Duration::from_millis(190));
        // The next slot is 200 ms away: a 50 ms budget gives up instead.
        let result = network
            .wait_for_host_slot("https://api.example.org/c", Duration::from_millis(50))
            .await;
        assert!(matches!(result, Err(NetworkError::Timeout)));
    }
    // -------------------------------------------------------------------------
    // Retry-After（429 の待機時間の指示。RFC 9110 §10.2.3）
    // -------------------------------------------------------------------------

    #[tokio::test]
    async fn stale_get_is_available_during_refresh_and_on_transient_failure() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let network = network_for_test_engine(&url);
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        let app = axum::Router::new().fallback(move || {
            let call = counter.fetch_add(1, Ordering::Relaxed);
            async move {
                if call == 0 {
                    (axum::http::StatusCode::OK, "fresh")
                } else {
                    (axum::http::StatusCode::SERVICE_UNAVAILABLE, "down")
                }
            }
        });
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let cache = Cache::memory(Duration::ZERO, 1024 * 1024);
        let fetch = || {
            network.fetch(
                EngineRequest::get(&url),
                Duration::from_secs(2),
                Some(&cache),
                None,
            )
        };
        assert_eq!(fetch().await.unwrap().body.as_slice(), b"fresh");
        let key = request_cache_key(&EngineRequest::get(&url), None).unwrap();
        let lock = cache.request_lock(&key);
        let guard = lock.mutex.lock().await;
        assert_eq!(fetch().await.unwrap().body.as_slice(), b"fresh");
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        drop(guard);
        assert_eq!(fetch().await.unwrap().body.as_slice(), b"fresh");
        assert_eq!(calls.load(Ordering::Relaxed), 3);
        server.abort();
    }

    #[tokio::test]
    async fn cancelled_waiters_do_not_consume_host_slots() {
        let network = network_with(|outgoing| outgoing.host_spacing_ms = 500);
        let wait = || network.wait_for_host_slot("https://example.org", Duration::from_secs(5));
        wait().await.unwrap();
        let slot = network.host_slots.lock().unwrap()["example.org"].clone();
        let before = *slot.lock().await;
        for _ in 0..3 {
            assert!(
                tokio::time::timeout(Duration::from_millis(5), wait())
                    .await
                    .is_err()
            );
        }
        assert_eq!(*slot.lock().await, before);
    }

    #[test]
    fn retry_after_seconds_is_honoured() {
        let mut headers = BTreeMap::new();
        headers.insert("retry-after".to_string(), "3".to_string());
        assert_eq!(parse_retry_after(&headers), Some(Duration::from_secs(3)));
    }

    #[test]
    fn retry_after_never_shortens_a_long_delay() {
        let mut headers = BTreeMap::new();
        headers.insert("retry-after".to_string(), "86400".to_string());
        assert_eq!(
            parse_retry_after(&headers),
            Some(Duration::from_secs(86400))
        );
    }

    #[test]
    fn retry_after_http_date_uses_the_origin_clock_hint() {
        let date = chrono::Utc::now() + chrono::Duration::seconds(15);
        let headers = BTreeMap::from([(
            "retry-after".into(),
            date.format("%a, %d %b %Y %H:%M:%S GMT").to_string(),
        )]);
        let delay = parse_retry_after(&headers).unwrap();
        assert!((13..=15).contains(&delay.as_secs()));
    }

    #[test]
    fn retry_after_missing_is_none() {
        assert_eq!(parse_retry_after(&BTreeMap::new()), None);
        let mut headers = BTreeMap::new();
        headers.insert("retry-after".to_string(), "".to_string());
        assert_eq!(parse_retry_after(&headers), None);
    }

    #[tokio::test]
    async fn retryable_statuses_retry_once() {
        for status in [429, 502, 503, 504] {
            retry_status(status).await;
        }
    }

    async fn retry_status(status: u16) {
        use axum::response::IntoResponse;
        use axum::{Router, routing::get};
        use std::sync::Arc;

        let calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        let app = Router::new().route(
            "/",
            get(move || {
                let counter = Arc::clone(&counter);
                async move {
                    if counter.fetch_add(1, Ordering::SeqCst) == 0 {
                        (
                            axum::http::StatusCode::from_u16(status).unwrap(),
                            [(axum::http::header::RETRY_AFTER, "0")],
                        )
                            .into_response()
                    } else {
                        "ok".into_response()
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let network = network_for_test_engine(&format!("http://{addr}/"));
        let response = network
            .fetch(
                EngineRequest::get(format!("http://{addr}/")),
                Duration::from_secs(5),
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(calls.load(Ordering::Relaxed), 2, "retry count for {status}");
        server.abort();
    }

    #[test]
    fn engine_redirects_may_not_leave_for_a_private_destination() {
        let engine = reqwest::Url::parse("https://engine.example/search?q=x").unwrap();
        for (target, expected) in [
            ("https://engine.example/search?q=y", true),
            ("https://engine.example:443/other", true),
            ("https://cdn.example/answer.json", true),
            ("http://engine.example/other", true),
            // A public host on another port is a destination the resolver can
            // validate, so it is allowed; only private ports are not exempt.
            ("https://engine.example:8443/other", true),
            ("https://127.0.0.1/secret", false),
            ("https://169.254.169.254/latest/meta-data/", false),
            ("http://10.1.2.3/admin", false),
            ("http://localhost:8080/", false),
            ("http://[::1]/", false),
            ("file:///etc/passwd", false),
        ] {
            let target = reqwest::Url::parse(target).unwrap();
            assert_eq!(
                allowed_by_default(Some(&engine), &target),
                expected,
                "{target}"
            );
        }
        // A configured private endpoint keeps working while the redirect stays
        // on its own origin, but a hop onto another loopback port is another
        // service and is refused.
        let private = reqwest::Url::parse("http://127.0.0.1:8080/api").unwrap();
        assert!(allowed_by_default(
            Some(&private),
            &reqwest::Url::parse("http://127.0.0.1:8080/api/v2").unwrap()
        ));
        assert!(!allowed_by_default(
            Some(&private),
            &reqwest::Url::parse("http://127.0.0.1:9090/admin").unwrap()
        ));
    }

    #[tokio::test]
    async fn engine_redirects_to_private_targets_are_refused() {
        use axum::Router;
        use axum::response::Redirect;

        // The engine answers 302 onto a host that is not its own. The client
        // has to refuse the hop before it connects anywhere.
        let app =
            Router::new().fallback(|| async { Redirect::temporary("http://10.255.255.1/secret") });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let network = network_for_test_engine(&format!("http://{addr}/"));
        let refused = network
            .fetch(
                EngineRequest::get(format!("http://{addr}/search")),
                Duration::from_secs(5),
                None,
                None,
            )
            .await;
        server.abort();
        let message = match refused {
            Err(NetworkError::Transport(message)) => message,
            other => panic!("the redirect has to be refused: {other:?}"),
        };
        assert!(message.contains("redirect"), "{message}");
    }

    #[tokio::test]
    async fn engine_bodies_are_cut_at_the_engine_limit() {
        use axum::Router;

        let app = Router::new().fallback(|| async { "A".repeat(ENGINE_MAX_BODY_BYTES + 1) });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let network = network_for_test_engine(&format!("http://{addr}/"));
        let result = network
            .fetch(
                EngineRequest::get(format!("http://{addr}/search")),
                Duration::from_secs(10),
                None,
                None,
            )
            .await;
        server.abort();
        assert!(
            matches!(result, Err(NetworkError::TooLarge(ENGINE_MAX_BODY_BYTES))),
            "{result:?}"
        );
    }
    #[test]
    fn only_enabled_engine_hosts_are_exempt() {
        let mut settings = crate::settings::Settings::defaults();
        let mut primary =
            crate::settings::EngineConfig::new("self hosted", "json_engine", "sh", &["general"]);
        primary.base_url = Some("https://Search.Internal./api".into());
        let mut templated =
            crate::settings::EngineConfig::new("templated", "json_engine", "tp", &["general"]);
        templated.search_url = Some("http://engine.lan:8080/search?q={query}&p={pageno}".into());
        let mut disabled =
            crate::settings::EngineConfig::new("disabled", "json_engine", "dis", &["general"]);
        disabled.base_url = Some("http://off.internal/".into());
        disabled.disabled = Some(true);
        settings.engines = vec![primary, templated, disabled];

        let hosts = configured_engine_hosts(&settings);
        assert!(hosts.contains(&"search.internal".to_string()), "{hosts:?}");
        assert!(hosts.contains(&"engine.lan".to_string()), "{hosts:?}");
        assert!(
            !hosts.contains(&"off.internal".to_string()),
            "disabled engines are not exempt: {hosts:?}"
        );
    }

    #[test]
    fn redirects_crossing_origins_are_restricted() {
        use std::collections::BTreeSet;
        let engine = reqwest::Url::parse("https://engine.example/search").unwrap();
        let same = reqwest::Url::parse("https://engine.example/next").unwrap();
        let public = reqwest::Url::parse("https://other.example/next").unwrap();
        let trusted = reqwest::Url::parse("http://engine.lan/search").unwrap();
        let mut hosts = BTreeSet::new();
        hosts.insert("engine.lan".to_string());

        assert!(redirect_allowed(Some(&engine), &same, false, &hosts));
        assert!(redirect_allowed(Some(&engine), &public, false, &hosts));
        assert!(
            !redirect_allowed(Some(&engine), &public, true, &hosts),
            "a proxy hides the destination from the resolver"
        );
        assert!(
            !redirect_allowed(Some(&engine), &trusted, false, &hosts),
            "another configured engine is not a redirect target"
        );
    }

    /// The redirect rule with no proxy and no configured engine hosts.
    fn allowed_by_default(previous: Option<&reqwest::Url>, target: &reqwest::Url) -> bool {
        redirect_allowed(previous, target, false, &std::collections::BTreeSet::new())
    }

    #[tokio::test]
    async fn cached_response_reuses_body_allocation_via_arc() {
        use axum::Router;
        use std::sync::Arc;

        let calls = Arc::new(AtomicUsize::new(0));
        let requests = Arc::clone(&calls);
        let app = Router::new().fallback(move || {
            requests.fetch_add(1, Ordering::Relaxed);
            async { "shared-response-body" }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let network = network_for_test_engine(&url);
        let cache = Cache::memory(Duration::from_secs(60), 1024 * 1024);

        let first = network
            .fetch(
                EngineRequest::get(&url),
                Duration::from_secs(2),
                Some(&cache),
                None,
            )
            .await
            .unwrap();
        let second = network
            .fetch(
                EngineRequest::get(&url),
                Duration::from_secs(2),
                Some(&cache),
                None,
            )
            .await
            .unwrap();

        server.abort();
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert_eq!(first.body.as_slice(), b"shared-response-body");
        assert!(
            Arc::ptr_eq(&first.body, &second.body),
            "cache hits should share the Arc<Vec<u8>> body allocation without copying"
        );
    }
}
