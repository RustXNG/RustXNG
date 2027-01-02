//! Restores missing host prefixes on Keenable results.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use reqwest::{Client, Response, header::LOCATION};
use url::Url;

use crate::engine::EngineItem;
use crate::evidence::independence::registrable_domain;
use crate::settings::Outgoing;

const MAX_ENTRIES: usize = 2048;
const TTL: Duration = Duration::from_secs(6 * 3600);
const SEED_TTL: Duration = Duration::from_secs(24 * 3600);
const MIN_FALLBACK: Duration = Duration::from_millis(40);
const MAX_WIKI_SUMMARY_BYTES: usize = 65_536;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostDecision {
    KeepBare,
    PreferWww { https: bool },
}

#[derive(Debug)]
struct CacheEntry {
    decision: HostDecision,
    inserted: Instant,
    expires: Instant,
}

#[derive(Debug)]
struct WikiCacheEntry {
    canonical_url: Option<String>,
    inserted: Instant,
    expires: Instant,
}

#[derive(Debug)]
pub struct HostCanonicalizer {
    client: Option<Client>,
    cache: Mutex<HashMap<String, CacheEntry>>,
    wiki_cache: Mutex<HashMap<String, WikiCacheEntry>>,
}

fn probe_client(outgoing: &Outgoing) -> Option<Client> {
    // public_client enforces the direct-access policy but follows redirects.
    // Probes need the first Location, with the same public-only DNS checks.
    let (_, blocked) = crate::fetch::public_client(outgoing, &[]).ok()?;
    if blocked {
        return None;
    }
    let mut builder = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .dns_resolver(Arc::new(crate::fetch::public_resolver()))
        .danger_accept_invalid_certs(!outgoing.verify)
        .pool_max_idle_per_host(outgoing.pool_connections)
        .pool_idle_timeout(Duration::try_from_secs_f64(outgoing.keepalive_expiry).ok()?)
        .user_agent(crate::network::identified_user_agent(&outgoing.contact));
    if !outgoing.enable_http2 {
        builder = builder.http1_only();
    }
    if let Some(path) = &outgoing.ca_bundle {
        let pem = std::fs::read(path).ok()?;
        for cert in reqwest::Certificate::from_pem_bundle(&pem).ok()? {
            builder = builder.add_root_certificate(cert);
        }
    }
    builder.build().ok()
}

fn valid_bare(host: &str) -> bool {
    host.len() <= 253 - "www.".len()
        && host.contains('.')
        && !host.starts_with("www.")
        && !host.ends_with(".localhost")
        && host.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
        // URL parsing also recognizes abbreviated, octal and hexadecimal IPv4.
        && matches!(url::Host::parse(host), Ok(url::Host::Domain(_)))
}

fn skip_www_probe(host: &str) -> bool {
    const LABELS: &[&str] = &[
        "docs",
        "doc",
        "developer",
        "developers",
        "api",
        "blog",
        "news",
        "wiki",
        "en",
        "ja",
        "ko",
        "zh",
        "de",
        "fr",
        "es",
        "man",
        "pkg",
        "crates",
        "lib",
        "learn",
        "support",
        "help",
        "status",
        "spec",
        "specs",
        "standards",
        "datatracker",
        "peps",
        "tools",
        "hub",
        "play",
        "cloud",
        "console",
        "dashboard",
        "forum",
        "discuss",
        "community",
        "lists",
        "mail",
        "git",
        "raw",
        "gist",
        "pages",
        "data",
    ];
    const SUFFIXES: &[&str] = &[
        ".github.io",
        ".readthedocs.io",
        ".readthedocs.org",
        ".wikipedia.org",
        ".stackexchange.com",
        ".mozilla.org",
    ];
    const BARE_HOSTS: &[&str] = &[
        "github.com",
        "gitlab.com",
        "stackoverflow.com",
        "stackexchange.com",
        "reddit.com",
        "wikipedia.org",
        "wikidata.org",
        "arxiv.org",
        "npmjs.com",
        "pypi.org",
        "crates.io",
        "docs.rs",
        "pkg.go.dev",
        "qiita.com",
        "zenn.dev",
        "medium.com",
    ];
    host.split_once('.')
        .is_some_and(|(label, _)| LABELS.contains(&label))
        || SUFFIXES.iter().any(|suffix| host.ends_with(suffix))
        || BARE_HOSTS.contains(&host)
}

fn web_url(url: &str) -> Option<Url> {
    let parsed = Url::parse(url).ok()?;
    (matches!(parsed.scheme(), "http" | "https")
        && parsed.username().is_empty()
        && parsed.password().is_none())
    .then_some(parsed)
}

fn snippet_prefix(text: &str) -> &str {
    let mut end = text.len().min(16_384);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// Finds a cited section index on a host already present in the response.
pub(crate) fn cited_landing_page(items: &[EngineItem], query: &str) -> Option<EngineItem> {
    if query.len() > 256 {
        return None;
    }
    let rows: Vec<_> = items
        .iter()
        .take(32)
        .filter_map(|item| {
            let EngineItem::Result(row) = item else {
                return None;
            };
            let url = web_url(&row.url)?;
            let domain = url.domain()?;
            let bare = domain.strip_prefix("www.").unwrap_or(domain);
            (url.port().is_none() && valid_bare(bare)).then(|| (bare.to_owned(), row))
        })
        .collect();
    #[derive(Default)]
    struct Citation<'a> {
        first_site: String,
        corroborated: bool,
        landing: Option<(&'a str, &'a str)>,
    }
    let mut votes = HashMap::<String, Citation<'_>>::new();
    for (source, row) in &rows {
        let site = registrable_domain(source);
        for part in snippet_prefix(&row.content).split('[').skip(1).take(48) {
            let Some((anchor, rest)) = part.split_once("](https://www.") else {
                continue;
            };
            let Some((target, _)) = rest.split_once(')') else {
                continue;
            };
            let Some((host, path)) = target.split_once('/') else {
                continue;
            };
            if !valid_bare(host)
                || host != host.to_ascii_lowercase()
                || registrable_domain(host) == site
                || skip_www_probe(host)
                || !rows.iter().any(|(domain, _)| domain == host)
            {
                continue;
            }
            let path = path.strip_suffix("index.html").unwrap_or(path);
            let Some(section) = path.strip_suffix('/') else {
                continue;
            };
            if section.is_empty()
                || section.len() > 80
                || !section
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            {
                continue;
            }
            let vote = votes
                .entry(format!("{host}/{path}"))
                .or_insert_with(|| Citation {
                    first_site: site.clone(),
                    ..Citation::default()
                });
            vote.corroborated |= vote.first_site != site;
            let anchor = anchor.trim();
            if (4..=96).contains(&anchor.len())
                && anchor.chars().count() >= 3
                && !matches!(
                    anchor.to_ascii_lowercase().as_str(),
                    "docs"
                        | "guide"
                        | "download"
                        | "documentation"
                        | "official"
                        | "home"
                        | "login"
                        | "website"
                        | "click"
                        | "here"
                        | "가이드"
                        | "ガイド"
                        | "ホーム"
                )
                && query.split_whitespace().any(|w| w == anchor)
                && anchor
                    .chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_'))
            {
                vote.landing = Some((anchor, target));
            }
            if vote.corroborated
                && let Some((title, target)) = vote.landing
            {
                let url = format!("https://www.{target}");
                let key = crate::results::dedup_key(&url);
                if !rows
                    .iter()
                    .any(|(_, row)| crate::results::dedup_key(&row.url) == key)
                {
                    return Some(EngineItem::result(crate::results::SearchResult::new(
                        url, title,
                    )));
                }
            }
        }
    }
    None
}

/// Finds explicit HTTPS host references within one web response.
pub(crate) fn cited_www_hosts<'a>(
    rows: impl Iterator<Item = (&'a str, &'a str)>,
) -> HashSet<String> {
    let mut evidence: HashMap<String, String> = HashMap::new();
    let mut hosts = HashSet::new();
    for (url, text) in rows.take(32) {
        let Some(source) = web_url(url) else { continue };
        let Some(domain) = source.domain().filter(|_| source.port().is_none()) else {
            continue;
        };
        let domain = domain.strip_prefix("www.").unwrap_or(domain);
        if !valid_bare(domain) {
            continue;
        }
        let site = registrable_domain(domain);
        let text = snippet_prefix(text);
        for (at, _) in text.match_indices("https://www.").take(64) {
            if at > 0
                && !matches!(
                    text.as_bytes()[at - 1],
                    b'(' | b'<' | b' ' | b'\n' | b'\t' | b'"'
                )
            {
                continue;
            }
            let rest = &text[at + "https://www.".len()..];
            let Some((host, _)) = rest.split_once('/') else {
                continue;
            };
            if !valid_bare(host) || skip_www_probe(host) || host != host.to_ascii_lowercase() {
                continue;
            }
            // A parent site may cite its own subdomain. Sibling sources get one vote.
            let parent = host
                .strip_suffix(domain)
                .is_some_and(|prefix| prefix.ends_with('.'))
                && registrable_domain(host) == domain;
            let first = evidence
                .entry(host.to_owned())
                .or_insert_with(|| site.clone());
            if domain == host || parent || first != &site {
                hosts.insert(host.to_owned());
            }
        }
    }
    hosts
}

impl HostCanonicalizer {
    pub fn new(outgoing: &Outgoing) -> Self {
        Self {
            client: probe_client(outgoing),
            ..Self::disabled()
        }
    }

    pub fn disabled() -> Self {
        Self {
            client: None,
            cache: Mutex::default(),
            wiki_cache: Mutex::default(),
        }
    }

    fn wiki_cache(&self) -> MutexGuard<'_, HashMap<String, WikiCacheEntry>> {
        self.wiki_cache
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    fn remember_wiki(&self, key: String, canonical_url: Option<String>) -> Option<String> {
        let mut cache = self.wiki_cache();
        let now = Instant::now();
        if cache.len() >= MAX_ENTRIES && !cache.contains_key(&key) {
            cache.retain(|_, entry| entry.expires > now);
            if cache.len() >= MAX_ENTRIES
                && let Some(oldest) = cache
                    .iter()
                    .min_by_key(|(_, e)| e.inserted)
                    .map(|(k, _)| k.clone())
            {
                cache.remove(&oldest);
            }
        }
        cache.insert(
            key,
            WikiCacheEntry {
                canonical_url: canonical_url.clone(),
                inserted: now,
                expires: now + TTL,
            },
        );
        canonical_url
    }

    /// True when the redirect status for `url` is cached and unexpired.
    pub(crate) fn is_wiki_redirect_cached(&self, url: &str) -> bool {
        let Some((lang, title)) = wikipedia_article_key(url) else {
            return true;
        };
        let key = format!("{lang}:{title}");
        let mut cache = self.wiki_cache();
        match cache.get(&key) {
            Some(entry) if entry.expires > Instant::now() => true,
            Some(_) => {
                cache.remove(&key);
                false
            }
            None => false,
        }
    }

    /// Returns a cached canonical Wikipedia URL when `url` is a redirect.
    pub(crate) fn lookup_cached_wiki_redirect(&self, url: &str) -> Option<String> {
        let (lang, title) = wikipedia_article_key(url)?;
        let key = format!("{lang}:{title}");
        let mut cache = self.wiki_cache();
        let entry = cache.get(&key)?;
        if entry.expires <= Instant::now() {
            cache.remove(&key);
            return None;
        }
        entry.canonical_url.clone()
    }

    /// Resolves a Wikipedia article URL to its canonical title via summary API.
    pub(crate) async fn probe_wikipedia_redirect(
        &self,
        url: &str,
        timeout: Duration,
    ) -> Option<String> {
        let (lang, title) = wikipedia_article_key(url)?;
        let key = format!("{lang}:{title}");
        if self.is_wiki_redirect_cached(url) {
            return self.lookup_cached_wiki_redirect(url);
        }
        let client = self.client.as_ref()?;
        if timeout.is_zero() {
            return None;
        }
        const WIKI_SUMMARY_ENCODE: &percent_encoding::AsciiSet =
            &percent_encoding::NON_ALPHANUMERIC
                .remove(b'-')
                .remove(b'_')
                .remove(b'.')
                .remove(b'~')
                .remove(b'(')
                .remove(b')');
        let encoded =
            percent_encoding::utf8_percent_encode(&title, WIKI_SUMMARY_ENCODE).to_string();
        let summary_url =
            format!("https://{lang}.wikipedia.org/api/rest_v1/page/summary/{encoded}");
        let parsed = Url::parse(&summary_url).ok()?;
        let mut response = client
            .get(parsed)
            .header(reqwest::header::ACCEPT, "application/json")
            .timeout(timeout)
            .send()
            .await
            .ok()?;
        if matches!(response.status().as_u16(), 301 | 302 | 307 | 308) {
            let loc = response.headers().get(LOCATION)?.to_str().ok()?;
            let target = Url::parse(&summary_url).ok()?.join(loc).ok()?;
            if target.scheme() == "https"
                && target.port().is_none()
                && target.query().is_none()
                && target.fragment().is_none()
                && target.domain() == Some(format!("{lang}.wikipedia.org").as_str())
                && let Some(raw_canon) = target
                    .path()
                    .strip_prefix("/api/rest_v1/page/summary/")
                    .or_else(|| target.path().strip_prefix("/wiki/"))
            {
                let decoded = percent_encoding::percent_decode_str(raw_canon)
                    .decode_utf8()
                    .ok()?
                    .replace(' ', "_");
                let canonical = canonical_wiki_url(&lang, &title, &decoded);
                return self.remember_wiki(key, canonical);
            }
            return None;
        }
        if !response.status().is_success() {
            return None;
        }
        if response
            .content_length()
            .is_some_and(|len| len as usize > MAX_WIKI_SUMMARY_BYTES)
        {
            return None;
        }
        let mut bytes = Vec::with_capacity(4096);
        while let Some(chunk) = response.chunk().await.ok()? {
            if bytes.len().saturating_add(chunk.len()) > MAX_WIKI_SUMMARY_BYTES {
                return None;
            }
            bytes.extend_from_slice(&chunk);
        }
        let canonical = parse_wiki_summary_canonical(&bytes, &lang, &title);
        self.remember_wiki(key, canonical)
    }

    fn cache(&self) -> MutexGuard<'_, HashMap<String, CacheEntry>> {
        self.cache.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn remember(
        &self,
        host: &str,
        decision: HostDecision,
        ttl: Duration,
        probe_started: Option<Instant>,
    ) -> HostDecision {
        let mut cache = self.cache();
        let now = Instant::now();
        if cache.len() >= MAX_ENTRIES && !cache.contains_key(host) {
            cache.retain(|_, entry| entry.expires > now);
            if cache.len() >= MAX_ENTRIES
                && let Some(oldest) = cache
                    .iter()
                    .min_by_key(|(_, e)| e.inserted)
                    .map(|(h, _)| h.clone())
            {
                cache.remove(&oldest);
            }
        }
        let mut expires = now + ttl;
        if let Some(entry) = cache.get(host) {
            // A detached probe may finish after another engine supplied the host.
            if probe_started.is_some_and(|start| entry.inserted >= start) && entry.expires > now {
                return entry.decision;
            }
            if entry.decision == decision {
                expires = expires.max(entry.expires);
            }
        }
        cache.insert(
            host.to_owned(),
            CacheEntry {
                decision,
                inserted: now,
                expires,
            },
        );
        decision
    }

    pub fn seed_known_www_hosts<I, S>(&self, hosts: I)
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        for host in hosts {
            self.record_www(host.as_ref(), SEED_TTL);
        }
    }

    pub fn record_observed_www(&self, www_host: &str) {
        self.record_www(www_host, TTL);
    }

    fn record_www(&self, host: &str, ttl: Duration) {
        if let Some(bare) = host.to_ascii_lowercase().strip_prefix("www.")
            && valid_bare(bare)
        {
            self.remember(bare, HostDecision::PreferWww { https: true }, ttl, None);
        }
    }

    pub fn lookup_cached(&self, bare_host: &str) -> Option<HostDecision> {
        let key = bare_host.to_ascii_lowercase();
        let mut cache = self.cache();
        let entry = cache.get(&key)?;
        if entry.expires <= Instant::now() {
            cache.remove(&key);
            return None;
        }
        Some(entry.decision)
    }

    pub fn extract_probe_candidates(items: &[EngineItem], limit: usize) -> Vec<String> {
        let mut seen = HashSet::new();
        items
            .iter()
            .filter_map(|item| {
                let EngineItem::Result(result) = item else {
                    return None;
                };
                let url = web_url(&result.url)?;
                let host = url.domain()?;
                if url.port().is_some() || skip_www_probe(host) || !valid_bare(host) {
                    return None;
                }
                seen.insert(host.to_owned()).then(|| host.to_owned())
            })
            .take(limit)
            .collect()
    }

    pub async fn probe_host(&self, bare_host: &str, timeout: Duration) -> Option<HostDecision> {
        let bare = bare_host.to_ascii_lowercase();
        if !valid_bare(&bare) || bare == "wikipedia.org" {
            return None;
        }
        if let Some(decision) = self.lookup_cached(&bare) {
            return Some(decision);
        }
        let client = self.client.as_ref()?;
        if timeout.is_zero() {
            return None;
        }
        self.probe_dual(&bare, timeout, |url, budget| async move {
            client.head(url).timeout(budget).send().await.ok()
        })
        .await
    }

    async fn probe_dual<F: Future<Output = Option<Response>>>(
        &self,
        bare: &str,
        timeout: Duration,
        head: impl Fn(Url, Duration) -> F,
    ) -> Option<HostDecision> {
        let Some(http_base) = Url::parse(&format!("http://{bare}/")).ok() else {
            return self.probe_with(bare, timeout, head).await;
        };
        let www = format!("www.{bare}");
        let start = Instant::now();
        // Plain HTTP can only promote to HTTPS on the same www host, never downgrade or keep bare.
        let http_fast = async {
            let response = head(http_base.clone(), timeout).await?;
            matches!(
                www_redirect_target(&http_base, &www, &response),
                Some(HostDecision::PreferWww { https: true })
            )
            .then_some(HostDecision::PreferWww { https: true })
        };
        let https_full = self.probe_with(bare, timeout, &head);
        tokio::pin!(http_fast);
        tokio::pin!(https_full);
        tokio::select! {
            fast = &mut http_fast => {
                if let Some(decision) = fast {
                    return Some(self.remember(bare, decision, TTL, Some(start)));
                }
                https_full.await
            }
            full = &mut https_full => full,
        }
    }

    async fn probe_with<F: Future<Output = Option<Response>>>(
        &self,
        bare: &str,
        timeout: Duration,
        mut head: impl FnMut(Url, Duration) -> F,
    ) -> Option<HostDecision> {
        let base = Url::parse(&format!("https://{bare}/")).ok()?;
        let www = format!("www.{bare}");
        let start = Instant::now();
        let decision = if let Some(response) = head(base.clone(), timeout).await {
            www_redirect_target(&base, &www, &response).unwrap_or(HostDecision::KeepBare)
        } else {
            let remaining = timeout.saturating_sub(start.elapsed());
            if remaining < MIN_FALLBACK {
                return None;
            }
            let www_response =
                head(Url::parse(&format!("https://{www}/")).ok()?, remaining).await?;
            if www_response.status().is_server_error() {
                return None;
            }
            HostDecision::PreferWww { https: true }
        };
        Some(self.remember(bare, decision, TTL, Some(start)))
    }
}

fn www_redirect_target(base: &Url, www: &str, response: &Response) -> Option<HostDecision> {
    if !matches!(response.status().as_u16(), 301 | 302 | 307 | 308) {
        return None;
    }
    let location = response.headers().get(LOCATION)?.to_str().ok()?;
    let target = base.join(location).ok()?;
    (matches!(target.scheme(), "http" | "https") && target.domain() == Some(www)).then_some(
        HostDecision::PreferWww {
            https: target.scheme() == "https",
        },
    )
}

/// Extracts `(lang, title)` from a public Wikipedia article URL.
pub(crate) fn wikipedia_article_key(url: &str) -> Option<(String, String)> {
    let parsed = web_url(url)?;
    if parsed.port().is_some() || parsed.query().is_some() || parsed.fragment().is_some() {
        return None;
    }
    let host = parsed.domain()?.to_ascii_lowercase();
    let lang = host.strip_suffix(".wikipedia.org")?;
    if !(2..=12).contains(&lang.len())
        || lang.starts_with('-')
        || lang.ends_with('-')
        || !lang.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')
        || matches!(lang, "www" | "m" | "meta" | "commons" | "species")
    {
        return None;
    }
    let raw_title = parsed.path().strip_prefix("/wiki/")?;
    if raw_title.is_empty() || raw_title.len() > 256 || url.chars().any(char::is_control) {
        return None;
    }
    let decoded = percent_encoding::percent_decode_str(raw_title)
        .decode_utf8()
        .ok()?
        .replace(' ', "_");
    if decoded.is_empty() || decoded.contains("..") || decoded.chars().any(char::is_control) {
        return None;
    }
    if let Some((ns, _)) = decoded.split_once(':') {
        let ns_lower = ns.to_ascii_lowercase();
        if matches!(
            ns_lower.as_str(),
            "special"
                | "category"
                | "file"
                | "image"
                | "wikipedia"
                | "help"
                | "talk"
                | "portal"
                | "template"
                | "module"
                | "mediawiki"
                | "user"
                | "draft"
                | "特別"
                | "カテゴリ"
                | "ファイル"
                | "利用者"
                | "ノート"
        ) {
            return None;
        }
    }
    Some((lang.to_owned(), decoded))
}

/// Builds and validates a canonical Wikipedia article URL.
fn canonical_wiki_url(lang: &str, original_title: &str, candidate_title: &str) -> Option<String> {
    if candidate_title.chars().any(char::is_control) {
        return None;
    }
    let normalized = candidate_title.trim().replace(' ', "_");
    if normalized.is_empty()
        || normalized.len() > 256
        || normalized.contains(['?', '#'])
        || normalized == original_title
    {
        return None;
    }
    let url = format!(
        "https://{lang}.wikipedia.org/wiki/{}",
        crate::engines::wikipedia::wiki_title_path(&normalized)
    );
    let (checked_lang, checked_title) = wikipedia_article_key(&url)?;
    (checked_lang == lang && checked_title != original_title).then_some(url)
}

/// Parses `titles.canonical` from a Wikipedia REST summary JSON response.
fn parse_wiki_summary_canonical(body: &[u8], lang: &str, original_title: &str) -> Option<String> {
    let json: serde_json::Value = serde_json::from_slice(body).ok()?;
    let canonical = json.get("titles")?.get("canonical")?.as_str()?;
    canonical_wiki_url(lang, original_title, canonical)
}

pub fn rewrite_url_with_decision(url: &str, decision: HostDecision) -> Option<String> {
    let HostDecision::PreferWww { https } = decision else {
        return None;
    };
    let mut parsed = web_url(url)?;
    if parsed.port().is_some() {
        return None;
    }
    let host = parsed.domain()?;
    if !valid_bare(host) {
        return None;
    }
    parsed.set_host(Some(&format!("www.{host}"))).ok()?;
    if https && parsed.scheme() == "http" {
        parsed.set_scheme("https").ok()?;
    }
    Some(parsed.into())
}

pub fn rewrite_bare_wikipedia_url(url: &str, query_language: &str) -> Option<String> {
    let mut parsed = web_url(url)?;
    if parsed.port().is_some() {
        return None;
    }
    if !matches!(parsed.domain()?, "wikipedia.org" | "www.wikipedia.org") {
        return None;
    }
    let title = parsed.path().strip_prefix("/wiki/")?;
    if title.is_empty() || url.chars().any(char::is_control) {
        return None;
    }
    let decoded = percent_encoding::percent_decode_str(title).decode_utf8_lossy();
    let lang = if decoded
        .chars()
        .any(|c| ('\u{3040}'..='\u{30ff}').contains(&c))
    {
        "ja"
    } else if decoded
        .chars()
        .any(|c| ('\u{ac00}'..='\u{d7af}').contains(&c))
    {
        "ko"
    } else if matches!(query_language, "ja" | "ko" | "zh")
        && decoded
            .chars()
            .any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c))
    {
        query_language
    } else {
        "en"
    };
    parsed.set_scheme("https").ok()?;
    parsed
        .set_host(Some(&format!("{lang}.wikipedia.org")))
        .ok()?;
    // Keep literal Unicode and the original escaping in the article link.
    let (_, suffix) = url.split_once("/wiki/")?;
    // The title path spells spaces as `_`, never `%20`.
    let (title, rest) = suffix.split_at(suffix.find(['?', '#']).unwrap_or(suffix.len()));
    Some(format!(
        "{}/wiki/{}{rest}",
        &parsed[..url::Position::BeforePath],
        title.replace("%20", "_")
    ))
}

/// Normalizes Wikipedia URLs (HTTPS, `.com`, `/w?title=`, interwiki, `_`, caps).
pub fn normalize_wikipedia_spaces(url: &str) -> Option<String> {
    const INTERWIKI_LANGS: &[&str] = &["ja", "en", "ko", "zh", "de", "fr", "es", "it", "pt", "ru"];
    let mut parsed = web_url(url)?;
    let host = parsed.domain()?.to_ascii_lowercase();
    let mut changed = false;
    if host == "wikipedia.com" {
        parsed.set_host(Some("wikipedia.org")).ok()?;
        changed = true;
    } else if let Some(prefix) = host.strip_suffix(".wikipedia.com") {
        let target = format!("{prefix}.wikipedia.org");
        parsed.set_host(Some(&target)).ok()?;
        changed = true;
    } else if host != "wikipedia.org" && !host.ends_with(".wikipedia.org") {
        return None;
    }
    if parsed.scheme() == "http" {
        parsed.set_scheme("https").ok()?;
        changed = true;
    }
    if rewrite_wikipedia_title_query(&mut parsed) {
        return Some(parsed.into());
    }
    let raw_path = parsed.path().to_owned();
    let Some(mut title) = raw_path.strip_prefix("/wiki/").map(str::to_owned) else {
        return changed.then(|| parsed.into());
    };
    if let Some((prefix, rest)) = title
        .split_once(':')
        .or_else(|| title.split_once("%3A"))
        .or_else(|| title.split_once("%3a"))
        && INTERWIKI_LANGS.contains(&prefix)
        && !rest.is_empty()
        && !rest.contains('/')
    {
        let target_host = format!("{prefix}.wikipedia.org");
        if parsed.set_host(Some(&target_host)).is_ok() {
            title = rest.to_owned();
            changed = true;
        }
    }
    if title.contains("%20") {
        title = title.replace("%20", "_");
        changed = true;
    }
    if let Some(&first) = title.as_bytes().first()
        && first.is_ascii_lowercase()
        && !title.contains(':')
    {
        let mut bytes = title.into_bytes();
        bytes[0] = first.to_ascii_uppercase();
        title = String::from_utf8(bytes).ok()?;
        changed = true;
    }
    if !changed {
        return None;
    }
    Some(format!(
        "{}/wiki/{}{}",
        &parsed[..url::Position::BeforePath],
        title,
        &parsed[url::Position::AfterPath..]
    ))
}

/// Rewrites `/w?title=` and `/w/index.php?title=` onto the canonical `/wiki/`
/// article path. Refused when a revision, action or redirect parameter could
/// select other content, or the title could smuggle traversal or separators.
pub(crate) fn rewrite_wikipedia_title_query(parsed: &mut Url) -> bool {
    const NON_ARTICLE_PARAMS: &[&str] = &[
        "oldid",
        "diff",
        "action",
        "curid",
        "redirect",
        "printable",
        "veaction",
    ];
    let host = parsed.domain();
    let wikipedia =
        host == Some("wikipedia.org") || host.is_some_and(|host| host.ends_with(".wikipedia.org"));
    if !wikipedia || !matches!(parsed.path(), "/w" | "/w/index.php") {
        return false;
    }
    let pairs: Vec<(String, String)> = parsed
        .query_pairs()
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect();
    // MediaWiki reads the last duplicate parameter, like PHP.
    let Some(title) = pairs
        .iter()
        .rev()
        .find(|(key, value)| key == "title" && !value.is_empty())
        .map(|(_, value)| value)
    else {
        return false;
    };
    if pairs.iter().any(|(key, _)| {
        NON_ARTICLE_PARAMS
            .iter()
            .any(|param| key.eq_ignore_ascii_case(param))
    }) || title.contains("..")
        || title.contains(['#', '?'])
        || title.chars().any(char::is_control)
    {
        return false;
    }
    parsed.set_path(&format!(
        "/wiki/{}",
        crate::engines::wikipedia::wiki_title_path(title)
    ));
    let kept: Vec<_> = pairs.iter().filter(|(key, _)| key != "title").collect();
    if kept.is_empty() {
        parsed.set_query(None);
    } else {
        let mut serializer = url::form_urlencoded::Serializer::new(String::new());
        for (key, value) in kept {
            serializer.append_pair(key, value);
        }
        parsed.set_query(Some(&serializer.finish()));
    }
    true
}

#[cfg(test)]
mod tests {
    use std::future::ready;

    use super::*;
    use crate::results::SearchResult;

    const WWW: HostDecision = HostDecision::PreferWww { https: true };
    const BUDGET: Duration = Duration::from_secs(2);

    #[test]
    fn host_citations_are_bounded_and_require_matching_authorities() {
        let own = "https://example.org/1";
        let link = "[test](https://www.example.org/link)";
        assert!(cited_www_hosts([(own, link)].into_iter()).contains("example.org"));
        assert!(
            cited_www_hosts([("https://a.org/", link), ("https://b.org/", link)].into_iter())
                .contains("example.org")
        );
        assert!(
            cited_www_hosts([("https://a.org/", link), ("https://www.a.org/2", link)].into_iter())
                .is_empty()
        );
        for fake in [
            "https://www.example.org@evil.test/",
            "https://www.example.org.evil.test/",
            "http://www.example.org/",
            "https://www.example.org:444/path",
            "https://www.127.0.0.1/",
            "https://evil.test/?next=https://www.example.org/path",
            "https://www.example.org\\@evil.test/",
        ] {
            assert!(
                !cited_www_hosts([(own, fake)].into_iter()).contains("example.org"),
                "{fake}"
            );
        }
        let long = format!("{} {link}", "字".repeat(6000));
        assert!(cited_www_hosts([(own, long.as_str())].into_iter()).is_empty());
    }

    #[test]
    fn landing_links_require_an_existing_host_two_sources_and_a_query_anchor() {
        let row = |domain: &str, link: &str| {
            let mut result = SearchResult::new(format!("https://{domain}/story"), "Page");
            result.content = link.to_owned();
            EngineItem::result(result)
        };
        let guide = "[Acme](https://www.example.org/docs/)";
        let index = "[Documentation](https://www.example.org/docs/index.html)";
        let rows = [
            row("example.org", ""),
            row("a.org", guide),
            row("b.org", index),
        ];
        let Some(EngineItem::Result(found)) = cited_landing_page(&rows, "My Acme") else {
            panic!("missing landing page")
        };
        assert_eq!(found.url, "https://www.example.org/docs/");
        assert_eq!(found.title, "Acme");
        assert!(cited_landing_page(&rows, "Other").is_none());
        let siblings = [
            row("example.org", ""),
            row("a.spam.test", guide),
            row("b.spam.test", index),
        ];
        assert!(cited_landing_page(&siblings, "Acme").is_none());
        let generic = [
            row("example.org", ""),
            row("a.org", &guide.replace("Acme", "download")),
            row("b.org", index),
        ];
        assert!(cited_landing_page(&generic, "download").is_none());
        assert!(cited_landing_page(&rows[1..], "Acme").is_none());
        assert!(cited_landing_page(&rows[..2], "Acme").is_none());
        for path in [
            "../",
            "docs/../",
            "docs/?x",
            "docs/%00",
            "docs/#fragment",
            "docs//",
            "docs.exe/",
        ] {
            let link = format!("[Acme](https://www.example.org/{path})");
            let items = [
                row("example.org", ""),
                row("a.org", &link),
                row("b.org", &link),
            ];
            assert!(cited_landing_page(&items, "Acme").is_none());
        }
    }

    #[test]
    fn rejects_non_domains_and_invalid_labels() {
        for host in [
            "",
            "localhost",
            "a.localhost",
            "printer",
            "127.0.0.1",
            "127.1",
            "0x7f.0x1",
            "[::1]",
            "::1",
            "www.example.org",
            "-a.org",
            "a-.org",
            ".org",
            "a..org",
            "a.org.",
            "a_b.org",
            "a.org:443",
            "a.org/path",
            "a@b.org",
            "a.org?b",
            "a.org#b",
            "a.org\n",
            "例.jp",
        ] {
            assert!(!valid_bare(host), "{host:?}");
        }
        assert!(!valid_bare(&format!("{}.org", "x".repeat(64))));
        assert!(!valid_bare(
            &[
                "x".repeat(63),
                "x".repeat(63),
                "x".repeat(63),
                "x".repeat(58)
            ]
            .join(".")
        ));
        assert!(valid_bare("kyoto-u.ac.jp"));
    }

    #[test]
    fn seeds_and_observations_expire_without_shortening_seed_lifetime() {
        fn assert_shared<T: Send + Sync>() {}
        assert_shared::<HostCanonicalizer>();
        let hosts = HostCanonicalizer::disabled();
        hosts.seed_known_www_hosts([
            "WWW.Nasa.Gov",
            "example.org",
            "www.127.0.0.1",
            "www.localhost",
        ]);
        hosts.record_observed_www("www.nasa.gov");
        hosts.record_observed_www("www.W3.ORG");
        hosts.record_observed_www("www.foo.localhost");
        assert_eq!(hosts.lookup_cached("NASA.GOV"), Some(WWW));
        assert_eq!(hosts.lookup_cached("w3.org"), Some(WWW));
        {
            let mut cache = hosts.cache();
            assert_eq!(cache.len(), 2);
            assert!(cache["nasa.gov"].expires > Instant::now() + TTL);
            assert_eq!(cache["w3.org"].expires - cache["w3.org"].inserted, TTL);
            cache.get_mut("w3.org").unwrap().expires = Instant::now();
        }
        assert_eq!(hosts.lookup_cached("w3.org"), None);
        assert_eq!(hosts.cache().len(), 1);
    }

    #[test]
    fn evicts_oldest_even_when_seed_has_longer_ttl() {
        let hosts = HostCanonicalizer::disabled();
        hosts.seed_known_www_hosts(["www.oldest.org"]);
        hosts.cache().get_mut("oldest.org").unwrap().inserted -= Duration::from_secs(1);
        for i in 0..MAX_ENTRIES {
            hosts.record_observed_www(&format!("www.site{i}.org"));
        }
        assert_eq!(hosts.cache().len(), MAX_ENTRIES);
        assert_eq!(hosts.lookup_cached("oldest.org"), None);
        assert_eq!(hosts.lookup_cached("site0.org"), Some(WWW));
    }

    #[test]
    fn candidates_are_distinct_bounded_and_in_source_order() {
        let mut items = vec![EngineItem::Answer("ignored".into())];
        items.extend(
            [
                "https://WWW.nasa.gov/",
                "https://wikipedia.org/wiki/Foo",
                "http://127.0.0.1/",
                "http://[::1]/",
                "http://foo.localhost/",
                "http://printer/",
                "http://bad_label.org/",
                "ftp://example.org/",
                "https://user:pw@example.org/",
                "http://example.org:8080/",
                "https://STAT.go.jp:443/path",
                "http://stat.go.jp/other",
                "http://nasa.gov:80/",
                "https://jma.go.jp/",
            ]
            .map(|url| EngineItem::Result(SearchResult::new(url, "title"))),
        );
        assert!(HostCanonicalizer::extract_probe_candidates(&items, 0).is_empty());
        assert_eq!(
            HostCanonicalizer::extract_probe_candidates(&items, 2),
            ["stat.go.jp", "nasa.gov"]
        );
        assert_eq!(
            HostCanonicalizer::extract_probe_candidates(&items, usize::MAX),
            ["stat.go.jp", "nasa.gov", "jma.go.jp"]
        );
    }

    #[test]
    fn skips_non_www_hosts_before_counting_probe_candidates() {
        let items = [
            "docs.python.org",
            "github.com",
            "en.wikipedia.org",
            "it.wikipedia.org",
            "project.github.io",
            "nhc.noaa.gov",
            "stat.go.jp",
            "docsportal.example.org",
            "notgithub.io",
            "mozilla.org",
        ]
        .map(|host| EngineItem::Result(SearchResult::new(format!("https://{host}/"), "title")));
        assert_eq!(
            HostCanonicalizer::extract_probe_candidates(&items, 5),
            [
                "nhc.noaa.gov",
                "stat.go.jp",
                "docsportal.example.org",
                "notgithub.io",
                "mozilla.org"
            ]
        );
    }

    #[test]
    fn rewrites_only_eligible_urls_without_downgrading() {
        for url in [
            "ftp://example.org/",
            "https://name:pw@example.org/",
            "https://www.example.org/",
            "http://127.0.0.1/",
            "https://localhost/",
            "https://a.localhost/",
            "invalid",
        ] {
            assert_eq!(rewrite_url_with_decision(url, WWW), None, "{url}");
        }
        assert_eq!(
            rewrite_url_with_decision("https://nasa.gov", HostDecision::KeepBare),
            None
        );
        assert_eq!(
            rewrite_url_with_decision("http://NASA.gov:80/a%2Fb?x=%2B&y=1#t", WWW).as_deref(),
            Some("https://www.nasa.gov/a%2Fb?x=%2B&y=1#t")
        );
        for scheme in ["http", "https"] {
            let url = format!("{scheme}://nasa.gov/");
            assert_eq!(
                rewrite_url_with_decision(&url, HostDecision::PreferWww { https: false }),
                Some(format!("{scheme}://www.nasa.gov/"))
            );
        }
    }

    #[test]
    fn wikipedia_uses_title_script_before_query_language() {
        for (title, query, lang) in [
            ("%E3%81%82", "zh", "ja"),
            ("%E3%82%A2", "en", "ja"),
            ("東京タワー", "en", "ja"),
            ("서울", "en", "ko"),
            ("%EA%B0%80", "ja", "ko"),
            ("%E6%97%A5", "zh", "zh"),
            ("%E6%97%A5", "ja", "ja"),
            ("%E6%97%A5", "ko", "ko"),
            ("%E6%97%A5", "fr", "en"),
            ("TCP/IP", "ja", "en"),
        ] {
            let suffix = format!("/wiki/{title}?x=%2f#frag");
            for host in ["wikipedia.org", "www.wikipedia.org"] {
                assert_eq!(
                    rewrite_bare_wikipedia_url(&format!("http://{host}{suffix}"), query),
                    Some(format!("https://{lang}.wikipedia.org{suffix}"))
                );
            }
        }
        for url in [
            "https://wikipedia.org/wiki/?q=x",
            "https://wikipedia.org/w/index.php",
            "https://ja.wikipedia.org/wiki/A",
            "ftp://wikipedia.org/wiki/A",
            "https://wikipedia.org.example/wiki/A",
            "https://user@wikipedia.org/wiki/A",
            "https://wikipedia.org:8443/wiki/A",
        ] {
            assert_eq!(rewrite_bare_wikipedia_url(url, "ja"), None, "{url}");
        }
    }

    #[test]
    fn wikipedia_percent20_paths_rewrite_to_underscores() {
        assert_eq!(
            normalize_wikipedia_spaces(
                "https://en.wikipedia.org/wiki/Grammy%20Award%20for%20Album%20of%20the%20Year?x=%20#frag%20"
            )
            .as_deref(),
            Some("https://en.wikipedia.org/wiki/Grammy_Award_for_Album_of_the_Year?x=%20#frag%20")
        );
        // The scheme upgrade applies to every Wikipedia URL, with or without %20.
        assert_eq!(
            normalize_wikipedia_spaces("http://wikipedia.org/wiki/A%20B"),
            Some("https://wikipedia.org/wiki/A_B".to_string())
        );
        assert_eq!(
            normalize_wikipedia_spaces("https://en.wikipedia.org/wiki/A_B"),
            None
        );
        for url in [
            "https://example.org/wiki/A%20B",
            "https://user@en.wikipedia.org/wiki/A%20B",
        ] {
            assert_eq!(normalize_wikipedia_spaces(url), None, "{url}");
        }
        // Bare-host rewriting normalizes the title path too.
        assert_eq!(
            rewrite_bare_wikipedia_url("https://wikipedia.org/wiki/Grammy%20Award?x=%20", "en"),
            Some("https://en.wikipedia.org/wiki/Grammy_Award?x=%20".to_string())
        );
        // MediaWiki interwiki prefixes and leading lowercase ASCII normalize canonically.
        assert_eq!(
            normalize_wikipedia_spaces(
                "https://en.wikipedia.org/wiki/ja:%E6%9D%B1%E4%BA%AC%E9%A7%85"
            )
            .as_deref(),
            Some("https://ja.wikipedia.org/wiki/%E6%9D%B1%E4%BA%AC%E9%A7%85")
        );
        assert_eq!(
            normalize_wikipedia_spaces("https://en.wikipedia.org/wiki/photosynthesis").as_deref(),
            Some("https://en.wikipedia.org/wiki/Photosynthesis")
        );
        assert_eq!(
            normalize_wikipedia_spaces("https://en.wikipedia.org/wiki/theory_of_relativity")
                .as_deref(),
            Some("https://en.wikipedia.org/wiki/Theory_of_relativity")
        );
    }

    #[test]
    fn wikipedia_title_query_links_normalize_to_the_wiki_path() {
        // HSTS: http always upgrades, even when nothing else changes.
        assert_eq!(
            normalize_wikipedia_spaces("http://en.wikipedia.org/wiki/2020s_in_film").as_deref(),
            Some("https://en.wikipedia.org/wiki/2020s_in_film")
        );
        assert_eq!(
            normalize_wikipedia_spaces(
                "https://en.wikipedia.org/w?title=List_of_most-liked_YouTube_videos"
            )
            .as_deref(),
            Some("https://en.wikipedia.org/wiki/List_of_most-liked_YouTube_videos")
        );
        assert_eq!(
            normalize_wikipedia_spaces(
                "https://en.wikipedia.org/w/index.php?title=Grammy%20Award#Top"
            )
            .as_deref(),
            Some("https://en.wikipedia.org/wiki/Grammy_Award#Top")
        );
        assert_eq!(
            normalize_wikipedia_spaces("https://en.wikipedia.org/w/index.php?title=A%20B",),
            Some("https://en.wikipedia.org/wiki/A_B".to_string())
        );
        // Revision parameters select other content, so the query survives.
        assert_eq!(
            normalize_wikipedia_spaces(
                "https://en.wikipedia.org/w/index.php?title=Google&oldid=1063104437"
            ),
            None
        );
        assert_eq!(
            normalize_wikipedia_spaces(
                "http://en.wikipedia.org/w/index.php?title=Google&oldid=1063104437"
            )
            .as_deref(),
            Some("https://en.wikipedia.org/w/index.php?title=Google&oldid=1063104437")
        );
        // Userinfo and lookalike hosts are not Wikipedia.
        assert_eq!(
            normalize_wikipedia_spaces("https://user:pass@en.wikipedia.org/w?title=Foo"),
            None
        );
        assert_eq!(
            normalize_wikipedia_spaces("https://en.wikipedia.org.evil.com/w?title=Foo"),
            None
        );
        for url in [
            "https://en.wikipedia.org/w?title=",
            "https://en.wikipedia.org/w?title=A&action=raw",
            "https://en.wikipedia.org/w?title=A..B",
        ] {
            assert_eq!(normalize_wikipedia_spaces(url), None, "{url}");
        }
    }

    #[tokio::test]
    async fn disabled_and_invalid_clients_still_serve_the_cache() {
        let outgoing = Outgoing {
            keepalive_expiry: f64::NAN,
            ..Outgoing::default()
        };
        for hosts in [
            HostCanonicalizer::disabled(),
            HostCanonicalizer::new(&outgoing),
        ] {
            assert!(hosts.client.is_none());
            hosts.record_observed_www("www.nasa.gov");
            assert_eq!(
                hosts.probe_host("NASA.GOV", Duration::ZERO).await,
                Some(WWW)
            );
            for host in ["localhost", "127.0.0.1", "www.nasa.gov", "example.org"] {
                assert_eq!(hosts.probe_host(host, BUDGET).await, None);
            }
        }
    }

    fn response(status: u16, location: &str) -> Response {
        axum::http::Response::builder()
            .status(status)
            .header(LOCATION, location)
            .body("")
            .unwrap()
            .into()
    }

    #[tokio::test]
    async fn only_direct_www_redirects_prefer_www() {
        use HostDecision::KeepBare;
        for (status, location, expected) in [
            (301, "//WWW.NASA.GOV/a", WWW),
            (
                302,
                "http://www.nasa.gov/",
                HostDecision::PreferWww { https: false },
            ),
            (307, "https://www.nasa.gov/", WWW),
            (308, "//www.nasa.gov", WWW),
            (301, "/www.nasa.gov", KeepBare),
            (302, "https://www.nasa.gov.evil.example/", KeepBare),
            (308, "https://www.nasa.gov@evil.example/", KeepBare),
            (301, "https://[", KeepBare),
            (303, "//www.nasa.gov", KeepBare),
            (200, "/", KeepBare),
            (405, "/", KeepBare),
            (503, "/", KeepBare),
        ] {
            let hosts = HostCanonicalizer::disabled();
            let decision = hosts
                .probe_with("nasa.gov", BUDGET, |url, budget| {
                    assert_eq!(url.as_str(), "https://nasa.gov/");
                    assert_eq!(budget, BUDGET);
                    ready(Some(response(status, location)))
                })
                .await;
            assert_eq!(decision, Some(expected), "{status} {location}");
            assert_eq!(hosts.lookup_cached("NASA.GOV"), decision);
        }
    }

    #[tokio::test]
    async fn late_probe_keeps_a_newer_observation() {
        let hosts = HostCanonicalizer::disabled();
        let decision = hosts
            .probe_with("nasa.gov", BUDGET, |_, _| {
                hosts.record_observed_www("www.nasa.gov");
                ready(Some(response(200, "/")))
            })
            .await;
        assert_eq!(decision, Some(WWW));
        assert_eq!(hosts.lookup_cached("nasa.gov"), Some(WWW));
    }

    #[tokio::test]
    async fn transport_failure_only_retries_with_remaining_budget() {
        for (budget, reachable, attempts) in [
            (BUDGET, true, 2),
            (BUDGET, false, 2),
            (Duration::from_millis(39), false, 1),
        ] {
            let hosts = HostCanonicalizer::disabled();
            let mut calls = 0;
            let decision = hosts
                .probe_with("stat.go.jp", budget, |url, remaining| {
                    calls += 1;
                    assert!(remaining <= budget);
                    if calls == 1 {
                        assert_eq!(url.as_str(), "https://stat.go.jp/");
                        return ready(None);
                    }
                    assert!(remaining >= MIN_FALLBACK);
                    assert_eq!(url.as_str(), "https://www.stat.go.jp/");
                    ready(reachable.then(|| response(403, "/")))
                })
                .await;
            assert_eq!(calls, attempts);
            assert_eq!(decision, reachable.then_some(WWW));
            assert_eq!(hosts.lookup_cached("stat.go.jp"), decision);
        }
    }

    #[tokio::test]
    async fn dual_probe_promotes_https_www_from_http_but_ignores_insecure_or_bare_http() {
        let hosts = HostCanonicalizer::disabled();
        let decision = hosts
            .probe_dual("nhc.noaa.gov", BUDGET, |url, _| async move {
                if url.scheme() == "http" {
                    Some(response(301, "https://www.nhc.noaa.gov/"))
                } else {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    Some(response(301, "https://www.nhc.noaa.gov/"))
                }
            })
            .await;
        assert_eq!(decision, Some(WWW));

        // Plain HTTP redirecting to http://www or another host must not short-circuit HTTPS.
        for bad_loc in [
            "http://www.example.org/",
            "https://evil.example/",
            "https://example.org/",
        ] {
            let hosts = HostCanonicalizer::disabled();
            let decision = hosts
                .probe_dual("example.org", BUDGET, move |url, _| async move {
                    if url.scheme() == "http" {
                        Some(response(301, bad_loc))
                    } else {
                        Some(response(200, "/"))
                    }
                })
                .await;
            assert_eq!(decision, Some(HostDecision::KeepBare), "{bad_loc}");
        }
        assert_eq!(
            normalize_wikipedia_spaces("https://en.wikipedia.com/wiki/Mount%20Fuji").as_deref(),
            Some("https://en.wikipedia.org/wiki/Mount_Fuji")
        );
        assert_eq!(
            normalize_wikipedia_spaces("https://en.wikipedia.org/wiki/Mount_Fuji"),
            None
        );
    }

    #[test]
    fn wikipedia_redirect_key_and_summary_parser_validate_strictly() {
        assert_eq!(
            wikipedia_article_key("https://en.wikipedia.org/wiki/Treaty_of_westphalia"),
            Some(("en".to_owned(), "Treaty_of_westphalia".to_owned()))
        );
        assert_eq!(
            wikipedia_article_key(
                "https://ja.wikipedia.org/wiki/%E9%96%A2%E3%81%8C%E5%8E%9F%E3%81%AE%E6%88%A6%E3%81%84"
            ),
            Some(("ja".to_owned(), "関が原の戦い".to_owned()))
        );
        for rejected in [
            "https://en.wikipedia.org/wiki/Special:Search",
            "https://en.wikipedia.org/wiki/File:Foo.png",
            "https://www.wikipedia.org/wiki/Rust",
            "https://evil.example/wiki/Rust",
            "https://en.wikipedia.org:8443/wiki/Rust",
            "https://en.wikipedia.org/wiki/Rust?oldid=1",
            "https://en.wikipedia.org/wiki/../etc/passwd",
        ] {
            assert_eq!(wikipedia_article_key(rejected), None, "{rejected}");
        }
        let body = br#"{"titles":{"canonical":"Peace_of_Westphalia"}}"#;
        assert_eq!(
            parse_wiki_summary_canonical(body, "en", "Treaty_of_westphalia").as_deref(),
            Some("https://en.wikipedia.org/wiki/Peace_of_Westphalia")
        );
        assert_eq!(
            parse_wiki_summary_canonical(body, "en", "Peace_of_Westphalia"),
            None
        );
        let ja_body = "{\"titles\":{\"canonical\":\"関ヶ原の戦い\"}}".as_bytes();
        assert_eq!(
            parse_wiki_summary_canonical(ja_body, "ja", "関が原の戦い").as_deref(),
            Some(
                "https://ja.wikipedia.org/wiki/%E9%96%A2%E3%83%B6%E5%8E%9F%E3%81%AE%E6%88%A6%E3%81%84"
            )
        );
        for bad_canon in [
            "Special:Search",
            "Talk:Rust",
            "User:Example",
            "MediaWiki:Common.css",
            "../etc/passwd",
            "Foo?oldid=1",
            "Foo#bar",
            "Rust\\n",
            "\\tRust",
        ] {
            let payload = format!(r#"{{"titles":{{"canonical":"{bad_canon}"}}}}"#);
            assert_eq!(
                parse_wiki_summary_canonical(payload.as_bytes(), "en", "Rust"),
                None,
                "{bad_canon}"
            );
        }
    }
}
