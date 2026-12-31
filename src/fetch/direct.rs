// SPDX-License-Identifier: AGPL-3.0-or-later
//! Direct page fetching shared by MCP `read_page` and HTTP raw content, safe
//! against server-side request forgery.
//!
//! Search results come from third parties, so a returned URL may point at a
//! private service, a hostname may resolve to one, and a public page may
//! redirect to one. This fetcher therefore:
//!
//! - refuses literal addresses that are not globally routable, IPv4 and IPv6,
//! - resolves hostnames itself and connects only to public addresses (the
//!   checked answers are the ones used, so DNS rebinding cannot swap them),
//! - checks every redirect hop the same way,
//! - stops reading a body after `MAX_BODY_BYTES` decoded bytes, and
//! - parses at most `MAX_CONCURRENT` pages at a time, off the async runtime.
//!
//! It does not use the shared response cache, whose entries may have been
//! fetched without these checks. The separate page cache stores only responses
//! admitted through this path; it is never shared with engine response caching.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::fmt::Write as _;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use reqwest::dns::{Addrs, Name, Resolve, Resolving};

use super::AcceptLanguage;
use super::cache::{CacheMetadata, CachePolicy, PageCache, ServedPage, ServedPageBody};
use crate::network::{CappedReadError, read_capped_body, retry_after_delay};

/// Decoded body bytes read from one page at most.
pub const MAX_BODY_BYTES: usize = 4 * 1024 * 1024;
/// Hard upper bound for the configured decoded body limit (32 MiB).
pub const MAX_BODY_BYTES_MAX: usize = 32 * 1024 * 1024;

/// Format a byte count the way readers and settings mention it.
pub(crate) fn body_limit_label(bytes: usize) -> String {
    format!("{} MiB", bytes / (1024 * 1024))
}

/// Decodes using the header charset, a first-KiB meta declaration, or UTF-8.
pub fn decode_text(body: &[u8], content_type: &str) -> String {
    let encoding =
        crate::content::declared_encoding(body, content_type).unwrap_or(encoding_rs::UTF_8);
    // `decode` honours a BOM over the declared label and maps malformed
    // sequences to U+FFFD, matching browser behaviour.
    encoding.decode(body).0.into_owned()
}

/// Classify a page-read error for the `raw_content_status` field. Returns
/// one of `too_large`, `robots_blocked`, `render_failed`, `extract_failed`,
/// `fetch_failed` or `unknown`.
pub fn classify_fetch_error(error: &str) -> &'static str {
    if error.contains("decoded body limit") || error.contains("body limit") {
        "too_large"
    } else if error.contains("robots.txt") {
        "robots_blocked"
    } else if error.contains("page rendering") || error.contains("page renderer") {
        "render_failed"
    } else if error.contains("no readable text") {
        "extract_failed"
    } else if [
        "answered",
        "could not be fetched",
        "could not be read",
        "took too long",
        "not a text page",
        "not a valid URL",
        "only public",
        "not a PDF",
    ]
    .iter()
    .any(|needle| error.contains(needle))
    {
        "fetch_failed"
    } else {
        "unknown"
    }
}

/// Pages fetched and parsed at the same time at most.
const MAX_CONCURRENT: usize = 4;
/// Time for connecting, redirects and the whole body.
const FETCH_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_REDIRECTS: usize = 5;
/// How long a site's robots.txt is remembered.
const ROBOTS_TTL: Duration = Duration::from_secs(3600);
/// Robots policies are remembered per origin; the cache is capped so a
/// public scrape endpoint walked across many hosts cannot grow it without
/// limit. A full cache of fresh entries simply stops remembering.
const MAX_ROBOTS_HOSTS: usize = 512;
/// robots.txt bytes read at most (RFC 9309 asks parsers to accept 500 KiB).
const ROBOTS_MAX_BYTES: usize = 500 * 1024;

fn encode_location_bytes(bytes: &[u8]) -> String {
    let mut location = String::with_capacity(bytes.len());
    for &byte in bytes {
        if (0x20..=0x7e).contains(&byte) {
            location.push(byte as char);
        } else {
            write!(&mut location, "%{byte:02X}").expect("writing to a string cannot fail");
        }
    }
    location
}

fn redirect_location(
    base: &reqwest::Url,
    value: &reqwest::header::HeaderValue,
) -> Result<reqwest::Url, String> {
    base.join(&encode_location_bytes(value.as_bytes()))
        .map_err(|_| "redirect has an invalid Location".to_string())
}

/// Whether an address is globally routable (not loopback, private, link
/// local, shared, multicast, documentation or otherwise reserved).
pub fn is_global(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => is_global_v4(address),
        IpAddr::V6(address) => is_global_v6(address),
    }
}

fn is_global_v4(address: Ipv4Addr) -> bool {
    let [a, b, c, _] = address.octets();
    !(a == 0
        || a == 10
        || a == 127
        || a >= 224
        || (a == 100 && (64..128).contains(&b))
        || (a == 169 && b == 254)
        || (a == 172 && (16..32).contains(&b))
        || (a == 192 && b == 168)
        || (a == 192 && b == 0 && c == 0)
        || (a == 192 && b == 0 && c == 2)
        || (a == 192 && b == 88 && c == 99)
        || (a == 198 && (18..20).contains(&b))
        || (a == 198 && b == 51 && c == 100)
        || (a == 203 && b == 0 && c == 113))
}

fn is_global_v6(address: Ipv6Addr) -> bool {
    if let Some(v4) = address.to_ipv4_mapped() {
        return is_global_v4(v4);
    }
    let segments = address.segments();
    let embedded_v4 = |high: u16, low: u16| {
        Ipv4Addr::new((high >> 8) as u8, high as u8, (low >> 8) as u8, low as u8)
    };
    match segments[0] {
        // NAT64 (64:ff9b::/96) reaches the embedded IPv4 address.
        0x0064 if segments[1] == 0xff9b && segments[2..6] == [0; 4] => {
            is_global_v4(embedded_v4(segments[6], segments[7]))
        }
        // 6to4 (2002::/16) reaches the embedded IPv4 address.
        0x2002 => is_global_v4(embedded_v4(segments[1], segments[2])),
        // Teredo, benchmarking and other IETF protocol assignments; documentation.
        0x2001 => segments[1] >= 0x0200 && segments[1] != 0x0db8,
        // Only global unicast (2000::/3) is public; this also excludes
        // ::/8 (loopback, unspecified, IPv4-compatible), fc00::/7, fe80::/10
        // and ff00::/8.
        first => (0x2000..0x4000).contains(&first) && first != 0x3fff,
    }
}

/// Whether a URL may be fetched: http(s) and not a literal non-global address.
/// Hostnames are checked when they are resolved.
pub fn is_fetchable(url: &reqwest::Url) -> bool {
    if !matches!(url.scheme(), "http" | "https") {
        return false;
    }
    match url.host() {
        Some(url::Host::Ipv4(address)) => is_global_v4(address),
        Some(url::Host::Ipv6(address)) => is_global_v6(address),
        Some(url::Host::Domain(domain)) => {
            let domain = domain.trim_end_matches('.').to_ascii_lowercase();
            domain != "localhost" && !domain.ends_with(".localhost")
        }
        None => false,
    }
}

struct SystemResolver;

impl Resolve for SystemResolver {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let host = name.as_str().to_string();
            let addresses: Vec<SocketAddr> =
                tokio::net::lookup_host((host.as_str(), 0)).await?.collect();
            Ok(Box::new(addresses.into_iter()) as Addrs)
        })
    }
}

/// Resolve once, keep only the global addresses from the answer, and pass
/// those exact checked addresses to the connector (no second lookup).
///
/// Split-horizon DNS and carrier-grade NAT commonly mix a public address with
/// a private or shared one for the same name. Rejecting the whole answer made
/// such names unreachable, so non-global entries are dropped instead; the set
/// that is connected to is still fully checked, and an answer with no global
/// address at all is refused.
struct PublicResolver(Arc<dyn Resolve>);

/// A fresh validating resolver for standalone clients (the self-updater):
/// sized so `ClientBuilder::dns_resolver` accepts it without a newtype.
pub(crate) fn public_resolver() -> impl Resolve {
    PublicResolver(Arc::new(SystemResolver))
}

impl Resolve for PublicResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_string();
        let answer = self.0.resolve(name);
        Box::pin(async move {
            let addresses: Vec<SocketAddr> = answer.await?.collect();
            let total = addresses.len();
            let addresses: Vec<SocketAddr> = addresses
                .into_iter()
                .filter(|address| is_global(address.ip()))
                .collect();
            let dropped = total - addresses.len();
            if dropped > 0 {
                tracing::warn!(
                    host = %host,
                    dropped,
                    kept = addresses.len(),
                    "ignoring non-public DNS answers"
                );
            }
            if addresses.is_empty() {
                return Err(format!(
                    "DNS answer for {host} contains no public address ({total} address(es))"
                )
                .into());
            }
            Ok(Box::new(addresses.into_iter()) as Addrs)
        })
    }
}

/// The validating resolver, with the operator-configured engine hosts allowed
/// to answer with any address.
///
/// A search engine endpoint is trusted configuration: an operator may point it
/// at a service on their own network, so those names are exempt from the
/// global-address rule. Every other name, including a redirect target, is
/// still resolved once and only its global addresses are connected to; an
/// answer with no global address is rejected.
pub(crate) fn validated_resolver(allow: Vec<String>) -> Arc<dyn Resolve> {
    let allow: BTreeSet<String> = allow
        .iter()
        .map(|name| name.trim().trim_end_matches('.').to_ascii_lowercase())
        .filter(|name| !name.is_empty())
        .collect();
    Arc::new(AllowedResolver {
        inner: Arc::new(PublicResolver(Arc::new(SystemResolver))),
        allow,
    })
}

/// Whether a configured engine endpoint owns this name.
pub(crate) fn is_configured_engine_name(allow: &BTreeSet<String>, name: &str) -> bool {
    allow.contains(&name.trim().trim_end_matches('.').to_ascii_lowercase())
}

struct AllowedResolver {
    inner: Arc<dyn Resolve>,
    allow: BTreeSet<String>,
}

impl Resolve for AllowedResolver {
    fn resolve(&self, name: Name) -> Resolving {
        if is_configured_engine_name(&self.allow, name.as_str()) {
            return Arc::new(SystemResolver).resolve(name);
        }
        self.inner.resolve(name)
    }
}

/// Build the direct-only client shared by untrusted page and media reads.
/// Configured engine endpoints never grant exceptions to this client.
pub(crate) fn public_client(
    outgoing: &crate::settings::Outgoing,
    overrides: &[(String, SocketAddr)],
) -> Result<(reqwest::Client, bool), String> {
    public_client_with_resolver(outgoing, overrides, Arc::new(SystemResolver))
}

fn public_client_with_resolver(
    outgoing: &crate::settings::Outgoing,
    overrides: &[(String, SocketAddr)],
    resolver: Arc<dyn Resolve>,
) -> Result<(reqwest::Client, bool), String> {
    public_client_with_redirects(outgoing, overrides, resolver, true)
}

fn public_client_with_redirects(
    outgoing: &crate::settings::Outgoing,
    overrides: &[(String, SocketAddr)],
    resolver: Arc<dyn Resolve>,
    automatic_redirects: bool,
) -> Result<(reqwest::Client, bool), String> {
    let checked_redirects = reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= MAX_REDIRECTS {
            attempt.error("too many redirects")
        } else if attempt
            .previous()
            .iter()
            .any(crate::network::url_has_credentials)
            && attempt
                .previous()
                .last()
                .is_some_and(|previous| previous.origin() != attempt.url().origin())
        {
            attempt.error("credentialed requests require same-origin redirects")
        } else if is_fetchable(attempt.url()) {
            attempt.follow()
        } else {
            attempt.error("redirect to a non-public address")
        }
    });
    let redirects = if automatic_redirects {
        checked_redirects
    } else {
        reqwest::redirect::Policy::none()
    };
    let mut builder = reqwest::Client::builder()
        .no_proxy()
        .referer(false)
        .redirect(redirects)
        .dns_resolver(Arc::new(PublicResolver(resolver)))
        .timeout(FETCH_TIMEOUT)
        .connect_timeout(Duration::from_secs(4))
        .pool_max_idle_per_host(outgoing.pool_connections)
        .pool_idle_timeout(
            Duration::try_from_secs_f64(outgoing.keepalive_expiry)
                .map_err(|_| "invalid outgoing.keepalive_expiry")?,
        )
        .danger_accept_invalid_certs(!outgoing.verify)
        .user_agent(crate::network::identified_user_agent(&outgoing.contact));
    if !outgoing.enable_http2 {
        builder = builder.http1_only();
    }
    // A proxy can resolve names itself and bypass PublicResolver. Disable
    // implicit environment proxies. Explicit proxy configurations fail page
    // reads closed, while search remains available through the proxy.
    let proxy_blocked = proxy_blocks_direct(outgoing);
    if let Some(path) = &outgoing.ca_bundle {
        let pem = std::fs::read(path).map_err(|e| format!("cannot read CA bundle: {e}"))?;
        let certificates = reqwest::Certificate::from_pem_bundle(&pem)
            .map_err(|e| format!("invalid CA bundle: {e}"))?;
        if certificates.is_empty() {
            return Err("CA bundle contains no certificates".into());
        }
        for certificate in certificates {
            builder = builder.add_root_certificate(certificate);
        }
    }
    for (host, address) in overrides {
        builder = builder.resolve(host, *address);
    }
    Ok((
        builder.build().map_err(|error| error.to_string())?,
        proxy_blocked,
    ))
}

/// Whether a configured proxy makes direct page reads impossible: a proxy
/// resolves names itself and would bypass the checked addresses.
fn proxy_blocks_direct(outgoing: &crate::settings::Outgoing) -> bool {
    !outgoing.proxies.is_empty() || outgoing.using_tor_proxy || environment_proxy_configured()
}

/// Reject the settings the client builder would reject, without building a
/// client: startup errors stay eager while the TLS stack stays lazy.
fn validate_direct_settings(outgoing: &crate::settings::Outgoing) -> Result<(), String> {
    Duration::try_from_secs_f64(outgoing.keepalive_expiry)
        .map_err(|_| "invalid outgoing.keepalive_expiry".to_string())?;
    // `add_root_certificate` only sees parsed certificates, so the bundle is
    // read and parsed here as well.
    if let Some(path) = &outgoing.ca_bundle {
        let pem = std::fs::read(path).map_err(|e| format!("cannot read CA bundle: {e}"))?;
        let certificates = reqwest::Certificate::from_pem_bundle(&pem)
            .map_err(|e| format!("invalid CA bundle: {e}"))?;
        if certificates.is_empty() {
            return Err("CA bundle contains no certificates".into());
        }
    }
    Ok(())
}

/// Direct-only crawler client. Callers validate literal URLs and each redirect.
pub fn public_blocking_client(user_agent: &str) -> Result<reqwest::blocking::Client, String> {
    if environment_proxy_configured() {
        return Err("crawling is unavailable with configured proxies: destination validation requires direct connections".into());
    }
    blocking_client_with_resolver(user_agent, Arc::new(SystemResolver))
}

fn blocking_client_with_resolver(
    user_agent: &str,
    resolver: Arc<dyn Resolve>,
) -> Result<reqwest::blocking::Client, String> {
    reqwest::blocking::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .dns_resolver(Arc::new(PublicResolver(resolver)))
        .timeout(Duration::from_secs(20))
        .connect_timeout(Duration::from_secs(4))
        .user_agent(user_agent)
        .build()
        .map_err(|error| format!("crawler client: {error}"))
}

/// Inject DNS before the production address check; address overrides are only
/// for an owned redirect entry server and bypass DNS deliberately.
#[cfg(test)]
pub(crate) fn test_public_client(
    outgoing: &crate::settings::Outgoing,
    overrides: &[(String, SocketAddr)],
    resolver: Arc<dyn Resolve>,
) -> reqwest::Client {
    public_client_with_resolver(outgoing, overrides, resolver)
        .unwrap()
        .0
}

enum PageBody {
    Text {
        url: reqwest::Url,
        content: String,
        html_media_type: Option<&'static str>,
        /// Lower-cased media type without parameters, for structured documents.
        media_type: String,
        /// `X-Robots-Tag` response header values, joined; a crawler must see
        /// them to honour a `nofollow` the markup never mentions.
        x_robots_tag: Option<String>,
        /// `Last-Modified` of the final response, for freshness callers.
        last_modified: Option<String>,
        /// `ETag` of the final response, for conditional re-fetch callers.
        etag: Option<String>,
        /// `Link:` response header values, joined — RFC 8288 pagination
        /// (`rel=next`/`prev`) lives there, never in the markup.
        link_header: Option<String>,
        cache_policy: CachePolicy,
        body_bytes: usize,
    },
    Pdf {
        bytes: Vec<u8>,
        url: reqwest::Url,
        last_modified: Option<String>,
        etag: Option<String>,
        cache_policy: CachePolicy,
        body_bytes: usize,
    },
    /// A 304: no body, but the response may carry refreshed validators.
    NotModified {
        url: reqwest::Url,
        last_modified: Option<String>,
        etag: Option<String>,
        cache_policy: Option<CachePolicy>,
    },
}

/// A served page with its kind preserved for a caller that wants more than
/// text: markup it parses itself, or PDF bytes it extracts.
pub enum ServedBody {
    Markup {
        body: String,
        x_robots_tag: Option<String>,
        last_modified: Option<String>,
        etag: Option<String>,
        /// `Link:` response header values, joined (RFC 8288 pagination).
        link_header: Option<String>,
    },
    Pdf {
        bytes: Vec<u8>,
        last_modified: Option<String>,
        etag: Option<String>,
    },
    /// The validators the caller sent still hold: a 304 carries no body,
    /// only (possibly refreshed) validators.
    NotModified {
        last_modified: Option<String>,
        etag: Option<String>,
    },
}

/// Validators for a conditional re-fetch (`If-Modified-Since` +
/// `If-None-Match`), from a previous answer's `last_modified`/`etag`.
#[derive(Debug, Clone, Default)]
pub struct ConditionalHeaders {
    pub if_modified_since: Option<String>,
    pub if_none_match: Option<String>,
}

impl ConditionalHeaders {
    /// No conditional headers — the common case.
    pub const NONE: ConditionalHeaders = ConditionalHeaders {
        if_modified_since: None,
        if_none_match: None,
    };

    /// Whether no validators were supplied — an unconditional fetch must
    /// not take a 304 at face value.
    pub fn is_unconditional(&self) -> bool {
        self.if_modified_since.is_none() && self.if_none_match.is_none()
    }

    /// Validate header values from an API caller: bounded, non-empty and
    /// free of control characters — a CR/LF would smuggle extra headers.
    pub fn parse(
        if_modified_since: Option<&str>,
        if_none_match: Option<&str>,
    ) -> Result<Self, String> {
        fn checked(name: &str, value: Option<&str>) -> Result<Option<String>, String> {
            let Some(value) = value else { return Ok(None) };
            let value = value.trim();
            if value.is_empty() {
                return Err(format!("{name} must not be empty"));
            }
            if value.len() > 256 {
                return Err(format!("{name} must be at most 256 bytes"));
            }
            if value.chars().any(|c| c.is_control()) {
                return Err(format!("{name} must not contain control characters"));
            }
            Ok(Some(value.to_string()))
        }
        Ok(Self {
            if_modified_since: checked("if_modified_since", if_modified_since)?,
            if_none_match: checked("if_none_match", if_none_match)?,
        })
    }

    fn apply(&self, mut request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        if let Some(value) = &self.if_modified_since {
            request = request.header(reqwest::header::IF_MODIFIED_SINCE, value);
        }
        if let Some(value) = &self.if_none_match {
            request = request.header(reqwest::header::IF_NONE_MATCH, value);
        }
        request
    }
}

/// Extracted page text and whether the readable source exceeded the limit.
pub use crate::fetch::FetchedPage as PageContent;

fn cache_policy(headers: &reqwest::header::HeaderMap) -> Option<CachePolicy> {
    let mut policy = CachePolicy::default();
    let mut values = headers
        .get_all(reqwest::header::CACHE_CONTROL)
        .iter()
        .peekable();
    values.peek()?;
    for directive in values
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
    {
        let (name, value) = directive.split_once('=').unwrap_or((directive, ""));
        match name.trim().to_ascii_lowercase().as_str() {
            "no-store" | "private" | "no-cache" => policy.prohibited = true,
            "max-age" => {
                let age = Duration::from_secs(value.trim().trim_matches('"').parse().unwrap_or(0));
                policy.max_age = Some(policy.max_age.map_or(age, |previous| age.min(previous)));
            }
            _ => {}
        }
    }
    Some(policy)
}

fn accepts_text_media_type(media_type: &str, markup: bool) -> bool {
    media_type.starts_with("text/")
        || media_type.ends_with("+xml")
        || media_type.ends_with("+json")
        || matches!(media_type, "application/json" | "application/xml")
        || (markup && media_type == "application/octet-stream")
}

fn served_page_from_body(body: &PageBody, fetched_at: String) -> Option<ServedPage> {
    match body {
        PageBody::Text {
            url,
            content,
            media_type,
            x_robots_tag,
            last_modified,
            etag,
            link_header,
            ..
        } => Some(ServedPage {
            body: ServedPageBody::Text(content.clone()),
            etag: etag.clone(),
            last_modified: last_modified.clone(),
            media_type: media_type.clone(),
            final_url: url.to_string(),
            fetched_at,
            x_robots_tag: x_robots_tag.clone(),
            link_header: link_header.clone(),
            redirect_hops: 0,
        }),
        PageBody::Pdf {
            bytes,
            url,
            last_modified,
            etag,
            ..
        } => Some(ServedPage {
            body: ServedPageBody::Pdf(bytes.clone()),
            etag: etag.clone(),
            last_modified: last_modified.clone(),
            media_type: "application/pdf".into(),
            final_url: url.to_string(),
            fetched_at,
            x_robots_tag: None,
            link_header: None,
            redirect_hops: 0,
        }),
        PageBody::NotModified { .. } => None,
    }
}

fn check_extraction(
    active: &tokio::sync::oneshot::Sender<()>,
    deadline: Option<Instant>,
) -> Result<(), String> {
    if active.is_closed() || deadline.is_some_and(|at| Instant::now() >= at) {
        return Err("the page took too long to load".into());
    }
    Ok(())
}

fn matches_cached_url(url: &reqwest::Url, page: &ServedPage) -> bool {
    page.redirect_hops == 0
        && reqwest::Url::parse(&page.final_url).is_ok_and(|final_url| {
            super::cache::canonical_url(url) == super::cache::canonical_url(&final_url)
        })
}

fn page_body_from_served(page: &ServedPage, metadata: &CacheMetadata) -> PageBody {
    let html_media_type = match page.media_type.as_str() {
        "text/html" => Some("text/html"),
        "application/xhtml+xml" => Some("application/xhtml+xml"),
        _ => None,
    };
    match &page.body {
        ServedPageBody::Text(content) => PageBody::Text {
            url: reqwest::Url::parse(&page.final_url).expect("cache stores valid final URLs"),
            content: content.clone(),
            html_media_type,
            media_type: page.media_type.clone(),
            x_robots_tag: page.x_robots_tag.clone(),
            last_modified: page.last_modified.clone(),
            etag: page.etag.clone(),
            link_header: page.link_header.clone(),
            cache_policy: metadata.policy,
            body_bytes: metadata.body_bytes,
        },
        ServedPageBody::Pdf(bytes) => PageBody::Pdf {
            bytes: bytes.clone(),
            url: reqwest::Url::parse(&page.final_url).expect("cache stores valid final URLs"),
            last_modified: page.last_modified.clone(),
            etag: page.etag.clone(),
            cache_policy: metadata.policy,
            body_bytes: metadata.body_bytes,
        },
    }
}

const MAX_EXTRACTED_PAGES: usize = 8;
const MAX_EXTRACTED_ENTRY_BYTES: usize = 1024 * 1024;

struct ExtractedPage {
    key: String,
    max_chars: usize,
    content: PageContent,
    validity: Validity,
}

/// What a session-cached extraction depends on.
enum Validity {
    /// Lives as long as the page-cache entry it was extracted from.
    Generation(Arc<()>),
    /// The page cache holds no redirected page: every requested URL must
    /// still be permitted whenever the text is reused.
    Redirected {
        chain: Vec<reqwest::Url>,
        expires_at: Instant,
        /// Storing needs the key's epoch to be unchanged since the fetch.
        epoch: u64,
    },
    External {
        expires_at: Instant,
    },
}

/// One answered page request, straight from its origin or the page cache.
struct Fetched {
    body: PageBody,
    hops: u16,
    /// Every requested URL in order; empty when the page cache has the body.
    chain: Vec<reqwest::Url>,
    /// Earliest end of freshness over all hops, from each response's receipt.
    expires_at: Instant,
    /// When the body left its origin or was last revalidated.
    fetched_at: String,
    /// Set when the page cache holds this body for reuse.
    generation: Option<Arc<()>>,
    /// The key's epoch before the first request, plus this fetch's own bump.
    epoch: u64,
}

/// Keys sharing a slot only cost each other a skipped store.
const EPOCH_SLOTS: usize = 32;

/// The session's extractions, least recently used first.
#[derive(Default)]
struct ExtractedPages {
    entries: VecDeque<ExtractedPage>,
    /// Invalidations per key slot, so that a read overtaken by one cannot
    /// restore the entry it removed.
    epochs: [u64; EPOCH_SLOTS],
}

impl ExtractedPages {
    fn epoch(&mut self, key: &str) -> &mut u64 {
        let mut hasher = DefaultHasher::new();
        key.hash(&mut hasher);
        &mut self.epochs[hasher.finish() as usize % EPOCH_SLOTS]
    }
}

type ExtractedCache = Arc<Mutex<ExtractedPages>>;

/// robots.txt policies by site, with the time they were fetched.
type RobotsCache = HashMap<String, (Instant, Arc<crate::robots::Robots>)>;

struct FetchValidators<'a> {
    conditional: &'a ConditionalHeaders,
    cache_key: Option<&'a str>,
}

/// The two direct clients, built on the first direct fetch so a profile that
/// reads no page never constructs a TLS stack.
struct DirectClients {
    client: reqwest::Client,
    /// Page requests follow redirects manually so every hop can be checked
    /// against robots.txt and, for /crawl, the seed origin.
    page_client: reqwest::Client,
}

/// Fetches pages and caches their extracted text.
#[derive(Clone)]
pub struct PageReader {
    outgoing: Arc<crate::settings::Outgoing>,
    /// Hostnames pinned to addresses, kept for the lazy client build.
    overrides: Arc<[(String, SocketAddr)]>,
    /// Built on the first direct fetch, robots check or render.
    clients: Arc<OnceLock<Result<DirectClients, String>>>,
    permits: Arc<tokio::sync::Semaphore>,
    /// Validated served responses, isolated from the engine HTTP cache.
    page_cache: PageCache,
    extracted: ExtractedCache,
    /// Computed eagerly: a proxied reader must fail closed before any client
    /// exists.
    proxy_blocked: bool,
    /// robots.txt per origin (scheme, host and port), kept for an hour.
    robots: Arc<Mutex<RobotsCache>>,
    /// Optional external backend, such as a provider API. `None` keeps the
    /// direct fetcher.
    source: Option<Arc<dyn crate::fetch::PageSource>>,
    renderer_command: Arc<[String]>,
    renderer_fallback: crate::settings::PageRendererFallback,
    /// Decoded body bytes read from one page at most (configurable).
    max_body_bytes: usize,
}

impl PageReader {
    /// Auxiliary probes must not invoke an operator's paid page backend.
    pub(crate) fn is_direct(&self) -> bool {
        self.source.is_none()
    }

    #[cfg(test)]
    pub(crate) fn with_test_client(mut self, client: reqwest::Client) -> Self {
        let clients = DirectClients {
            page_client: client.clone(),
            client,
        };
        self.clients = Arc::new(OnceLock::from(Ok(clients)));
        self.proxy_blocked = false;
        self
    }

    /// Both direct clients, built once on the first direct fetch, robots
    /// check or render.
    fn direct_clients(&self) -> Result<&DirectClients, String> {
        self.clients
            .get_or_init(|| {
                let (client, _) = public_client(&self.outgoing, &self.overrides)?;
                let (page_client, _) = public_client_with_redirects(
                    &self.outgoing,
                    &self.overrides,
                    Arc::new(SystemResolver),
                    false,
                )?;
                Ok(DirectClients {
                    client,
                    page_client,
                })
            })
            .as_ref()
            .map_err(Clone::clone)
    }

    /// A reader using the outgoing settings' TLS, HTTP/2 and proxy choices.
    /// `overrides` pin hostnames to addresses without checks; tests use it
    /// to serve pages from loopback.
    pub fn new(
        outgoing: &crate::settings::Outgoing,
        overrides: &[(String, SocketAddr)],
    ) -> Result<Self, String> {
        validate_direct_settings(outgoing)?;
        Ok(Self {
            outgoing: Arc::new(outgoing.clone()),
            overrides: Arc::from(overrides),
            clients: Arc::new(OnceLock::new()),
            proxy_blocked: proxy_blocks_direct(outgoing),
            renderer_command: Arc::from([]),
            permits: Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT)),
            page_cache: PageCache::default(),
            extracted: ExtractedCache::default(),
            robots: Arc::new(Mutex::new(HashMap::new())),
            source: None,
            renderer_fallback: crate::settings::PageRendererFallback::default(),
            max_body_bytes: MAX_BODY_BYTES,
        })
    }

    /// A reader with the backend selected by `[fetch]`. Provider-specific code
    /// lives in [`crate::fetch`], not in this module.
    pub fn from_settings(
        outgoing: &crate::settings::Outgoing,
        fetch: &crate::settings::FetchSettings,
        overrides: &[(String, SocketAddr)],
    ) -> Result<Self, String> {
        Ok(Self::new(outgoing, overrides)?
            .with_source(crate::fetch::from_settings(fetch, outgoing)?))
    }

    /// Replace the optional external backend. `None` keeps the direct fetcher.
    pub fn with_source(mut self, source: Option<Arc<dyn crate::fetch::PageSource>>) -> Self {
        self.source = source;
        self.extracted = ExtractedCache::default();
        self
    }

    /// Applies the configured cache expiry to the shared page reader.
    pub fn with_cache_ttl(self, ttl: Duration) -> Self {
        let max_bytes = self.page_cache.max_bytes();
        self.with_page_cache(PageCache::new(max_bytes, ttl))
    }

    /// Replace the validated page cache, primarily for bounded-cache tests.
    pub fn with_page_cache(mut self, cache: super::cache::PageCache) -> Self {
        self.page_cache = cache;
        self.extracted = ExtractedCache::default();
        self
    }

    pub fn page_cache(&self) -> super::cache::PageCache {
        self.page_cache.clone()
    }

    /// Empty commands keep static HTML extraction.
    pub fn with_renderer(
        mut self,
        command: Vec<String>,
        fallback: crate::settings::PageRendererFallback,
    ) -> Self {
        self.renderer_command = command.into();
        self.extracted = ExtractedCache::default();
        self.renderer_fallback = fallback;
        self
    }

    /// Cap the decoded body bytes read from one page. Values are bounded
    /// between 1 byte and [`MAX_BODY_BYTES_MAX`]; the default is
    /// [`MAX_BODY_BYTES`].
    pub fn with_max_body_bytes(mut self, bytes: usize) -> Self {
        self.max_body_bytes = bytes.clamp(1, MAX_BODY_BYTES_MAX);
        self.extracted = ExtractedCache::default();
        self
    }

    /// The readable text of a page, up to `max_chars` characters (with a
    /// trailing '…' when there was more), or an explanation.
    pub async fn text(&self, url: &str, max_chars: usize) -> Result<Arc<str>, String> {
        Ok(self.read(url, max_chars).await?.text)
    }

    /// Fetch and extract a page. `source_truncated` is set when readable text
    /// exceeded `max_chars`; callers can keep it distinct from output slicing.
    pub async fn read(&self, url: &str, max_chars: usize) -> Result<PageContent, String> {
        self.read_with_language(url, max_chars, &AcceptLanguage::default())
            .await
    }

    /// Read a language variant. The same preference must be used when paging.
    pub async fn read_with_language(
        &self,
        url: &str,
        max_chars: usize,
        language: &AcceptLanguage,
    ) -> Result<PageContent, String> {
        self.read_inner(url, max_chars, language, None).await
    }

    pub(crate) async fn read_before(
        &self,
        url: &str,
        max_chars: usize,
        language: &AcceptLanguage,
        deadline: Instant,
    ) -> Result<PageContent, String> {
        if Instant::now() >= deadline {
            return Err("the page took too long to load".into());
        }
        tokio::time::timeout_at(
            deadline.into(),
            self.read_inner(url, max_chars, language, Some(deadline)),
        )
        .await
        .map_err(|_| "the page took too long to load".to_string())?
    }

    async fn read_inner(
        &self,
        url: &str,
        max_chars: usize,
        language: &AcceptLanguage,
        deadline: Option<Instant>,
    ) -> Result<PageContent, String> {
        if self.source.is_some() && language.as_str().is_some() {
            return Err("accept_language requires the direct page fetch provider".into());
        }
        if self.source.is_none() && self.proxy_blocked {
            return Err("page reads are unavailable with configured proxies: destination validation requires direct connections".into());
        }
        let parsed = reqwest::Url::parse(url).map_err(|_| "not a valid URL".to_string())?;
        if !is_fetchable(&parsed) {
            return Err("only public http(s) pages can be read".into());
        }
        let key = PageCache::key(&parsed, language.as_str());
        if let Some(source) = &self.source {
            if let Some(page) = self.extracted_page(&key, max_chars, None) {
                return Ok(page);
            }
            let _permit = self.acquire_fetch_permit().await?;
            let mut page = source.fetch(&parsed, max_chars).await?;
            page.fetched_at
                .get_or_insert_with(crate::evidence::now_rfc3339);
            let expires_at = self.expiry(Instant::now(), None);
            self.store_extracted(key, max_chars, &page, Validity::External { expires_at });
            return Ok(page);
        }
        // Bound direct network/robots/redirect fetches by FETCH_TIMEOUT without truncating
        // external providers, JS rendering, or PDF extraction.
        let direct_fetch = async {
            if let Some((page, metadata)) = self.page_cache.lookup(&key, true)
                && matches_cached_url(&parsed, &page)
                && let Some(content) =
                    self.extracted_page(&key, max_chars, Some(&metadata.generation))
            {
                self.check_cached_body(&page, &metadata, false)?;
                if !self.robots_allow(&parsed).await {
                    return Err(
                        "the site's robots.txt asks automated tools not to read this page".into(),
                    );
                }
                if self
                    .page_cache
                    .lookup(&key, true)
                    .is_some_and(|(_, current)| {
                        Arc::ptr_eq(&current.generation, &metadata.generation)
                    })
                {
                    return Ok(Either::Ready(PageContent {
                        fetched_at: Some(crate::evidence::normalize_timestamp(&page.fetched_at)),
                        ..content
                    }));
                }
            }
            if let Some(page) = self.permitted_redirected_page(&key, max_chars).await? {
                return Ok(Either::Ready(page));
            }
            let mut permit = None;
            let fetched = self
                .fetch_cached(
                    parsed,
                    language,
                    false,
                    None,
                    &ConditionalHeaders::NONE,
                    &mut permit,
                )
                .await?;
            Ok(Either::Fetched(Box::new(fetched)))
        };
        enum Either {
            Ready(PageContent),
            Fetched(Box<Fetched>),
        }
        let fetched = match tokio::time::timeout(FETCH_TIMEOUT, direct_fetch).await {
            Ok(Ok(Either::Ready(page))) => return Ok(page),
            Ok(Ok(Either::Fetched(fetched))) => *fetched,
            Ok(Err(error)) => return Err(error),
            Err(_) => return Err("the page took too long to load".into()),
        };
        let Fetched {
            body,
            hops,
            chain,
            expires_at,
            fetched_at,
            generation,
            epoch,
        } = fetched;
        let fetched_at = Some(crate::evidence::normalize_timestamp(&fetched_at));
        if let Some(generation) = &generation
            && let Some(page) = self.extracted_page(&key, max_chars, Some(generation))
        {
            // A 304 renews the page while its extracted text stays valid.
            return Ok(PageContent { fetched_at, ..page });
        }
        let prohibited = match &body {
            PageBody::Text { cache_policy, .. } | PageBody::Pdf { cache_policy, .. } => {
                cache_policy.prohibited
            }
            PageBody::NotModified { .. } => true,
        };
        let mut degraded: Option<(Option<String>, Option<String>)> = None;
        let (text, source_truncated) = match body {
            PageBody::Text {
                url,
                mut content,
                html_media_type,
                media_type,
                ..
            } => {
                if let Some(media_type) = html_media_type
                    && !self.renderer_command.is_empty()
                {
                    match super::render::render(
                        &self.direct_clients()?.client,
                        &self.renderer_command,
                        url,
                        media_type,
                        content.clone(),
                        language,
                        self.max_body_bytes,
                    )
                    .await
                    {
                        Ok(rendered) => content = rendered,
                        Err(error)
                            if self.renderer_fallback
                                == crate::settings::PageRendererFallback::Static =>
                        {
                            // Keep the text already extracted from the static
                            // HTML instead of throwing the page away; the
                            // failure is reported through the status fields.
                            degraded = Some((
                                Some("render_failed".into()),
                                Some(error.chars().take(200).collect()),
                            ));
                        }
                        Err(error) => return Err(error),
                    }
                }
                let (active, _reader) = tokio::sync::oneshot::channel::<()>();
                let mut tasks = tokio::task::JoinSet::new();
                tasks.spawn_blocking(move || {
                    check_extraction(&active, deadline)?;
                    if html_media_type.is_some() {
                        let document = crate::content::parse_html(&content)?;
                        check_extraction(&active, deadline)?;
                        let text = crate::content::main_text_limited(&document, max_chars);
                        let truncated = text.chars().count() > max_chars;
                        Ok::<_, String>((text, truncated))
                    } else {
                        let document =
                            crate::content::render_document(&media_type, &content, max_chars);
                        Ok((document.markdown, document.truncated))
                    }
                });
                tasks
                    .join_next()
                    .await
                    .ok_or("page extraction cancelled")?
                    .map_err(|error| error.to_string())??
            }
            PageBody::Pdf { bytes, .. } => {
                let text = super::pdf::extract(bytes, max_chars).await?;
                let truncated = text.chars().count() > max_chars;
                (text, truncated)
            }
            // `read` sends no validators, so a 304 is the server misbehaving.
            PageBody::NotModified { .. } => {
                return Err("the page answered 304 Not Modified".into());
            }
        };
        if text.is_empty() {
            return Err("the page has no readable text".into());
        }
        let text: Arc<str> = text.into();
        let content = PageContent {
            source_truncated,
            text,
            status: degraded.as_ref().and_then(|(status, _)| status.clone()),
            error: degraded.as_ref().and_then(|(_, error)| error.clone()),
            fetched_at,
        };
        if let Some(generation) = generation {
            let validity = Validity::Generation(generation);
            self.store_extracted(key, max_chars, &content, validity);
        } else if hops > 0 && !prohibited {
            // A direct page without a generation was refused by the page cache.
            let validity = Validity::Redirected {
                chain,
                expires_at,
                epoch,
            };
            self.store_extracted(key, max_chars, &content, validity);
        }
        Ok(content)
    }

    /// When a response received at `received` stops being fresh.
    fn expiry(&self, received: Instant, max_age: Option<Duration>) -> Instant {
        let ttl = self.page_cache.ttl();
        let lifetime = max_age.map_or(ttl, |age| age.min(ttl));
        received.checked_add(lifetime).unwrap_or(received)
    }

    /// The session's text of a redirected page, while it is fresh and every
    /// hop is still a public address that robots.txt lets us read.
    async fn permitted_redirected_page(
        &self,
        key: &str,
        max_chars: usize,
    ) -> Result<Option<PageContent>, String> {
        let Some((page, chain, expires_at)) = self.extracted_redirected_page(key, max_chars) else {
            return Ok(None);
        };
        let _permit = self.acquire_fetch_permit().await?;
        for hop in &chain {
            if !is_fetchable(hop) || !self.robots_allow(hop).await {
                self.remove_extracted(key);
                return Ok(None);
            }
        }
        // Waiting for robots.txt may have outlived the entry.
        Ok((Instant::now() < expires_at).then_some(page))
    }

    fn extracted_redirected_page(
        &self,
        key: &str,
        max_chars: usize,
    ) -> Option<(PageContent, Vec<reqwest::Url>, Instant)> {
        if self.page_cache.ttl().is_zero() {
            return None;
        }
        let now = Instant::now();
        let mut extracted = self.lock_extracted();
        let cache = &mut extracted.entries;
        let position = cache.iter().position(|entry| {
            entry.key == key
                && entry.max_chars == max_chars
                && matches!(&entry.validity,
                    Validity::Redirected { expires_at, .. } if now < *expires_at)
        })?;
        let entry = cache.remove(position)?;
        let result = match &entry.validity {
            Validity::Redirected {
                chain, expires_at, ..
            } => Some((entry.content.clone(), chain.clone(), *expires_at)),
            _ => None,
        };
        cache.push_back(entry);
        result
    }

    fn extracted_page(
        &self,
        key: &str,
        max_chars: usize,
        generation: Option<&Arc<()>>,
    ) -> Option<PageContent> {
        let mut extracted = self.lock_extracted();
        let cache = &mut extracted.entries;
        let position = cache.iter().position(|entry| {
            entry.key == key
                && entry.max_chars == max_chars
                && match (&entry.validity, generation) {
                    (Validity::Generation(saved), Some(current)) => Arc::ptr_eq(saved, current),
                    (Validity::External { expires_at }, None) => Instant::now() < *expires_at,
                    _ => false,
                }
        })?;
        let entry = cache.remove(position)?;
        let content = entry.content.clone();
        cache.push_back(entry);
        Some(content)
    }

    fn store_extracted(
        &self,
        key: String,
        max_chars: usize,
        content: &PageContent,
        validity: Validity,
    ) {
        if key.len() + content.text.len() > MAX_EXTRACTED_ENTRY_BYTES
            || self.page_cache.ttl().is_zero()
            || content.status.is_some()
            || content.error.is_some()
        {
            return;
        }
        let mut extracted = self.lock_extracted();
        let reusable = match &validity {
            Validity::Generation(generation) => self
                .page_cache
                .lookup(&key, true)
                .is_some_and(|(_, metadata)| Arc::ptr_eq(generation, &metadata.generation)),
            Validity::Redirected {
                expires_at, epoch, ..
            } => Instant::now() < *expires_at && *extracted.epoch(&key) == *epoch,
            Validity::External { expires_at } => Instant::now() < *expires_at,
        };
        if !reusable {
            return;
        }
        let cache = &mut extracted.entries;
        cache.retain(|entry| entry.key != key || entry.max_chars != max_chars);
        if cache.len() == MAX_EXTRACTED_PAGES {
            cache.pop_front();
        }
        cache.push_back(ExtractedPage {
            key,
            max_chars,
            content: content.clone(),
            validity,
        });
    }

    /// The served body before text extraction, for callers that parse it.
    ///
    /// The same reachability checks as [`Self::read`] apply: public URL,
    /// robots.txt and the configured body cap. The raw response cache is
    /// validated before rendering, so a hit is still the page as served rather
    /// than a rendered variant. XML sitemaps and structured documents are
    /// accepted. PDF bodies and external page providers are refused: neither carries
    /// markup these callers parse.
    pub async fn raw(&self, url: &str) -> Result<String, String> {
        self.raw_resolved(url, &AcceptLanguage::default())
            .await
            .map(|(body, _final_url)| body)
    }

    /// Like [`raw`](Self::raw), but also reports the address the page was
    /// finally served from. Redirects are followed hop by hop, so markup
    /// fetched through one resolves `<a href>` relative to the *final* URL —
    /// callers that read links or label the answer must use it rather than
    /// the requested URL. `language` sets the Accept-Language preference.
    pub async fn raw_resolved(
        &self,
        url: &str,
        language: &AcceptLanguage,
    ) -> Result<(String, String), String> {
        self.raw_resolved_with_origin(url, None, language)
            .await
            .map(|(body, final_url, _)| (body, final_url))
    }

    async fn raw_resolved_with_origin(
        &self,
        url: &str,
        origin: Option<&reqwest::Url>,
        language: &AcceptLanguage,
    ) -> Result<(String, String, Option<String>), String> {
        match self
            .fetch_served(url, origin, language, &ConditionalHeaders::NONE)
            .await?
            .body
        {
            PageBody::Text {
                content,
                url: final_url,
                x_robots_tag,
                ..
            } => Ok((content, final_url.to_string(), x_robots_tag)),
            PageBody::Pdf { .. } => Err("the page is a PDF, not markup".into()),
            PageBody::NotModified { .. } => Err("the page answered 304 Not Modified".into()),
        }
    }

    /// The served body of a page for `/scrape`: markup to parse, or PDF
    /// bytes to extract — with the address it was finally served from and
    /// how many redirects led there.
    /// The same reachability checks as [`Self::raw`] apply.
    pub async fn served_resolved(
        &self,
        url: &str,
        language: &AcceptLanguage,
        conditional: &ConditionalHeaders,
    ) -> Result<(ServedBody, String, u16), String> {
        self.served_resolved_with_origin(url, None, language, conditional)
            .await
            .map(|(body, url, hops, _)| (body, url, hops))
    }

    /// Like [`served_resolved`](Self::served_resolved) but every redirect
    /// hop must stay within `origin` — the /crawl boundary rule.
    pub async fn served_resolved_same_origin(
        &self,
        url: &str,
        origin: &reqwest::Url,
        language: &AcceptLanguage,
        conditional: &ConditionalHeaders,
    ) -> Result<(ServedBody, String, u16), String> {
        self.served_resolved_with_origin(url, Some(origin), language, conditional)
            .await
            .map(|(body, url, hops, _)| (body, url, hops))
    }

    /// Reports when the served body was fetched or last revalidated.
    pub(crate) async fn served_resolved_with_origin(
        &self,
        url: &str,
        origin: Option<&reqwest::Url>,
        language: &AcceptLanguage,
        conditional: &ConditionalHeaders,
    ) -> Result<(ServedBody, String, u16, String), String> {
        let Fetched {
            body,
            hops,
            fetched_at,
            ..
        } = self
            .fetch_served(url, origin, language, conditional)
            .await?;
        let (served, url) = match body {
            PageBody::Text {
                content,
                url: final_url,
                x_robots_tag,
                last_modified,
                etag,
                link_header,
                ..
            } => (
                ServedBody::Markup {
                    body: content,
                    x_robots_tag,
                    last_modified,
                    etag,
                    link_header,
                },
                final_url,
            ),
            PageBody::Pdf {
                bytes,
                url,
                last_modified,
                etag,
                ..
            } => (
                ServedBody::Pdf {
                    bytes,
                    last_modified,
                    etag,
                },
                url,
            ),
            PageBody::NotModified {
                url,
                last_modified,
                etag,
                ..
            } => (
                ServedBody::NotModified {
                    last_modified,
                    etag,
                },
                url,
            ),
        };
        Ok((served, url.to_string(), hops, fetched_at))
    }

    async fn fetch_served(
        &self,
        url: &str,
        origin: Option<&reqwest::Url>,
        language: &AcceptLanguage,
        conditional: &ConditionalHeaders,
    ) -> Result<Fetched, String> {
        if self.source.is_some() {
            return Err("raw reads require the direct page fetch provider".into());
        }
        if self.proxy_blocked {
            return Err("page reads are unavailable with configured proxies: destination validation requires direct connections".into());
        }
        let parsed = reqwest::Url::parse(url).map_err(|_| "not a valid URL".to_string())?;
        if !is_fetchable(&parsed) {
            return Err("only public http(s) pages can be read".into());
        }
        let mut permit = None;
        let mut fetched = tokio::time::timeout(
            FETCH_TIMEOUT,
            self.fetch_cached(parsed, language, true, origin, conditional, &mut permit),
        )
        .await
        .map_err(|_| "the page took too long to load".to_string())??;
        // The configured page renderer applies to markup served to
        // /scrape and /crawl the same way it does to read_page: a
        // JavaScript-built page is only readable after rendering. The
        // configured fallback decides whether a failed render keeps the
        // static markup or fails the page.
        if let PageBody::Text {
            url,
            content,
            html_media_type: Some(media_type),
            ..
        } = &mut fetched.body
            && !self.renderer_command.is_empty()
        {
            match super::render::render(
                &self.direct_clients()?.client,
                &self.renderer_command,
                url.clone(),
                media_type,
                content.clone(),
                language,
                self.max_body_bytes,
            )
            .await
            {
                Ok(rendered) => *content = rendered,
                Err(error)
                    if self.renderer_fallback == crate::settings::PageRendererFallback::Static =>
                {
                    tracing::warn!(
                        "page rendering failed; serving the static markup instead: {error}"
                    );
                }
                Err(error) => return Err(error),
            }
        }
        Ok(fetched)
    }

    /// The pause the site's robots.txt asks for between two requests, when
    /// it asks for one (`Crawl-delay`, matched for this reader's agent).
    ///
    /// Destination validation runs before the robots fetch like every page
    /// read: a crawl seed must never trigger an unchecked request.
    pub async fn crawl_delay(&self, url: &str) -> Option<Duration> {
        if self.proxy_blocked {
            return None;
        }
        let parsed = reqwest::Url::parse(url).ok()?;
        if !is_fetchable(&parsed) {
            return None;
        }
        self.fetch_robots(&parsed).await.crawl_delay()
    }

    /// Whether the site's robots.txt lets us read this page.
    ///
    /// The same RFC 9309 rules as the crawler, with one difference: a robots.txt
    /// that cannot be reached at all (network failure) does not block a page
    /// the user asked for, because the page fetch would fail the same way.
    async fn robots_allow(&self, url: &reqwest::Url) -> bool {
        if url.host_str().is_none() {
            return true;
        }
        let site = url.origin().ascii_serialization();
        let cached = self.robots.lock().ok().and_then(|robots| {
            robots
                .get(&site)
                .filter(|(at, _)| at.elapsed() < ROBOTS_TTL)
                .map(|(_, policy)| Arc::clone(policy))
        });
        let policy = match cached {
            Some(policy) => policy,
            None => {
                let fetched = Arc::new(self.fetch_robots(url).await);
                if let Ok(mut robots) = self.robots.lock() {
                    if robots.len() >= MAX_ROBOTS_HOSTS {
                        robots.retain(|_, (at, _)| at.elapsed() < ROBOTS_TTL);
                    }
                    if robots.len() < MAX_ROBOTS_HOSTS {
                        robots.insert(site, (Instant::now(), Arc::clone(&fetched)));
                    }
                }
                fetched
            }
        };
        let target = match url.query() {
            Some(query) => format!("{}?{query}", url.path()),
            None => url.path().to_string(),
        };
        policy.allowed(&target)
    }

    async fn fetch_robots(&self, url: &reqwest::Url) -> crate::robots::Robots {
        let mut location = url.clone();
        location.set_path("/robots.txt");
        location.set_query(None);
        location.set_fragment(None);
        // Startup already validated the settings, so a failed build here is
        // reported by the page fetch that follows.
        let Ok(clients) = self.direct_clients() else {
            return crate::robots::Robots::allow_all();
        };
        let request = clients.client.get(location).timeout(Duration::from_secs(5));
        let Ok(mut response) = request.send().await else {
            return crate::robots::Robots::allow_all();
        };
        let status = response.status().as_u16();
        let mut body = Vec::new();
        while let Ok(Some(chunk)) = response.chunk().await {
            body.extend_from_slice(&chunk);
            if body.len() > ROBOTS_MAX_BYTES {
                body.truncate(ROBOTS_MAX_BYTES);
                break;
            }
        }
        crate::robots::Robots::from_response(status, &String::from_utf8_lossy(&body), "rustxng")
    }

    /// Fetch through the isolated page cache. Caller-supplied conditional
    /// requests and origin-bound crawl fetches bypass it because their 304
    /// and redirect semantics belong to the caller rather than the cache.
    async fn fetch_cached<'a>(
        &'a self,
        url: reqwest::Url,
        language: &AcceptLanguage,
        markup: bool,
        origin: Option<&reqwest::Url>,
        conditional: &ConditionalHeaders,
        permit: &mut Option<tokio::sync::SemaphorePermit<'a>>,
    ) -> Result<Fetched, String> {
        let key = PageCache::key(&url, language.as_str());
        let _guard = self.page_cache.inflight(&key).await;
        if origin.is_some() || !conditional.is_unconditional() {
            *permit = Some(self.acquire_fetch_permit().await?);
            return self
                .fetch(
                    url,
                    language,
                    markup,
                    origin,
                    FetchValidators {
                        conditional,
                        cache_key: None,
                    },
                    permit,
                )
                .await;
        }
        if let Some((page, metadata)) = self.page_cache.lookup(&key, true)
            && matches_cached_url(&url, &page)
        {
            if !self.robots_allow(&url).await {
                return Err(
                    "the site's robots.txt asks automated tools not to read this page".into(),
                );
            }
            self.check_cached_body(&page, &metadata, markup)?;
            return Ok(Fetched {
                body: page_body_from_served(&page, &metadata),
                hops: 0,
                chain: Vec::new(),
                expires_at: self.expiry(Instant::now(), metadata.policy.max_age),
                fetched_at: page.fetched_at.clone(),
                generation: Some(metadata.generation),
                epoch: 0,
            });
        }

        *permit = Some(self.acquire_fetch_permit().await?);
        let stale = self
            .page_cache
            .lookup(&key, false)
            .filter(|(page, metadata)| {
                matches_cached_url(&url, page)
                    && self.check_cached_body(page, metadata, markup).is_ok()
            });
        let conditional = stale
            .as_ref()
            .map_or_else(ConditionalHeaders::default, |(page, _)| {
                ConditionalHeaders {
                    if_modified_since: page.last_modified.clone(),
                    if_none_match: page.etag.clone(),
                }
            });
        let mut fetched = self
            .fetch(
                url,
                language,
                markup,
                None,
                FetchValidators {
                    conditional: &conditional,
                    cache_key: Some(&key),
                },
                permit,
            )
            .await?;
        if let PageBody::NotModified {
            last_modified,
            etag,
            cache_policy,
            ..
        } = fetched.body
        {
            let (page, mut metadata) =
                stale.ok_or("the page answered not-modified without being asked for it")?;
            let mut page = (*page).clone();
            page.last_modified = last_modified.or(page.last_modified);
            page.etag = etag.or(page.etag);
            page.fetched_at = fetched.fetched_at.clone();
            if let Some(policy) = cache_policy {
                metadata.policy = policy;
            }
            let body = page_body_from_served(&page, &metadata);
            let generation = self.store_page(&key, page, metadata);
            return Ok(Fetched {
                body,
                generation,
                chain: Vec::new(),
                ..fetched
            });
        }
        if fetched.hops == 0 {
            let (policy, body_bytes) = match &fetched.body {
                PageBody::Text {
                    cache_policy,
                    body_bytes,
                    ..
                }
                | PageBody::Pdf {
                    cache_policy,
                    body_bytes,
                    ..
                } => (*cache_policy, *body_bytes),
                PageBody::NotModified { .. } => unreachable!(),
            };
            if !policy.prohibited {
                let page = served_page_from_body(&fetched.body, fetched.fetched_at.clone())
                    .expect("body is cacheable");
                fetched.generation = self.store_page(
                    &key,
                    page,
                    CacheMetadata {
                        policy,
                        body_bytes,
                        generation: Arc::new(()),
                    },
                );
            }
        }
        Ok(fetched)
    }

    fn store_page(&self, key: &str, page: ServedPage, metadata: CacheMetadata) -> Option<Arc<()>> {
        let can_reuse_extraction =
            metadata.policy.max_age != Some(Duration::ZERO) && !self.page_cache.ttl().is_zero();
        let generation = Arc::clone(&metadata.generation);
        let stored = self.page_cache.store(key, page, metadata);
        if !stored || !can_reuse_extraction {
            self.remove_extracted(key);
        }
        (stored && can_reuse_extraction).then_some(generation)
    }

    fn lock_extracted(&self) -> MutexGuard<'_, ExtractedPages> {
        self.extracted.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn remove_extracted(&self, key: &str) {
        let mut extracted = self.lock_extracted();
        *extracted.epoch(key) += 1;
        extracted.entries.retain(|entry| entry.key != key);
    }

    fn check_cached_body(
        &self,
        page: &ServedPage,
        metadata: &CacheMetadata,
        markup: bool,
    ) -> Result<(), String> {
        if metadata.body_bytes > self.max_body_bytes {
            return Err(format!(
                "page exceeds the {} decoded body limit",
                body_limit_label(self.max_body_bytes)
            ));
        }
        if matches!(&page.body, ServedPageBody::Text(_))
            && !accepts_text_media_type(&page.media_type, markup)
        {
            let shown: String = page.media_type.chars().take(80).collect();
            return Err(format!("not a text page ({shown})"));
        }
        Ok(())
    }

    async fn acquire_fetch_permit(&self) -> Result<tokio::sync::SemaphorePermit<'_>, String> {
        tokio::time::timeout(Duration::from_secs(2), self.permits.acquire())
            .await
            .map_err(
                |_| "the page could not be fetched: fetch capacity is temporarily unavailable",
            )?
            .map_err(|error| error.to_string())
    }

    /// `markup` widens the accepted media types for [`Self::raw`]: XML
    /// documents (sitemaps) and untyped `octet-stream` bodies, which are
    /// sniffed for the PDF magic below like any other response.
    async fn fetch<'a>(
        &'a self,
        mut url: reqwest::Url,
        language: &AcceptLanguage,
        markup: bool,
        origin: Option<&reqwest::Url>,
        validators: FetchValidators<'_>,
        permit: &mut Option<tokio::sync::SemaphorePermit<'a>>,
    ) -> Result<Fetched, String> {
        let FetchValidators {
            conditional,
            cache_key,
        } = validators;
        let mut redirects: u16 = 0;
        let mut epoch = cache_key.map_or(0, |key| *self.lock_extracted().epoch(key));
        let mut chain: Vec<reqwest::Url> = Vec::new();
        let mut combined_policy = CachePolicy::default();
        let mut earliest_expiry: Option<Instant> = None;
        // One politeness retry when a site asks for it: a 429/503 carrying a
        // Retry-After gets one bounded wait, never an open-ended loop.
        let mut rate_retried = false;
        // Validators describe the requested document only: a redirect to
        // another origin must not leak the caller's ETag/Last-Modified to a
        // third-party host, nor answer its 304 for a different resource.
        if !is_fetchable(&url) {
            return Err("the page could not be fetched: redirect to a non-public address".into());
        }
        let first_origin = url.origin();
        let clients = self.direct_clients()?;
        let (mut response, policy, expires_at) = loop {
            if !is_fetchable(&url) {
                return Err(
                    "the page could not be fetched: redirect to a non-public address".into(),
                );
            }
            if origin.is_some_and(|origin| origin.origin() != url.origin()) {
                return Err("redirect left the crawl's origin".into());
            }
            if !self.robots_allow(&url).await {
                return Err(
                    "the site's robots.txt asks automated tools not to read this page".into(),
                );
            }
            if chain.last() != Some(&url) {
                chain.push(url.clone());
            }
            let request = clients.page_client.get(url.clone()).header(
                "Accept",
                "text/html,application/xhtml+xml;q=0.9,application/pdf;q=0.9,application/json;q=0.8,application/rss+xml;q=0.8,application/atom+xml;q=0.8,application/xml;q=0.8,text/xml;q=0.8,text/markdown;q=0.8,text/csv;q=0.8,text/tab-separated-values;q=0.8,text/plain;q=0.8",
            );
            let sent_validators =
                url.origin() == first_origin && (cache_key.is_none() || redirects == 0);
            let request = if sent_validators {
                conditional.apply(request)
            } else {
                request
            };
            let received = language.apply(request).send().await.map_err(|error| {
                format!("the page could not be fetched: {}", error.without_url())
            })?;
            let received_at = Instant::now();
            let status = received.status();
            let policy = cache_policy(received.headers());
            let hop_expiry = self.expiry(received_at, policy.and_then(|policy| policy.max_age));
            let expires_at = earliest_expiry.map_or(hop_expiry, |at| at.min(hop_expiry));
            earliest_expiry = Some(expires_at);
            if let Some(hop_policy) = policy {
                combined_policy.prohibited |= hop_policy.prohibited;
                if let Some(age) = hop_policy.max_age {
                    combined_policy.max_age =
                        Some(combined_policy.max_age.map_or(age, |prev| prev.min(age)));
                }
            }
            let redirected = status.is_redirection() && status != reqwest::StatusCode::NOT_MODIFIED;
            if let Some(key) = cache_key
                && redirects == 0
                && (status.is_success() || redirected)
            {
                self.page_cache.remove(key);
                self.remove_extracted(key);
                epoch += 1;
            }
            if (status.is_success() || status.is_redirection())
                && policy.is_some_and(|policy| {
                    policy.prohibited
                        || (cache_key.is_none() && policy.max_age == Some(Duration::ZERO))
                })
            {
                let key = PageCache::key(&url, language.as_str());
                self.page_cache.remove(&key);
                self.remove_extracted(&key);
            }
            // 304 is technically a redirection status but carries no
            // Location — it answers the conditional fetch, not a hop.
            if redirected {
                if usize::from(redirects) >= MAX_REDIRECTS {
                    return Err("too many redirects".into());
                }
                let location = received
                    .headers()
                    .get(reqwest::header::LOCATION)
                    .ok_or_else(|| "redirect has no valid Location".to_string())?;
                url = redirect_location(&url, location)?;
                redirects += 1;
                continue;
            }
            if !rate_retried
                && matches!(received.status().as_u16(), 429 | 503)
                && let Some(delay) = received
                    .headers()
                    .get(reqwest::header::RETRY_AFTER)
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| retry_after_delay(value, chrono::Utc::now()))
            {
                rate_retried = true;
                drop(received);
                drop(permit.take());
                if delay >= FETCH_TIMEOUT {
                    return Err("the page took too long to load".into());
                }
                tokio::time::sleep(delay).await;
                *permit = Some(self.acquire_fetch_permit().await?);
                continue;
            }
            break (received, policy, expires_at);
        };
        let fetched_at = chrono::Utc::now().to_rfc3339();
        let fetched = |body| Fetched {
            body,
            hops: redirects,
            chain,
            expires_at,
            fetched_at,
            generation: None,
            epoch,
        };
        if response.status() == reqwest::StatusCode::NOT_MODIFIED {
            // A 304 is only a valid answer to the conditional request this
            // loop actually sent: an unconditional fetch, or a redirect
            // hop whose validators were stripped at the origin change,
            // must not take a foreign 304 as proof of freshness.
            if conditional.is_unconditional()
                || url.origin() != first_origin
                || (cache_key.is_some() && redirects != 0)
            {
                return Err("the page answered not-modified without being asked for it".into());
            }
            let take = |name: reqwest::header::HeaderName| {
                response
                    .headers()
                    .get(name)
                    .and_then(|value| value.to_str().ok().map(str::to_string))
            };
            return Ok(fetched(PageBody::NotModified {
                url: response.url().clone(),
                last_modified: take(reqwest::header::LAST_MODIFIED),
                etag: take(reqwest::header::ETAG),
                cache_policy: policy,
            }));
        }
        if !response.status().is_success() {
            // Surface a Retry-After hint with the failure so an agent can
            // schedule its own retry when the wait exceeded our cap.
            let retry_hint = response
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|value| value.to_str().ok())
                .map(|value| {
                    let hint: String = value.trim().chars().take(30).collect();
                    format!("; the site asks to retry after {hint}")
                })
                .unwrap_or_default();
            return Err(format!(
                "the page answered {}{retry_hint}",
                response.status()
            ));
        }
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("text/html")
            .to_ascii_lowercase();
        let media_type = content_type.split(';').next().unwrap_or_default().trim();
        let is_text = accepts_text_media_type(media_type, markup);
        let is_pdf = media_type == "application/pdf";
        if !(is_text || is_pdf || media_type == "application/octet-stream") {
            // The header is upstream-controlled: keep the diagnostic but
            // bound it like the other echoed strings.
            let shown: String = content_type.trim().chars().take(80).collect();
            return Err(format!("not a text page ({shown})"));
        }
        let html_media_type = match media_type {
            "text/html" => Some("text/html"),
            "application/xhtml+xml" => Some("application/xhtml+xml"),
            _ => None,
        };
        let x_robots_tag = {
            let values: Vec<String> = response
                .headers()
                .get_all("x-robots-tag")
                .iter()
                .filter_map(|value| value.to_str().ok().map(str::to_string))
                .collect();
            (!values.is_empty()).then(|| values.join(", "))
        };
        let last_modified = response
            .headers()
            .get(reqwest::header::LAST_MODIFIED)
            .and_then(|value| value.to_str().ok().map(str::to_string));
        let etag = response
            .headers()
            .get(reqwest::header::ETAG)
            .and_then(|value| value.to_str().ok().map(str::to_string));
        let link_header = {
            let values: Vec<String> = response
                .headers()
                .get_all(reqwest::header::LINK)
                .iter()
                .filter_map(|value| value.to_str().ok().map(str::to_string))
                .collect();
            (!values.is_empty()).then(|| values.join(", "))
        };
        let cache_policy = combined_policy;
        // Read at most the configured decoded bytes, whatever Content-Length says.
        let max_bytes = self.max_body_bytes;
        let body =
            read_capped_body(&mut response, max_bytes)
                .await
                .map_err(|error| match error {
                    CappedReadError::Transport(error) => {
                        format!("the page could not be read: {error}")
                    }
                    CappedReadError::TooLarge => format!(
                        "page exceeds the {} decoded body limit",
                        body_limit_label(max_bytes)
                    ),
                })?;
        let body_bytes = body.len();
        if body.starts_with(b"%PDF-") {
            Ok(fetched(PageBody::Pdf {
                bytes: body,
                url: response.url().clone(),
                last_modified,
                etag,
                cache_policy,
                body_bytes,
            }))
        } else if is_pdf {
            Err("the response is not a PDF document".into())
        } else if is_text {
            Ok(fetched(PageBody::Text {
                url: response.url().clone(),
                content: decode_text(&body, &content_type),
                html_media_type,
                media_type: media_type.to_string(),
                x_robots_tag,
                last_modified,
                etag,
                link_header,
                cache_policy,
                body_bytes,
            }))
        } else {
            let shown: String = content_type.trim().chars().take(80).collect();
            Err(format!("not a text page ({shown})"))
        }
    }
}

/// Environment proxies are deliberately rejected: using one would delegate
/// DNS resolution and destination selection to the proxy, bypassing our pin.
fn environment_proxy_configured() -> bool {
    [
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
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    #[test]
    fn redirect_locations_percent_encode_non_ascii_and_control_bytes() {
        assert_eq!(
            encode_location_bytes("/日本語/❄?q=é".as_bytes()),
            "/%E6%97%A5%E6%9C%AC%E8%AA%9E/%E2%9D%84?q=%C3%A9"
        );
        assert_eq!(encode_location_bytes(b"/a\x07\x7f"), "/a%07%7F");
        let base = reqwest::Url::parse("https://example.com/dir/page").unwrap();
        let location = reqwest::header::HeaderValue::from_bytes("/日本語".as_bytes()).unwrap();
        assert_eq!(
            redirect_location(&base, &location).unwrap().as_str(),
            "https://example.com/%E6%97%A5%E6%9C%AC%E8%AA%9E"
        );
    }

    #[test]
    fn retry_after_accepts_seconds_and_http_dates() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-12-20T12:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        assert_eq!(retry_after_delay("10", now), Some(Duration::from_secs(10)));
        for (value, seconds) in [
            ("Sun, 20 Dec 2026 12:00:03 GMT", 3),
            ("Sun, 20 Dec 2026 12:00:05 +0000", 5),
            ("Sunday, 20-Dec-26 12:00:07 GMT", 7),
            ("Sun Dec 20 12:00:11 2026", 11),
        ] {
            assert_eq!(
                retry_after_delay(value, now),
                Some(Duration::from_secs(seconds)),
                "{value}"
            );
        }
        assert_eq!(
            retry_after_delay("Sun, 20 Dec 2026 11:00:00 GMT", now),
            Some(Duration::ZERO)
        );
        assert_eq!(retry_after_delay("not a date", now), None);
    }

    #[test]
    fn a_charset_header_decodes_a_legacy_body() {
        let (body, _, _) = encoding_rs::SHIFT_JIS.encode("日本語テスト");
        assert_eq!(
            decode_text(&body, "text/html; charset=shift_jis"),
            "日本語テスト"
        );
        assert_eq!(
            decode_text(&body, "text/html; charset=\"Shift_JIS\""),
            "日本語テスト"
        );
    }

    #[test]
    fn a_meta_charset_decodes_when_the_header_is_silent() {
        let (text, _, _) = encoding_rs::SHIFT_JIS.encode("<p>日本語</p>");
        let mut body = b"<html><head><meta charset=shift_jis></head>".to_vec();
        body.extend_from_slice(&text);
        assert_eq!(
            decode_text(&body, "text/html"),
            "<html><head><meta charset=shift_jis></head><p>日本語</p>"
        );
        // The header wins over a contradicting meta hint.
        let (euc, _, _) = encoding_rs::EUC_JP.encode("<p>日本語</p>");
        let mut euc_body = b"<meta charset=shift_jis>".to_vec();
        euc_body.extend_from_slice(&euc);
        assert_eq!(
            decode_text(&euc_body, "text/html; charset=euc-jp"),
            "<meta charset=shift_jis><p>日本語</p>"
        );
    }

    #[test]
    fn charset_declarations_allow_case_quotes_and_whitespace() {
        for (header, meta, encoding) in [
            (
                "text/html",
                "<META CHARSET = 'Shift_JIS'>",
                encoding_rs::SHIFT_JIS,
            ),
            (
                "text/html",
                r#"<meta content="text/html; charset = EUC-JP" http-equiv = "Content-Type">"#,
                encoding_rs::EUC_JP,
            ),
            (
                r#"text/html; note="a; charset=shift_jis;"; CHARSET = "EUC-JP""#,
                "<meta charset=shift_jis>",
                encoding_rs::EUC_JP,
            ),
        ] {
            let page = format!("{meta}日本語");
            let (body, _, _) = encoding.encode(&page);
            assert_eq!(decode_text(&body, header), page);
        }
    }

    #[test]
    fn charset_prescan_ignores_unrelated_markup() {
        for hint in [
            "<!-- <meta charset=shift_jis> -->",
            "<metadata charset=shift_jis>",
            "<meta data-charset=shift_jis>",
            "<meta content='text/html; charset=shift_jis'>",
            "<meta http-equiv=refresh content='text/html; charset=shift_jis'>",
            "<div title='<meta charset=shift_jis>'>",
            "<script>let tag = '<meta charset=shift_jis>';</script>",
        ] {
            let page = format!("{hint}日本語");
            assert_eq!(decode_text(page.as_bytes(), "text/html"), page);
        }
    }

    #[test]
    fn charset_prescan_requires_a_complete_tag_in_the_first_kib() {
        let tag = "<meta charset=shift_jis>";
        let page = format!("{}{tag}日本語", " ".repeat(1024 - tag.len()));
        let (bytes, _, _) = encoding_rs::SHIFT_JIS.encode(&page);
        assert_eq!(decode_text(&bytes, "text/html"), page);
        let beyond = format!(" {page}");
        assert_eq!(decode_text(beyond.as_bytes(), "text/html"), beyond);
    }

    #[test]
    fn an_unknown_or_absent_charset_stays_utf8() {
        assert_eq!(decode_text("héllo".as_bytes(), "text/plain"), "héllo");
        assert_eq!(
            decode_text("héllo".as_bytes(), "text/plain; charset=bogus-99"),
            "héllo"
        );
        // A UTF-8 BOM is honoured over a contradictory label.
        let mut bom = vec![0xEF, 0xBB, 0xBF];
        bom.extend_from_slice("héllo".as_bytes());
        assert_eq!(decode_text(&bom, "text/plain; charset=shift_jis"), "héllo");
    }

    #[tokio::test]
    async fn http_page_cache_expires_while_session_paging_stays_stable() {
        use axum::{Router, http::Uri, routing::get};
        use std::sync::atomic::{AtomicUsize, Ordering};

        let calls = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&calls);
        let app = Router::new().fallback(get(move |uri: Uri| {
            let count = Arc::clone(&count);
            async move {
                if uri.path() == "/robots.txt" {
                    return (axum::http::StatusCode::NOT_FOUND, String::new());
                }
                let request = count.fetch_add(1, Ordering::SeqCst);
                (
                    axum::http::StatusCode::OK,
                    format!("page version {request}"),
                )
            }
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let session = PageReader::new(
            &crate::settings::Outgoing::default(),
            &[("example.test".into(), address)],
        )
        .unwrap();
        let http = session.clone().with_cache_ttl(Duration::ZERO);
        let next_offset = session.clone();
        let url = format!("http://example.test:{}/page", address.port());

        let first = session.read(&url, 100).await.unwrap();
        assert_eq!(&*first.text, "page version 0");
        assert_eq!(&*http.read(&url, 100).await.unwrap().text, "page version 1");
        assert_eq!(
            &*http.clone().read(&url, 100).await.unwrap().text,
            "page version 2"
        );
        let next = next_offset.read(&url, 100).await.unwrap();
        assert!(Arc::ptr_eq(&first.text, &next.text));
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        server.abort();
    }

    /// A redirect across two hosts whose robots.txt answers slowly once
    /// `slow` is set; the pages are fresh for `max_age` seconds.
    async fn slow_robots_reader(
        max_age: u32,
        slow: Arc<std::sync::atomic::AtomicBool>,
        delay: Duration,
    ) -> (PageReader, String, Arc<std::sync::atomic::AtomicUsize>) {
        use axum::http::{StatusCode, Uri, header};
        use axum::response::IntoResponse;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let reads = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&reads);
        let target = format!("http://final.test:{}/target", address.port());
        let app = axum::Router::new().fallback(axum::routing::get(move |uri: Uri| {
            let (slow, count, target) = (slow.clone(), count.clone(), target.clone());
            async move {
                let fresh = (header::CACHE_CONTROL, format!("max-age={max_age}"));
                match uri.path() {
                    "/robots.txt" => {
                        if slow.load(Ordering::SeqCst) {
                            tokio::time::sleep(delay).await;
                        }
                        StatusCode::NOT_FOUND.into_response()
                    }
                    "/jump" => {
                        let location = (header::LOCATION, target);
                        (StatusCode::FOUND, [fresh, location]).into_response()
                    }
                    _ => {
                        let read = count.fetch_add(1, Ordering::SeqCst);
                        ([fresh], format!("version {read}")).into_response()
                    }
                }
            }
        }));
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let reader = PageReader::new(
            &crate::settings::Outgoing::default(),
            &[
                ("example.test".into(), address),
                ("final.test".into(), address),
            ],
        )
        .unwrap();
        let url = format!("http://example.test:{}/jump", address.port());
        (reader, url, reads)
    }

    #[tokio::test]
    async fn a_cached_redirect_that_expires_during_robots_checks_is_fetched_again() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let slow = Arc::new(AtomicBool::new(false));
        let delay = Duration::from_millis(1_200);
        let (reader, url, reads) = slow_robots_reader(2, slow.clone(), delay).await;
        assert_eq!(&*reader.read(&url, 100).await.unwrap().text, "version 0");
        assert_eq!(&*reader.read(&url, 100).await.unwrap().text, "version 0");
        reader.robots.lock().unwrap().clear();
        slow.store(true, Ordering::SeqCst);
        assert_eq!(&*reader.read(&url, 100).await.unwrap().text, "version 1");
        assert_eq!(reads.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn an_extraction_is_stored_only_in_the_epoch_it_was_fetched_in() {
        let reader = PageReader::new(&crate::settings::Outgoing::default(), &[]).unwrap();
        let content = PageContent {
            text: Arc::from("text"),
            ..PageContent::default()
        };
        let store = |epoch| {
            let validity = Validity::Redirected {
                chain: Vec::new(),
                expires_at: Instant::now() + Duration::from_secs(60),
                epoch,
            };
            reader.store_extracted("key".into(), 10, &content, validity);
            reader.extracted_redirected_page("key", 10).is_some()
        };
        let epoch = *reader.lock_extracted().epoch("key");
        assert!(store(epoch));
        reader.remove_extracted("key");
        assert!(!store(epoch));
        assert!(store(epoch + 1));
    }

    #[tokio::test]
    async fn revalidating_a_cached_redirect_obeys_the_fetch_timeout() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let slow = Arc::new(AtomicBool::new(false));
        let delay = Duration::from_millis(4_700);
        let (reader, url, reads) = slow_robots_reader(60, slow.clone(), delay).await;
        reader.read(&url, 100).await.unwrap();
        reader.robots.lock().unwrap().clear();
        slow.store(true, Ordering::SeqCst);
        let started = Instant::now();
        let error = reader.read(&url, 100).await.unwrap_err();
        assert!(error.contains("took too long"), "{error}");
        assert!(started.elapsed() < FETCH_TIMEOUT + Duration::from_secs(1));
        assert_eq!(reads.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn only_configured_engine_names_are_exempt_from_the_global_rule() {
        let allow: BTreeSet<String> = ["engine.internal", "Example.COM."]
            .into_iter()
            .map(|name| name.trim().trim_end_matches('.').to_ascii_lowercase())
            .collect();
        assert!(is_configured_engine_name(&allow, "engine.internal"));
        assert!(is_configured_engine_name(&allow, "EXAMPLE.com"));
        assert!(is_configured_engine_name(&allow, "Example.COM."));
        assert!(!is_configured_engine_name(&allow, "evil.internal"));
        assert!(!is_configured_engine_name(&allow, "127.0.0.1.nip.io"));
        assert!(!is_configured_engine_name(
            &BTreeSet::new(),
            "engine.internal"
        ));
    }

    #[test]
    fn only_global_addresses_are_public() {
        for private in [
            "0.0.0.0",
            "10.1.2.3",
            "100.64.0.1",
            "127.0.0.1",
            "169.254.169.254",
            "172.16.0.1",
            "192.0.0.8",
            "192.0.2.1",
            "192.88.99.1",
            "192.168.1.1",
            "198.18.0.1",
            "224.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "::127.0.0.1",
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.1",
            "64:ff9b::a9fe:a9fe",
            "64:ff9b:1::808:808",
            "2002:7f00:1::",
            "2001::1",
            "2001:db8::1",
            "fc00::1",
            "fd12:3456::1",
            "fe80::1",
            "ff02::1",
            "100::1",
        ] {
            assert!(!is_global(private.parse().unwrap()), "{private}");
        }
        for public in [
            "1.1.1.1",
            "8.8.8.8",
            "93.184.215.14",
            "::ffff:8.8.8.8",
            "64:ff9b::808:808",
            "2002:808:808::",
            "2606:4700::1111",
            "2a00:1450::1",
            "2001:4860::8888",
        ] {
            assert!(is_global(public.parse().unwrap()), "{public}");
        }
    }

    #[test]
    fn abandoned_or_expired_reads_do_not_start_extraction() {
        let (active, reader) = tokio::sync::oneshot::channel();
        let later = Instant::now() + Duration::from_secs(5);
        assert!(check_extraction(&active, None).is_ok());
        assert!(check_extraction(&active, Some(later)).is_ok());
        assert!(check_extraction(&active, Some(Instant::now())).is_err());
        drop(reader);
        assert!(check_extraction(&active, Some(later)).is_err());
    }

    #[tokio::test]
    async fn direct_retry_waits_the_full_seven_seconds() {
        use axum::http::{StatusCode, header};
        use std::sync::atomic::{AtomicUsize, Ordering};
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let app = axum::Router::new().route(
            "/page",
            axum::routing::get(move || {
                let first = count.fetch_add(1, Ordering::SeqCst) == 0;
                async move {
                    let status = if first {
                        StatusCode::SERVICE_UNAVAILABLE
                    } else {
                        StatusCode::OK
                    };
                    (status, [(header::RETRY_AFTER, "7")], "page body")
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let reader = PageReader::new(
            &crate::settings::Outgoing::default(),
            &[("example.test".into(), address)],
        )
        .unwrap();
        let url = format!("http://example.test:{}/page", address.port());
        let started = Instant::now();
        assert_eq!(&*reader.read(&url, 128).await.unwrap().text, "page body");
        assert!(started.elapsed() >= Duration::from_secs(7));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        server.abort();
    }

    #[tokio::test]
    async fn fresh_page_bypasses_saturated_fetch_permits() {
        let reader = PageReader::new(&crate::settings::Outgoing::default(), &[]).unwrap();
        let url = reqwest::Url::parse("https://example.org/").unwrap();
        let key = PageCache::key(&url, None);
        reader.robots.lock().unwrap().insert(
            url.origin().ascii_serialization(),
            (Instant::now(), Arc::new(crate::robots::Robots::allow_all())),
        );
        reader.page_cache.insert(
            &key,
            ServedPage {
                body: ServedPageBody::Text("<html><body>cached article</body></html>".into()),
                final_url: url.to_string(),
                fetched_at: crate::evidence::now_rfc3339(),
                media_type: "text/html".into(),
                etag: None,
                last_modified: None,
                x_robots_tag: None,
                link_header: None,
                redirect_hops: 0,
            },
        );
        let _permits = reader
            .permits
            .acquire_many(MAX_CONCURRENT as u32)
            .await
            .unwrap();
        for _ in 0..2 {
            let content = reader
                .read_before(
                    url.as_str(),
                    128,
                    &AcceptLanguage::default(),
                    Instant::now() + Duration::from_millis(500),
                )
                .await
                .unwrap();
            assert!(content.text.contains("cached article"));
        }
    }

    #[tokio::test]
    async fn fetch_queue_times_out_when_all_permits_are_held() {
        let reader = PageReader::new(&crate::settings::Outgoing::default(), &[]).unwrap();
        let _permits = reader
            .permits
            .acquire_many(MAX_CONCURRENT as u32)
            .await
            .unwrap();
        let start = Instant::now();
        let error = reader
            .read_before(
                "https://example.org/",
                128,
                &AcceptLanguage::default(),
                start + Duration::from_millis(30),
            )
            .await
            .unwrap_err();
        assert!(error.contains("too long"));
        assert!(start.elapsed() < Duration::from_secs(1));
        let error = reader.acquire_fetch_permit().await.unwrap_err();
        assert!(error.contains("fetch capacity is temporarily unavailable"));
        assert_eq!(classify_fetch_error(&error), "fetch_failed");
    }

    #[test]
    fn literal_hosts_and_schemes_are_checked() {
        for refused in [
            "http://127.0.0.1/",
            "http://[::ffff:127.0.0.1]:8080/",
            "http://[fe80::1]/",
            "http://localhost/",
            "http://a.localhost/",
            "http://LOCALHOST./",
            "file:///etc/passwd",
            "ftp://example.com/",
            "http://169.254.169.254/latest",
        ] {
            assert!(
                !is_fetchable(&reqwest::Url::parse(refused).unwrap()),
                "{refused}"
            );
        }
        for allowed in [
            "https://example.com/",
            "http://8.8.8.8/",
            "https://[2606:4700::1111]/",
        ] {
            assert!(
                is_fetchable(&reqwest::Url::parse(allowed).unwrap()),
                "{allowed}"
            );
        }
    }

    #[tokio::test]
    async fn configured_proxies_fail_closed() {
        let mut outgoing = crate::settings::Outgoing::default();
        outgoing
            .proxies
            .insert("all".into(), "http://127.0.0.1:8080".into());
        let reader = PageReader::new(&outgoing, &[]).unwrap();
        let error = reader.text("https://example.com/", 100).await.unwrap_err();
        assert!(error.contains("configured proxies"));
    }

    #[tokio::test]
    async fn external_sources_are_used_instead_of_the_direct_fetcher() {
        use crate::fetch::{FetchedPage, PageSource};
        use futures::future::BoxFuture;

        #[derive(Default)]
        struct StaticSource(std::sync::atomic::AtomicUsize);
        impl PageSource for StaticSource {
            fn fetch<'a>(
                &'a self,
                _url: &'a reqwest::Url,
                _max_chars: usize,
            ) -> BoxFuture<'a, Result<FetchedPage, String>> {
                Box::pin(async {
                    self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    Ok(FetchedPage {
                        text: Arc::from("from an external source"),
                        source_truncated: false,
                        ..Default::default()
                    })
                })
            }
        }

        let source = Arc::new(StaticSource::default());
        let reader = PageReader::new(&crate::settings::Outgoing::default(), &[])
            .unwrap()
            .with_source(Some(source.clone()));
        let page = reader
            .read("https://example.com/article", 100)
            .await
            .unwrap();
        assert_eq!(&*page.text, "from an external source");
        assert!(!page.source_truncated);
        let next = reader
            .clone()
            .read("https://example.com/article", 100)
            .await
            .unwrap();
        assert!(Arc::ptr_eq(&page.text, &next.text));
        assert_eq!(source.0.load(std::sync::atomic::Ordering::SeqCst), 1);
        let error = reader
            .read_with_language(
                "https://example.com/article",
                100,
                &AcceptLanguage::parse("ko-KR").unwrap(),
            )
            .await
            .unwrap_err();
        assert!(
            error.contains("requires the direct page fetch provider"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn configured_body_limit_is_enforced_and_classified() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut buffer = [0u8; 1024];
                loop {
                    let count = stream.read(&mut buffer).await.unwrap();
                    if count == 0 || buffer[..count].windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                let request = String::from_utf8_lossy(&buffer).into_owned();
                let is_robots = request.starts_with("GET /robots.txt ");
                let body: Vec<u8> = if is_robots {
                    Vec::new()
                } else {
                    vec![b'a'; 200]
                };
                let status = if is_robots { "404 Not Found" } else { "200 OK" };
                stream
                    .write_all(
                        format!(
                            "HTTP/1.1 {status}\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        )
                        .as_bytes(),
                    )
                    .await
                    .unwrap();
                stream.write_all(&body).await.unwrap();
            }
        });

        let reader = PageReader::new(
            &crate::settings::Outgoing::default(),
            &[("example.org".into(), address)],
        )
        .unwrap()
        .with_max_body_bytes(100);
        let error = reader
            .read("http://example.org/page", 100)
            .await
            .unwrap_err();
        assert!(error.contains("decoded body limit"), "{error}");
        assert_eq!(crate::fetch::classify_fetch_error(&error), "too_large");
    }

    #[tokio::test]
    async fn renderer_fallback_static_keeps_the_extracted_text() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut buffer = [0u8; 1024];
                loop {
                    let count = stream.read(&mut buffer).await.unwrap();
                    if count == 0 || buffer[..count].windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                let body = "<html><body>static fixture text</body></html>";
                stream
                    .write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        )
                        .as_bytes(),
                    )
                    .await
                    .unwrap();
            }
        });

        let reader = PageReader::new(
            &crate::settings::Outgoing::default(),
            &[("example.org".into(), address)],
        )
        .unwrap()
        .with_renderer(
            vec!["/nonexistent-renderer".into()],
            crate::settings::PageRendererFallback::Static,
        );
        let page = reader
            .read("http://example.org/article", 100)
            .await
            .unwrap();
        assert!(page.text.contains("static fixture text"), "{}", page.text);
        assert_eq!(page.status.as_deref(), Some("render_failed"));
        assert!(
            page.error
                .as_deref()
                .is_some_and(|e| e.contains("renderer")),
            "{page:?}"
        );

        let strict = PageReader::new(
            &crate::settings::Outgoing::default(),
            &[("example.org".into(), address)],
        )
        .unwrap()
        .with_renderer(
            vec!["/nonexistent-renderer".into()],
            crate::settings::PageRendererFallback::None,
        );
        let error = strict
            .read("http://example.org/article", 100)
            .await
            .unwrap_err();
        assert!(error.contains("renderer"), "{error}");
        assert_eq!(crate::fetch::classify_fetch_error(&error), "render_failed");
    }

    #[tokio::test]
    async fn names_resolving_to_private_addresses_are_refused() {
        let error = PublicResolver(Arc::new(SystemResolver))
            .resolve("localhost".parse().unwrap())
            .await
            .err()
            .expect("localhost must not resolve");
        assert!(error.to_string().contains("no public address"), "{error}");
    }

    struct Answers(Mutex<VecDeque<Vec<SocketAddr>>>);

    impl Resolve for Answers {
        fn resolve(&self, _: Name) -> Resolving {
            let addresses = self.0.lock().unwrap().pop_front().unwrap();
            Box::pin(async move { Ok(Box::new(addresses.into_iter()) as Addrs) })
        }
    }

    #[test]
    fn blocking_crawler_rejects_private_dns_answers_before_connecting() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let resolver = Arc::new(Answers(Mutex::new(VecDeque::from([vec![address]]))));
        let client = blocking_client_with_resolver("rustxng-index", resolver.clone()).unwrap();
        assert!(
            client
                .get(format!("http://example.test:{}/", address.port()))
                .send()
                .is_err()
        );
        assert!(
            resolver.0.lock().unwrap().is_empty(),
            "the production DNS check was reached"
        );
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }

    #[tokio::test]
    async fn dns_answers_with_private_addresses_keep_only_the_global_ones() {
        let public: SocketAddr = "8.8.8.8:80".parse().unwrap();
        let public_v6: SocketAddr = "[2001:4860:4860::8888]:443".parse().unwrap();
        let private: SocketAddr = "100.64.0.1:80".parse().unwrap();
        let inner = Arc::new(Answers(Mutex::new(VecDeque::from([vec![
            private,
            public,
            "[fd00::1]:80".parse().unwrap(),
            "[::ffff:127.0.0.1]:80".parse().unwrap(),
            public_v6,
        ]]))));
        let resolver = PublicResolver(inner.clone());
        let checked: Vec<_> = resolver
            .resolve("example.test".parse().unwrap())
            .await
            .unwrap()
            .collect();
        assert_eq!(checked, [public, public_v6]);
        assert!(
            inner.0.lock().unwrap().is_empty(),
            "one lookup per connection"
        );
    }

    #[tokio::test]
    async fn dns_answers_without_a_global_address_are_refused() {
        for answer in [
            Vec::<SocketAddr>::new(),
            vec!["100.64.0.1:80".parse().unwrap()],
            vec!["127.0.0.1:80".parse().unwrap()],
            vec!["[fd00::1]:80".parse().unwrap()],
            vec!["[::ffff:127.0.0.1]:80".parse().unwrap()],
            vec!["[64:ff9b::a9fe:a9fe]:80".parse().unwrap()],
        ] {
            let resolver = PublicResolver(Arc::new(Answers(Mutex::new(VecDeque::from([answer])))));
            let error = resolver
                .resolve("example.test".parse().unwrap())
                .await
                .err()
                .expect("an answer without a public address must fail");
            assert!(error.to_string().contains("no public address"), "{error}");
        }
    }

    #[test]
    fn a_reader_builds_its_direct_clients_only_on_first_use() {
        let reader = PageReader::new(&crate::settings::Outgoing::default(), &[]).unwrap();
        assert!(
            reader.clients.get().is_none(),
            "startup must not construct a TLS stack"
        );
        assert!(reader.direct_clients().is_ok());
        assert!(reader.clients.get().is_some());
    }

    #[test]
    fn unusable_outgoing_settings_fail_at_construction() {
        let mut outgoing = crate::settings::Outgoing {
            keepalive_expiry: -1.0,
            ..Default::default()
        };
        assert_eq!(
            PageReader::new(&outgoing, &[])
                .err()
                .expect("a negative keepalive must fail"),
            "invalid outgoing.keepalive_expiry"
        );
        outgoing.keepalive_expiry = 5.0;
        outgoing.ca_bundle = Some("/nonexistent/rustxng-ca.pem".into());
        assert!(
            PageReader::new(&outgoing, &[])
                .err()
                .expect("an unreadable CA bundle must fail")
                .starts_with("cannot read CA bundle")
        );
    }
}
