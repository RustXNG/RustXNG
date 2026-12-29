//! Search orchestration, ported from `searx/search/processors/online.py` and
//! `searx/search/__init__.py`: engine selection, concurrent execution,
//! per engine timeouts, suspensions, caching and result merging.

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::cache::Cache;
use crate::engine::state::{CircuitAdmission, CircuitState, EngineSnapshot, EngineStates};
use crate::engine::{EngineHandle, EngineItem, EngineRegistry, FailureKind};
use crate::localindex::{Hit, LocalIndex};
use crate::metrics::Metrics;
use crate::network::{CappedReadError, Network, read_capped_body};
use crate::plugins::{PluginContext, PluginManager, UserInfo};
use crate::query::{Query, QueryUnderstanding, SearchIntent, TimeRange};
use crate::results::{
    DedupPolicy, Infobox, RankingOptions, ResultContainer, SearchResult, Timing,
    UnresponsiveEngine, is_local_source,
};
use crate::settings::{SearchMode, Settings};

/// Largest per-request `timeout_limit`, in seconds, that the HTTP layer
/// accepts. The default search deadline is 3.0 seconds; 60 seconds matches
/// the largest timeout already present in the settings (the research and
/// LLM timeouts) and leaves ample headroom without letting one request
/// hold a search open indefinitely.
pub(crate) const MAX_TIMEOUT_LIMIT: f64 = 60.0;

/// Whether a caller-supplied `timeout_limit` (in seconds) may be honoured:
/// finite, positive and within the server cap.
pub(crate) fn is_valid_timeout_limit(value: f64) -> bool {
    value.is_finite() && value > 0.0 && value <= MAX_TIMEOUT_LIMIT
}

/// Resolve the effective search timeout in seconds. This is the single
/// point every override passes through — the HTTP parameter, the `\<seconds>`
/// query syntax and the library API — so an invalid value (non-finite,
/// non-positive or above the server cap) falls back to the configured limit.
fn resolve_timeout_limit(requested: Option<f64>, configured: f64) -> f64 {
    requested
        .filter(|value| is_valid_timeout_limit(*value))
        .unwrap_or(configured)
}

/// Everything the searcher needs to know about one search request.
#[derive(Debug, Clone)]
pub struct SearchRequest {
    pub query: Query,
    pub pageno: u32,
    pub categories: Vec<String>,
    pub engines: Vec<String>,
    pub disabled_engines: Vec<String>,
    pub time_range: Option<TimeRange>,
    pub safesearch: u8,
    pub language: String,
    pub timeout_limit: Option<f64>,
    pub enabled_plugins: Vec<String>,
    pub disabled_plugins: Vec<String>,
    pub locale: String,
    pub user: UserInfo,
    /// Keep at most this many results (agent-facing extension).
    pub max_results: Option<usize>,
    /// Keep only results whose host matches one of these domains.
    pub include_domains: Vec<String>,
    /// Drop results whose host matches one of these domains.
    pub exclude_domains: Vec<String>,
    /// Fetch the page text for the top results and return it as raw_content.
    pub include_raw_content: bool,
    /// Explicit Accept-Language preference for fetched page content.
    pub accept_language: crate::fetch::AcceptLanguage,
    /// How the selected engines are started.
    pub strategy: crate::settings::SearchStrategy,
    /// Set once the site-scoped second pass already ran, so it cannot recurse.
    pub site_retry_done: bool,
    /// Fail the request when explicit engine names do not exist, instead of
    /// SearXNG-compatible silent fallback to the default set.
    pub strict_engines: bool,
    /// Return each result's score components and the query analysis.
    pub explain: bool,
    /// Which sources may answer; `None` uses the configured mode.
    pub mode: Option<SearchMode>,
}

impl SearchRequest {
    /// A request with the defaults for a query, used by the API and tests.
    pub fn new(query: Query) -> Self {
        Self {
            pageno: 1,
            categories: query.selected_categories(),
            engines: Vec::new(),
            disabled_engines: query.disabled_engines.clone(),
            time_range: None,
            safesearch: query.safesearch,
            language: query.engine_language(),
            timeout_limit: query.timeout_limit,
            enabled_plugins: Vec::new(),
            disabled_plugins: Vec::new(),
            locale: query.locale.clone(),
            user: UserInfo::default(),
            max_results: None,
            include_domains: Vec::new(),
            exclude_domains: Vec::new(),
            include_raw_content: false,
            accept_language: crate::fetch::AcceptLanguage::default(),
            strategy: crate::settings::SearchStrategy::Parallel,
            site_retry_done: false,
            strict_engines: false,
            explain: false,
            mode: None,
            query,
        }
    }

    /// The script detector returns "en" for *any* unrecognized script.
    /// Only a requested locale or a positive script match is evidence.
    fn prefers_language_support(&self, inferred: &str) -> bool {
        let requested = self.query.languages.first().map(String::as_str);
        let locale = match requested {
            Some("all") => return false,
            Some("auto") => "",
            Some(language) => language,
            None if !self.locale.is_empty() => &self.locale,
            None if self.language != inferred => &self.language,
            None => "",
        };
        if locale.is_empty() || locale == "auto" {
            return matches!(inferred, "ja" | "ko");
        }
        let tag = locale.replace('_', "-");
        crate::locales::LOCALE_TAGS
            .iter()
            .any(|known| known.eq_ignore_ascii_case(&tag))
    }

    fn explicit_engines(&self) -> Vec<String> {
        if self.engines.is_empty() {
            self.query.engine_ref_names()
        } else {
            self.engines.clone()
        }
    }

    pub(crate) fn is_single_source(&self) -> bool {
        let engines = self.explicit_engines();
        engines
            .first()
            .is_some_and(|first| engines.iter().all(|name| name.eq_ignore_ascii_case(first)))
    }

    fn is_general_search(&self) -> bool {
        self.engines.is_empty()
            && !self.query.specific
            && self.query.engine_refs.is_empty()
            && self.categories.iter().all(|category| {
                crate::categories::normalize(category) == crate::categories::GENERAL
            })
    }

    /// Drops every external engine the request names. A request that names
    /// only external engines then means the default set, like unknown names do.
    fn keep_local_sources(&mut self) {
        self.engines = self.explicit_engines();
        self.engines.retain(|name| is_local_source(name));
        self.query.engine_refs.clear();
        self.query.specific = false;
    }
}

/// The result of a search, mirroring the fields of upstream's JSON response.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResponse {
    pub query: String,
    pub search_query: String,
    pub number_of_results: u64,
    pub results: Vec<SearchResult>,
    /// Upstream's JSON API emits an array of `{"answer": ...}` objects.
    #[serde(serialize_with = "serialize_answers")]
    pub answers: Vec<String>,
    pub corrections: Vec<String>,
    pub infoboxes: Vec<Infobox>,
    pub suggestions: Vec<String>,
    /// Upstream's JSON API emits `[engine, translated error]` pairs.
    #[serde(serialize_with = "serialize_unresponsive")]
    pub unresponsive_engines: Vec<UnresponsiveEngine>,
    pub timings: Vec<Timing>,
    pub redirect_url: Option<String>,
    pub engine_data: BTreeMap<String, BTreeMap<String, String>>,
    pub engines: Vec<String>,
    pub pageno: u32,
    pub paging: bool,
    /// Set when the request itself could not be served (no engine, ...).
    pub error: Option<String>,
    /// The query analysis, only when the request asked for an explanation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query_understanding: Option<QueryUnderstanding>,
    /// The mode that ran, when one was chosen or an explanation was asked for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search_mode: Option<SearchMode>,
    /// Whether `local_first` needed external engines; set with `search_mode`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_used: Option<bool>,
}

impl SearchResponse {
    pub fn new(query: &Query) -> Self {
        Self {
            query: query.full_query(),
            search_query: query.query_text(),
            number_of_results: 0,
            results: Vec::new(),
            answers: Vec::new(),
            corrections: Vec::new(),
            infoboxes: Vec::new(),
            suggestions: Vec::new(),
            unresponsive_engines: Vec::new(),
            timings: Vec::new(),
            redirect_url: None,
            engine_data: BTreeMap::new(),
            engines: Vec::new(),
            pageno: 1,
            paging: false,
            error: None,
            query_understanding: None,
            search_mode: None,
            fallback_used: None,
        }
    }

    /// The source family to report for `result`. A plain external result says
    /// nothing, so default responses keep the upstream shape.
    pub(crate) fn reported_family<'a>(&self, result: &'a SearchResult) -> Option<&'a str> {
        result
            .source_family
            .as_deref()
            .filter(|family| *family != "external" || self.search_mode.is_some())
    }
}

/// The outcome of one engine run.
struct EngineOutcome {
    engine: String,
    weight: f64,
    items: Result<Vec<EngineItem>, FailureKind>,
    elapsed: Duration,
    suspended: bool,
    /// Overrides the reported error type. The circuit breaker skips an engine
    /// without a `FailureKind` of its own, and "unexpected error" would hide
    /// the reason from the result page.
    reason: Option<&'static str>,
}

#[derive(Default)]
struct Eligibility {
    urls: std::collections::HashSet<String>,
    non_wiki: bool,
    external_non_wiki_engines: std::collections::HashSet<String>,
    has_doc_catalog: bool,
}

fn is_wikimedia_engine(name: &str) -> bool {
    matches!(
        name,
        "wikipedia"
            | "wikipedia entities"
            | "wikipedia any words"
            | "wikidata"
            | "wikibooks"
            | "wikinews"
            | "wikiquote"
            | "wikisource"
            | "wikispecies"
            | "wiktionary"
            | "wikiversity"
            | "wikivoyage"
            | "wikicommons"
    )
}

/// True for general-purpose web search engines managed by Wave 1/Wave 2 tiering.
fn is_general_web_engine(name: &str) -> bool {
    const WEB: &[&str] = &[
        "bing",
        "yahoo japan",
        "duckduckgo",
        "brave",
        "naver",
        "seznam",
        "yahoo",
        "qwant",
        "mojeek",
        "mwmbl",
        "fynd",
        "keenable",
        "quark",
        "swisscows",
        "yandex",
    ];
    WEB.iter()
        .any(|candidate| candidate.eq_ignore_ascii_case(name))
}

/// Distills a verbose natural-language question into <=6 keyword terms for fallback.
fn distill_nl_query(query: &str) -> Option<String> {
    let trimmed = query.trim();
    if trimmed.is_empty() || trimmed.contains('"') || trimmed.contains("site:") {
        return None;
    }
    let word_count = trimmed.split_whitespace().count();
    let cjk_chars = trimmed
        .chars()
        .filter(|&c| matches!(c as u32, 0x3040..=0x30ff | 0x3400..=0x9fff | 0xac00..=0xd7ff))
        .count();
    let looks_long_nl = word_count >= 7
        || (cjk_chars >= 18
            && [
                "方法",
                "どうやって",
                "ですか",
                "教えてください",
                "とは",
                "やり方",
                "仕組み",
                "違い",
                "？",
                "?",
            ]
            .iter()
            .any(|cue| trimmed.contains(cue)));
    if !looks_long_nl {
        return None;
    }
    const QUESTION_STOP: &[&str] = &[
        "how", "what", "why", "when", "where", "which", "who", "does", "do", "can", "could",
        "should", "would", "is", "are", "was", "were", "the", "a", "an", "to", "in", "of", "for",
        "with", "on", "at", "by", "from", "about", "into", "between", "using", "use", "work",
        "works", "best", "way", "ways", "please", "explain", "tell", "me",
    ];
    let mut kept: Vec<String> = Vec::new();
    let max_base = if cjk_chars >= 6 { 4 } else { 6 };
    for term in crate::results::query_terms(trimmed) {
        if term.chars().count() < 2
            || QUESTION_STOP.contains(&term.as_str())
            || kept.iter().any(|known| known == &term)
        {
            continue;
        }
        kept.push(term);
        if kept.len() >= max_base {
            break;
        }
    }
    // Append up to two English concept aliases for Japanese prose queries so
    // English-primary indexes can match translated technical terms.
    if cjk_chars >= 6 && kept.len() < 6 {
        let lower = trimmed.to_lowercase();
        let mut added_en = 0usize;
        for group in crate::query::CONCEPTS
            .iter()
            .chain(crate::query::TECH_CONCEPTS)
        {
            if added_en >= 2 || kept.len() >= 6 {
                break;
            }
            if group
                .iter()
                .any(|&alias| !alias.is_ascii() && lower.contains(alias))
                && let Some(&en) = group.iter().find(|&&alias| alias.is_ascii())
                && !kept.iter().any(|known| known.eq_ignore_ascii_case(en))
            {
                kept.push(en.to_string());
                added_en += 1;
            }
        }
    }
    if kept.len() < 2 {
        return None;
    }
    let distilled = kept.join(" ");
    (distilled != trimmed && distilled.len() <= trimmed.len() + 24).then_some(distilled)
}

/// Bounded in-memory cache of assembled search responses for identical repeat queries.
struct ResponseCache {
    ttl: Duration,
    entries: std::sync::Mutex<std::collections::HashMap<String, (Instant, SearchResponse)>>,
}

impl ResponseCache {
    const MAX_ENTRIES: usize = 256;

    fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            entries: std::sync::Mutex::new(std::collections::HashMap::new()),
        }
    }

    #[cfg(test)]
    fn disabled() -> Self {
        Self::new(Duration::ZERO)
    }

    fn get(&self, key: &str) -> Option<SearchResponse> {
        if self.ttl.is_zero() {
            return None;
        }
        let now = Instant::now();
        let mut map = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some((expires, response)) = map.get(key) {
            if *expires > now {
                return Some(response.clone());
            }
            map.remove(key);
        }
        None
    }

    fn insert(&self, key: String, response: SearchResponse) {
        if self.ttl.is_zero() {
            return;
        }
        let now = Instant::now();
        let mut map = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if map.len() >= Self::MAX_ENTRIES {
            map.retain(|_, (expires, _)| *expires > now);
            if map.len() >= Self::MAX_ENTRIES
                && let Some(oldest) = map
                    .iter()
                    .min_by_key(|(_, (expires, _))| *expires)
                    .map(|(k, _)| k.clone())
            {
                map.remove(&oldest);
            }
        }
        map.insert(key, (now + self.ttl, response));
    }

    fn clear(&self) {
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
    }
}

fn response_cache_key(
    request: &SearchRequest,
    mode: SearchMode,
    has_global_plugins: bool,
) -> Option<String> {
    // Bypass response caching whenever any plugin is active (e.g. `self_info`
    // writes per-requester IP/UA into answers) or the search is request-specific.
    if has_global_plugins
        || request.include_raw_content
        || request.strict_engines
        || request.site_retry_done
        || mode == SearchMode::LocalOnly
        || request.query.redirect_to_first_result
        || request.query.external_bang.is_some()
        || !request.enabled_plugins.is_empty()
        || !request.disabled_plugins.is_empty()
    {
        return None;
    }
    let query = request.query.full_query();
    if query.trim().is_empty() {
        return None;
    }
    use sha2::Digest;
    let payload = serde_json::json!({
        "q": query,
        "cats": request.categories,
        "eng": request.engines,
        "dis": request.disabled_engines,
        "lang": request.language,
        "loc": request.locale,
        "tr": request.time_range.map(|t| t.as_str()),
        "safe": request.safesearch,
        "page": request.pageno,
        "mode": format!("{mode:?}"),
        "inc": request.include_domains,
        "exc": request.exclude_domains,
        "max": request.max_results,
        "strat": format!("{:?}", request.strategy),
        "tl": request.timeout_limit.map(f64::to_bits),
        "exp": request.explain,
    });
    let digest = sha2::Sha256::digest(payload.to_string().as_bytes());
    Some(crate::engine::util::hex_encode(&digest))
}

impl Eligibility {
    fn observe(
        &mut self,
        outcome: &EngineOutcome,
        request: &SearchRequest,
        target: usize,
        require_two_non_wiki: bool,
    ) -> bool {
        use crate::results::{Template, dedup_key, domain_matches, host_of, unwrap_redirect};
        let wiki = is_wikimedia_engine(&outcome.engine);
        for item in outcome.items.iter().flatten() {
            let EngineItem::Result(result) = item else {
                continue;
            };
            let Some(url) = unwrap_redirect(&result.url) else {
                continue;
            };
            let valid = match url::Url::parse(&url) {
                Ok(url) => {
                    matches!(url.scheme(), "http" | "https")
                        || (result.template == Template::KeyValue && url.scheme() == "keyvalue")
                }
                Err(url::ParseError::RelativeUrlWithoutBase) => !url.trim().is_empty(),
                Err(_) => false,
            };
            if !valid {
                continue;
            }
            if !request.include_domains.is_empty() || !request.exclude_domains.is_empty() {
                let host = host_of(&url).unwrap_or_default();
                let matches = |domain: &String| domain_matches(&host, domain);
                if (!request.include_domains.is_empty()
                    && !request.include_domains.iter().any(matches))
                    || request.exclude_domains.iter().any(matches)
                {
                    continue;
                }
            }
            if !wiki {
                self.non_wiki = true;
                if outcome.engine == "doc catalog" {
                    self.has_doc_catalog = true;
                } else if outcome.engine != "resolver" {
                    self.external_non_wiki_engines
                        .insert(outcome.engine.clone());
                }
            }
            self.urls.insert(dedup_key(&url));
            let enough_sources = if !request.is_general_search() {
                true
            } else if require_two_non_wiki {
                // Require 2 external non-Wikimedia engines (or doc catalog + 1 external)
                // so fast Wikipedia/local results do not cut off slower web/science sources.
                self.external_non_wiki_engines.len() >= 2
                    || (self.has_doc_catalog && !self.external_non_wiki_engines.is_empty())
            } else {
                self.non_wiki
            };
            if self.urls.len() >= target.max(1) && enough_sources {
                return true;
            }
        }
        false
    }
}

fn circuit_reason(state: CircuitState) -> &'static str {
    match state {
        CircuitState::HalfOpen => "circuit half-open",
        _ => "circuit open",
    }
}

#[derive(Clone, Default)]
struct IndexSnapshot {
    local: Option<Arc<LocalIndex>>,
    wiki: Option<Arc<LocalIndex>>,
    /// Paths that existed at startup and are opened on first use.
    deferred_local: Option<String>,
    deferred_wiki: Option<String>,
}

impl IndexSnapshot {
    /// Keeps mmaps and reader threads out of an instance that never searches.
    fn deferred(local_path: &str, wiki_path: &str) -> Self {
        // A path missing now stays closed until a reload.
        let existing = |path: &str| {
            let path = path.trim();
            (!path.is_empty() && std::path::Path::new(path).try_exists().unwrap_or(true))
                .then(|| path.to_string())
        };
        Self {
            deferred_local: existing(local_path),
            deferred_wiki: existing(wiki_path),
            ..Self::default()
        }
    }

    fn is_deferred(&self) -> bool {
        self.deferred_local.is_some() || self.deferred_wiki.is_some()
    }

    fn open_deferred(&mut self) {
        if let Some(path) = self.deferred_local.take() {
            self.local = open_index_at(&path).unwrap_or_default();
        }
        if let Some(path) = self.deferred_wiki.take() {
            self.wiki = open_index_at(&path).unwrap_or_default();
        }
    }

    fn handles(self) -> (IndexHandle, IndexHandle) {
        let snapshot = Arc::new(std::sync::RwLock::new(self));
        let opening = Arc::new(std::sync::Mutex::new(()));
        (
            IndexHandle {
                snapshot: Arc::clone(&snapshot),
                opening: Arc::clone(&opening),
                select: |indexes| &indexes.local,
            },
            IndexHandle {
                snapshot,
                opening,
                select: |indexes| &indexes.wiki,
            },
        )
    }
}

/// Provides access to one index in the current snapshot.
pub struct IndexHandle {
    snapshot: Arc<std::sync::RwLock<IndexSnapshot>>,
    /// Serializes first opens so a startup burst loads each index once.
    opening: Arc<std::sync::Mutex<()>>,
    select: fn(&IndexSnapshot) -> &Option<Arc<LocalIndex>>,
}

impl IndexHandle {
    fn read(&self) -> IndexSnapshot {
        self.snapshot
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn snapshot(&self) -> IndexSnapshot {
        let current = self.read();
        if !current.is_deferred() {
            return current;
        }
        let _opening = self
            .opening
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // Open outside the RwLock: disk reads must not hold the writer.
        let mut opened = self.read();
        if !opened.is_deferred() {
            return opened;
        }
        opened.open_deferred();
        let mut current = self
            .snapshot
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // A reload may have published a newer snapshot meanwhile.
        if current.is_deferred() {
            *current = opened;
        }
        current.clone()
    }

    pub fn get(&self) -> Option<Arc<LocalIndex>> {
        (self.select)(&self.snapshot()).clone()
    }

    pub fn is_some(&self) -> bool {
        self.get().is_some()
    }
}

/// Runs searches against the configured engines.
pub struct Searcher {
    pub settings: Arc<Settings>,
    pub registry: Arc<EngineRegistry>,
    pub network: Arc<Network>,
    embed_client: OnceLock<Result<reqwest::Client, String>>,
    /// Checked, bounded page fetcher shared by optional raw-content requests.
    pub page_reader: crate::fetch::PageReader,
    pub cache: Arc<Cache>,
    response_cache: ResponseCache,
    pub states: Arc<EngineStates>,
    pub metrics: Arc<Metrics>,
    pub plugins: Arc<PluginManager>,
    /// Our own BM25 index, when one is configured and opened.
    pub local_index: IndexHandle,
    /// The Wikipedia index built from the dump, when configured.
    pub wiki_index: IndexHandle,
    index_reload: std::sync::Mutex<()>,
    /// Permits of `research.max_concurrency`, shared by HTTP and every MCP session.
    pub research_slots: Arc<tokio::sync::Semaphore>,
}

/// Extra weight for a source the query names ("... arxiv", "... npm").
const ROUTED_WEIGHT: f64 = 2.0;

/// Longest wait for the Wikidata official-site lookup.
const OFFICIAL_SITE_BUDGET: Duration = Duration::from_millis(1_800);

const SCIENCE_ENGINES: &[&str] = &[
    "arxiv",
    "europepmc",
    "dblp",
    "crossref",
    "semantic scholar",
    "openalex",
];

/// Sources `standard` adds by query cue; none belongs to the general category.
const GENRE_ENGINES: &[&str] = &[
    "rubygems",
    "packagist",
    "hex",
    "pub.dev",
    "nuget",
    "repology",
    "wiktionary",
    "openstreetmap",
    "photon",
    "wikivoyage",
    "open_meteo",
    "wikinews",
    "wikisource",
    "wikibooks",
    "wikiquote",
    "wikispecies",
    "artic",
    "iconify",
    "openverse",
    "wikicommons",
];

/// Caps a cue-added source so it cannot stretch the tail of a general search.
const GENRE_ENGINE_BUDGET: Duration = Duration::from_millis(1_700);

/// Longest an academic search holds early stop for a first science answer.
const SCIENCE_SOFT_WAIT: Duration = Duration::from_millis(1_450);

/// When a general search filled by other sources stops expecting web engines.
const WIKI_ONLY_SOFT_WAIT: Duration = Duration::from_millis(700);
const WIKI_ONLY_GRACE: Duration = Duration::from_millis(200);

/// Extra time for a local index on a cold disk cache.
const INDEX_GRACE: Duration = Duration::from_millis(400);
const LOCAL_PAGE_SIZE: usize = 20;
static INDEX_SEARCH_SLOTS: std::sync::LazyLock<Arc<tokio::sync::Semaphore>> =
    std::sync::LazyLock::new(|| Arc::new(tokio::sync::Semaphore::new(4)));

struct IndexFailure {
    kind: FailureKind,
    message: String,
}

struct IndexQuery {
    text: String,
    loose: bool,
    include_domains: Vec<String>,
    exclude_domains: Vec<String>,
    window: std::ops::Range<usize>,
    hybrid_query: Option<(Vec<f32>, f32)>,
}

/// Query a local index off the async workers and give up at the deadline.
async fn bounded_index_search(
    index: &Arc<LocalIndex>,
    query: IndexQuery,
    deadline: Instant,
) -> (bool, Result<Vec<Hit>, IndexFailure>) {
    let IndexQuery {
        text,
        loose,
        include_domains,
        exclude_domains,
        window,
        hybrid_query,
    } = query;
    let index = Arc::clone(index);
    let expires = tokio::time::Instant::from_std(deadline + INDEX_GRACE);
    let permit =
        match tokio::time::timeout_at(expires, Arc::clone(&INDEX_SEARCH_SLOTS).acquire_owned())
            .await
        {
            Ok(Ok(permit)) => permit,
            Ok(Err(error)) => {
                return (
                    false,
                    Err(IndexFailure {
                        kind: FailureKind::Other,
                        message: error.to_string(),
                    }),
                );
            }
            Err(_) => {
                return (
                    false,
                    Err(IndexFailure {
                        kind: FailureKind::Timeout,
                        message: "local search timed out waiting for capacity".to_string(),
                    }),
                );
            }
        };
    if tokio::time::Instant::now() >= expires {
        return (
            false,
            Err(IndexFailure {
                kind: FailureKind::Timeout,
                message: "local search timed out waiting for capacity".to_string(),
            }),
        );
    }
    let task = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let std::ops::Range { start, end } = window;
        let end = if end <= crate::localindex::MAX_SEARCH_WINDOW {
            end.saturating_add(1)
                .min(crate::localindex::MAX_SEARCH_WINDOW)
        } else {
            end
        };
        if let Some((query_vec, alpha)) = hybrid_query
            && start == 0
            && include_domains.is_empty()
            && exclude_domains.is_empty()
            && index.has_vectors()
        {
            match index.search_hybrid_vector(&text, Some(&query_vec), end, alpha) {
                Ok(hits) => return (true, Ok(hits)),
                Err(error) => {
                    tracing::warn!(%error, "hybrid vector search failed; falling back to BM25");
                }
            }
        }
        (
            false,
            index.search_range(&text, start..end, &include_domains, &exclude_domains, loose),
        )
    });
    match tokio::time::timeout_at(expires, task).await {
        Ok(Ok((hybrid_rrf, Ok(hits)))) => (hybrid_rrf, Ok(hits)),
        Ok(Ok((hybrid_rrf, Err(message)))) => (
            hybrid_rrf,
            Err(IndexFailure {
                kind: FailureKind::Other,
                message,
            }),
        ),
        Ok(Err(error)) => (
            false,
            Err(IndexFailure {
                kind: FailureKind::Other,
                message: format!("local search task failed: {error}"),
            }),
        ),
        Err(_) => (
            false,
            Err(IndexFailure {
                kind: FailureKind::Timeout,
                message: "local search timed out".to_string(),
            }),
        ),
    }
}

/// At most this many hits per host from a multi-host index. A single-host
/// index (the encyclopedia) is exempt: every hit is the same host.
const MAX_PER_HOST: usize = 3;

/// Largest lift a local-index hit's semantic score may add to its merge
/// weight. Kept below 1.0: the merge is a position fusion, and the semantic
/// score refines it instead of replacing it.
const SEMANTIC_MERGE_LIFT: f64 = 0.5;

/// Per-item merge weights for local-index hits.
///
/// The merge scores a source by position, so a semantic score that only
/// reordered the hits would disappear from the number the caller sees. Each
/// hit's weight is lifted by its cosine similarity instead, and never above
/// the previous hit's weight. Non-increasing weights keep the blended order
/// intact, because weight / position stays descending.
fn semantic_weights(hits: &[Hit]) -> Vec<f64> {
    let mut weights = Vec::with_capacity(hits.len());
    let mut previous = f64::INFINITY;
    for hit in hits {
        let weight = match hit.semantic {
            Some(cosine) => {
                // Only a positive similarity argues for the page; a cosine at
                // or below zero is no evidence and takes no lift.
                let similarity = if cosine.is_finite() {
                    f64::from(cosine).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                (1.0 + SEMANTIC_MERGE_LIFT * similarity).min(previous)
            }
            None => 1.0,
        };
        previous = weight;
        weights.push(weight);
    }
    weights
}

/// Upper bound of the page bodies fetched for one search response.
///
/// Each body is buffered in memory; the shipped default is 5.
const MAX_RAW_CONTENT_LIMIT: usize = 10;

/// Keep at most MAX hits per host, best first.
fn cap_per_host(hits: Vec<Hit>, max: usize) -> Vec<Hit> {
    let hosts: Vec<String> = hits
        .iter()
        .map(|hit| {
            url::Url::parse(&hit.url)
                .ok()
                .and_then(|parsed| parsed.host_str().map(str::to_owned))
                .unwrap_or_default()
        })
        .collect();
    let mut first: Option<&str> = None;
    let multi_host = hosts
        .iter()
        .filter(|host| !host.is_empty())
        .any(|host| *first.get_or_insert(host.as_str()) != host.as_str());
    if !multi_host {
        return hits;
    }
    let mut counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    hits.into_iter()
        .zip(hosts)
        .filter_map(|(hit, host)| {
            let count = counts.entry(host).or_insert(0);
            if *count >= max {
                return None;
            }
            *count += 1;
            Some(hit)
        })
        .collect()
}

/// What one local index returned, trimmed to the hits that get merged.
struct IndexAnswer {
    elapsed: Duration,
    more: bool,
    hybrid_rrf: bool,
    hits: Result<Vec<Hit>, IndexFailure>,
}

type IndexTasks =
    tokio::task::JoinSet<(&'static str, Duration, bool, Result<Vec<Hit>, IndexFailure>)>;

/// Wait for the index searches. The map keeps the merge order fixed.
async fn collect_index_answers(
    mut tasks: IndexTasks,
    single_source: bool,
    page_size: usize,
) -> BTreeMap<&'static str, IndexAnswer> {
    let mut answers = BTreeMap::new();
    while let Some(joined) = tasks.join_next().await {
        let Ok((source, elapsed, hybrid_rrf, mut hits)) = joined else {
            continue;
        };
        let mut more = false;
        if let Ok(hits) = &mut hits {
            more = hits.len() > page_size;
            hits.truncate(page_size);
            if source == "local_index" && !single_source {
                *hits = cap_per_host(std::mem::take(hits), MAX_PER_HOST);
            }
        }
        answers.insert(
            source,
            IndexAnswer {
                elapsed,
                more,
                hybrid_rrf,
                hits,
            },
        );
    }
    answers
}

/// `Ok(None)` when no path is configured or nothing was built there.
fn open_index_at(path: &str) -> Result<Option<Arc<LocalIndex>>, String> {
    let path = path.trim();
    if path.is_empty() {
        return Ok(None);
    }
    match std::path::Path::new(path).try_exists() {
        Ok(true) => {}
        Ok(false) => {
            tracing::debug!(path, "local index not built; skipping it");
            return Ok(None);
        }
        Err(error) => {
            tracing::warn!(path, %error, "local index path could not be checked");
            return Err(error.to_string());
        }
    }
    match LocalIndex::open(std::path::Path::new(path)) {
        Ok(index) => {
            tracing::info!(
                path,
                documents = index.document_count(),
                "local index opened"
            );
            Ok(Some(Arc::new(index)))
        }
        Err(error) => {
            tracing::warn!(path, %error, "local index could not be opened");
            Err(error)
        }
    }
}

fn research_slots(settings: &Settings) -> Arc<tokio::sync::Semaphore> {
    let permits = settings.research.max_concurrency.max(1);
    Arc::new(tokio::sync::Semaphore::new(permits))
}

impl Searcher {
    pub fn new(mut settings: Settings) -> Result<Self, String> {
        settings.ensure_secret_key()?;
        let registry = EngineRegistry::from_settings(&settings)?;
        let network = Network::from_settings(&settings).map_err(|error| error.to_string())?;
        let cache = match settings.cache.backend.as_str() {
            "valkey" | "redis" => Cache::valkey(
                &settings.cache.url,
                Duration::from_secs(settings.cache.ttl.max(1)),
            ),
            _ => Cache::memory(
                Duration::from_secs(settings.cache.ttl.max(1)),
                settings.cache.max_bytes.max(1024),
            ),
        };
        let page_reader =
            crate::fetch::PageReader::from_settings(&settings.outgoing, &settings.fetch, &[])?
                .with_max_body_bytes(settings.search.raw_content_max_bytes)
                .with_renderer(
                    settings.search.page_renderer_command.clone(),
                    settings.search.page_renderer_fallback,
                )
                .with_cache_ttl(Duration::from_secs(settings.cache.ttl.max(1)));
        let response_cache_ttl = Duration::from_secs(settings.cache.ttl.min(180));
        let (local_index, wiki_index) = IndexSnapshot::deferred(
            &settings.search.local_index_path,
            &settings.search.wikipedia_index_path,
        )
        .handles();
        Ok(Self {
            embed_client: OnceLock::new(),
            page_reader,
            local_index,
            wiki_index,
            index_reload: std::sync::Mutex::new(()),
            research_slots: research_slots(&settings),
            plugins: Arc::new(PluginManager::from_settings(&settings)),
            settings: Arc::new(settings),
            registry: Arc::new(registry),
            network: Arc::new(network),
            cache: Arc::new(cache),
            response_cache: ResponseCache::new(response_cache_ttl),
            states: Arc::new(EngineStates::new()),
            metrics: Arc::new(Metrics::new()),
        })
    }

    /// Open the configured local indexes again, without a restart.
    ///
    /// Commits to an open index are already picked up; this is for an index
    /// that was built, replaced or removed. It reads from disk, so async
    /// callers should use a blocking task.
    pub fn reload_local_indexes(&self) {
        self.reload_indexes_with(open_index_at);
    }

    fn reload_indexes_with(&self, open: impl Fn(&str) -> Result<Option<Arc<LocalIndex>>, String>) {
        let _reload = self
            .index_reload
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let previous = self.local_index.snapshot();
        let search = &self.settings.search;
        let next = IndexSnapshot {
            local: open(&search.local_index_path).unwrap_or(previous.local),
            wiki: open(&search.wikipedia_index_path).unwrap_or(previous.wiki),
            ..IndexSnapshot::default()
        };
        *self
            .local_index
            .snapshot
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = next;
        self.response_cache.clear();
    }

    /// Returns whether either index is open in the current snapshot.
    pub fn has_open_index(&self) -> bool {
        let indexes = self.local_index.snapshot();
        indexes.local.is_some() || indexes.wiki.is_some()
    }

    /// Whether this instance must stay off the network: by setting, or because
    /// it has no external engine.
    pub fn is_local_only(&self) -> bool {
        self.settings.search.default_mode() == SearchMode::LocalOnly || self.registry.is_empty()
    }

    /// The mode a request runs in. A local-only instance cannot be widened per
    /// request.
    fn effective_mode(&self, request: &SearchRequest) -> SearchMode {
        if self.is_local_only() {
            SearchMode::LocalOnly
        } else {
            request
                .mode
                .unwrap_or_else(|| self.settings.search.default_mode())
        }
    }

    fn result_container(&self, request: &SearchRequest) -> ResultContainer {
        let mut container = ResultContainer::new();
        container.set_dedup(DedupPolicy {
            url_variants: self.settings.search.dedup_fuzzy,
            near_duplicates: self.settings.search.dedup_fuzzy,
        });
        container.set_domain_filter(&request.include_domains, &request.exclude_domains);
        container.set_explain(request.explain);
        container
    }

    fn merge_index_hits(&self, container: &mut ResultContainer, source: &str, hits: Vec<Hit>) {
        let source_weight = if source == "wikipedia_index" {
            self.settings.search.wikipedia_index_weight
        } else {
            self.settings.search.local_index_weight
        };
        let weights = semantic_weights(&hits);
        let items = hits
            .into_iter()
            .zip(weights)
            .map(|(hit, weight)| {
                let url = if source == "wikipedia_index" {
                    crate::official::article_of(&hit.url)
                        .map(|article| crate::official::article_iri(&article))
                        .unwrap_or(hit.url)
                } else {
                    hit.url
                };
                let mut result = SearchResult::new(url, hit.title);
                result.content = hit.snippet;
                (weight * source_weight, EngineItem::Result(result))
            })
            .collect();
        container.extend_weighted(source, items);
    }

    fn local_answers_suffice(
        &self,
        answers: &BTreeMap<&'static str, IndexAnswer>,
        request: &SearchRequest,
        close: impl FnOnce(&mut ResultContainer),
    ) -> bool {
        let settings = &self.settings.search;
        let has_score = answers.values().any(|answer| {
            let Ok(hits) = &answer.hits else {
                return false;
            };
            if answer.hybrid_rrf {
                // RRF scores max out around 1/(RRF_K+1) (~0.016), below BM25 thresholds.
                hits.iter()
                    .any(|hit| hit.score > 0.0 && hit.semantic.is_none_or(|sim| sim >= 0.0))
            } else {
                hits.iter()
                    .any(|hit| f64::from(hit.score) >= settings.local_first_min_score)
            }
        });
        if !has_score {
            return false;
        }
        let mut local = self.result_container(request);
        for (&source, answer) in answers {
            if let Ok(hits) = &answer.hits {
                self.merge_index_hits(&mut local, source, hits.clone());
            }
        }
        if local.main_results().len() < settings.local_first_min_results {
            return false;
        }
        close(&mut local);
        // The container applied the domain filter when it closed, so the
        // remaining results are already the eligible ones.
        local.into_ordered().len() >= settings.local_first_min_results
    }

    /// Engines that answer a request, in registry order.
    pub fn select_engines(&self, request: &SearchRequest) -> Vec<EngineHandle> {
        let explicit = request.explicit_engines();
        let wanted_categories: Vec<String> = if !request.categories.is_empty() {
            request.categories.clone()
        } else {
            vec![crate::categories::GENERAL.to_string()]
        };

        // SearXNG ignores unknown engine names: fall back to the default set
        // when nothing matched, instead of failing the request.
        let run = |explicit: &[String]| {
            let mut selected = Vec::new();
            for engine in self.registry.iter() {
                let name = engine.name().to_string();
                if !explicit.is_empty() {
                    if explicit
                        .iter()
                        .any(|wanted| wanted.eq_ignore_ascii_case(&name))
                    {
                        selected.push(engine.clone());
                    }
                    continue;
                }
                let matches = engine.categories().iter().any(|category| {
                    let normalised = crate::categories::normalize(category);
                    wanted_categories
                        .iter()
                        .any(|wanted| crate::categories::normalize(wanted) == normalised)
                });
                if matches {
                    selected.push(engine.clone());
                }
            }
            selected
        };
        let mut selected = run(&explicit);
        if selected.is_empty()
            && !explicit.is_empty()
            && !explicit.iter().any(|name| is_local_source(name))
        {
            selected = run(&[]);
        }
        // A disabled match is still a known name and must not trigger defaults.
        selected.retain(|engine| {
            !request
                .disabled_engines
                .iter()
                .any(|disabled| disabled.eq_ignore_ascii_case(engine.name()))
        });
        selected
    }

    /// The stable health sort keeps language and intent preferences only on equal scores.
    /// A weak intent is ignored: a wrong first tier costs more than a neutral one.
    /// Start with the selected set so a preference cannot add a provider.
    fn rank_engines_by_health(
        &self,
        engines: &mut [EngineHandle],
        understanding: &QueryUnderstanding,
        prefer_language: bool,
    ) {
        use crate::categories::{CODE, IT, NEWS, PACKAGES, QA, REPOSITORIES, SCIENCE};
        let preferred: &[&str] = match understanding.intent {
            _ if !understanding.has_strong_intent() => &[],
            SearchIntent::CodeTechnical => &[IT, CODE, REPOSITORIES, PACKAGES, QA],
            SearchIntent::News => &[NEWS],
            SearchIntent::Factual => &[SCIENCE],
            SearchIntent::Navigational | SearchIntent::Informational => &[],
        };
        if prefer_language || !preferred.is_empty() {
            engines.sort_by_cached_key(|engine| {
                let matches_intent = engine.categories().iter().any(|category| {
                    preferred.contains(&crate::categories::normalize(category).as_str())
                });
                (
                    prefer_language && !engine.language_support(),
                    !matches_intent,
                )
            });
        }
        let names: Vec<String> = engines
            .iter()
            .map(|engine| engine.name().to_string())
            .collect();
        let ranked = self.states.rank_engines(&names, &self.settings.search);
        let position: std::collections::HashMap<String, usize> = ranked
            .into_iter()
            .enumerate()
            .map(|(index, name)| (name, index))
            .collect();
        // Group healthy engines by coarse score band so minor latency jitter
        // cannot erase language or intent preference while degraded/suspended
        // engines still fall behind.
        engines.sort_by_cached_key(|engine| {
            let score = self
                .states
                .routing_score(engine.name(), &self.settings.search);
            let band = if score <= 0.0 {
                0
            } else {
                ((score * 10.0).ceil() as u8).clamp(1, 10)
            };
            let matches_intent = engine.categories().iter().any(|category| {
                preferred.contains(&crate::categories::normalize(category).as_str())
            });
            let pos = position.get(engine.name()).copied().unwrap_or(usize::MAX);
            (
                std::cmp::Reverse(band),
                prefer_language && !engine.language_support(),
                !matches_intent,
                pos,
            )
        });
    }

    /// Compare a bounded sample of organic hits. Raw relevance is independent
    /// of engine weight, position fusion and inferred intent, so the ranking
    /// cannot reward itself. Empty answers are handled by the rest policy.
    fn weight_by_quality(&self, outcomes: &mut [EngineOutcome], terms: &[String]) {
        if terms.is_empty() || outcomes.len() < 2 {
            return;
        }
        let mut samples = Vec::new();
        for outcome in outcomes {
            // Cue-added sources search rewritten terms, so they are not comparable.
            if GENRE_ENGINES.contains(&outcome.engine.as_str()) {
                continue;
            }
            let Ok(items) = &outcome.items else { continue };
            let mut sum = 0.0;
            let mut count = 0;
            for result in items
                .iter()
                .filter_map(|item| match item {
                    EngineItem::Result(result) => Some(result),
                    _ => None,
                })
                .take(5)
            {
                sum += crate::results::relevance_score(result, terms);
                count += 1;
            }
            if count > 0 {
                samples.push((outcome, sum / f64::from(count)));
            }
        }
        if samples.len() < 2 {
            return;
        }
        let mean = samples.iter().map(|(_, score)| score).sum::<f64>() / samples.len() as f64;
        for (outcome, score) in samples {
            outcome.weight *= self.states.observe_quality(&outcome.engine, score - mean);
        }
    }

    fn index_is_selected(&self, request: &SearchRequest, name: &str, mode: SearchMode) -> bool {
        if request
            .disabled_engines
            .iter()
            .any(|disabled| disabled.eq_ignore_ascii_case(name))
        {
            return false;
        }
        let explicit = request.explicit_engines();
        if !explicit.is_empty() {
            return explicit
                .iter()
                .any(|selected| selected.eq_ignore_ascii_case(name));
        }
        mode != SearchMode::ExternalOnly && request.is_general_search()
    }

    /// Specialised engines a general search names by their own name
    /// ("attention is all you need arxiv", "tokio-rs tokio github"), with the
    /// request they should get: the same query without the site's name.
    /// Only engines of developer and science categories are routed, so a
    /// common word that happens to be an engine name does not add requests.
    fn site_routes(
        &self,
        request: &SearchRequest,
        selected: &[EngineHandle],
    ) -> Option<(Vec<EngineHandle>, SearchRequest)> {
        const ROUTABLE: &[&str] = &[
            "it",
            "repos",
            "packages",
            "q&a",
            "science",
            "scientific publications",
        ];
        const MAX_ROUTED: usize = 2;
        if !request.is_general_search() {
            return None;
        }
        let words: Vec<String> = request
            .query
            .user_query_parts
            .iter()
            .map(|word| word.to_lowercase())
            .collect();
        let mut routed: Vec<EngineHandle> = Vec::new();
        let mut matched: Vec<usize> = Vec::new();
        for engine in self.registry.iter() {
            if routed.len() >= MAX_ROUTED {
                break;
            }
            let name = engine.name().to_lowercase();
            if request
                .disabled_engines
                .iter()
                .any(|disabled| disabled.eq_ignore_ascii_case(&name))
                || selected.iter().any(|known| known.name() == engine.name())
                || !engine.categories().iter().any(|category| {
                    ROUTABLE.contains(&crate::categories::normalize(category).as_str())
                })
            {
                continue;
            }
            let name_words: Vec<&str> = name.split_whitespace().collect();
            if name_words.is_empty() || name.chars().count() < 3 || words.len() <= name_words.len()
            {
                continue;
            }
            let found = words
                .windows(name_words.len())
                .position(|window| window.iter().zip(&name_words).all(|(a, b)| a == b));
            if let Some(start) = found {
                routed.push(engine.clone());
                matched.extend(start..start + name_words.len());
            }
        }
        if routed.is_empty() {
            return None;
        }
        // Words that only say what kind of thing is wanted ("serde crate",
        // "react package") match unrelated entries inside the source itself.
        const KIND_WORDS: &[&str] = &[
            "crate",
            "crates",
            "package",
            "packages",
            "repo",
            "repository",
            "library",
            "paper",
        ];
        let kept: Vec<String> = request
            .query
            .user_query_parts
            .iter()
            .enumerate()
            .filter(|(index, _)| !matched.contains(index))
            .map(|(_, word)| word.clone())
            .collect();
        let without_kind: Vec<String> = kept
            .iter()
            .filter(|word| !KIND_WORDS.contains(&word.to_lowercase().as_str()))
            .cloned()
            .collect();
        let mut routed_request = request.clone();
        routed_request.query.user_query_parts = if without_kind.is_empty() {
            kept
        } else {
            without_kind
        };
        tracing::debug!(
            engines = ?routed.iter().map(|engine| engine.name().to_string()).collect::<Vec<_>>(),
            "query names a specialised source"
        );
        Some((routed, routed_request))
    }

    /// Expands or prunes enabled engines on general searches by intent and language.
    fn expand_general_engines(
        &self,
        request: &SearchRequest,
        understanding: &QueryUnderstanding,
        engines: &mut Vec<EngineHandle>,
        routed: &[EngineHandle],
    ) {
        if !request.is_general_search() || self.settings.profile == crate::settings::Profile::Clean
        {
            return;
        }
        let lower = understanding.normalized.to_lowercase();
        let academic = is_academic_query(&lower);
        let technical = is_technical_query(understanding, &lower, academic);

        let add_if_enabled = |engines: &mut Vec<EngineHandle>, name: &str| {
            if request
                .disabled_engines
                .iter()
                .any(|disabled| disabled.eq_ignore_ascii_case(name))
                || engines
                    .iter()
                    .any(|known| known.name().eq_ignore_ascii_case(name))
                || routed
                    .iter()
                    .any(|known| known.name().eq_ignore_ascii_case(name))
            {
                return;
            }
            if let Some(handle) = self.registry.get(name) {
                engines.push(Arc::clone(handle));
            }
        };

        if technical {
            for name in ["stack overflow", "github", "hackernews", "mdn"] {
                add_if_enabled(engines, name);
            }
            let asks_official_docs = any_concept(
                &lower,
                &[
                    "official",
                    "docs",
                    "documentation",
                    "reference",
                    "manual",
                    "mdn",
                    "公式",
                    "ドキュメント",
                    "リファレンス",
                    "マニュアル",
                ],
            );
            if understanding.language == "ja" && !asks_official_docs {
                add_if_enabled(engines, "qiita");
                add_if_enabled(engines, "zenn");
                add_if_enabled(engines, "hatena bookmark");
            }
            if is_rust_cargo_query(&lower) {
                add_if_enabled(engines, "crates.io");
                add_if_enabled(engines, "lib_rs");
            }
            if is_js_ts_node_query(&lower) {
                add_if_enabled(engines, "npm");
            }
            if any_concept(
                &lower,
                &[
                    "python",
                    "pip",
                    "pypi",
                    "pytest",
                    "django",
                    "flask",
                    "fastapi",
                    "pandas",
                    "numpy",
                    "pytorch",
                    "scipy",
                    "sqlalchemy",
                    "polars",
                ],
            ) {
                add_if_enabled(engines, "pypi");
            }
            if any_concept(&lower, &["golang"])
                || (any_concept(&lower, &["go"])
                    && any_concept(
                        &lower,
                        &[
                            "goroutine",
                            "package",
                            "module",
                            "struct",
                            "channel",
                            "concurrency",
                            "並行処理",
                            "言語",
                        ],
                    ))
            {
                add_if_enabled(engines, "pkg_go_dev");
            }
            if any_concept(&lower, &["docker", "dockerfile", "compose", "container"]) {
                add_if_enabled(engines, "docker hub");
            }
            if any_concept(
                &lower,
                &[
                    "azure",
                    "dotnet",
                    ".net",
                    "c#",
                    "csharp",
                    "powershell",
                    "windows",
                    "win32",
                    "typescript",
                    "vscode",
                ],
            ) {
                add_if_enabled(engines, "microsoft_learn");
            }
        }
        if academic {
            for name in SCIENCE_ENGINES {
                add_if_enabled(engines, name);
            }
            add_if_enabled(engines, "openalex");
            if understanding.language == "ja" {
                add_if_enabled(engines, "cinii");
            }
            if any_concept(
                &lower,
                &[
                    "clinical",
                    "biomedical",
                    "genome",
                    "protein",
                    "medical",
                    "medicine",
                    "disease",
                    "drug",
                    "rna",
                    "dna",
                ],
            ) {
                add_if_enabled(engines, "pubmed");
            }
        }
        if any_concept(
            &lower,
            &[
                "github",
                "repo",
                "repository",
                "リポジトリ",
                "ソースコード",
                "깃허브",
                "저장소",
            ],
        ) {
            add_if_enabled(engines, "github");
        }
        if understanding.intent == SearchIntent::News
            || (!technical && !academic && request.time_range.is_some())
            || any_concept(
                &lower,
                &["news", "breaking", "latest", "ニュース", "速報", "最新"],
            )
        {
            add_if_enabled(engines, "google news");
            add_if_enabled(engines, "bing news");
        }
        for name in genre_engines(&lower, technical, academic) {
            if name == "open_meteo" && !self.has_weather_place() {
                continue;
            }
            add_if_enabled(engines, name);
        }
        // Skip English-only web and vulnerability noise on non-technical, non-academic Japanese queries,
        // and re-include OR-mode Wikipedia fallback so multi-word Japanese queries do not return empty.
        if !technical && !academic && understanding.language == "ja" {
            engines.retain(|engine| !matches!(engine.name(), "wiby" | "mdn" | "osv"));
            add_if_enabled(engines, "wikipedia any words");
            add_if_enabled(engines, "hatena bookmark");
        }
    }

    /// Selects top healthy general-web engines for Wave 1 and keeps remaining
    /// healthy web engines as Wave 2 fallback so suspended/blocked primaries
    /// are automatically substituted without firing all scrapers at once.
    fn partition_web_tiers(
        &self,
        engines: Vec<EngineHandle>,
        understanding: &QueryUnderstanding,
        general: bool,
    ) -> (Vec<EngineHandle>, Vec<EngineHandle>) {
        if !general {
            return (engines, Vec::new());
        }
        const MAX_PRIMARY_WEB: usize = 7;
        const MAX_FALLBACK_WEB: usize = 3;
        const PRIMARY_JA: &[&str] = &[
            "yahoo japan",
            "bing",
            "duckduckgo",
            "brave",
            "naver",
            "seznam",
            "yahoo",
            "mwmbl",
        ];
        const PRIMARY_KO: &[&str] = &[
            "naver",
            "bing",
            "duckduckgo",
            "brave",
            "yahoo japan",
            "yahoo",
            "seznam",
            "mwmbl",
        ];
        const PRIMARY_EN: &[&str] = &[
            "bing",
            "yahoo japan",
            "duckduckgo",
            "brave",
            "yahoo",
            "seznam",
            "naver",
            "qwant",
            "mojeek",
            "mwmbl",
        ];
        const BACKUP_WEB: &[&str] = &["fynd", "keenable", "quark", "swisscows", "yandex"];

        let preferred: &[&str] = match understanding.language.as_str() {
            "ja" => PRIMARY_JA,
            "ko" => PRIMARY_KO,
            _ => PRIMARY_EN,
        };
        let web_rank = |name: &str| -> Option<usize> {
            preferred
                .iter()
                .position(|&candidate| candidate.eq_ignore_ascii_case(name))
                .or_else(|| {
                    BACKUP_WEB
                        .iter()
                        .position(|&candidate| candidate.eq_ignore_ascii_case(name))
                        .map(|idx| preferred.len() + idx)
                })
        };

        let mut keep = Vec::with_capacity(engines.len());
        let mut web_pool = Vec::new();
        for engine in engines {
            if web_rank(engine.name()).is_some() {
                web_pool.push(engine);
            } else {
                keep.push(engine);
            }
        }
        if web_pool.len() <= MAX_PRIMARY_WEB {
            keep.extend(web_pool);
            return (keep, Vec::new());
        }

        // Order web pool: available/healthy first, then language-preferred tier order,
        // then higher historical routing score.
        web_pool.sort_by(|a, b| {
            let a_score = self.states.routing_score(a.name(), &self.settings.search);
            let b_score = self.states.routing_score(b.name(), &self.settings.search);
            let a_avail = self.states.is_available(a.name()) && a_score > 0.0;
            let b_avail = self.states.is_available(b.name()) && b_score > 0.0;
            let a_tier = web_rank(a.name()).unwrap_or(usize::MAX);
            let b_tier = web_rank(b.name()).unwrap_or(usize::MAX);
            b_avail
                .cmp(&a_avail)
                .then_with(|| a_tier.cmp(&b_tier))
                .then_with(|| {
                    b_score
                        .partial_cmp(&a_score)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
        });

        let mut iter = web_pool.into_iter();
        let mut wave1_web = Vec::with_capacity(MAX_PRIMARY_WEB);
        for engine in iter.by_ref().take(MAX_PRIMARY_WEB) {
            wave1_web.push(engine);
        }
        let fallback_web: Vec<EngineHandle> = iter
            .filter(|engine| {
                self.states.is_available(engine.name())
                    && self
                        .states
                        .routing_score(engine.name(), &self.settings.search)
                        > 0.0
            })
            .take(MAX_FALLBACK_WEB)
            .collect();
        keep.extend(wave1_web);
        (keep, fallback_web)
    }

    /// The weather adapter ignores the query, so it needs an operator-set place.
    fn has_weather_place(&self) -> bool {
        self.registry.get("open_meteo").is_some_and(|engine| {
            let meta = engine.meta();
            ["latitude", "longitude", "location"]
                .iter()
                .all(|key| meta.opt_str(key).is_some() || meta.opt_f64(key).is_some())
        })
    }

    fn is_genre_source(&self, name: &str, request: &SearchRequest) -> bool {
        self.settings.profile != crate::settings::Profile::Clean
            && request.is_general_search()
            && GENRE_ENGINES.contains(&name)
    }

    /// Run a search: this is the entry point used by the web layer.
    pub async fn search(&self, request: SearchRequest) -> SearchResponse {
        let started = std::time::Instant::now();
        let mode = self.effective_mode(&request);
        let has_global_plugins = !self.settings.plugins.enabled.is_empty();
        let cache_key = response_cache_key(&request, mode, has_global_plugins);
        if let Some(key) = &cache_key
            && let Some(cached) = self.response_cache.get(key)
        {
            self.metrics.record_search_duration(started.elapsed());
            return cached;
        }
        let response = self.search_inner(request).await;
        if let Some(key) = cache_key
            && response.error.is_none()
            && !response.results.is_empty()
            && response.redirect_url.is_none()
        {
            self.response_cache.insert(key, response.clone());
        }
        self.metrics.record_search_duration(started.elapsed());
        response
    }

    async fn search_inner(&self, mut request: SearchRequest) -> SearchResponse {
        Metrics::incr(&self.metrics.searches, 1);
        let context = PluginContext {
            search_query: request.query.query_text(),
            locale: if request.locale.is_empty() {
                self.settings.search.default_lang.clone()
            } else {
                request.locale.clone()
            },
            base_url: self.settings.base_url(),
            user: request.user.clone(),
        };
        self.plugins.pre_search(
            &mut request.query,
            &context,
            &request.enabled_plugins,
            &request.disabled_plugins,
        );

        let mut response = SearchResponse::new(&request.query);
        response.pageno = request.pageno;

        let mode = self.effective_mode(&request);
        if mode != SearchMode::LocalOnly
            && let Some(bang) = &request.query.external_bang
            && let Some(definition) = crate::external_bangs::lookup(bang)
        {
            response.redirect_url = Some(crate::external_bangs::expand_url(
                definition.url,
                &request.query.query_text(),
            ));
            return response;
        }
        let understanding = request.query.understanding();
        response.query_understanding = request.explain.then(|| understanding.clone());
        // Inferred recency influences ranking. Only explicit ranges restrict providers.
        request.time_range = request.time_range.or(request.query.time_range);
        if request.mode.is_some()
            || request.explain
            || !matches!(self.settings.search.mode, None | Some(SearchMode::Hybrid))
        {
            response.search_mode = Some(mode);
            response.fallback_used = Some(false);
        }
        if request.strict_engines {
            let explicit = request.explicit_engines();
            let unknown: Vec<&str> = explicit
                .iter()
                .filter(|name| {
                    let external = mode != SearchMode::LocalOnly;
                    !(is_local_source(name) || external && self.registry.get(name).is_some())
                })
                .map(String::as_str)
                .collect();
            if !unknown.is_empty() {
                response.error = Some(format!("unknown engines: {}", unknown.join(", "),));
                return response;
            }
        }
        let mut engines = if mode == SearchMode::LocalOnly {
            request.keep_local_sources();
            Vec::new()
        } else {
            self.select_engines(&request)
        };
        // Identify explicit site routes before intent expansion so "... arxiv" keeps ROUTED_WEIGHT.
        let routed = (mode != SearchMode::LocalOnly)
            .then(|| self.site_routes(&request, &engines))
            .flatten();
        if mode != SearchMode::LocalOnly {
            let routed_ref = routed
                .as_ref()
                .map(|(list, _)| list.as_slice())
                .unwrap_or(&[]);
            self.expand_general_engines(&request, &understanding, &mut engines, routed_ref);
        }
        let indexes = self.local_index.snapshot();
        let local_index = indexes
            .local
            .filter(|_| self.index_is_selected(&request, "local_index", mode));
        let wiki_index = indexes
            .wiki
            .filter(|_| self.index_is_selected(&request, "wikipedia_index", mode));
        if engines.is_empty() && local_index.is_none() && wiki_index.is_none() {
            response.error = Some("no engine selected for this request".to_string());
            return response;
        }
        // Some upstream online processors only apply when the query carries
        // their own syntax (for example currency conversion or a translation
        // language pair). Skip those engines before requests and failure
        // accounting instead of reporting an unrelated general query as an
        // engine failure.
        engines.retain(|engine| engine.is_applicable(&request.query));

        // Adaptive routing: healthiest engines first. Degraded or slow
        // engines stay in the set — as fallback — but move to the back, so
        // the staged and bounded strategies spend their first tiers on
        // providers that are actually answering.
        let (mut engines, fallback_web) =
            self.partition_web_tiers(engines, &understanding, request.is_general_search());
        self.rank_engines_by_health(
            &mut engines,
            &understanding,
            request.prefers_language_support(&understanding.language),
        );

        // All providers share one deadline; completed results are retained.
        // `try_from_secs_f64` keeps an unrepresentable configured value
        // (settings validation normally rejects those) from panicking here.
        let budget = Duration::try_from_secs_f64(
            resolve_timeout_limit(request.timeout_limit, self.settings.search.timeout_limit)
                .max(0.1),
        )
        .unwrap_or(Duration::from_millis(100));
        let now = Instant::now();
        let deadline = now + budget;
        let single_source = request.is_single_source();
        let local_page_size = if mode == SearchMode::LocalFirst {
            self.settings
                .search
                .local_first_min_results
                .clamp(LOCAL_PAGE_SIZE, crate::settings::MAX_LOCAL_FIRST_RESULTS)
        } else {
            LOCAL_PAGE_SIZE
        };
        let local_start =
            (request.pageno.saturating_sub(1) as usize).saturating_mul(local_page_size);
        let local_end = local_start.saturating_add(local_page_size);
        // A slow index must leave half the budget to the external fallback.
        let index_deadline = if mode == SearchMode::LocalFirst && !engines.is_empty() {
            (now + budget / 2).checked_sub(INDEX_GRACE).unwrap_or(now)
        } else {
            deadline
        };
        let use_sidecar = !self.settings.search.embedding_url.is_empty()
            && self.settings.search.embedding_weight > 0.0
            && local_start == 0
            && request.include_domains.is_empty()
            && request.exclude_domains.is_empty()
            && (local_index.as_ref().is_some_and(|i| i.has_vectors())
                || wiki_index.as_ref().is_some_and(|i| i.has_vectors()));
        let mut local = Box::pin(async {
            let hybrid_query = if use_sidecar {
                let alpha = (self.settings.search.embedding_weight
                    / (1.0 + self.settings.search.embedding_weight))
                    .clamp(0.0, 1.0) as f32;
                match self
                    .embed(&[request.query.query_text()], index_deadline)
                    .await
                {
                    Ok(mut vectors) if vectors.len() == 1 => Some((vectors.swap_remove(0), alpha)),
                    Ok(_) => {
                        tracing::debug!("hybrid query embedding skipped: unexpected vector count");
                        None
                    }
                    Err(error) => {
                        tracing::debug!("hybrid query embedding skipped: {error}");
                        None
                    }
                }
            } else {
                None
            };
            let mut index_tasks = IndexTasks::new();
            for (source, index, loose) in [
                ("local_index", local_index, false),
                ("wikipedia_index", wiki_index, true),
            ] {
                if let Some(index) = index {
                    let text = if loose {
                        crate::engine::util::search_keywords(
                            &crate::engines::wikipedia::without_site_name(
                                &request.query.query_text(),
                            ),
                        )
                    } else {
                        request.query.query_text()
                    };
                    let include_domains = request.include_domains.clone();
                    let exclude_domains = request.exclude_domains.clone();
                    let hybrid_query = hybrid_query.clone();
                    index_tasks.spawn(async move {
                        let started = Instant::now();
                        let (hybrid_rrf, hits) = bounded_index_search(
                            &index,
                            IndexQuery {
                                text,
                                loose,
                                include_domains,
                                exclude_domains,
                                window: local_start..local_end,
                                hybrid_query,
                            },
                            index_deadline,
                        )
                        .await;
                        (source, started.elapsed(), hybrid_rrf, hits)
                    });
                }
            }
            collect_index_answers(index_tasks, single_source, local_page_size).await
        });
        // Relevance re-ranking only applies when the response merges several
        // engines (the general search). A single pinned engine keeps the
        // engine's own order, which preserves exact SearXNG overlap@10.
        let relevance_weight = if single_source {
            0.0
        } else {
            self.settings.search.relevance_weight
        };
        // Canonical-site boost: naming a site means "that site's own page".
        let query_text = request.query.query_text();
        let authority_weight = if single_source {
            0.0
        } else {
            self.settings.search.authority_weight
        };
        // Agreement and title/snippet match are merged-result terms: a single
        // pinned engine keeps its own order, exactly like relevance above.
        let ranking = RankingOptions {
            relevance: relevance_weight,
            authority: authority_weight,
            consensus: if single_source {
                0.0
            } else {
                self.settings.search.consensus_weight
            },
            text_match: if single_source {
                0.0
            } else {
                self.settings.search.text_match_weight
            },
        };
        let query_terms = crate::results::query_terms(&query_text);
        let close = |container: &mut ResultContainer| {
            container.close_with_understanding(
                |engine| self.registry.weight_of(engine),
                &query_terms,
                &query_text,
                &ranking,
                Some(&understanding),
                |_, _| {},
            );
        };
        // `local_first` decides about external engines before starting any.
        let mut index_answers = None;
        let mut external_allowed = mode != SearchMode::LocalOnly;
        if mode == SearchMode::LocalFirst {
            let answers = local.as_mut().await;
            if self.local_answers_suffice(&answers, &request, close) {
                external_allowed = false;
                engines.clear();
            }
            index_answers = Some(answers);
        }
        // Keep only the routed search when external engines are allowed after local_first.
        let routed = external_allowed.then_some(routed).flatten();
        if mode == SearchMode::LocalFirst && (!engines.is_empty() || routed.is_some()) {
            response.fallback_used = response.fallback_used.map(|_| true);
        }
        // Wikipedia articles can lack P856. Run the explicit lookup independently.
        let mut entity_tasks = tokio::task::JoinSet::new();
        if external_allowed && !request.site_retry_done {
            self.start_official_entity_lookup(&request, &mut entity_tasks);
        }
        let official_tasks = std::sync::Mutex::new(tokio::task::JoinSet::new());
        let start_official = |outcome: &EngineOutcome| {
            if let Ok(mut tasks) = official_tasks.lock() {
                self.start_official_lookup(&request, outcome, &mut tasks);
            }
        };
        let main = async {
            match request.strategy {
                crate::settings::SearchStrategy::Parallel
                    if self.settings.search.early_stop_grace > 0.0 =>
                {
                    self.run_parallel_bounded(&engines, &request, deadline, &start_official)
                        .await
                }
                crate::settings::SearchStrategy::Parallel => {
                    futures::future::join_all(engines.iter().map(|engine| async {
                        let outcome = self.run_engine_catching(engine, &request, deadline).await;
                        start_official(&outcome);
                        outcome
                    }))
                    .await
                }
                crate::settings::SearchStrategy::Staged => {
                    self.run_staged(&engines, &request, deadline).await
                }
            }
        };
        let extra =
            async {
                match &routed {
                    Some((routed_engines, routed_request)) => {
                        futures::future::join_all(routed_engines.iter().map(|engine| {
                            self.run_engine_catching(engine, routed_request, deadline)
                        }))
                        .await
                    }
                    None => Vec::new(),
                }
            };
        let indexes = async {
            match index_answers {
                Some(answers) => answers,
                None => local.await,
            }
        };
        let (mut outcomes, extra_outcomes, index_answers) = futures::join!(main, extra, indexes);

        // Wave 2 fallback: count only general-web engines so specialist API hits
        // never hide a blocked primary web pool, and substitute healthy backups.
        if !fallback_web.is_empty()
            && external_allowed
            && !request.site_retry_done
            && Instant::now() + Duration::from_millis(350) < deadline
        {
            let web_hits = outcomes
                .iter()
                .filter(|outcome| {
                    is_general_web_engine(&outcome.engine)
                        && outcome.items.as_ref().is_ok_and(|items| {
                            items
                                .iter()
                                .any(|item| matches!(item, EngineItem::Result(_)))
                        })
                })
                .count();
            if web_hits < 2 {
                let fallback_outcomes = futures::future::join_all(
                    fallback_web
                        .iter()
                        .map(|engine| self.run_engine_catching(engine, &request, deadline)),
                )
                .await;
                outcomes.extend(fallback_outcomes);
            }
        }

        // Distilled keyword retry for verbose natural-language questions when the
        // first pass returned almost nothing and search budget remains.
        if external_allowed
            && request.is_general_search()
            && !request.site_retry_done
            && Instant::now() + Duration::from_millis(500) < deadline
            && let Some(distilled) = distill_nl_query(&query_text)
        {
            let total_hits: usize = outcomes
                .iter()
                .filter_map(|o| o.items.as_ref().ok())
                .flat_map(|items| items.iter())
                .filter(|item| matches!(item, EngineItem::Result(_)))
                .count();
            if total_hits < 3 {
                let mut distilled_req = request.clone();
                distilled_req.query = request.query.with_query(&distilled);
                let retry_engines: Vec<EngineHandle> = engines
                    .iter()
                    .filter(|e| {
                        is_general_web_engine(e.name()) && self.states.is_available(e.name())
                    })
                    .take(4)
                    .cloned()
                    .collect();
                if !retry_engines.is_empty() {
                    let retry_outcomes =
                        futures::future::join_all(retry_engines.iter().map(|engine| {
                            self.run_engine_catching(engine, &distilled_req, deadline)
                        }))
                        .await;
                    outcomes.extend(retry_outcomes);
                }
            }
        }

        // Named routes search different terms. Compare only providers that
        // answered the same main query, once per search, before fusion.
        if !single_source && !request.site_retry_done {
            self.weight_by_quality(&mut outcomes, &query_terms);
        }
        // The query named these sources: their own results are what was asked for.
        outcomes.extend(extra_outcomes.into_iter().map(|mut outcome| {
            outcome.weight *= ROUTED_WEIGHT;
            outcome
        }));

        // Staged searches did not start the lookup while running.
        for outcome in &outcomes {
            start_official(outcome);
        }
        let official_tasks = official_tasks
            .into_inner()
            .unwrap_or_else(|error| error.into_inner());

        // Remember which engines answered before the outcomes are consumed;
        // the deep-page pass only asks those again.
        let healthy: BTreeMap<String, f64> = outcomes
            .iter()
            .filter(|outcome| outcome.items.is_ok())
            .map(|outcome| (outcome.engine.clone(), outcome.weight))
            .collect();

        let mut container = self.result_container(&request);
        for outcome in outcomes {
            response.engines.push(outcome.engine.clone());
            match outcome.items {
                Ok(items) => container.extend(&outcome.engine, outcome.weight, items),
                Err(kind) => {
                    let error_type = outcome.reason.unwrap_or_else(|| kind.error_type());
                    container.add_unresponsive_engine(
                        &outcome.engine,
                        error_type,
                        outcome.suspended,
                    );
                }
            }
            container.add_timing(&outcome.engine, outcome.elapsed.as_secs_f64(), 0.0);
        }

        // Extra result pages: coverage, not ranking, is what limits recall for
        // documentation questions, so page 2 is worth fetching when asked for.
        let deep_pages = self.settings.search.deep_pages;
        if deep_pages > 0 && !single_source && Instant::now() < deadline {
            let paging: Vec<EngineHandle> = engines
                .iter()
                .filter(|engine| engine.paging() && healthy.contains_key(engine.name()))
                .cloned()
                .collect();
            for extra in 1..=deep_pages {
                if paging.is_empty() || Instant::now() >= deadline {
                    break;
                }
                let mut deeper = request.clone();
                deeper.pageno = request.pageno.saturating_add(extra);
                let page_outcomes = futures::future::join_all(
                    paging
                        .iter()
                        .map(|engine| self.run_engine_catching(engine, &deeper, deadline)),
                )
                .await;
                for outcome in page_outcomes {
                    if let Ok(items) = outcome.items {
                        container.extend_from_page(
                            &outcome.engine,
                            healthy[&outcome.engine],
                            items,
                            extra,
                        );
                    }
                }
            }
        }

        let mut index_errors = Vec::new();
        for (source, answer) in index_answers {
            response.engines.push(source.to_string());
            container.add_timing(source, answer.elapsed.as_secs_f64(), 0.0);
            let mut hits = match answer.hits {
                Ok(hits) => hits,
                Err(error) => {
                    tracing::debug!(source, message = %error.message, "local index search failed");
                    container.add_unresponsive_engine(source, error.kind.error_type(), false);
                    index_errors.push(format!("{source}: {}", error.message));
                    continue;
                }
            };
            container.paging |= answer.more;
            if source == "local_index" {
                self.rerank_index_hits(&request.query, &mut hits, deadline)
                    .await;
            }
            // The merge keeps only the position of these hits, not their BM25
            // score, so this is the last point where a local-index hit can
            // carry a semantic score. A named source keeps its own order, and
            // without an embeddings endpoint nothing is requested.
            if !single_source && !engines.is_empty() {
                self.blend_index_hits(&request.query, &mut hits, deadline)
                    .await;
            }
            self.merge_index_hits(&mut container, source, hits);
        }
        if engines.is_empty() && container.main_results().is_empty() && !index_errors.is_empty() {
            response.error = Some(index_errors.join("; "));
        }

        let base_wait = Duration::from_millis(self.settings.search.official_sites_wait_ms);
        let has_authoritative_hit = container.main_results().iter().any(|result| {
            result
                .engines
                .iter()
                .any(|e| matches!(e.as_str(), "doc catalog" | "resolver"))
        });
        let wait = if Self::official_site_query(&query_text) {
            base_wait.max(Duration::from_millis(1_100))
        } else if has_authoritative_hit {
            // Tech doc queries with catalog/resolver hits should not stall on Wikidata SPARQL.
            base_wait.min(Duration::from_millis(200))
        } else {
            base_wait
        };
        if let Some(items) =
            collect_official_sites([entity_tasks, official_tasks], deadline, wait).await
        {
            response.engines.push("official site".to_string());
            container.extend(
                "official site",
                self.settings.search.official_sites_weight,
                items,
            );
        }

        close(&mut container);

        // The parts move out of the container: the ordered results are handed
        // over, not cloned, and the response metadata follows them.
        let parts = container.into_parts();
        let mut results = parts.results;
        for result in &mut results {
            self.plugins.on_result(
                result,
                &context,
                &request.enabled_plugins,
                &request.disabled_plugins,
            );
        }

        // Local-only searches never contact an embeddings or rerank service.
        let semantic_deadline = if request.timeout_limit.is_some() {
            deadline
        } else {
            deadline.max(Instant::now() + Duration::from_millis(1_200))
        };
        if !engines.is_empty()
            && !single_source
            && !self.settings.search.embedding_url.is_empty()
            && self.settings.search.embedding_weight > 0.0
        {
            results = self
                .rerank_by_embedding(&request.query, results, semantic_deadline)
                .await;
        }
        if !engines.is_empty() && !single_source && !self.settings.search.rerank_url.is_empty() {
            results = self
                .rerank_merged_results(&request.query, results, semantic_deadline)
                .await;
        }

        // Site-scoped second pass: when the query names a known site but that
        // site barely shows up, search within it explicitly. Metasearch engines
        // answer "python dict get method" with a tutorial page; asking for a
        // site-scoped query surfaces the reference page itself.
        if external_allowed && !request.site_retry_done {
            results = self.site_scoped_retry(&request, results, deadline).await;
        }

        // Both passes above sort by score, so spreading hosts has to come last.
        // Named engines, categories and domains are the caller's own choice.
        if request.is_general_search() && request.include_domains.is_empty() {
            results = crate::results::diversify_for_query(
                results,
                self.settings.search.max_results_per_domain,
                &query_text,
                &understanding,
            );
        }

        crate::results::filter_results(
            &mut results,
            &request.include_domains,
            &request.exclude_domains,
            request.max_results,
        );
        if request.include_raw_content && mode == SearchMode::LocalOnly {
            for result in &mut results {
                result.raw_content_status = Some("not_requested".into());
                result.raw_content_error = Some("local_only searches do not fetch pages".into());
            }
        } else if request.include_raw_content {
            // Give post-search page fetches their own bounded window unless the caller
            // pinned an explicit total timeout.
            let raw_deadline = if request.timeout_limit.is_some() {
                deadline
            } else {
                let fetch_window =
                    Duration::from_secs_f64(self.settings.outgoing.request_timeout.clamp(2.0, 5.0));
                deadline.max(Instant::now() + fetch_window)
            };
            self.attach_raw_content_for_query(
                &mut results,
                &query_text,
                &request.accept_language,
                raw_deadline,
            )
            .await;
        }

        response.number_of_results = parts.number_of_results;
        response.paging = parts.paging;
        response.answers = parts.answers;
        response.corrections = parts.corrections;
        response.infoboxes = parts.infoboxes;
        response.suggestions = parts.suggestions;
        response.unresponsive_engines = parts.unresponsive_engines;
        response.timings = parts.timings;
        response.engine_data = parts.engine_data;
        response.results = results;

        if request.query.redirect_to_first_result {
            if let Some(first) = response.results.first() {
                response.redirect_url = Some(first.url.clone());
            }
        }

        // The calculator plugin answers first, so it needs the same label guard.
        let mut disabled = std::borrow::Cow::from(request.disabled_plugins.as_slice());
        if is_bare_label(&response.search_query) {
            disabled.to_mut().push("calculator".to_string());
        }
        self.plugins
            .post_search(&mut response, &context, &request.enabled_plugins, &disabled);
        // Upstream answerers (statistics, random, weather) answer in front of
        // the results; they run after the plugins like upstream's answerers.
        let answer_context = crate::answerers::AnswerContext {
            locale: context.locale.clone(),
            base_url: context.base_url.clone(),
            network: (!engines.is_empty()).then(|| Arc::clone(&self.network)),
        };
        let answerers = crate::answerers::all();
        let answers = crate::answerers::ask(&answerers, &response.search_query, &answer_context);
        response
            .answers
            .extend(answers_before(deadline, answers).await);
        // Fill in only when no engine, plugin or answerer replied.
        if response.answers.is_empty() && request.pageno == 1 {
            let calculator = self.plugins.is_enabled(
                "calculator",
                &request.enabled_plugins,
                &request.disabled_plugins,
            );
            response.answers.extend(instant_answer(
                &response.search_query,
                &response.results,
                calculator,
            ));
        }
        Metrics::incr(&self.metrics.results, response.results.len() as u64);
        response
    }

    /// Rejects candidates unrelated to the query subject (e.g. "flask" vs FreeBSD).
    fn target_matches_subject(
        subject: &str,
        subject_tokens: &[String],
        title: &str,
        url: &str,
    ) -> bool {
        if subject_tokens.is_empty() {
            // Short ASCII names ("LG") yield no tokens and stay unfiltered.
            if subject.is_ascii() {
                return !subject.trim().is_empty();
            }
            let page = url.rsplit('/').next().unwrap_or_default();
            let page = percent_encoding::percent_decode_str(page)
                .decode_utf8_lossy()
                .replace('_', " ");
            return std::iter::once(subject.trim())
                .chain(subject.split_whitespace().filter(|word| !word.is_ascii()))
                .any(|term| {
                    crate::official::label_matches_term(title, term)
                        || crate::official::label_matches_term(&page, term)
                });
        }
        let title_lower = title.to_lowercase();
        let url_lower = url.to_lowercase();
        subject_tokens
            .iter()
            .any(|tok| title_lower.contains(tok) || url_lower.contains(tok))
    }

    /// Start the official-site lookup for Wikipedia articles or Wikidata entities.
    fn start_official_lookup(
        &self,
        request: &SearchRequest,
        outcome: &EngineOutcome,
        tasks: &mut tokio::task::JoinSet<Vec<SearchResult>>,
    ) {
        if !self.settings.search.official_sites
            || !request.is_general_search()
            || !matches!(
                outcome.engine.as_str(),
                "wikipedia" | "wikipedia entities" | "wikipedia any words" | "wikidata"
            )
            || !tasks.is_empty()
        {
            return;
        }
        let Ok(items) = &outcome.items else {
            return;
        };
        const SKIP_ASCII: &[&str] = &[
            "and",
            "api",
            "app",
            "cli",
            "cost",
            "doc",
            "docs",
            "documentation",
            "fee",
            "fees",
            "for",
            "free",
            "from",
            "guide",
            "how",
            "manual",
            "max",
            "new",
            "official",
            "plan",
            "plans",
            "price",
            "pricing",
            "pro",
            "quickstart",
            "sdk",
            "site",
            "the",
            "tutorial",
            "web",
            "what",
            "with",
        ];
        let subject = crate::official::official_search_term(&request.query.query_text());
        let subject_tokens: Vec<String> = subject
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|w| w.len() >= 3)
            .map(str::to_ascii_lowercase)
            .filter(|w| !SKIP_ASCII.contains(&w.as_str()))
            .collect();
        let is_wikidata = outcome.engine == "wikidata";
        let targets: Vec<crate::official::Target> = items
            .iter()
            .filter_map(|item| match item {
                EngineItem::Result(result) if is_wikidata => {
                    if !Self::target_matches_subject(
                        &subject,
                        &subject_tokens,
                        &result.title,
                        &result.url,
                    ) {
                        return None;
                    }
                    crate::official::entity_id_of(&result.url).map(|id| {
                        crate::official::Target::Entity {
                            id,
                            label: result.title.clone(),
                        }
                    })
                }
                EngineItem::Result(result) => {
                    if !Self::target_matches_subject(
                        &subject,
                        &subject_tokens,
                        &result.title,
                        &result.url,
                    ) {
                        return None;
                    }
                    crate::official::article_of(&result.url).map(crate::official::Target::Article)
                }
                _ => None,
            })
            .take(crate::official::MAX_ARTICLES)
            .collect();
        if targets.is_empty() {
            return;
        }
        let network = Arc::clone(&self.network);
        let kinds = crate::official::kinds_for(&request.query.query_text());
        let locale = request.language.clone();
        let cache = Arc::clone(&self.cache);
        let reader = self.page_reader.clone();
        tasks.spawn(async move {
            crate::official::lookup_targets_cached(
                &network,
                &cache,
                &reader,
                &targets,
                &kinds,
                OFFICIAL_SITE_BUDGET,
                &locale,
            )
            .await
        });
    }

    fn official_site_query(query_text: &str) -> bool {
        crate::official::wants_official_lookup(query_text)
    }

    fn start_official_entity_lookup(
        &self,
        request: &SearchRequest,
        tasks: &mut tokio::task::JoinSet<Vec<SearchResult>>,
    ) {
        let query_text = request.query.query_text();
        if !self.settings.search.official_sites
            || !request.is_general_search()
            || !tasks.is_empty()
            || !Self::official_site_query(&query_text)
        {
            return;
        }
        // wbsearchentities wants a single language code; "" defaults to "en".
        let language = match request.language.split(['-', '_']).next() {
            Some("" | "all") | None => String::new(),
            Some(language) => language.to_string(),
        };
        let Some(url) = crate::official::official_entity_search_url(&query_text, &language) else {
            return;
        };
        let network = Arc::clone(&self.network);
        let cache = Arc::clone(&self.cache);
        let reader = self.page_reader.clone();
        let kinds = crate::official::kinds_for(&query_text);
        let locale = request.language.clone();
        tasks.spawn(async move {
            // The entity search shares the official-site budget.
            let started = Instant::now();
            let search =
                crate::engine::EngineRequest::get(url).header("Accept", "application/json");
            let response = match network
                .fetch(search, OFFICIAL_SITE_BUDGET, Some(&cache), None)
                .await
            {
                Ok(response) if response.status == 200 => response,
                Ok(response) => {
                    tracing::debug!(status = response.status, "official entity search refused");
                    return Vec::new();
                }
                Err(error) => {
                    tracing::debug!(%error, "official entity search failed");
                    return Vec::new();
                }
            };
            let Ok(json) = response.json() else {
                return Vec::new();
            };
            let targets: Vec<crate::official::Target> =
                crate::official::parse_wbsearchentities(&json, crate::official::MAX_ARTICLES)
                    .into_iter()
                    .map(|(id, label)| crate::official::Target::Entity { id, label })
                    .collect();
            if targets.is_empty() {
                return Vec::new();
            }
            let remaining = OFFICIAL_SITE_BUDGET.saturating_sub(started.elapsed());
            crate::official::lookup_targets_cached(
                &network, &cache, &reader, &targets, &kinds, remaining, &locale,
            )
            .await
        });
    }

    async fn run_engine_catching(
        &self,
        engine: &EngineHandle,
        request: &SearchRequest,
        deadline: Instant,
    ) -> EngineOutcome {
        let name = engine.name().to_string();
        let weight = engine.weight();

        // engine ごとの timeout は観測レイテンシから動的に決め、残り時間で上限を切る。
        // 締め切りを過ぎていれば走らせない。
        let now = Instant::now();
        let Some(timeout) = adaptive_engine_budget(
            self.states.latency_ewma(&name),
            engine.timeout(),
            deadline,
            now,
        ) else {
            return EngineOutcome {
                engine: name,
                weight,
                items: Err(FailureKind::Timeout),
                elapsed: Duration::ZERO,
                suspended: false,
                reason: None,
            };
        };

        let timeout = if self.is_genre_source(&name, request) {
            timeout.min(GENRE_ENGINE_BUDGET)
        } else {
            timeout
        };

        // The circuit is the softer layer behind the suspension check: an
        // engine the window judged unhealthy waits here until its trial.
        // The budget check above runs first so a trial is never consumed by a
        // search that will not start the engine. The permit stays alive for
        // the whole run: dropping it early would hand the trial to the next
        // request while this one is still in flight.
        let (generation, admission) = match self.states.admit(&name, &self.settings.search) {
            Ok(admission) => admission,
            Err((_, reason)) => {
                return EngineOutcome {
                    engine: name,
                    weight,
                    items: Err(failure_kind_from_error_type(
                        reason.as_deref().unwrap_or("suspended"),
                    )),
                    elapsed: Duration::ZERO,
                    suspended: true,
                    reason: None,
                };
            }
        };
        let permit = match admission {
            CircuitAdmission::Allow => None,
            CircuitAdmission::Trial(permit) => Some(permit),
            CircuitAdmission::Skip { state, remaining } => {
                tracing::debug!(
                    engine = %name,
                    circuit = state.as_str(),
                    remaining = ?remaining,
                    "engine circuit open, skipping"
                );
                return EngineOutcome {
                    engine: name,
                    weight,
                    items: Err(FailureKind::Other),
                    elapsed: Duration::ZERO,
                    suspended: true,
                    reason: Some(circuit_reason(state)),
                };
            }
        };

        let started = Instant::now();

        // Ensure engines cancelled at the search deadline still record their timeout.
        struct FinishOnDrop<'a> {
            states: &'a EngineStates,
            metrics: &'a Metrics,
            settings: &'a crate::settings::Search,
            name: &'a str,
            generation: u64,
            permit: Option<crate::engine::state::TrialPermit>,
            started: Instant,
            deadline: Instant,
            disarmed: bool,
        }
        impl Drop for FinishOnDrop<'_> {
            fn drop(&mut self) {
                if !self.disarmed && Instant::now() >= self.deadline {
                    Metrics::incr(&self.metrics.engine_errors, 1);
                    Metrics::incr(&self.metrics.engine_timeouts, 1);
                    self.states.finish(
                        self.name,
                        self.generation,
                        self.permit.take(),
                        Err(FailureKind::Timeout),
                        self.started.elapsed(),
                        self.settings,
                    );
                }
            }
        }
        let mut guard = FinishOnDrop {
            states: &self.states,
            metrics: &self.metrics,
            settings: &self.settings.search,
            name: &name,
            generation,
            permit,
            started,
            deadline,
            disarmed: false,
        };

        Metrics::incr(&self.metrics.engine_requests, 1);
        use futures::FutureExt;
        let mut cached = false;
        let invocation = self.run_engine_inner(
            engine,
            request,
            timeout,
            deadline,
            guard.permit.is_some(),
            &mut cached,
        );
        let (items, reason) = match std::panic::AssertUnwindSafe(invocation)
            .catch_unwind()
            .await
        {
            Ok(items) => (items, None),
            Err(_) => {
                tracing::warn!(engine = %name, "engine run panicked");
                (Err(FailureKind::Other), Some("engine panicked"))
            }
        };
        let elapsed = started.elapsed();
        guard.disarmed = true;
        let permit = guard.permit.take();
        drop(guard);

        if let Err(kind) = &items {
            Metrics::incr(&self.metrics.engine_errors, 1);
            if *kind == FailureKind::Timeout {
                Metrics::incr(&self.metrics.engine_timeouts, 1);
            }
        }
        let report = items
            .as_ref()
            .map(|items| items.len().max(usize::from(engine.is_offline())))
            .map_err(|kind| *kind);
        if cached && let Ok(count) = report {
            self.states.cache_hit(&name, count);
        } else {
            self.states.finish(
                &name,
                generation,
                permit,
                report,
                elapsed,
                &self.settings.search,
            );
        }

        EngineOutcome {
            engine: name,
            weight,
            items,
            elapsed,
            suspended: false,
            reason,
        }
    }

    async fn run_engine_inner(
        &self,
        engine: &EngineHandle,
        request: &SearchRequest,
        timeout: Duration,
        deadline: Instant,
        probe: bool,
        cached: &mut bool,
    ) -> Result<Vec<EngineItem>, FailureKind> {
        let mut query = std::borrow::Cow::Borrowed(&request.query);
        if engine.time_range_support() && request.time_range != query.time_range {
            query.to_mut().time_range = request.time_range;
        }
        let general_non_clean =
            self.settings.profile != crate::settings::Profile::Clean && request.is_general_search();
        if general_non_clean
            && let Some(parts) = genre_query_parts(engine.name(), &query.user_query_parts)
        {
            query.to_mut().user_query_parts = parts;
        }
        if self.is_genre_source(engine.name(), request)
            || (general_non_clean && engine.name() == "google news")
        {
            // Wiki and news hosts follow the locale, so CJK queries need an explicit script hint.
            let language = crate::query::query_language(&query.query_text());
            if matches!(language, "ja" | "ko")
                && crate::engine::util::locale_language(&query.locale) == "all"
            {
                query.to_mut().locale = language.to_string();
            }
        }
        let query = query.as_ref();
        // Database backed engines do their work on a blocking thread; the HTTP
        // path below only applies to network engines.
        if engine.is_offline() {
            let handle = Arc::clone(engine);
            let offline_query = query.clone();
            let pageno = request.pageno;
            let expires = deadline.min(Instant::now() + timeout);
            let network = Arc::clone(&self.network);
            let cache = Arc::clone(&self.cache);
            // Dropping the set aborts a search still queued for a thread.
            let mut task = tokio::task::JoinSet::new();
            task.spawn_blocking(move || {
                (Instant::now() < expires).then(|| {
                    handle.search_offline_with(
                        &offline_query,
                        pageno,
                        &network,
                        (!probe).then_some(cache.as_ref()),
                    )
                })
            });
            return match tokio::time::timeout_at(expires.into(), task.join_next()).await {
                // Decoy detection is for remote pages, not for a local database.
                Ok(Some(Ok(Some(Ok(items))))) => Ok(items),
                Ok(Some(Ok(Some(Err(error))))) => Err(FailureKind::from(&error)),
                Ok(Some(Err(_)) | None) => Err(FailureKind::Other),
                Ok(Some(Ok(None))) | Err(_) => Err(FailureKind::Timeout),
            };
        }
        let engine_request = engine
            .build_request(query, request.pageno)
            .map_err(|error| FailureKind::from(&error))?;
        let validate = |response: &crate::engine::EngineResponse| {
            let items = engine.parse(response, query).map_err(|error| {
                tracing::debug!(engine = %engine.name(), %error, "engine response rejected");
                FailureKind::from(&error)
            })?;
            check_quality(engine.name(), query, items)
        };
        match self
            .network
            .fetch_validated(
                engine_request,
                timeout,
                deadline,
                (!probe).then_some(self.cache.as_ref()),
                engine,
                validate,
            )
            .await
        {
            Ok((result, hit)) => {
                *cached = hit;
                result
            }
            Err(crate::network::NetworkError::Status { response, .. })
                if engine.accepts_status(response.status) =>
            {
                validate(&response)
            }
            Err(error) => {
                tracing::debug!(engine = %engine.name(), %error, "engine request failed");
                Err(error.failure_kind())
            }
        }
    }

    /// Gives stragglers one grace window after reaching the result target.
    ///
    /// Academic searches first wait, briefly, for a science source. General
    /// searches filled without any web engine stop waiting for stalled ones.
    async fn run_parallel_bounded<F>(
        &self,
        engines: &[EngineHandle],
        request: &SearchRequest,
        deadline: Instant,
        start_official: &F,
    ) -> Vec<EngineOutcome>
    where
        F: Fn(&EngineOutcome),
    {
        use futures::StreamExt;
        let grace = Duration::from_secs_f64(self.settings.search.early_stop_grace.max(0.0));
        let is_external_non_wiki =
            |name: &str| !is_wikimedia_engine(name) && !matches!(name, "doc catalog" | "resolver");
        let has_wikimedia = engines.iter().any(|e| is_wikimedia_engine(e.name()));
        let mut remaining_external_non_wiki = engines
            .iter()
            .filter(|e| is_external_non_wiki(e.name()))
            .count();
        // Require 2 external non-Wikimedia engines when enough external sources are dispatched
        // (or no Wikimedia engine is present); pruned JA general sets only need 1.
        let require_two_non_wiki = remaining_external_non_wiki >= 4 || !has_wikimedia;
        let target = self.settings.search.staged_min_results;
        let is_science = |name: &str| SCIENCE_ENGINES.contains(&name);
        let mut science_remaining = if is_academic_query(&request.query.query_text().to_lowercase())
        {
            engines.iter().filter(|e| is_science(e.name())).count()
        } else {
            0
        };
        let science_gated = science_remaining > 0;
        let mut science_answered = false;
        let general = request.is_general_search();
        let started = Instant::now();
        let mut futures = futures::stream::FuturesUnordered::new();
        for (index, engine) in engines.iter().enumerate() {
            futures.push(async move {
                let outcome = self.run_engine_catching(engine, request, deadline).await;
                (index, outcome)
            });
        }
        let mut done: Vec<Option<EngineOutcome>> = (0..engines.len()).map(|_| None).collect();
        let mut eligibility = Eligibility::default();
        let mut cutoff = deadline;
        // `ready`: the result target is met. `armed`: the grace window is running.
        let (mut ready, mut armed, mut wiki_capped) = (false, false, false);
        loop {
            let now = Instant::now();
            let wiki_only = general
                && !science_gated
                && !wiki_capped
                && eligibility.urls.len() >= target.max(1)
                && eligibility.external_non_wiki_engines.is_empty();
            let wiki_soft_at = started + WIKI_ONLY_SOFT_WAIT;
            if wiki_only && now >= wiki_soft_at {
                cutoff = cutoff.min(now + WIKI_ONLY_GRACE);
                wiki_capped = true;
            }
            if now >= cutoff {
                break;
            }
            let wake = if wiki_only && !wiki_capped {
                cutoff.min(wiki_soft_at)
            } else {
                cutoff
            };
            let (index, outcome) = match tokio::time::timeout_at(wake.into(), futures.next()).await
            {
                Ok(Some(finished)) => finished,
                Ok(None) => break,
                Err(_) => continue,
            };
            if is_external_non_wiki(&outcome.engine) {
                remaining_external_non_wiki = remaining_external_non_wiki.saturating_sub(1);
            }
            if science_gated && is_science(&outcome.engine) {
                science_remaining = science_remaining.saturating_sub(1);
                science_answered |= outcome
                    .items
                    .iter()
                    .flatten()
                    .any(|item| matches!(item, EngineItem::Result(_)));
            }
            if !armed {
                if !ready {
                    let reached =
                        eligibility.observe(&outcome, request, target, require_two_non_wiki);
                    let cannot_reach_two = general
                        && eligibility.urls.len() >= target.max(1)
                        && (remaining_external_non_wiki == 0
                            || (require_two_non_wiki
                                && eligibility.non_wiki
                                && eligibility.external_non_wiki_engines.len()
                                    + remaining_external_non_wiki
                                    < 2));
                    ready = reached || cannot_reach_two;
                }
                if ready {
                    let now = Instant::now();
                    let soft_at = started + SCIENCE_SOFT_WAIT;
                    if science_answered || science_remaining == 0 || now >= soft_at {
                        // Trim grace tail once >=3 distinct external engines already answered.
                        let effective_grace = if eligibility.external_non_wiki_engines.len() >= 3 {
                            grace.min(Duration::from_millis(350))
                        } else {
                            grace
                        };
                        cutoff = cutoff.min(now + effective_grace);
                        armed = true;
                    } else {
                        cutoff = cutoff.min(soft_at);
                    }
                }
            }
            start_official(&outcome);
            done[index] = Some(outcome);
        }
        done.into_iter()
            .enumerate()
            .map(|(index, outcome)| {
                outcome.unwrap_or_else(|| EngineOutcome {
                    engine: engines[index].name().to_string(),
                    weight: engines[index].weight(),
                    items: Err(FailureKind::Timeout),
                    elapsed: Duration::ZERO,
                    suspended: false,
                    reason: None,
                })
            })
            .collect()
    }

    /// Start engines tier by tier and stop once enough results were collected.
    ///
    /// SearXNG issue #6825: querying every engine at once is what makes many
    /// engines suspend together. The staged strategy starts a smaller tier,
    /// checks whether the results are already enough and only then continues.
    async fn run_staged(
        &self,
        engines: &[EngineHandle],
        request: &SearchRequest,
        deadline: Instant,
    ) -> Vec<EngineOutcome> {
        let tier = self.settings.search.staged_tier.max(1);
        // `engines` arrives already ranked best first by `search_inner`.
        let mut outcomes = Vec::new();
        let mut eligibility = Eligibility::default();
        for chunk in engines.chunks(tier) {
            if Instant::now() >= deadline {
                break;
            }
            let tier_outcomes = futures::future::join_all(
                chunk
                    .iter()
                    .map(|engine| self.run_engine_catching(engine, request, deadline)),
            )
            .await;
            let enough = tier_outcomes.iter().any(|outcome| {
                eligibility.observe(
                    outcome,
                    request,
                    self.settings.search.staged_min_results,
                    false,
                )
            });
            outcomes.extend(tier_outcomes);
            if enough {
                break;
            }
        }
        outcomes
    }

    /// Run a site-scoped search when the site named in the query is missing
    /// from the first pass, and splice its best pages into the results.
    ///
    /// The second pass shares the original search's absolute deadline: when
    /// that budget is already spent, the first pass's results are returned
    /// as they are.
    async fn site_scoped_retry(
        &self,
        request: &SearchRequest,
        mut results: Vec<SearchResult>,
        deadline: Instant,
    ) -> Vec<SearchResult> {
        if !self.settings.search.site_scoped_retry || !request.is_general_search() {
            return results;
        }
        let now = Instant::now();
        if now >= deadline {
            return results;
        }
        let text = request.query.query_text();
        let Some(host) = crate::results::canonical_host_for_query(&text) else {
            return results;
        };
        let on_site = |result: &SearchResult| {
            crate::results::host_of(&result.url).is_some_and(|h| {
                h.strip_suffix(host)
                    .is_some_and(|prefix| prefix.is_empty() || prefix.ends_with('.'))
            })
        };
        // Only the top of the list matters: a docs page buried at rank 40 does
        // not answer the query, even if the site is technically present.
        let present = results
            .iter()
            .take(3)
            .filter(|result| on_site(result))
            .count();
        if present >= 2 {
            return results;
        }

        let scoped = format!("site:{host} {text}");
        let mut second = request.clone();
        second.query = request.query.with_query(&scoped);
        second.site_retry_done = true;
        // Restrict site-scoped retries to engines that honor `site:`, avoiding wasted
        // calls on encyclopedias/APIs that ignore the operator.
        const SITE_CAPABLE: &[&str] = &[
            "bing",
            "yahoo japan",
            "brave",
            "duckduckgo",
            "naver",
            "seznam",
            "yahoo",
            "qwant",
            "mojeek",
            "google",
            "serper",
            "tavily",
            "exa",
            "perplexity",
        ];
        let site_engines: Vec<String> = SITE_CAPABLE
            .iter()
            .filter(|&&name| {
                self.registry.get(name).is_some()
                    && self.states.is_available(name)
                    && !request
                        .disabled_engines
                        .iter()
                        .any(|d| d.eq_ignore_ascii_case(name))
            })
            .take(5)
            .map(|&name| name.to_string())
            .collect();
        if !site_engines.is_empty() {
            second.engines = site_engines;
        }
        if self.effective_mode(request) == SearchMode::LocalFirst {
            // The indexes were already found wanting; ask the engines too.
            second.mode = Some(SearchMode::Hybrid);
        }
        // Whatever is left of the original budget, capped tightly so retries stay fast.
        second.timeout_limit = Some((deadline - now).as_secs_f64().min(1.2));
        second.include_raw_content = false;
        second.max_results = None;
        let Ok(response) =
            tokio::time::timeout_at(deadline.into(), Box::pin(self.search(second))).await
        else {
            return results;
        };
        tracing::debug!(
            host,
            present,
            second_results = response.results.len(),
            "site-scoped second pass ran"
        );

        let reference = results.first().map(|result| result.score).unwrap_or(1.0);
        let discount_scale = if reference <= 0.0 {
            reference.abs().max(1.0)
        } else {
            reference.abs()
        };
        let terms = crate::results::query_terms(&text);
        // Pick the pages of this site that best match the original query, not
        // merely the ones the scoped pass happened to rank first.
        let mut candidates: Vec<_> = response
            .results
            .into_iter()
            .filter(on_site)
            .map(|candidate| {
                (
                    crate::results::relevance_score(&candidate, &terms),
                    candidate,
                )
            })
            .collect();
        candidates.sort_by(|(a, _), (b, _)| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal));
        let mut added = 0usize;
        let mut updated = false;
        let mut by_key: std::collections::HashMap<String, usize> = results
            .iter()
            .enumerate()
            .map(|(index, result)| (crate::results::dedup_key(&result.url), index))
            .collect();
        for (_, candidate) in candidates {
            if added >= 3 {
                break;
            }
            let key = crate::results::dedup_key(&candidate.url);
            if let Some(index) = by_key.get(&key).copied() {
                let score = reference - 0.05 * discount_scale;
                let existing = &mut results[index];
                if score > existing.score {
                    updated |= promote(existing, score);
                }
                existing.merge_provenance(candidate);
                continue;
            }
            let mut promoted = candidate;
            let discount = 0.05 + 0.10 * added as f64;
            if !promote(&mut promoted, reference - discount * discount_scale) {
                continue;
            }
            by_key.insert(key, results.len());
            results.push(promoted);
            added += 1;
        }
        if added > 0 || updated {
            tracing::debug!(
                host,
                added,
                updated,
                "site-scoped second pass changed ranking"
            );
            results.sort_by(|a, b| {
                b.score
                    .partial_cmp(&a.score)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
        }
        results
    }

    /// Re-rank the top results by cosine similarity between the query and each
    /// result's title + snippet, using an OpenAI-compatible embeddings endpoint.
    ///
    /// Returns the input unchanged when the endpoint fails (degrades to the
    /// position + relevance ranking).
    async fn rerank_by_embedding(
        &self,
        query: &Query,
        mut results: Vec<SearchResult>,
        deadline: Instant,
    ) -> Vec<SearchResult> {
        let settings = &self.settings.search;
        let topk = results.len().min(settings.embedding_topk);
        if topk < 2 || deadline.saturating_duration_since(Instant::now()).is_zero() {
            return results;
        }
        let e5 = settings.embedding_model.to_ascii_lowercase().contains("e5");
        let query_text = query.query_text();
        let mut texts = vec![if e5 && !query_text.starts_with("query: ") {
            format!("query: {query_text}")
        } else {
            query_text
        }];
        for result in &results[..topk] {
            let snippet: String = result.content.chars().take(240).collect();
            let hint = url_semantic_hint(&result.url);
            let doc = if hint.is_empty() {
                format!("{} {snippet}", result.title)
            } else {
                format!("{} {snippet} ({hint})", result.title)
            };
            texts.push(if e5 && !doc.starts_with("passage: ") {
                format!("passage: {doc}")
            } else {
                doc
            });
        }
        let vectors = match self.embed(&texts, deadline).await {
            Ok(vectors) if vectors.len() == texts.len() => vectors,
            Ok(_) | Err(_) => {
                tracing::warn!("embedding re-ranking skipped (bad response)");
                return results;
            }
        };
        let query_vec = &vectors[0];
        for (index, result) in results.iter_mut().take(topk).enumerate() {
            let cosine = dot(query_vec, &vectors[index + 1]);
            let lift = settings.embedding_weight * cosine;
            let score = result.score + lift;
            if !score.is_finite() {
                continue;
            }
            result.score = score;
            if let Some(breakdown) = &mut result.score_breakdown {
                breakdown.embedding += lift;
            }
        }
        results[..topk].sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        results
    }

    /// Blend the embeddings cosine into the BM25 order of local index hits.
    ///
    /// The merge keeps only the position of a hit, not its BM25 score, so this
    /// is the last point where a local-index hit can carry a semantic score.
    /// It runs only when an embeddings endpoint is configured; without one
    /// nothing is requested and the hits keep the BM25 order.
    async fn blend_index_hits(&self, query: &Query, hits: &mut [Hit], deadline: Instant) {
        let settings = &self.settings.search;
        let topk = hits.len().min(settings.embedding_topk);
        if settings.embedding_url.is_empty()
            || topk == 0
            || hits.iter().any(|hit| hit.semantic.is_some())
            || deadline.saturating_duration_since(Instant::now()).is_zero()
        {
            return;
        }
        let e5 = settings.embedding_model.to_ascii_lowercase().contains("e5");
        let query_text = query.query_text();
        let mut texts = Vec::with_capacity(topk + 1);
        texts.push(if e5 && !query_text.starts_with("query: ") {
            format!("query: {query_text}")
        } else {
            query_text
        });
        for hit in &hits[..topk] {
            let snippet: String = hit.snippet.chars().take(240).collect();
            let doc = format!("{} {snippet}", hit.title);
            texts.push(if e5 && !doc.starts_with("passage: ") {
                format!("passage: {doc}")
            } else {
                doc
            });
        }
        let vectors = match self.embed(&texts, deadline).await {
            Ok(vectors) if vectors.len() == texts.len() => vectors,
            Ok(_) | Err(_) => {
                tracing::warn!("local index embedding re-ranking skipped (bad response)");
                return;
            }
        };
        let query_vec = &vectors[0];
        for (index, hit) in hits.iter_mut().take(topk).enumerate() {
            let cosine = dot(query_vec, &vectors[index + 1]);
            hit.semantic = Some(cosine as f32);
            let lift = (settings.embedding_weight * cosine) as f32;
            if lift.is_finite() {
                hit.score += lift;
            }
        }
        hits[..topk].sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
    }

    /// Reorder the first local index hits with a cross-encoder.
    ///
    /// The model reads query and page together, so it separates sibling pages
    /// that embeddings place side by side. Any failure keeps the given order.
    async fn rerank_index_hits(&self, query: &Query, hits: &mut [Hit], deadline: Instant) {
        let settings = &self.settings.search;
        let topk = hits.len().min(settings.rerank_topk);
        let remaining = deadline.saturating_duration_since(Instant::now());
        if settings.rerank_url.is_empty() || topk < 2 || remaining.is_zero() {
            return;
        }
        let documents: Vec<String> = hits[..topk]
            .iter()
            .map(|hit| {
                let text = format!("{}\n{}", hit.title, hit.snippet);
                text.chars().take(RERANK_CHARS).collect()
            })
            .collect();
        let request = self.request_rerank(query.query_text(), &documents);
        match tokio::time::timeout(remaining, request).await {
            Ok(Ok(relevance)) => apply_rerank(&mut hits[..topk], &relevance),
            Ok(Err(error)) => tracing::warn!(%error, "local index reranking skipped"),
            Err(_) => tracing::warn!("local index reranking timed out at the search deadline"),
        }
    }

    /// Reorders the top merged search results with the configured cross-encoder.
    ///
    /// Applies to external and hybrid searches alike when `search.rerank_url`
    /// is set, failing open to preserve the merged order on timeout or error.
    async fn rerank_merged_results(
        &self,
        query: &Query,
        mut results: Vec<SearchResult>,
        deadline: Instant,
    ) -> Vec<SearchResult> {
        let settings = &self.settings.search;
        let topk = results.len().min(settings.rerank_topk);
        let remaining = deadline.saturating_duration_since(Instant::now());
        if settings.rerank_url.is_empty() || topk < 2 || remaining.is_zero() {
            return results;
        }
        let documents: Vec<String> = results[..topk]
            .iter()
            .map(|result| {
                let hint = url_semantic_hint(&result.url);
                let text = if hint.is_empty() {
                    format!("{}\n{}", result.title, result.content)
                } else {
                    format!("{}\n{}\n{}", result.title, hint, result.content)
                };
                text.chars().take(RERANK_CHARS).collect()
            })
            .collect();
        let request = self.request_rerank(query.query_text(), &documents);
        let relevance = match tokio::time::timeout(remaining, request).await {
            Ok(Ok(scores)) => scores,
            Ok(Err(error)) => {
                tracing::warn!(%error, "merged result reranking skipped");
                return results;
            }
            Err(_) => {
                tracing::warn!("merged result reranking timed out at the search deadline");
                return results;
            }
        };
        let z_scores = standardized(&relevance);
        // Keep reranker lifts bounded so noisy bi-encoder z-scores break ties
        // without overriding authoritative official pages.
        let weight = settings.embedding_weight.clamp(0.5, 1.5);
        for (result, z) in results[..topk].iter_mut().zip(z_scores) {
            let lift = weight * z.clamp(-2.0, 2.0);
            let score = result.score + lift;
            if !score.is_finite() {
                continue;
            }
            result.score = score;
            if let Some(breakdown) = &mut result.score_breakdown {
                breakdown.embedding += lift;
            }
        }
        results[..topk].sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        results
    }

    fn embed_client(&self) -> Result<&reqwest::Client, String> {
        self.embed_client
            .get_or_init(|| {
                reqwest::Client::builder()
                    .redirect(reqwest::redirect::Policy::none())
                    .timeout(Duration::from_secs(15))
                    .build()
                    .map_err(|error| error.to_string())
            })
            .as_ref()
            .map_err(Clone::clone)
    }

    async fn request_rerank(
        &self,
        query: String,
        documents: &[String],
    ) -> Result<Vec<f64>, String> {
        let base = self.settings.search.rerank_url.trim_end_matches('/');
        let url = if base.ends_with("/rerank") {
            base.to_string()
        } else if base.ends_with("/v1") {
            format!("{base}/rerank")
        } else {
            format!("{base}/v1/rerank")
        };
        let mut response = self
            .embed_client()?
            .post(&url)
            .json(&serde_json::json!({
                "model": self.settings.search.rerank_model,
                "query": query,
                "documents": documents,
            }))
            .send()
            .await
            .map_err(|error| error.without_url().to_string())?;
        if !response.status().is_success() {
            return Err(format!("rerank http {}", response.status().as_u16()));
        }
        let bytes = read_capped_body(&mut response, 1024 * 1024)
            .await
            .map_err(|_| "rerank response could not be read".to_string())?;
        let payload: serde_json::Value =
            serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
        rerank_scores(&payload, documents.len())
            .ok_or_else(|| "rerank response does not score every document once".to_string())
    }

    /// Ask the embeddings endpoint for one vector per input text, bounded by `deadline`.
    async fn embed(&self, texts: &[String], deadline: Instant) -> Result<Vec<Vec<f32>>, String> {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err("embedding skipped: search deadline exceeded".into());
        }
        tokio::time::timeout(remaining, self.embed_inner(texts))
            .await
            .map_err(|_| "embedding timed out at search deadline".to_string())?
    }

    async fn embed_inner(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, String> {
        let base = self.settings.search.embedding_url.trim_end_matches('/');
        let url = if base.ends_with("/embeddings") {
            base.to_string()
        } else if base.ends_with("/v1") {
            format!("{base}/embeddings")
        } else {
            format!("{base}/v1/embeddings")
        };
        let body = serde_json::json!({
            "model": self.settings.search.embedding_model,
            "input": texts,
        });
        let mut response = self
            .embed_client()?
            .post(&url)
            .json(&body)
            .send()
            .await
            .map_err(|error| error.to_string())?;
        let status = response.status();
        if !status.is_success() {
            return Err(format!("embeddings http {}", status.as_u16()));
        }
        let bytes = read_capped_body(&mut response, 16 * 1024 * 1024)
            .await
            .map_err(|error| match error {
                CappedReadError::Transport(error) => error.to_string(),
                CappedReadError::TooLarge => "embeddings response too large".to_string(),
            })?;
        let payload: serde_json::Value =
            serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
        let mut data = payload
            .get("data")
            .and_then(|value| value.as_array())
            .cloned()
            .ok_or_else(|| "embeddings: missing data".to_string())?;
        data.sort_by_key(|item| item.get("index").and_then(|v| v.as_u64()).unwrap_or(0));
        data.iter()
            .map(|item| {
                item.get("embedding")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_f64())
                            .map(|v| v as f32)
                            .collect()
                    })
                    .ok_or_else(|| "embeddings: missing vector".to_string())
            })
            .collect()
    }

    #[cfg(test)]
    async fn attach_raw_content(
        &self,
        results: &mut [SearchResult],
        language: &crate::fetch::AcceptLanguage,
        deadline: Instant,
    ) {
        self.attach_raw_content_for_query(results, "", language, deadline)
            .await;
    }

    async fn attach_raw_content_for_query(
        &self,
        results: &mut [SearchResult],
        query_text: &str,
        language: &crate::fetch::AcceptLanguage,
        deadline: Instant,
    ) {
        // Every fetched body is buffered, so the fan-out stays small even
        // when a settings file asks for an unbounded page count.
        let limit = self
            .settings
            .search
            .raw_content_limit
            .clamp(1, MAX_RAW_CONTENT_LIMIT);
        let count = results.len().min(limit);
        let texts = futures::future::join_all(
            results
                .iter()
                .take(count)
                .map(|result| self.page_text(&result.url, language, deadline)),
        )
        .await;
        for (result, (page, error)) in results.iter_mut().zip(texts) {
            match (page, error) {
                (Some(page), _) => {
                    let text = page.text.to_string();
                    if !query_text.trim().is_empty() {
                        result.highlights =
                            crate::content::extract_highlights(&text, query_text, 3, 400);
                    }
                    result.raw_content = Some(text);
                    result.raw_content_truncated = Some(page.source_truncated);
                    result.raw_content_status =
                        Some(page.status.unwrap_or_else(|| "ok".to_string()));
                    result.raw_content_error = page.error;
                }
                (None, Some(error)) => {
                    result.raw_content_status =
                        Some(crate::fetch::classify_fetch_error(&error).to_string());
                    result.raw_content_error = Some(error);
                }
                (None, None) => {
                    result.raw_content_status = Some("unknown".into());
                }
            }
        }
        for result in results.iter_mut().skip(count) {
            result.raw_content_status = Some("not_requested".into());
        }
    }

    /// Optional page reads use the same DNS, redirect, body and concurrency
    /// checks as MCP. Unchecked engine-response cache entries are not reused.
    /// Returns the extracted page or the reader's error so callers can report
    /// why a body is missing.
    async fn page_text(
        &self,
        url: &str,
        language: &crate::fetch::AcceptLanguage,
        deadline: Instant,
    ) -> (Option<crate::fetch::PageContent>, Option<String>) {
        match self
            .page_reader
            .read_before(
                url,
                self.settings.search.raw_content_chars.max(1),
                language,
                deadline,
            )
            .await
        {
            Ok(page) => (Some(page), None),
            Err(error) => {
                tracing::debug!(url, %error, "raw content unavailable");
                (None, Some(error))
            }
        }
    }

    /// Engine statistics for `/stats`.
    pub fn engine_snapshots(&self) -> Vec<EngineSnapshot> {
        self.states
            .snapshot_configured(&self.registry.names(), self.registry.failed())
    }
}

/// Extracts a short readable host + path hint for cross-lingual semantic reranking.
fn url_semantic_hint(url: &str) -> String {
    let Ok(parsed) = url::Url::parse(url) else {
        return String::new();
    };
    let host = parsed
        .host_str()
        .map(|h| h.strip_prefix("www.").unwrap_or(h))
        .unwrap_or_default();
    let decoded = percent_encoding::percent_decode_str(parsed.path()).decode_utf8_lossy();
    let trimmed = decoded
        .trim_end_matches('/')
        .strip_suffix(".html")
        .or_else(|| decoded.trim_end_matches('/').strip_suffix(".htm"))
        .unwrap_or(decoded.trim_end_matches('/'));
    let mut words = Vec::new();
    if !host.is_empty() {
        words.push(host.to_string());
    }
    for part in trimmed.split(['/', '-', '_', '.']) {
        let part = part.trim();
        if part.len() >= 2 {
            words.push(part.to_string());
            if words.len() >= 12 {
                break;
            }
        }
    }
    words.join(" ").chars().take(140).collect()
}

/// Applies a site-scoped score when its adjustment can represent it.
fn promote(result: &mut SearchResult, score: f64) -> bool {
    let lift = score - result.score;
    // Use the same rounded sum as the explanation.
    let recombined = result.score + lift;
    if !recombined.is_finite() || (recombined - score).abs() > 1e-9 {
        return false;
    }
    if let Some(breakdown) = &mut result.score_breakdown {
        breakdown.site_promotion += lift;
    }
    result.score = recombined;
    true
}

/// Reject a parsed response that looks fabricated or unrelated.
///
/// Upstream SearXNG issue #6358: a blocked upstream can answer with HTTP 200
/// and placeholder content that still parses. Dropping such an engine is
/// better than poisoning the merged result set.
fn check_quality(
    engine: &str,
    query: &crate::query::Query,
    items: Vec<crate::engine::EngineItem>,
) -> Result<Vec<crate::engine::EngineItem>, FailureKind> {
    if let Some(suspicion) = crate::quality::inspect(query, &items) {
        // Geocoders legitimately return multiple distinct features sharing a place name.
        if suspicion == crate::quality::Suspicion::Repeated
            && matches!(engine, "openstreetmap" | "photon")
            && mentions_query(query, &items)
        {
            return Ok(items);
        }
        tracing::warn!(
            %engine,
            reason = suspicion.reason(),
            "discarding a suspicious engine response"
        );
        return Err(FailureKind::Suspicious);
    }
    Ok(items)
}

/// Whether a result names a query term; a query without terms gives no signal.
fn mentions_query(query: &crate::query::Query, items: &[crate::engine::EngineItem]) -> bool {
    let terms = crate::results::query_terms(&query.query_text());
    terms.is_empty()
        || items.iter().any(|item| {
            let crate::engine::EngineItem::Result(result) = item else {
                return false;
            };
            // The licence credit would match terms such as "map" on any result.
            let content = result.content.split(" · © ").next().unwrap_or_default();
            let text = format!("{} {content}", result.title);
            let text = crate::localindex::tokenizer::fold_width(&text).to_lowercase();
            terms.iter().any(|term| text.contains(term.as_str()))
        })
}

/// Longest snippet quoted in a synthesized answer, in characters.
const MAX_ANSWER_CHARS: usize = 300;

/// Builds an answer from arithmetic or from a dictionary or map top hit.
fn instant_answer(query: &str, results: &[SearchResult], calculator: bool) -> Option<String> {
    if calculator && let Some(answer) = arithmetic_answer(query) {
        return Some(answer);
    }
    let top = results.first()?;
    let from = |name: &str| top.engine == name || top.engines.iter().any(|engine| engine == name);
    let geocoder = from("openstreetmap") || from("photon");
    if !geocoder && !from("wiktionary") {
        return None;
    }
    let content = top.content.split_whitespace().collect::<Vec<_>>().join(" ");
    if content.is_empty() {
        return None;
    }
    // The data licence credit must survive truncation.
    let (body, credit) = match content.find(" · © ") {
        Some(at) => content.split_at(at),
        None => (content.as_str(), ""),
    };
    let body = match body.char_indices().nth(MAX_ANSWER_CHARS) {
        Some((end, _)) => format!("{}…", body[..end].trim_end()),
        None => body.to_owned(),
    };
    let title = top.title.trim();
    if title.is_empty() || body.starts_with(title) {
        Some(format!("{body}{credit}"))
    } else {
        Some(format!("{title}: {body}{credit}"))
    }
}

/// Splits a query into its displayed form and the evaluator's ASCII syntax.
fn arithmetic_input(query: &str) -> (&str, String) {
    let shown = query.trim().trim_end_matches(['=', '＝', '?', '？']).trim();
    let expression = crate::localindex::tokenizer::fold_width(shown)
        .replace('×', "*")
        .replace('÷', "/")
        .replace('−', "-");
    (shown, expression.trim().to_string())
}

/// Whether unspaced `-` or `/` spell a date, range or idiom such as "24/7".
fn is_bare_label(query: &str) -> bool {
    let (shown, expression) = arithmetic_input(query);
    !shown.contains('÷')
        && expression
            .chars()
            .all(|c| c.is_ascii_digit() || "-/.".contains(c))
        && expression.trim_start_matches('-').contains(['-', '/'])
}

/// Solves a bare expression, also accepting `×`, `÷` and full-width input.
fn arithmetic_answer(query: &str) -> Option<String> {
    let (shown, expression) = arithmetic_input(query);
    let expression = expression.as_str();
    if !expression
        .chars()
        .all(|c| c.is_ascii_digit() || " +-*/^%().".contains(c))
    {
        return None;
    }
    let mut operand_before = false;
    let mut binary = false;
    for c in expression.chars().filter(|c| *c != ' ') {
        binary |= operand_before && "+-*/^%".contains(c);
        operand_before = c.is_ascii_digit() || c == '.' || c == ')';
    }
    if !binary || is_bare_label(query) {
        return None;
    }
    let value = crate::plugins::builtin::evaluate(expression)?;
    let value = if value.fract() == 0.0 && value.abs() < 1e15 {
        format!("{}", value as i64)
    } else {
        format!("{value}")
    };
    Some(format!("{shown} = {value}"))
}

/// `[{"answer": "..."}]`, the shape upstream uses for answers.
pub(crate) fn serialize_answers<S>(answers: &[String], serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    use serde::Serialize;
    #[derive(Serialize)]
    struct Answer<'a> {
        answer: &'a str,
    }
    serializer.collect_seq(answers.iter().map(|answer| Answer { answer }))
}

/// `[[engine, "Translated error"]]`, the shape upstream uses.
/// The label shown for an engine that did not answer (JSON, feeds and HTML).
pub fn unresponsive_text(error_type: &str, suspended: bool) -> String {
    let mut text = match error_type {
        "timeout" => "Timeout".to_string(),
        "access denied" => "Access denied".to_string(),
        "captcha" => "CAPTCHA".to_string(),
        "too many requests" => "Too many requests".to_string(),
        "http error" => "HTTP error".to_string(),
        "parsing error" => "Parsing error".to_string(),
        "suspended" => "Suspended".to_string(),
        "resting" => "Resting: no results lately".to_string(),
        "circuit open" => "Circuit open: skipped after repeated failures".to_string(),
        "circuit half-open" => "Circuit half-open: trial in progress".to_string(),
        "engine panicked" => "Engine panicked".to_string(),
        _ => "Unexpected error".to_string(),
    };
    // A resting engine and an open circuit already say why they are out of
    // the rotation; prefixing "Suspended:" would only repeat that.
    let explains_itself = error_type == "resting" || error_type.starts_with("circuit ");
    if suspended && !explains_itself && text != "Suspended" {
        text = format!("Suspended: {text}");
    }
    text
}

pub(crate) fn serialize_unresponsive<S>(
    engines: &[UnresponsiveEngine],
    serializer: S,
) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    use serde::Serialize;
    let mut pairs: Vec<(&str, String)> = engines
        .iter()
        .map(|engine| {
            let text = unresponsive_text(&engine.error_type, engine.suspended);
            (engine.engine.as_str(), text)
        })
        .collect();
    pairs.sort();
    pairs.serialize(serializer)
}

/// Cosine similarity of two equally sized vectors.
/// Characters of title and excerpt sent to the reranker per page.
const RERANK_CHARS: usize = 900;

/// One finite relevance score per document, in document order.
fn rerank_scores(payload: &serde_json::Value, count: usize) -> Option<Vec<f64>> {
    let mut scores = vec![None; count];
    for item in payload.get("results")?.as_array()? {
        let index = usize::try_from(item.get("index")?.as_u64()?).ok()?;
        let score = item.get("relevance_score")?.as_f64()?;
        let slot = scores.get_mut(index)?;
        if slot.is_some() || !score.is_finite() {
            return None;
        }
        *slot = Some(score);
    }
    scores.into_iter().collect()
}

/// Rescales values to mean 0 and deviation 1; equal values all become 0.
fn standardized(values: &[f64]) -> Vec<f64> {
    let count = values.len().max(1) as f64;
    let mean = values.iter().sum::<f64>() / count;
    let deviation = (values.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / count).sqrt();
    values
        .iter()
        .map(|value| {
            if deviation > 0.0 {
                (value - mean) / deviation
            } else {
                0.0
            }
        })
        .collect()
}

/// Sorts hits by reranker score plus embedding similarity, equally weighted.
///
/// The two scales differ, so both are standardized within this one answer.
/// Scores move with the order: the best score stays on the first hit.
fn apply_rerank(hits: &mut [Hit], relevance: &[f64]) {
    let lowest = hits
        .iter()
        .filter_map(|hit| hit.semantic)
        .fold(f32::INFINITY, f32::min);
    let similarity: Vec<f64> = hits
        .iter()
        .map(|hit| hit.semantic.unwrap_or(lowest))
        .map(|value| {
            if value.is_finite() {
                f64::from(value)
            } else {
                0.0
            }
        })
        .collect();
    let mut order: Vec<(f64, Hit)> = standardized(relevance)
        .into_iter()
        .zip(standardized(&similarity))
        .zip(hits.iter())
        .map(|((relevance, similarity), hit)| (relevance + similarity, hit.clone()))
        .collect();
    order.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut scores: Vec<f32> = hits.iter().map(|hit| hit.score).collect();
    scores.sort_by(|a, b| b.total_cmp(a));
    for ((slot, (_, hit)), score) in hits.iter_mut().zip(order).zip(scores) {
        *slot = hit;
        slot.score = score;
    }
}

fn dot(a: &[f32], b: &[f32]) -> f64 {
    if a.is_empty() || a.len() != b.len() {
        return 0.0;
    }
    let mut dot = 0.0f64;
    let mut norm_a = 0.0f64;
    let mut norm_b = 0.0f64;
    for (x, y) in a.iter().zip(b) {
        let x = *x as f64;
        let y = *y as f64;
        dot += x * y;
        norm_a += x * x;
        norm_b += y * y;
    }
    if norm_a == 0.0 || norm_b == 0.0 {
        0.0
    } else {
        let cosine = dot / (norm_a.sqrt() * norm_b.sqrt());
        if cosine.is_finite() {
            cosine.clamp(-1.0, 1.0)
        } else {
            0.0
        }
    }
}

fn failure_kind_from_error_type(error_type: &str) -> FailureKind {
    match error_type {
        "timeout" => FailureKind::Timeout,
        "access denied" => FailureKind::AccessDenied,
        "captcha" => FailureKind::Captcha,
        "too many requests" => FailureKind::TooManyRequests,
        "http error" => FailureKind::Http,
        "parsing error" => FailureKind::Parse,
        "suspicious response" => FailureKind::Suspicious,
        "resting" => FailureKind::Resting,
        _ => FailureKind::Other,
    }
}

/// Collects both lookup paths in a fixed order under one shared deadline.
async fn collect_official_sites(
    lookups: [tokio::task::JoinSet<Vec<SearchResult>>; 2],
    deadline: Instant,
    wait: Duration,
) -> Option<Vec<EngineItem>> {
    let now = Instant::now();
    let expires = now + wait.min(deadline.saturating_duration_since(now));
    let mut items = None;
    for mut tasks in lookups {
        if tasks.is_empty() {
            continue;
        }
        if let Ok(Some(Ok(found))) =
            tokio::time::timeout_at(expires.into(), tasks.join_next()).await
        {
            items
                .get_or_insert_with(Vec::new)
                .extend(found.into_iter().map(EngineItem::Result));
        }
    }
    items
}

/// The answers that are ready by `deadline`; instant ones always are.
async fn answers_before(
    deadline: Instant,
    answers: impl Future<Output = Vec<String>>,
) -> Vec<String> {
    tokio::time::timeout_at(deadline.into(), answers)
        .await
        .unwrap_or_default()
}

fn any_concept(lower: &str, terms: &[&str]) -> bool {
    terms
        .iter()
        .any(|term| crate::query::contains_concept(lower, term))
}

fn is_technical_query(understanding: &QueryUnderstanding, lower: &str, academic: bool) -> bool {
    // Names like "AlphaFold" look like code identifiers, so papers need explicit dev tokens.
    let code_intent = !academic
        && understanding.intent == SearchIntent::CodeTechnical
        && understanding.has_strong_intent();
    if code_intent || lower.contains("::") || lower.contains("->") || lower.contains("=>") {
        return true;
    }
    const TECH_TERMS: &[&str] = &[
        "rust",
        "cargo",
        "crates",
        "crates.io",
        "rustc",
        "rustup",
        "tokio",
        "serde",
        "axum",
        "actix",
        "python",
        "pytest",
        "django",
        "flask",
        "fastapi",
        "pandas",
        "pytorch",
        "numpy",
        "pip",
        "uv",
        "typescript",
        "javascript",
        "js",
        "ts",
        "node",
        "nodejs",
        "node.js",
        "npm",
        "pnpm",
        "yarn",
        "bun",
        "deno",
        "react",
        "nextjs",
        "next.js",
        "vue",
        "svelte",
        "angular",
        "vite",
        "webpack",
        "golang",
        "java",
        "kotlin",
        "swift",
        "cpp",
        "c++",
        "csharp",
        "c#",
        "ruby",
        "rails",
        "php",
        "laravel",
        "elixir",
        "haskell",
        "scala",
        "zig",
        "sql",
        "postgres",
        "postgresql",
        "sqlite",
        "mysql",
        "redis",
        "mongodb",
        "docker",
        "dockerfile",
        "kubernetes",
        "k8s",
        "kubectl",
        "helm",
        "git",
        "github",
        "gitlab",
        "linux",
        "ubuntu",
        "debian",
        "systemd",
        "nginx",
        "caddy",
        "bash",
        "zsh",
        "ssh",
        "http",
        "https",
        "grpc",
        "graphql",
        "json",
        "toml",
        "yaml",
        "wasm",
        "webassembly",
        "llvm",
        "gcc",
        "clang",
        "cmake",
        "async",
        "await",
        "mutex",
        "trait",
        "regex",
        "cli",
        "docs",
        "documentation",
        "api",
        "sdk",
        "error",
        "errors",
        "exception",
        "traceback",
        "debug",
        "compiler",
        "compile",
        "css",
        "html",
        "dom",
        "cors",
        "oauth",
        "jwt",
        "tls",
        "ssl",
        "dns",
        "tcp",
        "udp",
        "mdn",
        "stackoverflow",
        "hackernews",
    ];
    if any_concept(lower, TECH_TERMS) {
        return true;
    }
    const GO_CONTEXT: &[&str] = &[
        "mod",
        "test",
        "goroutine",
        "struct",
        "interface",
        "channel",
        "slice",
        "defer",
        "package",
        "module",
        "server",
        "concurrency",
        "runtime",
        "syntax",
        "build",
        "install",
        "fmt",
        "vet",
        "tutorial",
    ];
    any_concept(lower, &["go"]) && any_concept(lower, GO_CONTEXT)
}

fn is_rust_cargo_query(lower: &str) -> bool {
    any_concept(
        lower,
        &[
            "rust",
            "cargo",
            "crate",
            "crates",
            "crates.io",
            "rustc",
            "rustup",
            "tokio",
            "serde",
            "axum",
            "clippy",
            "rustdoc",
        ],
    )
}

fn is_js_ts_node_query(lower: &str) -> bool {
    any_concept(
        lower,
        &[
            "js",
            "ts",
            "javascript",
            "typescript",
            "node",
            "nodejs",
            "node.js",
            "npm",
            "pnpm",
            "yarn",
            "bun",
            "deno",
            "react",
            "nextjs",
            "next.js",
            "vue",
            "svelte",
            "angular",
            "vite",
            "webpack",
            "eslint",
            "tsconfig",
        ],
    )
}

/// Genre sources a general query asks for by an explicit cue.
fn genre_engines(lower: &str, technical: bool, academic: bool) -> Vec<&'static str> {
    let words: Vec<&str> = lower
        .split_whitespace()
        .map(|word| {
            word.trim_matches(|c: char| !(c.is_alphanumeric() || matches!(c, '#' | '+' | '.')))
                .trim_end_matches('.')
        })
        .filter(|word| !word.is_empty())
        .collect();
    let has = |terms: &[&str]| any_concept(lower, terms);
    let word_ends = |suffixes: &[&str]| {
        words
            .iter()
            .any(|word| suffixes.iter().any(|suffix| word.ends_with(suffix)))
    };
    // A trailing cue ("paris map") counts unless the word before changes its sense.
    let trails = |cues: &[&str], unless: &[&str]| match words.as_slice() {
        [.., before, last] => cues.contains(last) && !unless.contains(before),
        _ => false,
    };
    let everyday = !technical && !academic;
    let mut found: Vec<&'static str> = Vec::new();
    let mut add = |names: &[&'static str]| {
        for &name in names {
            if !found.contains(&name) {
                found.push(name);
            }
        }
    };

    if has(&["ruby", "rubygems", "rails", "gemfile", "gem install"]) {
        add(&["rubygems"]);
    }
    if has(&[
        "php",
        "laravel",
        "symfony",
        "packagist",
        "composer require",
        "composer install",
        "composer.json",
        "composer package",
    ]) {
        add(&["packagist"]);
    }
    // "phoenix" alone is a city, so it needs a framework word.
    if has(&[
        "elixir",
        "erlang",
        "hex.pm",
        "phoenix liveview",
        "phoenix framework",
    ]) {
        add(&["hex"]);
    }
    if has(&["flutter", "pubspec", "pub.dev", "dartlang"])
        || (has(&["dart"])
            && has(&[
                "package", "library", "async", "future", "stream", "class", "null", "sdk",
            ]))
    {
        add(&["pub.dev"]);
    }
    if has(&[
        "nuget", "dotnet", ".net", "c#", "csharp", "aspnet", "asp.net",
    ]) {
        add(&["nuget"]);
    }
    // Bare "apt", "rpm", "pacman" and "nix" have everyday meanings.
    if has(&[
        "repology",
        "apt-get",
        "apt install",
        "apt package",
        "apt repository",
        "pacman -s",
        "pacman -syu",
        "pacman install",
        "pacman package",
        "aur",
        "rpm package",
        "rpm install",
        "flatpak",
        "nixpkgs",
        "nix package",
        "brew install",
        "homebrew formula",
        "homebrew package",
        "homebrew cask",
    ]) {
        add(&["repology"]);
    }
    if everyday
        && !has(&["high definition", "standard definition"])
        && (has(&[
            "definition",
            "meaning",
            "etymology",
            "synonym",
            "synonyms",
            "antonym",
            "意味",
            "語源",
            "読み方",
            "辞書",
        ]) || word_ends(&["とは"]))
    {
        add(&["wiktionary"]);
    }
    const NOT_PLACE_MAPS: &[&str] = &[
        "hash", "source", "site", "mind", "road", "heat", "bit", "tile", "texture", "key",
        "keyboard", "memory", "tree", "concept", "value", "priority", "flat", "weather",
    ];
    if everyday
        && (has(&[
            "travel guide",
            "map of",
            "directions to",
            "coordinates of",
            "観光",
            "地図",
            "へのアクセス",
        ]) || trails(
            &["map", "maps", "coordinates", "directions"],
            NOT_PLACE_MAPS,
        ) || words.contains(&"アクセス")
            || word_ends(&["美術館", "博物館", "資料館", "図書館"]))
    {
        add(&["openstreetmap", "photon", "wikivoyage"]);
    }
    if everyday && has(&["weather", "temperature in", "forecast for", "天気", "気温"]) {
        add(&["open_meteo"]);
    }
    if (has(&["news", "ニュース", "速報"]) && !has(&["hacker news"]))
        || (everyday && has(&["latest", "breaking news", "最新"]))
    {
        add(&["wikinews"]);
    }
    if everyday {
        if (has(&["book", "books", "isbn", "novel", "author", "literature"])
            && !has(&["book a", "book an"]))
            || has(&["書籍", "著者", "文献"])
        {
            add(&["ndl search", "wikisource", "wikibooks"]);
        }
        if (has(&["quote", "quotes"]) && !has(&["stock quote", "insurance quote"]))
            || has(&["名言"])
        {
            add(&["wikiquote"]);
        }
        if has(&["history of", "歴史"])
            || trails(
                &["history"],
                &["browser", "search", "command", "chat", "watch"],
            )
        {
            add(&["wikisource", "wikibooks"]);
        }
    }
    if !technical
        && (has(&[
            "species",
            "genus",
            "taxonomy",
            "flora",
            "fauna",
            "scientific name",
            "学名",
            "生物分類",
        ]) || words.iter().any(|word| matches!(*word, "生物" | "分類")))
    {
        add(&["wikispecies", "europepmc"]);
    }
    if !technical {
        if has(&[
            "painting",
            "paintings",
            "artwork",
            "artworks",
            "sculpture",
            "sculptures",
            "絵画",
        ]) || word_ends(&["美術"])
        {
            add(&["artic", "openverse", "wikicommons"]);
        }
        if has(&["icon", "icons", "svg", "アイコン"]) {
            add(&["iconify"]);
        }
    }
    found
}

/// Drops cue words a source would otherwise require in every match.
fn genre_query_parts(engine: &str, parts: &[String]) -> Option<Vec<String>> {
    const PACKAGE: &[&str] = &["package", "packages", "library", "install"];
    let (cues, extra): (&[&str], &[&str]) = match engine {
        "pkg_go_dev" => (
            &["go", "golang", "doc", "docs", "documentation", "stdlib"],
            PACKAGE,
        ),
        "pypi" => (&["python", "python3", "pip", "pypi", "wheel"], PACKAGE),
        "crates.io" | "lib_rs" => (
            &["rust", "rustlang", "cargo", "crate", "crates", "crates.io"],
            PACKAGE,
        ),
        "docker hub" => (
            &[
                "docker",
                "dockerhub",
                "hub",
                "image",
                "images",
                "container",
                "official",
            ],
            &[],
        ),
        "github" => (
            &[
                "github",
                "repo",
                "repository",
                "source",
                "code",
                "リポジトリ",
                "ソースコード",
                "깃허브",
                "저장소",
            ],
            &[],
        ),
        "rubygems" => (&["ruby", "gem", "gems", "rubygems", "gemfile"], PACKAGE),
        "packagist" => (
            &["php", "composer", "composer.json", "packagist", "require"],
            PACKAGE,
        ),
        "hex" => (&["elixir", "erlang", "hex.pm"], PACKAGE),
        "nuget" => (&["nuget", "dotnet", ".net", "c#", "csharp"], PACKAGE),
        "repology" => (
            &[
                "repology",
                "apt",
                "apt-get",
                "pacman",
                "-s",
                "-syu",
                "aur",
                "rpm",
                "flatpak",
                "nix",
                "nixpkgs",
                "brew",
                "homebrew",
                "formula",
                "cask",
                "repository",
            ],
            PACKAGE,
        ),
        "wiktionary" => (
            &[
                "definition",
                "define",
                "meaning",
                "etymology",
                "synonym",
                "synonyms",
                "antonym",
                "意味",
                "語源",
                "読み方",
                "辞書",
            ],
            &[],
        ),
        "openstreetmap" | "photon" | "wikivoyage" => (
            &[
                "map",
                "maps",
                "coordinates",
                "directions",
                "travel",
                "guide",
                "地図",
                "アクセス",
                "観光",
            ],
            &[],
        ),
        "wikinews" | "google news" | "bing news" => (
            &["news", "breaking", "latest", "ニュース", "最新", "速報"],
            &[],
        ),
        "wikisource" | "wikibooks" => (&["book", "books", "isbn", "novel", "書籍"], &[]),
        "wikiquote" => (&["quote", "quotes", "名言"], &[]),
        "wikispecies" => (
            &[
                "species",
                "genus",
                "taxonomy",
                "scientific",
                "name",
                "学名",
                "分類",
            ],
            &[],
        ),
        "artic" | "openverse" | "wikicommons" => (
            &["painting", "paintings", "artwork", "artworks", "絵画"],
            &[],
        ),
        "iconify" => (&["icon", "icons", "svg", "アイコン"], &[]),
        _ => return None,
    };
    const CONNECTORS: &[&str] = &["of", "for", "in", "to", "the", "a", "an", "の"];
    let mut kept: Vec<String> = parts
        .iter()
        .filter_map(|part| {
            let lower = part.to_lowercase();
            let is_cue = |word: &str| cues.contains(&word) || extra.contains(&word);
            if is_cue(&lower) {
                return None;
            }
            // Japanese attaches the cue: "侘寂とは", "京都の地図".
            let stem = cues
                .iter()
                .filter(|cue| !cue.is_ascii())
                .chain(std::iter::once(&"とは"))
                .find_map(|cue| part.strip_suffix(cue))
                .map(|stem| stem.strip_suffix('の').unwrap_or(stem));
            match stem {
                Some("") => None,
                Some(stem) => Some(stem.to_string()),
                None => Some(part.clone()),
            }
        })
        .collect();
    let connector = |word: &String| CONNECTORS.contains(&word.to_lowercase().as_str());
    // Connectors are only left over when a neighbouring cue was removed.
    if kept.len() < parts.len() {
        while kept.first().is_some_and(connector) {
            kept.remove(0);
        }
        while kept.last().is_some_and(connector) {
            kept.pop();
        }
    }
    (!kept.is_empty() && kept != parts).then_some(kept)
}

fn is_academic_query(lower: &str) -> bool {
    const ACADEMIC_TERMS: &[&str] = &[
        "paper",
        "papers",
        "arxiv",
        "doi",
        "preprint",
        "citation",
        "citations",
        "survey",
        "theorem",
        "lemma",
        "transformer",
        "transformers",
        "llm",
        "llms",
        "language model",
        "language models",
        "machine learning",
        "deep learning",
        "reinforcement learning",
        "fine-tuning",
        "adaptation",
        "quantization",
        "neural",
        "diffusion",
        "genome",
        "genomic",
        "crispr",
        "protein",
        "proteomics",
        "molecular",
        "clinical",
        "epidemiology",
        "meta-analysis",
        "quantum",
        "pubmed",
        "medline",
        "biomedical",
        "molecular",
        "journal",
        "proceedings",
        "icml",
        "neurips",
        "iclr",
        "acl",
        "emnlp",
        "cvpr",
        "sigir",
        "ieee",
        "acm",
        "論文",
        "査読",
        "学会",
        "予稿",
        "抄録",
        "学術",
        "先行研究",
        "文献",
        "논문",
        "학회",
        "연구",
    ];
    any_concept(lower, ACADEMIC_TERMS) || lower.contains("doi:") || lower.contains("arxiv:")
}

/// How long an engine may run, given the whole-search deadline.
///
/// The engine's own timeout is the ceiling; the search deadline may cut it short.
/// Returns `None` when the deadline has already passed (do not run at all).
fn engine_budget(engine_timeout: Duration, deadline: Instant, now: Instant) -> Option<Duration> {
    let remaining = deadline.saturating_duration_since(now);
    if remaining.is_zero() {
        return None;
    }
    Some(engine_timeout.min(remaining))
}

/// An engine that answered within the latency EWMA usually answers within
/// this multiple of it; the engine's own timeout stays the ceiling.
const ADAPTIVE_TIMEOUT_FACTOR: f64 = 2.0;

/// Lower clamp of the adaptive per-engine timeout, so a fast engine is not
/// cut off before it can answer.
const MIN_ADAPTIVE_TIMEOUT: Duration = Duration::from_millis(500);

/// Adaptive per-engine timeout: the observed latency EWMA scaled by
/// [`ADAPTIVE_TIMEOUT_FACTOR`], clamped into `[MIN_ADAPTIVE_TIMEOUT,
/// engine_timeout]` (an engine timeout below the floor is its own floor),
/// and finally cut by the whole-search deadline through [`engine_budget`].
/// `ewma_secs == 0` (the engine never answered) keeps the engine's own
/// timeout. Returns `None` when the deadline has already passed.
fn adaptive_engine_budget(
    ewma_secs: f64,
    engine_timeout: Duration,
    deadline: Instant,
    now: Instant,
) -> Option<Duration> {
    let adaptive = if ewma_secs > 0.0 {
        Duration::try_from_secs_f64(ewma_secs * ADAPTIVE_TIMEOUT_FACTOR).unwrap_or(engine_timeout)
    } else {
        engine_timeout
    };
    let floor = MIN_ADAPTIVE_TIMEOUT.min(engine_timeout);
    engine_budget(adaptive.clamp(floor, engine_timeout), deadline, now)
}

#[cfg(test)]
mod orchestration_tests {
    use super::*;
    use crate::engine::{Engine, EngineError, EngineMeta, EngineRequest, EngineResponse};

    type ApplicabilityPredicate = Box<dyn Fn(&Query) -> bool + Send + Sync>;

    /// An engine that never touches the network: it either fails while
    /// building the request or returns synthetic results.
    struct FakeEngine {
        meta: EngineMeta,
        result_origin: &'static str,
        result_urls: Vec<&'static str>,
        results: usize,
        build_error: bool,
        /// Panic inside `build_request`, to exercise the isolation an engine
        /// on the inline path gets from `run_engine_catching`.
        panic_on_build: bool,
        /// `false` puts the engine on the network path, which is the path
        /// that runs without `spawn_blocking`'s JoinError isolation.
        offline: bool,
        queries: std::sync::Mutex<Vec<Query>>,
        applicable: Option<ApplicabilityPredicate>,
        /// How long the fake engine takes, to exercise the bounded wait.
        delay: Option<Duration>,
    }

    impl FakeEngine {
        fn build(name: &str, categories: &[&str], results: usize, build_error: bool) -> Arc<Self> {
            Self::build_with_predicate(name, categories, results, build_error, None)
        }

        fn build_with_predicate(
            name: &str,
            categories: &[&str],
            results: usize,
            build_error: bool,
            applicable: Option<ApplicabilityPredicate>,
        ) -> Arc<Self> {
            let config = crate::settings::EngineConfig::new(name, "fake", name, categories);
            let mut meta = EngineMeta::from_config(
                &config,
                crate::engine::EngineDefaults {
                    categories: &["general"],
                    shortcut: "fake",
                    ..Default::default()
                },
            );
            meta.categories = categories.iter().map(|c| (*c).to_string()).collect();
            std::sync::Arc::new(Self {
                meta,
                result_origin: "https://example.com",
                result_urls: Vec::new(),
                results,
                build_error,
                panic_on_build: false,
                offline: true,
                queries: std::sync::Mutex::new(Vec::new()),
                applicable,
                delay: None,
            })
        }

        /// An engine on the network path whose `build_request` panics.
        fn panicking(name: &str, categories: &[&str]) -> Arc<Self> {
            let mut engine = Self::build(name, categories, 0, false);
            {
                let inner = std::sync::Arc::get_mut(&mut engine).unwrap();
                inner.panic_on_build = true;
                inner.offline = false;
            }
            engine
        }
    }

    impl Engine for FakeEngine {
        fn meta(&self) -> &EngineMeta {
            &self.meta
        }
        fn is_applicable(&self, query: &Query) -> bool {
            self.applicable
                .as_ref()
                .map(|predicate| predicate(query))
                .unwrap_or(true)
        }
        fn is_offline(&self) -> bool {
            self.offline
        }
        fn search_offline(
            &self,
            query: &Query,
            pageno: u32,
        ) -> Result<Vec<EngineItem>, EngineError> {
            self.build_request(query, pageno)?;
            if let Some(delay) = self.delay {
                std::thread::sleep(delay);
            }
            self.parse(
                &EngineResponse::new(200, "https://fake.invalid/", Vec::new()),
                query,
            )
        }
        fn build_request(&self, query: &Query, _pageno: u32) -> Result<EngineRequest, EngineError> {
            self.queries.lock().unwrap().push(query.clone());
            if self.panic_on_build {
                panic!("{} exploded while building a request", self.meta.name);
            }
            if self.build_error {
                return Err(EngineError::Message("boom".into()));
            }
            if let Some(url) = &self.meta.base_url {
                return Ok(EngineRequest::get(url));
            }
            Ok(EngineRequest::get(format!(
                "https://fake.invalid/?q={}",
                crate::engine::util::encode(&query.query_text())
            )))
        }
        fn parse(
            &self,
            response: &EngineResponse,
            _query: &Query,
        ) -> Result<Vec<EngineItem>, EngineError> {
            match response.body.as_slice() {
                b"broken" => return Err(EngineError::Parse("invalid body".into())),
                b"captcha" => return Err(EngineError::Captcha),
                b"blocked" => return Err(EngineError::AccessDenied),
                _ => {}
            }
            if !self.result_urls.is_empty() {
                return Ok(self
                    .result_urls
                    .iter()
                    .enumerate()
                    .map(|(index, url)| {
                        EngineItem::Result(SearchResult::new(*url, format!("Result {index}")))
                    })
                    .collect());
            }
            Ok((0..self.results)
                .map(|index| {
                    EngineItem::Result(SearchResult::new(
                        format!("{}/{}/{index}", self.result_origin, self.meta.name),
                        format!("{} result {index}", self.meta.name),
                    ))
                })
                .collect())
        }
    }

    fn searcher(engines: Vec<EngineHandle>) -> Searcher {
        let settings = Settings::defaults();
        let mut registry = EngineRegistry::default();
        for handle in engines {
            registry.push(handle);
        }
        let network = Network::from_settings(&settings).unwrap();
        let (local_index, wiki_index) = IndexSnapshot::default().handles();
        Searcher {
            embed_client: OnceLock::new(),
            page_reader: crate::fetch::PageReader::new(&settings.outgoing, &[]).unwrap(),
            local_index,
            wiki_index,
            index_reload: std::sync::Mutex::new(()),
            research_slots: research_slots(&settings),
            plugins: Arc::new(PluginManager::new()),
            settings: Arc::new(settings),
            registry: Arc::new(registry),
            network: Arc::new(network),
            cache: Arc::new(Cache::default()),
            response_cache: ResponseCache::disabled(),
            states: Arc::new(EngineStates::new()),
            metrics: Arc::new(Metrics::new()),
        }
    }

    fn query(text: &str, registry: &EngineRegistry) -> Query {
        Query::parse(text, registry, &[])
    }

    #[test]
    fn instant_answers_solve_bare_arithmetic() {
        let solve = |query: &str| instant_answer(query, &[], true);
        for (query, answer) in [
            ("2 + 3 * 4", "2 + 3 * 4 = 14"),
            ("(100 - 20) / 4 =", "(100 - 20) / 4 = 20"),
            ("12 × 3", "12 × 3 = 36"),
            ("１０÷４＝？", "１０÷４ = 2.5"),
        ] {
            assert_eq!(solve(query).as_deref(), Some(answer), "{query}");
        }
        for query in [
            "42",
            "-5",
            "(7)",
            "2026-12-28",
            "03-1234-5678",
            "1/0",
            "2 +",
            "rust 1 + 1",
            "sqrt(4)",
            "",
        ] {
            assert_eq!(solve(query), None, "{query}");
        }
        assert_eq!(instant_answer("1 + 1", &[], false), None);
    }

    #[test]
    fn unspaced_dashes_and_slashes_are_not_sums() {
        for query in [
            "24/7",
            "9-11",
            "10-20",
            "24/7?",
            "9-11=",
            "２４／７",
            "1.5-2",
        ] {
            assert_eq!(arithmetic_answer(query), None, "{query}");
        }
        for (query, answer) in [
            ("10 - 4", "10 - 4 = 6"),
            ("10÷4", "10÷4 = 2.5"),
            ("(9-4)", "(9-4) = 5"),
            ("2 × 3", "2 × 3 = 6"),
            ("2×3", "2×3 = 6"),
            ("１０＋２０", "１０＋２０ = 30"),
        ] {
            assert_eq!(arithmetic_answer(query).as_deref(), Some(answer), "{query}");
        }
        assert!(
            arithmetic_answer("24 / 7").is_some_and(|answer| answer.starts_with("24 / 7 = 3.428"))
        );
    }

    #[tokio::test]
    async fn no_calculator_answers_an_idiom_search() {
        let searcher = searcher(vec![FakeEngine::build("mwmbl", &["general"], 1, false)]);
        for text in ["24/7", "9-11"] {
            let request = SearchRequest::new(query(text, &searcher.registry));
            assert!(searcher.search(request).await.answers.is_empty(), "{text}");
        }
    }

    #[test]
    fn repeated_geocoder_results_must_still_name_the_query() {
        let registry = EngineRegistry::default();
        let repeated = |title: &str| -> Vec<EngineItem> {
            (0..4)
                .map(|index| {
                    let url = format!("https://example.org/{index}");
                    let mut result = SearchResult::new(url, title);
                    result.content = format!("{title} · © OpenStreetMap contributors");
                    EngineItem::result(result)
                })
                .collect()
        };
        let paris = query("paris map", &registry);
        for engine in ["openstreetmap", "photon"] {
            assert!(check_quality(engine, &paris, repeated("Paris")).is_ok());
            assert!(matches!(
                check_quality(engine, &paris, repeated("Cheap watches")),
                Err(FailureKind::Suspicious)
            ));
        }
        assert!(check_quality("mwmbl", &paris, repeated("Paris")).is_err());
    }

    #[test]
    fn instant_answers_quote_dictionary_and_map_top_hits() {
        let hit = |engine: &str, title: &str, content: &str| {
            let mut result = SearchResult::new("https://example.org/", title);
            result.engine = engine.into();
            result.content = content.into();
            result
        };
        let word = hit("wiktionary", "serendipity", "An unsought,\n  lucky find.");
        assert_eq!(
            instant_answer("serendipity meaning", std::slice::from_ref(&word), true).as_deref(),
            Some("serendipity: An unsought, lucky find.")
        );
        let place = hit(
            "openstreetmap",
            "Kyoto",
            "Kyoto, Japan · © OpenStreetMap contributors",
        );
        assert_eq!(
            instant_answer("kyoto map", std::slice::from_ref(&place), true).as_deref(),
            Some("Kyoto, Japan · © OpenStreetMap contributors")
        );
        let long = hit(
            "photon",
            "Paris",
            &format!("{} · © OpenStreetMap contributors", "é".repeat(400)),
        );
        let answer = instant_answer("paris", std::slice::from_ref(&long), true).unwrap();
        assert!(answer.ends_with("é… · © OpenStreetMap contributors"));
        assert_eq!(answer.matches('é').count(), MAX_ANSWER_CHARS);
        // Only rank #1 is quoted, and only from a dictionary or geocoder.
        let web = hit("mwmbl", "Serendipity", "A film.");
        assert_eq!(instant_answer("serendipity", &[web, word], true), None);
        let empty = hit("photon", "Paris", " ");
        assert_eq!(instant_answer("paris", &[empty], true), None);
    }

    #[tokio::test]
    async fn search_synthesizes_one_answer_and_honours_the_calculator_switch() {
        let searcher = searcher(vec![FakeEngine::build("mwmbl", &["general"], 1, false)]);
        let search = |text: &str| SearchRequest::new(query(text, &searcher.registry));
        let response = searcher.search(search("12 × 3")).await;
        assert_eq!(response.answers, ["12 × 3 = 36"]);
        let response = searcher.search(search("2 + 2")).await;
        assert_eq!(
            response.answers,
            ["2 + 2 = 4"],
            "no duplicate of the plugin"
        );
        let mut request = search("6 × 7");
        request.disabled_plugins = vec!["calculator".to_string()];
        assert!(searcher.search(request).await.answers.is_empty());
    }

    #[test]
    fn engine_quality_uses_only_prior_comparable_results() {
        let searcher = searcher(vec![]);
        let outcome = |engine: &str, title: &str| EngineOutcome {
            engine: engine.to_owned(),
            weight: 1.0,
            items: Ok(vec![EngineItem::result(SearchResult::new(
                "https://example.org/page",
                title,
            ))]),
            elapsed: Duration::ZERO,
            suspended: false,
            reason: None,
        };
        let news = crate::results::query_terms("東京 天気予報");
        let mut first = [outcome("a", "東京 天気予報"), outcome("b", "Other")];
        searcher.weight_by_quality(&mut first, &news);
        assert_eq!(first.map(|o| o.weight), [1.0, 1.0]);

        let tech = crate::results::query_terms("rust traits");
        let mut alone = [outcome("a", "Other")];
        searcher.weight_by_quality(&mut alone, &tech);
        assert_eq!(alone[0].weight, 1.0);

        let mut next = [outcome("a", "Other"), outcome("b", "Rust traits")];
        searcher.weight_by_quality(&mut next, &tech);
        assert!(next[0].weight > 1.0 && next[1].weight < 1.0);
    }

    fn searcher_for_routes(engine: EngineHandle) -> Searcher {
        searcher(vec![engine])
    }

    fn with_local_index(engines: Vec<EngineHandle>) -> (tempfile::TempDir, Searcher) {
        let directory = tempfile::tempdir().unwrap();
        let index = LocalIndex::open_for_write(directory.path()).unwrap();
        index
            .add(&crate::localindex::Page {
                url: "https://docs.example/needle",
                title: "Needle",
                body: "The needle reference page.",
                lang: "en",
                snippet: "",
            })
            .unwrap();
        index.commit().unwrap();
        let searcher = searcher(engines);
        searcher.local_index.snapshot.write().unwrap().local = Some(Arc::new(index));
        (directory, searcher)
    }

    #[test]
    fn reloads_publish_complete_snapshots_in_order() {
        let (directory, mut searcher) = with_local_index(vec![]);
        let original = searcher.local_index.get().unwrap();
        searcher.local_index.snapshot.write().unwrap().wiki = Some(Arc::clone(&original));
        let settings = Arc::get_mut(&mut searcher.settings).unwrap();
        settings.search.local_index_path = "local".into();
        settings.search.wikipedia_index_path = "wiki".into();
        let first = Arc::new(LocalIndex::open(directory.path()).unwrap());
        let second = Arc::new(LocalIndex::open(directory.path()).unwrap());

        std::thread::scope(|scope| {
            let (waiting, at_wiki) = std::sync::mpsc::channel();
            let (resume, released) = std::sync::mpsc::channel();
            let first_reload = scope.spawn(|| {
                searcher.reload_indexes_with(move |path| {
                    if path == "wiki" {
                        waiting.send(()).unwrap();
                        released.recv().unwrap();
                    }
                    Ok(Some(Arc::clone(&first)))
                });
            });
            at_wiki.recv().unwrap();
            let during = searcher.local_index.snapshot();
            let serialized = matches!(
                searcher.index_reload.try_lock(),
                Err(std::sync::TryLockError::WouldBlock)
            );
            let second_reload = scope.spawn(|| {
                searcher.reload_indexes_with(|_| Ok(Some(Arc::clone(&second))));
            });
            resume.send(()).unwrap();
            first_reload.join().unwrap();
            second_reload.join().unwrap();

            assert!(Arc::ptr_eq(during.local.as_ref().unwrap(), &original));
            assert!(Arc::ptr_eq(during.wiki.as_ref().unwrap(), &original));
            assert!(serialized);
            let after = searcher.local_index.snapshot();
            assert!(Arc::ptr_eq(after.local.as_ref().unwrap(), &second));
            assert!(Arc::ptr_eq(after.wiki.as_ref().unwrap(), &second));
        });
    }

    #[cfg(unix)]
    #[test]
    fn reload_keeps_an_index_when_the_path_check_fails() {
        let (directory, mut searcher) = with_local_index(vec![]);
        let active = searcher.local_index.get().unwrap();
        let path = directory.path().join("index");
        std::os::unix::fs::symlink("index", &path).unwrap();
        Arc::get_mut(&mut searcher.settings)
            .unwrap()
            .search
            .local_index_path = path.display().to_string();

        searcher.reload_local_indexes();
        assert!(Arc::ptr_eq(&searcher.local_index.get().unwrap(), &active));
        std::fs::remove_file(&path).unwrap();
        searcher.reload_local_indexes();
        assert!(!searcher.has_open_index());
    }

    #[tokio::test]
    async fn a_local_index_can_search_without_remote_engines() {
        let (_directory, searcher) = with_local_index(vec![]);
        let response = searcher
            .search(SearchRequest::new(query("needle", &searcher.registry)))
            .await;
        assert!(response.error.is_none());
        assert_eq!(response.engines, ["local_index"]);
        assert_eq!(response.results.len(), 1);
        assert_eq!(response.results[0].url, "https://docs.example/needle");
    }

    #[tokio::test]
    async fn local_search_waits_for_capacity_only_until_its_deadline() {
        let (_directory, searcher) = with_local_index(vec![]);
        let occupied = Arc::clone(&INDEX_SEARCH_SLOTS)
            .acquire_many_owned(4)
            .await
            .unwrap();
        let deadline = Instant::now() - INDEX_GRACE + Duration::from_millis(20);
        let error = bounded_index_search(
            &searcher.local_index.get().unwrap(),
            IndexQuery {
                text: "needle".into(),
                loose: false,
                include_domains: Vec::new(),
                exclude_domains: Vec::new(),
                window: 0..LOCAL_PAGE_SIZE,
                hybrid_query: None,
            },
            deadline,
        )
        .await
        .1
        .unwrap_err();
        assert_eq!(error.kind, FailureKind::Timeout);
        drop(occupied);
        let hits = bounded_index_search(
            &searcher.local_index.get().unwrap(),
            IndexQuery {
                text: "needle".into(),
                loose: false,
                include_domains: Vec::new(),
                exclude_domains: Vec::new(),
                window: 0..LOCAL_PAGE_SIZE,
                hybrid_query: None,
            },
            Instant::now() + Duration::from_secs(1),
        )
        .await
        .1
        .map_err(|error| error.message)
        .unwrap();
        assert_eq!(hits.len(), 1);
    }

    #[tokio::test]
    async fn local_pages_are_disjoint_and_out_of_range_errors_are_visible() {
        let (_directory, searcher) = with_local_index(vec![]);
        let index = searcher.local_index.get().unwrap();
        for number in 1..45 {
            index
                .add(&crate::localindex::Page {
                    url: &format!("https://docs.example/needle/{number}"),
                    title: "Needle reference",
                    body: "The needle reference page.",
                    lang: "en",
                    snippet: "",
                })
                .unwrap();
        }
        index.commit().unwrap();
        let mut seen = std::collections::BTreeSet::new();
        for (page, expected, more) in [(1, 20, true), (2, 20, true), (3, 5, false)] {
            let mut request = SearchRequest::new(query("!local_index needle", &searcher.registry));
            request.pageno = page;
            let response = searcher.search(request).await;
            assert!(response.error.is_none());
            assert_eq!(response.results.len(), expected);
            assert_eq!(response.paging, more);
            for result in response.results {
                assert!(seen.insert(result.url), "page {page} repeated a result");
            }
        }
        let mut request = SearchRequest::new(query("!local_index needle", &searcher.registry));
        request.pageno = u32::MAX;
        let response = searcher.search(request).await;
        assert!(response.error.as_deref().unwrap().contains("window"));
        assert_eq!(response.unresponsive_engines.len(), 1);
        assert_eq!(response.unresponsive_engines[0].engine, "local_index");
        assert!(!response.paging);
    }

    #[tokio::test]
    async fn recent_search_dispatches_only_explicit_ranges_with_request_precedence() {
        let mut capable = FakeEngine::build("capable", &["general"], 1, false);
        Arc::get_mut(&mut capable).unwrap().meta.time_range_support = true;
        let plain = FakeEngine::build("plain", &["general"], 1, false);
        let searcher = searcher(vec![plain.clone(), capable.clone()]);
        for (query_range, request_range) in [
            (None, None),
            (Some(TimeRange::Month), None),
            (None, Some(TimeRange::Day)),
            (Some(TimeRange::Month), Some(TimeRange::Day)),
        ] {
            let mut request = SearchRequest::new(query("latest rust release", &searcher.registry));
            request.query.time_range = query_range;
            request.time_range = request_range;
            let response = searcher.search(request).await;
            assert!(response.error.is_none());
            assert_eq!(
                capable.queries.lock().unwrap().pop().unwrap().time_range,
                request_range.or(query_range)
            );
            assert_eq!(
                plain.queries.lock().unwrap().pop().unwrap().time_range,
                query_range
            );
        }
    }

    #[tokio::test]
    async fn staged_language_preference_respects_scope_and_neutral_fallback() {
        for (text, locale, expected) in [
            ("ocean tides", "", "plain"),
            ("海の潮汐", "", "localized"),
            ("바다 조수", "", "localized"),
            ("ocean tides", "fr_CA", "localized"),
            ("海の潮汐", "unknown", "plain"),
            ("海の潮汐", "all", "plain"),
        ] {
            let mut localized = FakeEngine::build("localized", &["general"], 1, false);
            Arc::get_mut(&mut localized).unwrap().meta.language_support = true;
            let mut searcher = searcher(vec![
                FakeEngine::build("plain", &["general"], 1, false),
                localized,
                FakeEngine::build("excluded", &["general"], 1, false),
            ]);
            let settings = &mut Arc::make_mut(&mut searcher.settings).search;
            settings.staged_tier = 1;
            settings.staged_min_results = 1;
            let mut query = query(text, &searcher.registry);
            query.locale = locale.into();
            let mut request = SearchRequest::new(query);
            request.engines = vec!["plain".into(), "localized".into()];
            request.strict_engines = true;
            request.strategy = crate::settings::SearchStrategy::Staged;
            assert_eq!(
                searcher.search(request).await.engines,
                [expected],
                "{text} {locale}"
            );
        }
    }

    #[tokio::test]
    async fn comparable_hits_adjust_fusion_even_when_intent_is_misleading() {
        let mut waves = FakeEngine::build("waves", &["general", "science"], 1, false);
        Arc::get_mut(&mut waves).unwrap().meta.weight = 2.0;
        let mut headlines = FakeEngine::build("headlines", &["general", "news"], 1, false);
        Arc::get_mut(&mut headlines).unwrap().meta.weight = 2.0;
        let mut searcher = searcher(vec![waves, headlines]);
        let settings = &mut Arc::make_mut(&mut searcher.settings).search;
        settings.relevance_weight = 0.0;
        settings.authority_weight = 0.0;
        settings.consensus_weight = 0.0;
        settings.text_match_weight = 0.0;
        let mut request = SearchRequest::new(query("breaking waves", &searcher.registry));
        request.engines = vec!["waves".into(), "headlines".into()];
        request.strict_engines = true;
        let cold = searcher.search(request.clone()).await;
        assert_eq!(cold.engines[0], "headlines");
        assert_eq!(cold.results.len(), 2);
        assert!(cold.results.iter().all(|hit| hit.score == 2.0));

        let warm = searcher.search(request.clone()).await;
        assert_eq!(warm.results[0].engine, "waves");
        assert!(warm.results[0].score > 2.0 && warm.results[0].score <= 2.04);
        assert!(warm.results[1].score < 2.0 && warm.results[1].score >= 1.96);
        request.engines = vec!["waves".into()];
        let pinned = searcher.search(request).await;
        assert_eq!(pinned.engines, ["waves"]);
        assert_eq!(pinned.results[0].score, 2.0);
    }

    #[tokio::test]
    async fn only_a_strong_intent_breaks_health_ties_within_strict_selection() {
        for (text, expected) in [
            ("breaking rust release", ["headlines", "plain", "developer"]),
            (
                "tokio::runtime panics on drop",
                ["developer", "plain", "headlines"],
            ),
            ("latest rust release", ["plain", "developer", "headlines"]),
        ] {
            let searcher = searcher(vec![
                FakeEngine::build("plain", &["general"], 1, false),
                FakeEngine::build("developer", &["general", "code"], 1, false),
                FakeEngine::build("headlines", &["general", "news"], 1, false),
                FakeEngine::build("excluded", &["general", "code", "news"], 1, false),
            ]);
            let mut request = SearchRequest::new(query(text, &searcher.registry));
            request.engines = vec!["plain".into(), "developer".into(), "headlines".into()];
            request.strict_engines = true;
            let response = searcher.search(request).await;
            assert_eq!(response.engines, expected, "{text}");
        }
    }

    #[tokio::test]
    async fn explanations_are_opt_in_and_add_up_to_the_score() {
        let searcher = searcher(vec![
            FakeEngine::build("a", &["general"], 3, false),
            FakeEngine::build("b", &["general"], 2, false),
        ]);
        let mut request = SearchRequest::new(query("latest result", &searcher.registry));
        let plain = searcher.search(request.clone()).await;
        assert!(plain.query_understanding.is_none());
        assert!(plain.results.iter().all(|r| r.score_breakdown.is_none()));
        assert!(
            serde_json::to_value(&plain)
                .unwrap()
                .get("query_understanding")
                .is_none()
        );

        request.explain = true;
        let explained = searcher.search(request).await;
        assert_eq!(
            explained.query_understanding.as_ref().unwrap().intent,
            SearchIntent::News
        );
        assert_eq!(explained.results.len(), 5);
        for result in &explained.results {
            assert_eq!(result.score_breakdown.unwrap().total(), result.score);
        }
    }

    #[tokio::test]
    async fn embedding_and_site_lifts_are_part_of_the_explanation() {
        let (address, _calls, server) = marker_embeddings("result 1").await;
        let mut searcher = searcher(vec![FakeEngine::build("a", &["general"], 3, false)]);
        let settings = &mut Arc::make_mut(&mut searcher.settings).search;
        settings.embedding_url = format!("http://{address}");
        settings.embedding_weight = 100.0;
        let mut request = SearchRequest::new(query("needle", &searcher.registry));
        let order = |response: &SearchResponse| -> Vec<String> {
            response.results.iter().map(|r| r.url.clone()).collect()
        };
        let plain = searcher.search(request.clone()).await;
        request.explain = true;
        let explained = searcher.search(request).await;
        server.abort();
        assert_eq!(order(&plain), order(&explained));
        let top = &explained.results[0];
        let mut breakdown = top.score_breakdown.unwrap();
        assert_eq!(breakdown.embedding, 100.0);
        assert_eq!(breakdown.total(), top.score);
        assert_eq!(explained.results[1].score_breakdown.unwrap().embedding, 0.0);

        let mut promoted = top.clone();
        assert!(promote(&mut promoted, 7.5));
        breakdown = promoted.score_breakdown.unwrap();
        assert_eq!(promoted.score, 7.5);
        assert!((breakdown.total() - 7.5).abs() < 1e-9);
        assert_eq!(breakdown.embedding, 100.0);

        breakdown.position = 1e18;
        breakdown.site_promotion = 0.0;
        promoted.score = breakdown.total();
        promoted.score_breakdown = Some(breakdown);
        assert!(!promote(&mut promoted, -0.05));
        assert_eq!(promoted.score, breakdown.total());
        assert_eq!(promoted.score_breakdown, Some(breakdown));
    }

    #[tokio::test]
    async fn overflowing_embedding_vectors_keep_numeric_scores() {
        let app = axum::Router::new().route(
            "/v1/embeddings",
            axum::routing::post(|| async {
                axum::Json(serde_json::json!({
                    "data": [
                        {"index": 0, "embedding": [1.0, 0.0]},
                        {"index": 1, "embedding": [1e100, 0.0]},
                        {"index": 2, "embedding": [1.0, 0.0]}
                    ]
                }))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mut searcher = searcher(vec![FakeEngine::build("fixture", &["general"], 2, false)]);
        Arc::make_mut(&mut searcher.settings).search.embedding_url = format!("http://{address}");
        let mut request = SearchRequest::new(query("result", &searcher.registry));
        request.explain = true;
        let response = searcher.search(request).await;
        server.abort();

        assert_eq!(response.results.len(), 2);
        assert_eq!(response.results[0].score_breakdown.unwrap().embedding, 2.5);
        assert_eq!(response.results[1].score_breakdown.unwrap().embedding, 0.0);
        for result in serde_json::to_value(response).unwrap()["results"]
            .as_array()
            .unwrap()
        {
            let score = result["score"].as_f64().unwrap();
            let breakdown: crate::results::ScoreBreakdown =
                serde_json::from_value(result["score_breakdown"].clone()).unwrap();
            assert!((breakdown.total() - score).abs() < 1e-9);
        }
    }

    #[tokio::test]
    async fn general_searches_spread_hosts_and_scoped_searches_do_not() {
        let mut remote = FakeEngine::build("remote", &["general"], 4, false);
        Arc::get_mut(&mut remote).unwrap().meta.weight = 100.0;
        let (_directory, mut searcher) = with_local_index(vec![remote]);
        let limit_hosts = |searcher: &mut Searcher, limit| {
            Arc::make_mut(&mut searcher.settings)
                .search
                .max_results_per_domain = limit;
        };
        let hosts = |response: SearchResponse| -> Vec<String> {
            response
                .results
                .iter()
                .map(|result| crate::results::host_of(&result.url).unwrap())
                .collect()
        };
        let request = SearchRequest::new(query("needle", &searcher.registry));
        limit_hosts(&mut searcher, 0);
        let ranked = hosts(searcher.search(request.clone()).await);
        let (site, other) = ("example.com", "docs.example");
        assert_eq!(ranked, [site, site, site, site, other]);

        limit_hosts(&mut searcher, 1);
        let spread = hosts(searcher.search(request.clone()).await);
        assert_eq!(spread, [site, other, site, site, site]);
        let mut limited = request.clone();
        limited.max_results = Some(2);
        assert_eq!(hosts(searcher.search(limited).await), [site, other]);

        let mut named = request.clone();
        named.engines = vec!["remote".into(), "local_index".into()];
        assert_eq!(hosts(searcher.search(named).await), ranked);
        let mut general = request.clone();
        general.categories = vec!["general".into()];
        assert_eq!(hosts(searcher.search(general).await), spread);
        let mut scoped = request;
        scoped.include_domains = vec![site.into(), other.into()];
        assert_eq!(hosts(searcher.search(scoped).await), ranked);
    }

    #[tokio::test]
    async fn local_source_selection_never_falls_back_to_remote_engines() {
        let remote = FakeEngine::build("remote", &["general"], 1, false);
        let (_directory, mut searcher) = with_local_index(vec![remote.clone()]);
        Arc::make_mut(&mut searcher.settings)
            .search
            .local_index_merge = false;
        for bang in [false, true] {
            let text = if bang {
                "!local_index needle"
            } else {
                "needle"
            };
            let mut request = SearchRequest::new(query(text, &searcher.registry));
            if !bang {
                request.engines = vec!["LOCAL_INDEX".to_string()];
            }
            let response = searcher.search(request).await;
            assert!(response.error.is_none());
            assert_eq!(response.engines, ["local_index"]);
            assert_eq!(response.results.len(), 1);
        }
        assert!(remote.queries.lock().unwrap().is_empty());

        let request = SearchRequest::new(query(
            "!local_index latest rust release",
            &searcher.registry,
        ));
        assert_eq!(searcher.search(request).await.engines, ["local_index"]);
        assert!(remote.queries.lock().unwrap().is_empty());

        searcher.local_index.snapshot.write().unwrap().local = None;
        let request = SearchRequest::new(query("!local_index needle", &searcher.registry));
        let response = searcher.search(request).await;
        assert!(response.error.is_some());
        assert!(remote.queries.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn combining_local_indexes_does_not_contact_embeddings() {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let observed = Arc::clone(&calls);
        let app = axum::Router::new().route(
            "/v1/embeddings",
            axum::routing::post(move || {
                observed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                async { axum::Json(serde_json::json!({"data": []})) }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let (_directory, mut searcher) = with_local_index(vec![]);
        let index = searcher.local_index.get().unwrap();
        index
            .add(&crate::localindex::Page {
                url: "https://docs.example/other",
                title: "Needle notes",
                body: "More notes about the needle reference.",
                lang: "en",
                snippet: "",
            })
            .unwrap();
        index.commit().unwrap();
        searcher.wiki_index.snapshot.write().unwrap().wiki = Some(Arc::clone(&index));
        Arc::make_mut(&mut searcher.settings).search.embedding_url = format!("http://{address}");
        let mut request = SearchRequest::new(query("needle", &searcher.registry));
        request.engines = vec!["local_index".into(), "wikipedia_index".into()];
        let response = searcher.search(request).await;
        server.abort();
        assert_eq!(response.results.len(), 2);
        assert_eq!(response.engines, ["local_index", "wikipedia_index"]);
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    /// An embeddings endpoint that gives the query and pages containing
    /// `marker` the same vector and every other page an orthogonal one.
    async fn marker_embeddings(
        marker: &'static str,
    ) -> (
        std::net::SocketAddr,
        Arc<std::sync::atomic::AtomicUsize>,
        tokio::task::JoinHandle<()>,
    ) {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let observed = Arc::clone(&calls);
        let app = axum::Router::new().route(
            "/v1/embeddings",
            axum::routing::post(move |axum::Json(body): axum::Json<serde_json::Value>| {
                let observed = Arc::clone(&observed);
                async move {
                    observed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let inputs = body
                        .get("input")
                        .and_then(|value| value.as_array())
                        .cloned()
                        .unwrap_or_default();
                    let data: Vec<serde_json::Value> = inputs
                        .iter()
                        .enumerate()
                        .map(|(index, input)| {
                            let text = input.as_str().unwrap_or_default();
                            let vector = if index == 0 || text.contains(marker) {
                                vec![1.0, 0.0]
                            } else {
                                vec![0.0, 1.0]
                            };
                            serde_json::json!({ "index": index, "embedding": vector })
                        })
                        .collect();
                    axum::Json(serde_json::json!({ "data": data }))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (address, calls, server)
    }

    #[tokio::test]
    async fn a_local_index_merge_without_embeddings_keeps_bm25_order_and_scores() {
        let (_directory, searcher) = with_local_index(vec![]);
        let index = searcher.local_index.get().unwrap();
        index
            .add(&crate::localindex::Page {
                url: "https://docs.example/notes",
                title: "Notes",
                body: "The needle appears once here.",
                lang: "en",
                snippet: "",
            })
            .unwrap();
        index.commit().unwrap();
        // Without an endpoint nothing is requested and the merge keeps the
        // index's own order and the position fusion it had before.
        assert!(searcher.settings.search.embedding_url.is_empty());
        let ranked: Vec<String> = index
            .search("needle", 5)
            .unwrap()
            .into_iter()
            .map(|hit| hit.url)
            .collect();
        let mut request = SearchRequest::new(query("needle", &searcher.registry));
        request.engines = vec!["local_index".into()];
        let response = searcher.search(request).await;
        assert!(response.error.is_none());
        assert_eq!(response.engines, ["local_index"]);
        let merged: Vec<String> = response
            .results
            .iter()
            .map(|result| result.url.clone())
            .collect();
        assert_eq!(merged, ranked);
        assert_eq!(response.results[0].score, 1.0);
        assert_eq!(response.results[1].score, 0.5);
    }

    #[tokio::test]
    async fn a_single_local_index_hit_carries_the_embedding_cosine() {
        let (address, calls, server) = marker_embeddings("needle").await;
        let (_directory, mut searcher) = with_local_index(vec![]);
        Arc::make_mut(&mut searcher.settings).search.embedding_url = format!("http://{address}");
        let mut hits = searcher
            .local_index
            .get()
            .unwrap()
            .search("needle", 5)
            .unwrap();
        assert_eq!(hits.len(), 1);
        searcher
            .blend_index_hits(
                &query("needle", &searcher.registry),
                &mut hits,
                Instant::now() + Duration::from_secs(5),
            )
            .await;
        server.abort();
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(hits[0].semantic, Some(1.0));
        assert!(semantic_weights(&hits)[0] > 1.0);
    }

    #[tokio::test]
    async fn a_local_index_hit_carries_the_embedding_cosine() {
        let (address, calls, server) = marker_embeddings("Semantic guide").await;
        let (_directory, mut searcher) = with_local_index(vec![]);
        let index = searcher.local_index.get().unwrap();
        index
            .add(&crate::localindex::Page {
                url: "https://docs.example/semantic",
                title: "Semantic guide",
                body: "The needle appears once here.",
                lang: "en",
                snippet: "",
            })
            .unwrap();
        index.commit().unwrap();
        Arc::make_mut(&mut searcher.settings).search.embedding_url = format!("http://{address}");
        Arc::make_mut(&mut searcher.settings)
            .search
            .embedding_weight = 100.0;
        let mut hits = index.search("needle", 5).unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].url, "https://docs.example/needle");
        assert!(hits.iter().all(|hit| hit.semantic.is_none()));
        searcher
            .blend_index_hits(
                &query("needle", &searcher.registry),
                &mut hits,
                Instant::now() + Duration::from_secs(5),
            )
            .await;
        server.abort();
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(hits[0].url, "https://docs.example/semantic");
        assert_eq!(hits[0].semantic, Some(1.0));
        assert_eq!(hits[1].semantic, Some(0.0));
    }

    #[tokio::test]
    async fn remote_engines_start_while_hybrid_embeddings_are_pending() {
        let remote = FakeEngine::build("remote", &["general"], 1, false);
        let (directory, mut searcher) = with_local_index(vec![remote.clone()]);
        crate::localindex::VectorStore::save_atomic(
            directory.path(),
            &[("https://docs.example/needle".into(), vec![1., 0.])],
        )
        .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let settings = &mut Arc::make_mut(&mut searcher.settings).search;
        settings.embedding_weight = 1.;
        settings.embedding_url = format!("http://{}", listener.local_addr().unwrap());
        let mut request = SearchRequest::new(query("needle", &searcher.registry));
        request.mode = Some(SearchMode::Hybrid);
        let search = searcher.search(request);
        let observe = async {
            let (_pending, _) = listener.accept().await.unwrap();
            while remote.queries.lock().unwrap().is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::select! {
            _ = search => panic!("search completed before the pending embedding request"),
            observed = tokio::time::timeout(Duration::from_secs(1),observe) => observed.unwrap(),
        }
    }

    #[tokio::test]
    async fn embedding_requests_respect_the_search_deadline() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let app = axum::Router::new().fallback(|| async {
                tokio::time::sleep(Duration::from_secs(10)).await;
                axum::Json(serde_json::json!({"data": []}))
            });
            axum::serve(listener, app).await.unwrap();
        });
        let (_directory, mut searcher) = with_local_index(vec![]);
        Arc::make_mut(&mut searcher.settings).search.embedding_url = format!("http://{address}");
        let mut hits = searcher
            .local_index
            .get()
            .unwrap()
            .search("needle", 5)
            .unwrap();
        let started = Instant::now();
        searcher
            .blend_index_hits(
                &query("needle", &searcher.registry),
                &mut hits,
                started + Duration::from_millis(80),
            )
            .await;
        server.abort();
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "stalled embedding server must not outlive the search deadline"
        );
        assert!(hits.iter().all(|hit| hit.semantic.is_none()));
    }

    #[tokio::test]
    async fn a_merged_search_blends_local_index_hits_with_embeddings() {
        let (address, calls, server) = marker_embeddings("Semantic guide").await;
        let remote = FakeEngine::build("remote", &["general"], 1, false);
        let (_directory, mut searcher) = with_local_index(vec![remote]);
        let index = searcher.local_index.get().unwrap();
        index
            .add(&crate::localindex::Page {
                url: "https://docs.example/semantic",
                title: "Semantic guide",
                body: "The needle appears once here.",
                lang: "en",
                snippet: "",
            })
            .unwrap();
        index.commit().unwrap();
        Arc::make_mut(&mut searcher.settings).search.embedding_url = format!("http://{address}");
        Arc::make_mut(&mut searcher.settings)
            .search
            .embedding_weight = 100.0;
        let response = searcher
            .search(SearchRequest::new(query("needle", &searcher.registry)))
            .await;
        server.abort();
        assert!(
            calls.load(std::sync::atomic::Ordering::SeqCst) >= 1,
            "the configured endpoint must be asked"
        );
        assert_eq!(response.engines, ["remote", "local_index"]);
        assert_eq!(response.results[0].url, "https://docs.example/semantic");
    }

    fn rerank_hit(url: &str, score: f32, semantic: Option<f32>) -> Hit {
        Hit {
            url: url.to_string(),
            title: String::new(),
            snippet: String::new(),
            score,
            semantic,
        }
    }

    #[test]
    fn reranking_combines_both_signals_and_keeps_scores_descending() {
        let mut hits = vec![
            rerank_hit("a", 3.0, Some(0.5)),
            rerank_hit("b", 2.0, Some(0.6)),
            rerank_hit("c", 1.0, None),
        ];
        apply_rerank(&mut hits, &[-4.0, 5.0, -3.0]);
        let order: Vec<(&str, f32)> = hits.iter().map(|h| (h.url.as_str(), h.score)).collect();
        assert_eq!(order, [("b", 3.0), ("c", 2.0), ("a", 1.0)]);

        // Without any vector the reranker decides alone.
        let mut plain = vec![rerank_hit("a", 2.0, None), rerank_hit("b", 1.0, None)];
        apply_rerank(&mut plain, &[0.1, 0.9]);
        assert_eq!(plain[0].url, "b");
    }

    #[test]
    fn incomplete_rerank_answers_are_refused() {
        let answer = |results| serde_json::json!({ "results": results });
        let good = answer(serde_json::json!([
            {"index": 1, "relevance_score": 2.0}, {"index": 0, "relevance_score": -1.0}
        ]));
        assert_eq!(rerank_scores(&good, 2), Some(vec![-1.0, 2.0]));
        assert_eq!(rerank_scores(&good, 3), None);
        assert_eq!(rerank_scores(&good, 1), None);
        let twice = answer(serde_json::json!([
            {"index": 0, "relevance_score": 2.0}, {"index": 0, "relevance_score": 1.0}
        ]));
        assert_eq!(rerank_scores(&twice, 2), None);
    }

    #[test]
    fn semantic_weights_lift_the_number_without_reordering_the_source() {
        let hit = |score: f32, semantic: Option<f32>| Hit {
            url: String::new(),
            title: String::new(),
            snippet: String::new(),
            score,
            semantic,
        };
        // Without an embeddings endpoint the weights are the old uniform 1.0,
        // so BM25 order and the merged numbers do not move.
        let plain = [hit(7.0, None), hit(5.0, None)];
        assert_eq!(semantic_weights(&plain), vec![1.0, 1.0]);

        // A positive cosine lifts the merged number.
        let lifted = semantic_weights(&[hit(7.0, Some(1.0)), hit(5.0, Some(-1.0))]);
        assert_eq!(lifted[0], 1.5);
        assert_eq!(lifted[1], 1.0);

        // A later hit with a higher cosine still never outweighs an earlier
        // one: the blended order survives the position fusion.
        let inverted = semantic_weights(&[hit(7.0, Some(-1.0)), hit(5.0, Some(1.0))]);
        assert!(inverted[0] >= inverted[1]);
        assert!(inverted[0] / 1.0 > inverted[1] / 2.0);
    }

    #[tokio::test]
    async fn the_semantic_cosine_reaches_the_merged_score() {
        let (address, _calls, server) = marker_embeddings("Semantic guide").await;
        let remote = FakeEngine::build("remote", &["general"], 1, false);
        let (_directory, mut searcher) = with_local_index(vec![remote]);
        let index = searcher.local_index.get().unwrap();
        index
            .add(&crate::localindex::Page {
                url: "https://docs.example/semantic",
                title: "Semantic guide",
                body: "The needle appears once here.",
                lang: "en",
                snippet: "",
            })
            .unwrap();
        index.commit().unwrap();
        let semantic = "https://docs.example/semantic";
        let plain = searcher
            .search(SearchRequest::new(query("needle", &searcher.registry)))
            .await;
        let plain_score = plain
            .results
            .iter()
            .find(|result| result.url == semantic)
            .expect("the index page must be merged")
            .score;

        Arc::make_mut(&mut searcher.settings).search.embedding_url = format!("http://{address}");
        let blended = searcher
            .search(SearchRequest::new(query("needle", &searcher.registry)))
            .await;
        server.abort();
        let blended_score = blended
            .results
            .iter()
            .find(|result| result.url == semantic)
            .expect("the index page must still be merged")
            .score;
        // The blend moves the page to the front, and the merged number now
        // carries that: it is larger than the plain position score by more
        // than the position change alone.
        assert_eq!(blended.results[0].url, semantic);
        assert!(
            blended_score > plain_score + 1.0,
            "semantic score did not reach the merge: {blended_score} vs {plain_score}"
        );
    }

    #[tokio::test]
    async fn explicit_remote_sources_do_not_merge_unrequested_indexes() {
        let first = FakeEngine::build("first", &["general"], 1, false);
        let second = FakeEngine::build("second", &["general"], 1, false);
        let (_directory, searcher) = with_local_index(vec![first, second]);
        let mut request = SearchRequest::new(query("needle", &searcher.registry));
        request.engines = vec!["first".to_string(), "second".to_string()];
        let response = searcher.search(request).await;
        assert_eq!(response.engines, ["first", "second"]);
        assert_eq!(response.results.len(), 2);
        assert!(
            response
                .results
                .iter()
                .all(|result| result.engine != "local_index")
        );
    }

    #[tokio::test]
    async fn engine_bangs_preserve_source_order_and_exclude_local_results() {
        let remote = FakeEngine::build("remote", &["general"], 2, false);
        let (_directory, searcher) = with_local_index(vec![remote]);
        let request = SearchRequest::new(query("!remote needle", &searcher.registry));
        let response = searcher.search(request).await;
        assert_eq!(response.engines, ["remote"]);
        assert_eq!(response.results.len(), 2);
        assert_eq!(response.results[0].score, 1.0);
        assert_eq!(response.results[1].score, 0.5);
    }

    #[tokio::test]
    async fn category_searches_do_not_merge_general_indexes() {
        let images = FakeEngine::build("images", &["images"], 1, false);
        let (_directory, searcher) = with_local_index(vec![images]);
        let mut request = SearchRequest::new(query("needle", &searcher.registry));
        request.categories = vec!["images".to_string()];
        let response = searcher.search(request).await;
        assert_eq!(response.engines, ["images"]);
        assert_eq!(response.results.len(), 1);
    }

    #[tokio::test]
    async fn a_routed_source_gets_its_requested_weight() {
        let web = FakeEngine::build("web", &["general"], 1, false);
        let arxiv = FakeEngine::build("arxiv", &["science"], 1, false);
        let mut searcher = searcher(vec![web, arxiv]);
        let settings = Arc::make_mut(&mut searcher.settings);
        settings.search.relevance_weight = 0.0;
        settings.search.authority_weight = 0.0;
        // This test isolates the routed weight, so every other ranking term
        // stays off.
        settings.search.consensus_weight = 0.0;
        settings.search.text_match_weight = 0.0;
        let request = SearchRequest::new(query("arxiv needle", &searcher.registry));
        let response = searcher.search(request).await;
        assert_eq!(response.results[0].engine, "arxiv");
        assert_eq!(response.results[0].score, ROUTED_WEIGHT);
        assert_eq!(response.results[1].score, 1.0);
    }

    #[tokio::test]
    async fn official_lookups_are_started_once_and_respect_source_selection() {
        let searcher = searcher(vec![]);
        let outcome = EngineOutcome {
            engine: "wikipedia".to_string(),
            weight: 1.0,
            items: Ok(vec![EngineItem::Result(SearchResult::new(
                "https://en.wikipedia.org/wiki/Rust_(programming_language)",
                "Rust",
            ))]),
            elapsed: Duration::ZERO,
            suspended: false,
            reason: None,
        };
        let request = SearchRequest::new(query("rust", &searcher.registry));
        let mut tasks = tokio::task::JoinSet::new();
        searcher.start_official_lookup(&request, &outcome, &mut tasks);
        searcher.start_official_lookup(&request, &outcome, &mut tasks);
        assert_eq!(tasks.len(), 1);
        drop(tasks);

        let mut request = request;
        request.engines = vec!["wikipedia".to_string(), "wikidata".to_string()];
        let mut tasks = tokio::task::JoinSet::new();
        searcher.start_official_lookup(&request, &outcome, &mut tasks);
        assert!(tasks.is_empty());

        let wd_outcome = EngineOutcome {
            engine: "wikidata".to_string(),
            weight: 1.0,
            items: Ok(vec![EngineItem::Result(SearchResult::new(
                "https://www.wikidata.org/wiki/Q10185",
                "Example",
            ))]),
            elapsed: Duration::ZERO,
            suspended: false,
            reason: None,
        };
        let general_req = SearchRequest::new(query("example", &searcher.registry));
        let mut wd_tasks = tokio::task::JoinSet::new();
        searcher.start_official_lookup(&general_req, &wd_outcome, &mut wd_tasks);
        assert_eq!(wd_tasks.len(), 1);
        drop(wd_tasks);
    }

    #[test]
    fn official_entity_lookups_want_explicit_official_queries() {
        assert!(Searcher::official_site_query("気象庁 公式"));
        assert!(Searcher::official_site_query("npm official site"));
        assert!(Searcher::official_site_query("Rust Official"));
        // Plain queries keep their own words as the term.
        assert!(!Searcher::official_site_query("気象庁 天気"));
        assert!(!Searcher::official_site_query("rust site"));
        // Nothing but the official words remains.
        assert!(!Searcher::official_site_query("公式"));
        assert!(!Searcher::official_site_query("official site"));
    }

    #[test]
    fn official_lookup_skips_unrelated_ascii_subjects() {
        let flask = vec!["flask".to_string()];
        assert!(!Searcher::target_matches_subject(
            "flask",
            &flask,
            "FreeBSD",
            "https://en.wikipedia.org/wiki/FreeBSD"
        ));
        assert!(Searcher::target_matches_subject(
            "flask",
            &flask,
            "Flask (web framework)",
            "https://en.wikipedia.org/wiki/Flask_(web_framework)"
        ));
        let openai = vec!["openai".to_string()];
        assert!(!Searcher::target_matches_subject(
            "openai",
            &openai,
            "Google Cloud",
            "https://en.wikipedia.org/wiki/Google_Cloud_Platform"
        ));
        assert!(Searcher::target_matches_subject(
            "openai",
            &openai,
            "OpenAI",
            "https://en.wikipedia.org/wiki/OpenAI"
        ));
        assert!(Searcher::target_matches_subject(
            "国税庁",
            &[],
            "国税庁",
            "https://ja.wikipedia.org/wiki/%E5%9B%BD%E7%A8%8E%E5%BA%81"
        ));
    }

    #[test]
    fn official_lookup_requires_a_cjk_subject_match() {
        let subject = crate::official::official_search_term("ソニー 公式サイト");
        let matches = |title: &str| {
            let url = format!(
                "https://ja.wikipedia.org/wiki/{}",
                crate::engine::util::encode(title)
            );
            Searcher::target_matches_subject(&subject, &[], title, &url)
        };
        assert!(matches("ソニー"));
        assert!(!matches("ソニック"));
        assert!(!Searcher::target_matches_subject(
            "",
            &[],
            "ソニー",
            "https://ja.wikipedia.org/wiki/x"
        ));
    }

    #[test]
    fn official_entity_lookup_requires_intent_and_a_subject() {
        for query in [
            "OpenAI API 料金",
            "Claude API 料金",
            "Supabase 料金 プラン",
            "金沢 兼六園 入園料",
            "兼六園の営業時間",
            "JR 時刻表",
            "JR 運賃",
            "国税庁 確定申告",
            "Stripe 手数料",
            "Acme 価格",
            "Acme pricing",
            "Acme Price",
            "Acme fees",
        ] {
            assert!(Searcher::official_site_query(query), "{query}");
        }
        for query in [
            "rust async",
            "python list methods documentation",
            "attention is all you need arxiv",
            "pricing api",
            "Rust API docs",
        ] {
            assert!(!Searcher::official_site_query(query), "{query}");
        }
    }

    #[tokio::test]
    async fn official_entity_lookup_starts_once_for_explicit_general_queries() {
        let searcher = searcher(vec![]);
        let mut tasks = tokio::task::JoinSet::new();
        let plain = SearchRequest::new(query("気象庁 天気", &searcher.registry));
        searcher.start_official_entity_lookup(&plain, &mut tasks);
        assert!(tasks.is_empty());

        let mut named = SearchRequest::new(query("気象庁 公式サイト", &searcher.registry));
        named.engines = vec!["wikipedia".to_string()];
        searcher.start_official_entity_lookup(&named, &mut tasks);
        assert!(tasks.is_empty());

        let official = SearchRequest::new(query("気象庁の公式サイト", &searcher.registry));
        searcher.start_official_entity_lookup(&official, &mut tasks);
        assert_eq!(tasks.len(), 1);
        searcher.start_official_entity_lookup(&official, &mut tasks);
        assert_eq!(tasks.len(), 1);
        drop(tasks);
    }

    #[tokio::test]
    async fn official_lookups_keep_ready_results_when_the_other_path_stalls() {
        for entity_ready in [true, false] {
            let mut ready = tokio::task::JoinSet::new();
            ready.spawn(async { vec![SearchResult::new("https://example.org/", "Example")] });
            let mut stalled = tokio::task::JoinSet::new();
            stalled.spawn(std::future::pending());
            tokio::task::yield_now().await;
            let lookups = if entity_ready {
                [ready, stalled]
            } else {
                [stalled, ready]
            };
            let items = collect_official_sites(lookups, Instant::now(), Duration::ZERO)
                .await
                .unwrap();
            assert_eq!(items.len(), 1);
        }
    }

    #[tokio::test]
    async fn official_lookups_merge_overlapping_results_once() {
        let lookups = ["entity", "article"].map(|source| {
            let mut tasks = tokio::task::JoinSet::new();
            tasks.spawn(async move {
                vec![
                    SearchResult::new("https://example.org/", "Example"),
                    SearchResult::new(format!("https://example.org/{source}"), source),
                ]
            });
            tasks
        });
        let wait = Duration::from_secs(1);
        let items = collect_official_sites(lookups, Instant::now() + wait, wait)
            .await
            .unwrap();
        let mut container = ResultContainer::new();
        container.extend("official site", 1.0, items);
        assert_eq!(container.main_results().len(), 3);
    }

    #[tokio::test]
    async fn resolved_identifiers_rank_first_in_general_search() {
        let settings = Settings::defaults();
        let resolver =
            crate::engines::resolver::Resolver::from_config(settings.engine("resolver").unwrap())
                .unwrap();
        let web = FakeEngine::build("web", &["general"], 3, false);
        let searcher = searcher(vec![web, resolver]);
        for (text, expected) in [
            ("rfc 9110", "https://www.rfc-editor.org/rfc/rfc9110"),
            ("pep 8", "https://peps.python.org/pep-0008/"),
            ("10.1038/nature12345", "https://doi.org/10.1038/nature12345"),
            ("tokio-rs/tokio github", "https://github.com/tokio-rs/tokio"),
        ] {
            let request = SearchRequest::new(query(text, &searcher.registry));
            let response = searcher.search(request).await;
            assert!(
                response.results.iter().any(|hit| hit.engine == "web"),
                "{text}"
            );
            assert_eq!(response.results[0].engine, "resolver", "{text}");
            assert_eq!(response.results[0].url, expected, "{text}");
        }
    }

    #[test]
    fn a_named_specialised_source_is_asked_without_its_name() {
        let general = FakeEngine::build("web", &["general"], 1, false);
        let arxiv = FakeEngine::build("arxiv", &["science"], 1, false);
        let steam = FakeEngine::build("steam", &["games"], 1, false);
        let searcher = searcher(vec![general.clone(), arxiv, steam]);
        let selected = vec![general as EngineHandle];

        let request =
            SearchRequest::new(query("attention is all you need arxiv", &searcher.registry));
        let (routed, routed_request) = searcher.site_routes(&request, &selected).unwrap();
        assert_eq!(routed.len(), 1);
        assert_eq!(routed[0].name(), "arxiv");
        assert_eq!(
            routed_request.query.query_text(),
            "attention is all you need"
        );
        // Every other engine still gets the query as typed.
        assert_eq!(
            request.query.query_text(),
            "attention is all you need arxiv"
        );

        // Only developer/science sources are routed, and a lone name is not.
        let crates = FakeEngine::build("crates.io", &["it", "packages"], 1, false);
        let searcher_with_crates = searcher_for_routes(crates);
        let request = SearchRequest::new(query(
            "crates.io serde crate",
            &searcher_with_crates.registry,
        ));
        let (_, routed_request) = searcher_with_crates.site_routes(&request, &[]).unwrap();
        assert_eq!(routed_request.query.query_text(), "serde");

        let request = SearchRequest::new(query("steam engine history", &searcher.registry));
        assert!(searcher.site_routes(&request, &selected).is_none());
        let request = SearchRequest::new(query("arxiv", &searcher.registry));
        assert!(searcher.site_routes(&request, &selected).is_none());
    }

    #[test]
    fn local_index_diversity_keeps_order_and_exempts_single_host_indexes() {
        let hit = |host: &str, number| Hit {
            url: format!("https://{host}/{number}"),
            title: String::new(),
            snippet: String::new(),
            score: 1.0,
            semantic: None,
        };
        let same = (0..5).map(|i| hit("docs.example", i)).collect();
        assert_eq!(cap_per_host(same, 3).len(), 5);
        let mut mixed: Vec<_> = (0..5).map(|i| hit("docs.example", i)).collect();
        mixed.push(hit("reference.example", 0));
        let kept = cap_per_host(mixed, 3);
        assert_eq!(kept.len(), 4);
        assert_eq!(kept[0].url, "https://docs.example/0");
        assert_eq!(kept[2].url, "https://docs.example/2");
        assert_eq!(kept[3].url, "https://reference.example/0");
    }

    #[tokio::test]
    async fn raw_content_uses_and_isolates_request_languages() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let server = tokio::spawn(async move {
            for _ in 0..3 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let mut buffer = [0u8; 1024];
                loop {
                    let count = stream.read(&mut buffer).await.unwrap();
                    if count == 0 {
                        break;
                    }
                    request.extend_from_slice(&buffer[..count]);
                    if request.windows(4).any(|window| window == b"\r\n\r\n") {
                        break;
                    }
                }
                let request = String::from_utf8_lossy(&request).into_owned();
                let is_robots = request.starts_with("GET /robots.txt ");
                tx.send(request).unwrap();
                let body = if is_robots {
                    ""
                } else {
                    "<html><body>localized fixture text</body></html>"
                };
                let status = if is_robots { "404 Not Found" } else { "200 OK" };
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(response.as_bytes()).await.unwrap();
            }
        });

        let mut searcher = searcher(vec![]);
        searcher.page_reader = crate::fetch::PageReader::new(
            &searcher.settings.outgoing,
            &[("example.org".into(), address)],
        )
        .unwrap();
        let url = "http://example.org/article";
        let mut english = vec![SearchResult::new(url, "fixture")];
        searcher
            .attach_raw_content(
                &mut english,
                &crate::fetch::AcceptLanguage::parse("en-US").unwrap(),
                Instant::now() + Duration::from_secs(5),
            )
            .await;
        assert!(english[0].raw_content.is_some());
        let mut japanese = vec![SearchResult::new(url, "fixture")];
        searcher
            .attach_raw_content(
                &mut japanese,
                &crate::fetch::AcceptLanguage::parse("ja-JP").unwrap(),
                Instant::now() + Duration::from_secs(5),
            )
            .await;
        assert!(japanese[0].raw_content.is_some());

        let _robots = rx.recv().await.unwrap();
        let english_request = rx.recv().await.unwrap();
        let japanese_request = rx.recv().await.unwrap();
        assert!(
            english_request
                .to_ascii_lowercase()
                .contains("accept-language: en-us")
        );
        assert!(
            japanese_request
                .to_ascii_lowercase()
                .contains("accept-language: ja-jp")
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn expired_raw_deadline_retains_completed_results() {
        let searcher = searcher(vec![]);
        let mut results = vec![SearchResult::new("https://example.org/", "kept")];
        searcher
            .attach_raw_content(
                &mut results,
                &crate::fetch::AcceptLanguage::default(),
                Instant::now(),
            )
            .await;
        assert_eq!(results[0].title, "kept");
        assert!(results[0].raw_content.is_none());
        assert!(
            results[0]
                .raw_content_error
                .as_ref()
                .unwrap()
                .contains("too long")
        );
    }

    #[tokio::test]
    async fn raw_content_refuses_private_result_urls() {
        let searcher = searcher(vec![]);
        let mut results = vec![SearchResult::new(
            "http://127.0.0.1:9/private",
            "poisoned result",
        )];
        searcher
            .attach_raw_content(
                &mut results,
                &crate::fetch::AcceptLanguage::default(),
                Instant::now() + Duration::from_secs(5),
            )
            .await;
        assert!(results[0].raw_content.is_none());
        assert!(results[0].raw_content_truncated.is_none());
        assert_eq!(
            results[0].raw_content_status.as_deref(),
            Some("fetch_failed")
        );
    }

    #[tokio::test]
    async fn raw_content_statuses_report_success_and_limit() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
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
                let body = if is_robots {
                    ""
                } else {
                    "<html><body>fixture body text</body></html>"
                };
                let status = if is_robots { "404 Not Found" } else { "200 OK" };
                stream
                    .write_all(
                        format!(
                            "HTTP/1.1 {status}\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        )
                        .as_bytes(),
                    )
                    .await
                    .unwrap();
            }
        });

        let mut searcher = searcher(vec![]);
        searcher.page_reader = crate::fetch::PageReader::new(
            &searcher.settings.outgoing,
            &[("example.org".into(), address)],
        )
        .unwrap();
        let mut results = vec![
            SearchResult::new("http://example.org/first", "fixture"),
            SearchResult::new("http://example.org/second", "fixture"),
        ];
        Arc::make_mut(&mut searcher.settings)
            .search
            .raw_content_limit = 1;
        searcher
            .attach_raw_content(
                &mut results,
                &crate::fetch::AcceptLanguage::default(),
                Instant::now() + Duration::from_secs(5),
            )
            .await;
        assert_eq!(results[0].raw_content_status.as_deref(), Some("ok"));
        assert!(results[0].raw_content.is_some());
        assert!(results[0].raw_content_error.is_none());
        assert_eq!(
            results[1].raw_content_status.as_deref(),
            Some("not_requested")
        );
        assert!(results[1].raw_content.is_none());
        assert!(results[1].raw_content_truncated.is_none());
        server.abort();
    }

    #[tokio::test]
    async fn site_retry_preserves_first_pass_at_the_absolute_deadline() {
        let mut engine = FakeEngine::build("rust", &["general"], 1, false);
        let fake = Arc::get_mut(&mut engine).unwrap();
        fake.result_origin = "https://doc.rust-lang.org";
        fake.delay = Some(Duration::from_millis(65));
        let mut searcher = searcher(vec![engine.clone()]);
        Arc::make_mut(&mut searcher.settings)
            .search
            .site_scoped_retry = true;
        let request = SearchRequest::new(query("rust traits", &searcher.registry));
        let first = SearchResult::new("https://example.org/reference", "Rust traits");
        let results = searcher
            .site_scoped_retry(
                &request,
                vec![first.clone()],
                Instant::now() + Duration::from_millis(25),
            )
            .await;
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].url, first.url);
    }

    #[tokio::test]
    async fn site_retry_preserves_query_options() {
        let selected = FakeEngine::build("selected", &["general"], 0, true);
        let mut searcher = searcher(vec![selected.clone()]);
        Arc::make_mut(&mut searcher.settings)
            .search
            .site_scoped_retry = true;
        let mut original = query(":ja rust traits", &searcher.registry);
        original.safesearch = 2;
        original.time_range = Some(TimeRange::Week);
        original.locale = "ja-JP".into();
        let request = SearchRequest::new(original.clone());

        searcher
            .site_scoped_retry(
                &request,
                Vec::new(),
                Instant::now() + Duration::from_secs(10),
            )
            .await;

        let queries = selected.queries.lock().unwrap();
        assert_eq!(queries.len(), 1);
        let retried = &queries[0];
        assert_eq!(retried.query_text(), "site:doc.rust-lang.org rust traits");
        assert_eq!(retried.safesearch, original.safesearch);
        assert_eq!(retried.time_range, original.time_range);
        assert_eq!(retried.locale, original.locale);
        assert_eq!(retried.languages, original.languages);
        assert_eq!(retried.engine_refs, original.engine_refs);
    }

    #[tokio::test]
    async fn site_retry_does_not_expand_explicit_source_queries() {
        let selected = FakeEngine::build("selected", &["general"], 0, true);
        let mut searcher = searcher(vec![selected.clone()]);
        Arc::make_mut(&mut searcher.settings)
            .search
            .site_scoped_retry = true;
        let request = SearchRequest::new(query("!selected rust traits", &searcher.registry));
        searcher
            .site_scoped_retry(
                &request,
                Vec::new(),
                Instant::now() + Duration::from_secs(10),
            )
            .await;
        assert!(selected.queries.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn site_retry_ranks_by_original_terms_within_the_named_site() {
        let mut engine = FakeEngine::build("rust", &["general"], 0, false);
        Arc::get_mut(&mut engine).unwrap().result_urls = vec![
            "https://doc.rust-lang.org/book",
            "https://notdoc.rust-lang.org/rust/traits",
            "https://en.doc.rust-lang.org/rust/traits",
        ];
        let mut searcher = searcher(vec![engine]);
        Arc::make_mut(&mut searcher.settings)
            .search
            .site_scoped_retry = true;
        let request = SearchRequest::new(query("rust traits", &searcher.registry));
        let results = searcher
            .site_scoped_retry(
                &request,
                Vec::new(),
                Instant::now() + Duration::from_secs(10),
            )
            .await;
        assert_eq!(
            results
                .iter()
                .map(|hit| hit.url.as_str())
                .collect::<Vec<_>>(),
            [
                "https://en.doc.rust-lang.org/rust/traits",
                "https://doc.rust-lang.org/book"
            ]
        );
    }

    #[tokio::test]
    async fn site_retry_resorts_results_after_a_duplicate_only_boost() {
        let mut engine = FakeEngine::build("rust", &["general"], 1, false);
        Arc::get_mut(&mut engine).unwrap().result_origin = "https://doc.rust-lang.org";
        let mut searcher = searcher(vec![engine]);
        Arc::make_mut(&mut searcher.settings)
            .search
            .site_scoped_retry = true;
        let request = SearchRequest::new(query("rust traits", &searcher.registry));
        let result = |url, score| SearchResult {
            score,
            ..SearchResult::new(url, "Rust traits")
        };
        let first = result("https://example.org/reference", 10.0);
        let second = result("https://example.net/reference", 9.0);
        let duplicate = result("https://doc.rust-lang.org/rust/0", 2.0);
        let results = searcher
            .site_scoped_retry(
                &request,
                vec![first, second, duplicate],
                Instant::now() + Duration::from_secs(10),
            )
            .await;

        assert_eq!(results.len(), 3);
        assert_eq!(results[1].url, "https://doc.rust-lang.org/rust/0");
        assert_eq!(results[1].score, 9.5);
        assert_eq!(results[2].score, 9.0);
    }

    #[tokio::test]
    async fn site_retry_discounts_new_results_below_a_nonpositive_reference() {
        let mut engine = FakeEngine::build("rust", &["general"], 3, false);
        Arc::get_mut(&mut engine).unwrap().result_origin = "https://doc.rust-lang.org";
        let mut searcher = searcher(vec![engine]);
        Arc::make_mut(&mut searcher.settings)
            .search
            .site_scoped_retry = true;
        let mut request = SearchRequest::new(query("rust traits", &searcher.registry));
        request.explain = true;
        for score in [0.0, -10.0] {
            let reference = SearchResult {
                score,
                ..SearchResult::new("https://example.org/reference", "Rust traits")
            };
            let results = searcher
                .site_scoped_retry(
                    &request,
                    vec![reference],
                    Instant::now() + Duration::from_secs(10),
                )
                .await;
            assert_eq!(results.len(), 4);
            assert_eq!(results[0].url, "https://example.org/reference");
            assert!(results.windows(2).all(|pair| pair[0].score > pair[1].score));
            for item in &results[1..] {
                assert!((item.score_breakdown.unwrap().total() - item.score).abs() < 1e-9);
            }
        }
    }

    #[tokio::test]
    async fn non_general_categories_keep_score_order() {
        let mut preferred = FakeEngine::build("preferred", &["general", "news"], 2, false);
        Arc::get_mut(&mut preferred).unwrap().meta.weight = 10.0;
        let mut other = FakeEngine::build("other", &["general", "news"], 1, false);
        Arc::get_mut(&mut other).unwrap().result_origin = "https://example.org";
        let mut searcher = searcher(vec![preferred, other]);
        Arc::make_mut(&mut searcher.settings)
            .search
            .max_results_per_domain = 1;
        let mut request = SearchRequest::new(query("result", &searcher.registry));
        for (category, other_index) in [("general", 1), ("news", 2)] {
            request.categories = vec![category.into()];
            let results = searcher.search(request.clone()).await.results;
            assert_eq!(results.len(), 3);
            assert!(results[other_index].url.starts_with("https://example.org/"));
        }
    }

    #[test]
    fn engines_of_the_selected_category_are_used() {
        let searcher = searcher(vec![
            FakeEngine::build("web engine", &["general"], 1, true),
            FakeEngine::build("image engine", &["images"], 1, true),
        ]);
        let request = SearchRequest::new(query("cats", &searcher.registry));
        let selected: Vec<String> = searcher
            .select_engines(&request)
            .iter()
            .map(|engine| engine.name().to_string())
            .collect();
        assert_eq!(selected, vec!["web engine".to_string()]);
    }

    #[test]
    fn a_bang_selects_a_single_engine() {
        let searcher = searcher(vec![
            FakeEngine::build("web engine", &["general"], 1, true),
            FakeEngine::build("image engine", &["images"], 1, true),
        ]);
        let registry = searcher.registry.clone();
        let request = SearchRequest::new(query("!image_engine cats", &registry));
        let selected: Vec<String> = searcher
            .select_engines(&request)
            .iter()
            .map(|engine| engine.name().to_string())
            .collect();
        assert_eq!(selected, vec!["image engine".to_string()]);
    }

    /// The engine's own timeout is the ceiling when the deadline is far away.
    #[test]
    fn engine_budget_uses_the_engine_timeout_when_the_deadline_is_far() {
        let now = Instant::now();
        let budget = engine_budget(Duration::from_secs(4), now + Duration::from_secs(30), now);
        assert_eq!(budget, Some(Duration::from_secs(4)));
    }

    /// The search deadline cuts a slow engine short, so one slow engine cannot
    /// hold the whole request open.
    #[test]
    fn engine_budget_is_cut_by_the_search_deadline() {
        let now = Instant::now();
        let budget = engine_budget(
            Duration::from_secs(20),
            now + Duration::from_millis(300),
            now,
        );
        assert_eq!(budget, Some(Duration::from_millis(300)));
    }

    /// A request whose deadline has already passed must not start engines at all.
    /// Before this, a short `timeout_limit` was applied to every engine, so engines
    /// that had already answered in time were also reported as timeouts and their
    /// results were dropped (measured: a 45 ms engine failed under a 100 ms limit).
    #[test]
    fn engine_budget_is_none_after_the_deadline() {
        let now = Instant::now();
        assert_eq!(
            engine_budget(Duration::from_secs(4), now, now + Duration::from_millis(1)),
            None
        );
    }

    /// No observation yet: the engine's own timeout stays the ceiling.
    #[test]
    fn adaptive_budget_without_observations_uses_the_engine_timeout() {
        let now = Instant::now();
        assert_eq!(
            adaptive_engine_budget(
                0.0,
                Duration::from_secs(4),
                now + Duration::from_secs(30),
                now
            ),
            Some(Duration::from_secs(4))
        );
    }

    /// The observed latency scaled by the safety factor decides the budget.
    #[test]
    fn adaptive_budget_scales_with_the_observed_latency() {
        let now = Instant::now();
        assert_eq!(
            adaptive_engine_budget(
                1.0,
                Duration::from_secs(4),
                now + Duration::from_secs(30),
                now
            ),
            Some(Duration::from_secs(2)),
            "ewma 1.0s * factor 2.0"
        );
    }

    /// A fast engine is not cut below the safe floor.
    #[test]
    fn adaptive_budget_clamps_to_the_floor() {
        let now = Instant::now();
        assert_eq!(
            adaptive_engine_budget(
                0.05,
                Duration::from_secs(4),
                now + Duration::from_secs(30),
                now
            ),
            Some(MIN_ADAPTIVE_TIMEOUT),
            "ewma 0.05s * 2.0 = 0.1s is below the floor"
        );
    }

    /// A slow engine never gets more than its own configured timeout.
    #[test]
    fn adaptive_budget_is_capped_by_the_engine_timeout() {
        let now = Instant::now();
        assert_eq!(
            adaptive_engine_budget(
                30.0,
                Duration::from_secs(4),
                now + Duration::from_secs(60),
                now
            ),
            Some(Duration::from_secs(4))
        );
    }

    /// An engine timeout below the floor is its own floor.
    #[test]
    fn adaptive_budget_below_the_floor_uses_the_engine_timeout() {
        let now = Instant::now();
        assert_eq!(
            adaptive_engine_budget(
                0.01,
                Duration::from_millis(200),
                now + Duration::from_secs(30),
                now
            ),
            Some(Duration::from_millis(200))
        );
    }

    /// The whole-search deadline still cuts the adaptive budget short, and a
    /// passed deadline means the engine does not run at all.
    #[test]
    fn adaptive_budget_respects_the_search_deadline() {
        let now = Instant::now();
        assert_eq!(
            adaptive_engine_budget(
                1.0,
                Duration::from_secs(4),
                now + Duration::from_millis(300),
                now
            ),
            Some(Duration::from_millis(300))
        );
        assert_eq!(
            adaptive_engine_budget(
                1.0,
                Duration::from_secs(4),
                now,
                now + Duration::from_millis(1)
            ),
            None
        );
    }

    #[tokio::test]
    async fn timeout_restores_configured_budget_until_a_new_success() {
        let mut engine = FakeEngine::build("slow", &["general"], 1, false);
        let fake = Arc::get_mut(&mut engine).unwrap();
        fake.delay = Some(Duration::from_millis(600));
        fake.meta.timeout = Duration::from_secs(2);
        let searcher = searcher(vec![engine]);
        searcher.states.record_success(
            "slow",
            1,
            Duration::from_millis(100),
            &searcher.settings.search,
        );
        let request = SearchRequest::new(query("cats", &searcher.registry));

        let now = Instant::now();
        let budget = |remaining| {
            adaptive_engine_budget(
                searcher.states.latency_ewma("slow"),
                Duration::from_secs(2),
                now + remaining,
                now,
            )
        };
        assert_eq!(
            budget(Duration::from_secs(3)),
            Some(Duration::from_millis(500))
        );
        let first = searcher.search(request.clone()).await;
        assert_eq!(first.unresponsive_engines[0].error_type, "timeout");
        assert_eq!(budget(Duration::from_secs(3)), Some(Duration::from_secs(2)));
        assert_eq!(
            budget(Duration::from_millis(200)),
            Some(Duration::from_millis(200))
        );
        let recovered = searcher.search(request).await;
        assert_eq!(recovered.results.len(), 1);
        assert!(recovered.unresponsive_engines.is_empty());
        assert!(searcher.states.latency_ewma("slow") >= 0.6);
    }

    /// Below the result target the search keeps waiting: a category with few
    /// engines must not answer with nothing just because one engine is slow.
    #[tokio::test]
    async fn a_slow_engine_is_still_awaited_below_the_result_target() {
        let mut slow_engine = FakeEngine::build("slow", &["general"], 3, false);
        // Inside the search deadline but well past the grace window.
        Arc::get_mut(&mut slow_engine).unwrap().delay = Some(Duration::from_millis(600));
        let fast = FakeEngine::build("fast", &["general"], 1, false);
        let mut searcher = searcher(vec![slow_engine, fast]);
        searcher.settings = Arc::new({
            let mut settings = (*searcher.settings).clone();
            settings.search.early_stop_grace = 0.05;
            settings.search.staged_min_results = 5;
            settings
        });

        let request = SearchRequest::new(query("cats", &searcher.registry));
        let response = searcher.search(request).await;

        assert_eq!(
            response.results.len(),
            4,
            "the slow engine's results are kept: the target was not reached"
        );
    }
    #[tokio::test]
    async fn more_answers_do_not_extend_parallel_grace() {
        // Keep second < grace < late < second + grace with wide margins for busy CI runners.
        let engines = [
            ("anchor", 0),
            ("first", 0),
            ("second", 350),
            ("late", 1_000),
        ]
        .into_iter()
        .map(|(name, ms)| {
            let mut engine = FakeEngine::build(name, &["general"], 1, false);
            Arc::get_mut(&mut engine).unwrap().delay = Some(Duration::from_millis(ms));
            engine as EngineHandle
        })
        .collect();
        let mut searcher = searcher(engines);
        let settings = &mut Arc::make_mut(&mut searcher.settings).search;
        settings.early_stop_grace = 0.8;
        settings.staged_min_results = 1;
        let request = SearchRequest::new(query("needle", &searcher.registry));
        let response = searcher.search(request).await;
        assert_eq!(response.results.len(), 3);
        assert!(
            response
                .unresponsive_engines
                .iter()
                .any(|e| e.engine == "late")
        );
    }

    #[tokio::test]
    async fn both_early_stop_strategies_wait_for_distinct_eligible_results() {
        use crate::settings::SearchStrategy;

        for strategy in [SearchStrategy::Staged, SearchStrategy::Parallel] {
            let mut first = FakeEngine::build("first", &["general"], 0, false);
            Arc::get_mut(&mut first).unwrap().result_urls = vec![
                "https://example.com/one",
                "http://example.com/one?utm_source=test#top",
                "https://sub.excluded.test/result",
                "javascript:void(0)",
            ];
            let mut second = FakeEngine::build("second", &["general"], 1, false);
            Arc::get_mut(&mut second).unwrap().delay = Some(Duration::from_millis(160));
            let mut searcher = searcher(vec![first, second.clone()]);
            let settings = &mut Arc::make_mut(&mut searcher.settings).search;
            settings.early_stop_grace = 0.02;
            settings.staged_min_results = 2;
            settings.staged_tier = 1;
            let mut request = SearchRequest::new(query("needle", &searcher.registry));
            request.exclude_domains = vec!["excluded.test".into()];
            request.strategy = strategy;
            let response = searcher.search(request).await;
            assert_eq!(response.results.len(), 2, "{strategy:?}");
            assert_eq!(second.queries.lock().unwrap().len(), 1, "{strategy:?}");
            assert!(response.unresponsive_engines.is_empty(), "{strategy:?}");
        }
    }

    /// A straggler must not hold the request open to the deadline: once an
    /// engine has answered, the bounded wait gives the rest only the grace
    /// window and reports the cancelled ones as timeouts.
    #[tokio::test]
    async fn a_straggler_does_not_hold_the_search_open() {
        let mut slow_engine = FakeEngine::build("slow", &["general"], 1, false);
        // Long enough that waiting for it would fail the assertion below.
        Arc::get_mut(&mut slow_engine).unwrap().delay = Some(Duration::from_secs(2));
        // Two fast non-Wikimedia engines satisfy the early-stop threshold on their own.
        let fast_a = FakeEngine::build("fast_a", &["general"], 6, false);
        let fast_b = FakeEngine::build("fast_b", &["general"], 6, false);
        let mut searcher = searcher(vec![slow_engine, fast_a, fast_b]);
        searcher.settings = Arc::new({
            let mut settings = (*searcher.settings).clone();
            settings.search.early_stop_grace = 0.2;
            settings.search.staged_min_results = 10;
            settings
        });

        let request = SearchRequest::new(query("cats", &searcher.registry));
        let started = Instant::now();
        let response = searcher.search(request).await;
        let elapsed = started.elapsed();

        assert!(
            elapsed < Duration::from_millis(1_200),
            "the slow engine held the search for {elapsed:?}"
        );
        assert_eq!(response.results.len(), 12, "the fast engines still answer");
        assert!(
            response
                .unresponsive_engines
                .iter()
                .any(|engine| engine.engine == "slow"),
            "the cancelled engine is reported, not silently dropped"
        );
    }

    #[test]
    fn parallel_eligibility_waits_for_two_non_wiki_or_doc_catalog_plus_external() {
        let outcome = |engine: &str, urls: &[&str]| EngineOutcome {
            engine: engine.to_string(),
            weight: 1.0,
            items: Ok(urls
                .iter()
                .map(|url| EngineItem::Result(SearchResult::new(*url, "Title")))
                .collect()),
            elapsed: Duration::ZERO,
            suspended: false,
            reason: None,
        };
        let request = SearchRequest::new(query("rust", &EngineRegistry::default()));

        // Wikipedia + 1 external non-wiki engine does not arm early-stop yet.
        let mut elig = Eligibility::default();
        assert!(!elig.observe(
            &outcome("wikipedia", &["https://en.wikipedia.org/wiki/Rust"]),
            &request,
            2,
            true
        ));
        assert!(!elig.observe(
            &outcome("mwmbl", &["https://mwmbl.org/1"]),
            &request,
            2,
            true
        ));
        assert!(elig.observe(
            &outcome("e-gov laws", &["https://laws.e-gov.go.jp/1"]),
            &request,
            2,
            true
        ));

        // doc catalog + resolver alone is not enough, but doc catalog + 1 external is.
        let mut doc_elig = Eligibility::default();
        assert!(!doc_elig.observe(
            &outcome("doc catalog", &["https://doc.rust-lang.org/1"]),
            &request,
            2,
            true
        ));
        assert!(!doc_elig.observe(
            &outcome("resolver", &["https://docs.rs/tokio"]),
            &request,
            2,
            true
        ));
        assert!(doc_elig.observe(
            &outcome("mwmbl", &["https://mwmbl.org/1"]),
            &request,
            2,
            true
        ));
    }

    fn delayed(name: &str, categories: &[&str], results: usize, ms: u64) -> Arc<FakeEngine> {
        let mut engine = FakeEngine::build(name, categories, results, false);
        Arc::get_mut(&mut engine).unwrap().delay = Some(Duration::from_millis(ms));
        engine
    }

    async fn timed_search(engines: Vec<EngineHandle>, text: &str) -> (Duration, SearchResponse) {
        let mut searcher = searcher(engines);
        let settings = &mut Arc::make_mut(&mut searcher.settings).search;
        settings.early_stop_grace = 0.05;
        settings.staged_min_results = 10;
        let request = SearchRequest::new(query(text, &searcher.registry));
        let started = Instant::now();
        let response = searcher.search(request).await;
        (started.elapsed(), response)
    }

    fn timed_out(response: &SearchResponse, name: &str) -> bool {
        response
            .unresponsive_engines
            .iter()
            .any(|engine| engine.engine == name)
    }

    #[tokio::test]
    async fn academic_early_stop_waits_for_a_science_answer() {
        let engines: Vec<EngineHandle> = vec![
            FakeEngine::build("fast_a", &["general"], 6, false),
            FakeEngine::build("fast_b", &["general"], 6, false),
            delayed("crossref", &["science"], 1, 500),
            delayed("arxiv", &["science"], 1, 2_500),
        ];
        let (elapsed, response) = timed_search(engines, "protein folding paper").await;
        assert!(!timed_out(&response, "crossref"), "{elapsed:?}");
        assert!(timed_out(&response, "arxiv"), "{elapsed:?}");
    }

    #[tokio::test]
    async fn slow_science_engines_hold_an_academic_search_only_briefly() {
        let engines: Vec<EngineHandle> = vec![
            FakeEngine::build("fast_a", &["general"], 6, false),
            FakeEngine::build("fast_b", &["general"], 6, false),
            delayed("crossref", &["science"], 1, 2_500),
        ];
        let (elapsed, response) = timed_search(engines, "protein folding paper").await;
        assert!(elapsed >= SCIENCE_SOFT_WAIT, "{elapsed:?}");
        assert!(elapsed < Duration::from_millis(2_300), "{elapsed:?}");
        assert!(timed_out(&response, "crossref"));
        assert_eq!(response.results.len(), 12);
    }

    #[tokio::test]
    async fn empty_science_answers_release_the_academic_wait() {
        let engines: Vec<EngineHandle> = vec![
            FakeEngine::build("fast_a", &["general"], 6, false),
            FakeEngine::build("fast_b", &["general"], 6, false),
            FakeEngine::build("crossref", &["science"], 0, false),
            delayed("slow", &["general"], 1, 2_500),
        ];
        let (elapsed, response) = timed_search(engines, "protein folding paper").await;
        assert!(elapsed < SCIENCE_SOFT_WAIT, "{elapsed:?}");
        assert!(timed_out(&response, "slow"));
    }

    #[tokio::test]
    async fn wiki_hits_alone_cap_the_wait_for_stalled_external_engines() {
        let engines: Vec<EngineHandle> = vec![
            FakeEngine::build("wikipedia", &["general"], 10, false),
            delayed("mwmbl", &["general"], 1, 2_500),
            delayed("ndl search", &["general"], 1, 2_500),
        ];
        let (elapsed, response) = timed_search(engines, "cats").await;
        assert!(
            elapsed >= WIKI_ONLY_SOFT_WAIT + WIKI_ONLY_GRACE,
            "{elapsed:?}"
        );
        assert!(elapsed < Duration::from_millis(1_800), "{elapsed:?}");
        assert!(timed_out(&response, "mwmbl") && timed_out(&response, "ndl search"));
        assert_eq!(response.results.len(), 10);
    }

    #[test]
    fn a_deferred_index_opens_on_first_use() {
        let (directory, _searcher) = with_local_index(vec![]);
        let path = directory.path().display().to_string();
        let missing = directory.path().join("missing").display().to_string();
        let (local, wiki) = IndexSnapshot::deferred(&path, &missing).handles();
        {
            let pending = local.snapshot.read().unwrap();
            assert!(pending.is_deferred() && pending.local.is_none());
            assert!(pending.deferred_wiki.is_none());
        }
        assert!(local.is_some());
        assert!(!wiki.is_some());
        assert!(!local.snapshot.read().unwrap().is_deferred());
    }

    #[tokio::test]
    async fn standard_intent_expansion_routes_dev_academic_and_ja_queries() {
        let engines: Vec<EngineHandle> = vec![
            FakeEngine::build("wikipedia", &["general"], 1, false),
            FakeEngine::build("mwmbl", &["general"], 1, false),
            FakeEngine::build("e-gov laws", &["general"], 1, false),
            FakeEngine::build("ndl search", &["general", "science"], 1, false),
            FakeEngine::build("wiby", &["general"], 1, false),
            FakeEngine::build("mdn", &["general", "it"], 1, false),
            FakeEngine::build("stack overflow", &["it", "q&a"], 1, false),
            FakeEngine::build("github", &["it", "repositories"], 1, false),
            FakeEngine::build("hackernews", &["it", "news"], 1, false),
            FakeEngine::build("crates.io", &["it", "packages"], 1, false),
            FakeEngine::build("npm", &["it", "packages"], 1, false),
            FakeEngine::build("arxiv", &["science", "scientific publications"], 1, false),
            FakeEngine::build(
                "europepmc",
                &["science", "scientific publications"],
                1,
                false,
            ),
            FakeEngine::build("dblp", &["science", "scientific publications"], 1, false),
            FakeEngine::build(
                "crossref",
                &["science", "scientific publications"],
                1,
                false,
            ),
            FakeEngine::build(
                "semantic scholar",
                &["science", "scientific publications"],
                1,
                false,
            ),
        ];
        let searcher = searcher(engines);

        // Rust technical query expands dev engines + crates.io (not npm).
        let rust_resp = searcher
            .search(SearchRequest::new(query(
                "rust async tokio",
                &searcher.registry,
            )))
            .await;
        for name in ["stack overflow", "github", "hackernews", "mdn", "crates.io"] {
            assert!(
                rust_resp.engines.contains(&name.to_string()),
                "{name}: {:?}",
                rust_resp.engines
            );
        }
        assert!(!rust_resp.engines.contains(&"npm".to_string()));
        assert!(!rust_resp.engines.contains(&"arxiv".to_string()));

        // JS/TS query expands dev engines + npm (not crates.io).
        let ts_resp = searcher
            .search(SearchRequest::new(query(
                "typescript react hooks",
                &searcher.registry,
            )))
            .await;
        assert!(ts_resp.engines.contains(&"npm".to_string()));
        assert!(!ts_resp.engines.contains(&"crates.io".to_string()));

        // Academic query expands science engines (and skips unregistered openalex cleanly).
        let sci_resp = searcher
            .search(SearchRequest::new(query(
                "transformer attention paper",
                &searcher.registry,
            )))
            .await;
        for name in ["arxiv", "europepmc", "dblp", "crossref", "semantic scholar"] {
            assert!(
                sci_resp.engines.contains(&name.to_string()),
                "{name}: {:?}",
                sci_resp.engines
            );
        }

        // A CamelCase paper subject is not a developer query.
        let bio_resp = searcher
            .search(SearchRequest::new(query(
                "AlphaFold highly accurate protein structure prediction",
                &searcher.registry,
            )))
            .await;
        for name in ["stack overflow", "github", "hackernews"] {
            assert!(
                !bio_resp.engines.contains(&name.to_string()),
                "{name}: {:?}",
                bio_resp.engines
            );
        }

        // Explicit dev tokens still reach dev engines from an academic query.
        let both_resp = searcher
            .search(SearchRequest::new(query(
                "rust borrow checker paper",
                &searcher.registry,
            )))
            .await;
        for name in ["github", "arxiv"] {
            assert!(
                both_resp.engines.contains(&name.to_string()),
                "{name}: {:?}",
                both_resp.engines
            );
        }

        // Japanese general/legal query drops wiby and mdn while keeping ja/general sources.
        let ja_resp = searcher
            .search(SearchRequest::new(query(
                "個人情報保護法 条文",
                &searcher.registry,
            )))
            .await;
        assert!(!ja_resp.engines.contains(&"wiby".to_string()));
        assert!(!ja_resp.engines.contains(&"mdn".to_string()));
        for name in ["wikipedia", "e-gov laws", "ndl search", "mwmbl"] {
            assert!(
                ja_resp.engines.contains(&name.to_string()),
                "{name}: {:?}",
                ja_resp.engines
            );
        }
    }

    #[test]
    fn genre_cues_route_each_genre_and_ignore_tech_queries() {
        let route = |text: &str| {
            let understanding = crate::query::QueryUnderstanding::analyze(text);
            let lower = understanding.normalized.to_lowercase();
            let academic = is_academic_query(&lower);
            let technical = is_technical_query(&understanding, &lower, academic);
            genre_engines(&lower, technical, academic)
        };
        let cases: &[(&str, &[&str])] = &[
            ("rails authentication gem", &["rubygems"]),
            ("laravel queue", &["packagist"]),
            ("elixir websocket", &["hex"]),
            ("flutter state management", &["pub.dev"]),
            ("c# json serializer", &["nuget"]),
            ("flatpak obs studio", &["repology"]),
            ("serendipity meaning", &["wiktionary"]),
            ("侘寂とは", &["wiktionary"]),
            (
                "kyoto travel guide",
                &["openstreetmap", "photon", "wikivoyage"],
            ),
            ("東京国立博物館", &["openstreetmap", "photon", "wikivoyage"]),
            ("weather in osaka", &["open_meteo"]),
            ("東京の天気", &["open_meteo"]),
            ("olympics news", &["wikinews"]),
            ("最新 ニュース", &["wikinews"]),
            (
                "great gatsby book",
                &["ndl search", "wikisource", "wikibooks"],
            ),
            ("history of rome", &["wikisource", "wikibooks"]),
            ("einstein quotes", &["wikiquote"]),
            ("lion scientific name", &["wikispecies", "europepmc"]),
            ("monet painting", &["artic", "openverse", "wikicommons"]),
            ("home icon svg", &["iconify"]),
        ];
        for (text, expected) in cases {
            assert_eq!(route(text), *expected, "{text}");
        }
        for text in [
            "rust hash map",
            "javascript array map",
            "css source map",
            "python dict definition",
            "latest ubuntu release",
            "git history",
            "browser history",
            "book a flight",
            "cheap flights phoenix",
            "engine rpm limit",
            "music composer biography",
            "アクセス制御 設計",
            "個人情報保護法 条文",
            "transformer attention paper",
            "cats",
        ] {
            assert!(route(text).is_empty(), "{text}: {:?}", route(text));
        }
    }

    #[test]
    fn genre_sources_receive_the_query_without_cue_words() {
        let strip = |engine: &str, text: &str| {
            let parts: Vec<String> = text.split(' ').map(str::to_string).collect();
            genre_query_parts(engine, &parts).map(|kept| kept.join(" "))
        };
        for (engine, text, expected) in [
            ("wiktionary", "meaning of serendipity", "serendipity"),
            ("wiktionary", "侘寂とは", "侘寂"),
            ("openstreetmap", "京都の地図", "京都"),
            ("photon", "map of paris", "paris"),
            ("repology", "pacman package firefox", "firefox"),
            ("wikispecies", "scientific name of lion", "lion"),
            ("iconify", "home icon svg", "home"),
        ] {
            assert_eq!(strip(engine, text).as_deref(), Some(expected), "{text}");
        }
        // Nothing to drop, or nothing left to search: the query goes out as typed.
        assert_eq!(strip("wikinews", "olympics"), None);
        assert_eq!(strip("wikinews", "latest news"), None);
        assert_eq!(strip("mwmbl", "paris map"), None);
    }

    #[tokio::test]
    async fn genre_expansion_queries_added_sources_with_stripped_terms() {
        let dictionary = FakeEngine::build("wiktionary", &["dictionaries"], 1, false);
        let web = FakeEngine::build("mwmbl", &["general"], 1, false);
        let weather = FakeEngine::build("open_meteo", &["weather"], 1, false);
        let searcher = searcher(vec![dictionary.clone(), web.clone(), weather]);

        let response = searcher
            .search(SearchRequest::new(query(
                "serendipity meaning",
                &searcher.registry,
            )))
            .await;
        assert!(response.engines.contains(&"wiktionary".to_string()));
        assert_eq!(
            dictionary.queries.lock().unwrap()[0].query_text(),
            "serendipity"
        );
        assert_eq!(
            web.queries.lock().unwrap()[0].query_text(),
            "serendipity meaning"
        );

        // Without a configured place the weather source could only fail.
        let response = searcher
            .search(SearchRequest::new(query(
                "osaka weather",
                &searcher.registry,
            )))
            .await;
        assert!(!response.engines.contains(&"open_meteo".to_string()));
    }

    #[tokio::test]
    async fn failing_engines_are_reported_as_unresponsive() {
        let searcher = searcher(vec![FakeEngine::build("broken", &["general"], 0, true)]);
        let request = SearchRequest::new(query("cats", &searcher.registry));
        let response = searcher.search(request).await;
        assert!(response.results.is_empty());
        assert_eq!(response.unresponsive_engines.len(), 1);
        assert_eq!(response.unresponsive_engines[0].engine, "broken");
    }

    /// Health-aware ranking: a degraded engine moves behind a healthy one in
    /// the run order instead of ahead of it.
    #[tokio::test]
    async fn degraded_engines_run_behind_healthy_ones() {
        let searcher = searcher(vec![
            FakeEngine::build("bad", &["general"], 2, false),
            FakeEngine::build("good", &["general"], 2, false),
        ]);
        // Degrade "bad" (two soft failures suspend it briefly) and make
        // "good" look fast and healthy.
        searcher
            .states
            .record_failure("bad", FailureKind::Other, &searcher.settings.search);
        searcher
            .states
            .record_failure("bad", FailureKind::Other, &searcher.settings.search);
        searcher.states.record_success(
            "good",
            2,
            Duration::from_millis(40),
            &searcher.settings.search,
        );

        let request = SearchRequest::new(query("cats", &searcher.registry));
        let response = searcher.search(request).await;
        assert_eq!(
            response.engines.first().map(String::as_str),
            Some("good"),
            "the healthy engine is ranked first, got {response:?}"
        );
        assert!(
            response.engines.contains(&"bad".to_string()),
            "the degraded engine still ran as fallback"
        );
    }

    #[tokio::test]
    async fn pinned_offline_failure_or_empty_answer_stays_scoped() {
        for fails in [true, false] {
            let primary = FakeEngine::build("primary", &["general"], 0, fails);
            let backup = FakeEngine::build("backup", &["general"], 3, false);
            let searcher = searcher(vec![primary.clone(), backup.clone()]);
            let mut request = SearchRequest::new(query("cats", &searcher.registry));
            request.engines = vec!["primary".into(), "unknown".into()];
            let response = searcher.search(request).await;
            assert!(response.error.is_none());
            assert!(response.results.is_empty());
            assert_eq!(response.engines, ["primary"]);
            assert_eq!(response.unresponsive_engines.len(), usize::from(fails));
            assert_eq!(primary.queries.lock().unwrap().len(), 1);
            assert!(backup.queries.lock().unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn disabled_known_engine_does_not_select_defaults() {
        let backup = FakeEngine::build("backup", &["general"], 3, false);
        let searcher = searcher(vec![
            FakeEngine::build("primary", &["general"], 1, false),
            backup.clone(),
        ]);
        let mut request = SearchRequest::new(query("cats", &searcher.registry));
        request.engines = vec!["PRIMARY".into()];
        request.disabled_engines = vec!["primary".into()];
        let response = searcher.search(request).await;
        assert!(response.error.is_some());
        assert!(response.engines.is_empty());
        assert!(backup.queries.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn staged_failure_advances_only_to_selected_engines() {
        let other = FakeEngine::build("other", &["general"], 3, false);
        let mut searcher = searcher(vec![
            FakeEngine::build("primary", &["general"], 0, true),
            FakeEngine::build("backup", &["general"], 2, false),
            other.clone(),
        ]);
        Arc::make_mut(&mut searcher.settings).search.staged_tier = 1;
        let mut request = SearchRequest::new(query("cats", &searcher.registry));
        request.engines = vec!["primary".into(), "backup".into()];
        request.strategy = crate::settings::SearchStrategy::Staged;
        let response = searcher.search(request).await;
        assert_eq!(response.engines, ["primary", "backup"]);
        assert_eq!(response.unresponsive_engines[0].engine, "primary");
        assert_eq!(response.results.len(), 2);
        assert!(other.queries.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn staged_deadline_does_not_report_an_unstarted_tier() {
        let mut slow = FakeEngine::build("slow", &["general"], 1, false);
        Arc::get_mut(&mut slow).unwrap().delay = Some(Duration::from_millis(300));
        let backup = FakeEngine::build("backup", &["general"], 1, false);
        let mut searcher = searcher(vec![slow, backup.clone()]);
        Arc::make_mut(&mut searcher.settings).search.staged_tier = 1;
        let mut request = SearchRequest::new(query("cats", &searcher.registry));
        request.strategy = crate::settings::SearchStrategy::Staged;
        request.timeout_limit = Some(0.1);
        let response = searcher.search(request).await;
        assert_eq!(response.engines, ["slow"]);
        assert_eq!(response.unresponsive_engines.len(), 1);
        assert_eq!(response.unresponsive_engines[0].error_type, "timeout");
        assert!(backup.queries.lock().unwrap().is_empty());
    }

    #[test]
    fn a_queued_offline_search_does_not_start_after_its_deadline() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        runtime.block_on(async {
            let (release, blocked) = std::sync::mpsc::channel::<()>();
            let busy = tokio::task::spawn_blocking(move || blocked.recv());
            let engine = FakeEngine::build("queued", &["general"], 1, false);
            let searcher = searcher(vec![engine.clone()]);
            let mut request = SearchRequest::new(query("cats", &searcher.registry));
            request.timeout_limit = Some(0.1);
            let response = searcher.search(request).await;
            assert_eq!(response.unresponsive_engines[0].error_type, "timeout");

            drop(release);
            let _ = busy.await.unwrap();
            // The pool has one thread: this runs after anything still queued.
            tokio::task::spawn_blocking(|| ()).await.unwrap();
            assert!(engine.queries.lock().unwrap().is_empty());
        });
    }

    #[tokio::test]
    async fn answerers_may_not_outlive_the_search_deadline() {
        let started = Instant::now();
        let stalled = answers_before(
            started + Duration::from_millis(50),
            std::future::pending::<Vec<String>>(),
        );
        assert!(stalled.await.is_empty());
        assert!(started.elapsed() < Duration::from_secs(1));

        let instant = answers_before(started, std::future::ready(vec!["42".to_string()]));
        assert_eq!(instant.await, ["42"]);
    }

    #[tokio::test]
    async fn circuit_broken_bang_does_not_contact_other_engines() {
        let primary = FakeEngine::build("primary", &["general"], 0, false);
        let backup = FakeEngine::build("backup", &["general"], 2, false);
        let mut searcher = searcher(vec![primary.clone(), backup.clone()]);
        searcher.settings = Arc::new({
            let mut settings = (*searcher.settings).clone();
            settings.search.circuit = crate::settings::CircuitSettings {
                window: 2,
                minimum_samples: 2,
                failure_ratio: 1.0,
                ..Default::default()
            };
            settings
        });
        // Open the primary's circuit.
        searcher
            .states
            .record_failure("primary", FailureKind::Timeout, &searcher.settings.search);
        searcher
            .states
            .record_failure("primary", FailureKind::Timeout, &searcher.settings.search);

        let request = SearchRequest::new(query("!primary cats", &searcher.registry));
        assert_eq!(request.explicit_engines(), ["primary"]);
        let response = searcher.search(request).await;
        assert!(response.results.is_empty());
        assert_eq!(response.engines, ["primary"]);
        assert!(primary.queries.lock().unwrap().is_empty());
        assert!(backup.queries.lock().unwrap().is_empty());
        let primary = response
            .unresponsive_engines
            .iter()
            .find(|engine| engine.engine == "primary")
            .expect("the skipped primary is reported");
        assert!(
            primary.error_type.contains("circuit"),
            "the circuit skip is the reported reason, got {}",
            primary.error_type
        );
    }

    /// No fallback when the primary answered: the backup is not queried.
    #[tokio::test]
    async fn a_successful_primary_does_not_trigger_fallback() {
        let searcher = searcher(vec![
            FakeEngine::build("primary", &["general"], 2, false),
            FakeEngine::build("backup", &["general"], 3, false),
        ]);
        let mut request = SearchRequest::new(query("cats", &searcher.registry));
        request.engines = vec!["primary".to_string()];

        let response = searcher.search(request).await;
        assert_eq!(response.results.len(), 2);
        assert!(
            !response.engines.contains(&"backup".to_string()),
            "the backup must not run when the primary answered"
        );
    }

    /// Strict requests keep SearXNG semantics: no silent fallback.
    #[tokio::test]
    async fn strict_requests_do_not_fall_back() {
        let searcher = searcher(vec![
            FakeEngine::build("primary", &["general"], 0, true),
            FakeEngine::build("backup", &["general"], 3, false),
        ]);
        let mut request = SearchRequest::new(query("cats", &searcher.registry));
        request.engines = vec!["primary".to_string()];
        request.strict_engines = true;

        let response = searcher.search(request).await;
        assert!(response.results.is_empty());
        assert!(!response.engines.contains(&"backup".to_string()));
    }

    /// A request pinned to the local index never falls back to the network.
    #[tokio::test]
    async fn a_local_index_request_does_not_fall_back_to_network_engines() {
        let (directory, searcher) =
            with_local_index(vec![FakeEngine::build("web", &["general"], 5, false)]);
        let request = SearchRequest::new(query("!local_index needle", &searcher.registry));
        let response = searcher.search(request).await;
        assert!(response.error.is_none());
        assert_eq!(response.engines, ["local_index"]);
        assert_eq!(response.results.len(), 1);
        drop(directory);
    }

    #[tokio::test]
    async fn inapplicable_engines_are_skipped_without_failure() {
        let searcher = searcher(vec![
            FakeEngine::build_with_predicate(
                "syntax engine",
                &["general"],
                1,
                true,
                Some(Box::new(|query| query.query_text().starts_with("run:"))),
            ),
            FakeEngine::build("web engine", &["general"], 0, true),
        ]);
        let request = SearchRequest::new(query("ordinary query", &searcher.registry));
        let response = searcher.search(request).await;
        assert!(!response.engines.contains(&"syntax engine".to_string()));
        assert!(
            response
                .unresponsive_engines
                .iter()
                .all(|engine| engine.engine != "syntax engine")
        );
    }

    #[tokio::test]
    async fn matching_syntax_keeps_the_engine_in_the_run_set() {
        let searcher = searcher(vec![FakeEngine::build_with_predicate(
            "syntax engine",
            &["general"],
            0,
            true,
            Some(Box::new(|query| query.query_text().starts_with("run:"))),
        )]);
        let request = SearchRequest::new(query("run: value", &searcher.registry));
        let response = searcher.search(request).await;
        assert_eq!(response.engines, vec!["syntax engine".to_string()]);
        assert_eq!(response.unresponsive_engines.len(), 1);
    }

    #[tokio::test]
    async fn strict_engines_fails_on_unknown_names() {
        let searcher = searcher(vec![FakeEngine::build("web engine", &["general"], 1, true)]);
        let mut request = SearchRequest::new(query("cats", &searcher.registry));
        request.engines = vec!["web engine".to_string(), "nope".to_string()];
        request.strict_engines = true;
        let response = searcher.search(request).await;
        assert_eq!(response.error.as_deref(), Some("unknown engines: nope"),);
    }

    #[tokio::test]
    async fn rejected_bodies_are_never_published_and_probes_bypass_fresh_hits() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        let app = axum::Router::new().fallback(move || {
            let index = counter.fetch_add(1, Ordering::Relaxed);
            async move { ["broken", "captcha", "blocked", "valid", "broken"][index] }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mut engine = FakeEngine::build("web", &["general"], 1, false);
        let fake = Arc::get_mut(&mut engine).unwrap();
        fake.offline = false;
        fake.meta.base_url = Some(url.clone());
        let engine: EngineHandle = engine;
        let mut searcher = searcher(vec![engine.clone()]);
        let settings = Arc::make_mut(&mut searcher.settings);
        let mut config = crate::settings::EngineConfig::new("web", "mwmbl", "", &["general"]);
        config.base_url = Some(url);
        settings.engines = vec![config];
        searcher.network = Arc::new(Network::from_settings(settings).unwrap());
        settings.search.circuit = crate::settings::CircuitSettings {
            window: 1,
            minimum_samples: 1,
            open_seconds: 1,
            ..Default::default()
        };
        let request = SearchRequest::new(query("needle", &searcher.registry));
        let run = || {
            searcher.run_engine_catching(&engine, &request, Instant::now() + Duration::from_secs(3))
        };
        for kind in [
            FailureKind::Parse,
            FailureKind::Captcha,
            FailureKind::AccessDenied,
        ] {
            assert_eq!(run().await.items.unwrap_err(), kind);
            assert_eq!(searcher.cache.stats().entries, 0);
            searcher.states.reset();
        }
        assert!(run().await.items.is_ok());
        let latency = searcher.states.latency_ewma("web");
        assert!(run().await.items.is_ok());
        assert_eq!(searcher.states.latency_ewma("web"), latency);
        assert_eq!(calls.load(Ordering::Relaxed), 4);
        searcher
            .states
            .record_failure("web", FailureKind::Timeout, &searcher.settings.search);
        tokio::time::sleep(Duration::from_millis(1020)).await;
        assert_eq!(run().await.items.unwrap_err(), FailureKind::Parse);
        assert_eq!(calls.load(Ordering::Relaxed), 5);
        assert_eq!(searcher.states.snapshot()[0].circuit, CircuitState::Open);
        server.abort();
    }

    #[tokio::test]
    async fn search_counts_origin_requests_after_rejected_200_and_during_half_open_trials() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        let app = axum::Router::new().fallback(move || {
            let index = counter.fetch_add(1, Ordering::Relaxed);
            async move { ["broken", "broken", "valid", "broken", "valid"][index] }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let mut engine = FakeEngine::build("web", &["general"], 1, false);
        let fake = Arc::get_mut(&mut engine).unwrap();
        fake.offline = false;
        fake.meta.base_url = Some(url.clone());

        let mut searcher = searcher(vec![engine]);
        let settings = Arc::make_mut(&mut searcher.settings);
        let mut config = crate::settings::EngineConfig::new("web", "mwmbl", "", &["general"]);
        config.base_url = Some(url);
        settings.engines = vec![config];
        searcher.network = Arc::new(Network::from_settings(settings).unwrap());
        settings.search.ban_time_on_fail = 0;
        settings.search.circuit = crate::settings::CircuitSettings {
            window: 3,
            minimum_samples: 3,
            failure_ratio: 1.0,
            open_seconds: 1,
            ..Default::default()
        };

        let run_search =
            || searcher.search(SearchRequest::new(query("needle", &searcher.registry)));

        // Rejected HTTP 200 responses must not populate the cache, so the next search hits origin.
        let first = run_search().await;
        assert!(first.results.is_empty());
        assert_eq!(first.unresponsive_engines[0].error_type, "parsing error");
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert_eq!(searcher.cache.stats().entries, 0);

        let second = run_search().await;
        assert!(second.results.is_empty());
        assert_eq!(calls.load(Ordering::Relaxed), 2);
        assert_eq!(searcher.cache.stats().entries, 0);

        // An accepted HTTP 200 populates the cache and serves the following closed-circuit search.
        let third = run_search().await;
        assert_eq!(third.results.len(), 1);
        assert_eq!(calls.load(Ordering::Relaxed), 3);
        assert_eq!(searcher.cache.stats().entries, 1);

        let cached = run_search().await;
        assert_eq!(cached.results.len(), 1);
        assert_eq!(calls.load(Ordering::Relaxed), 3);

        for _ in 0..3 {
            searcher
                .states
                .record_failure("web", FailureKind::Timeout, &searcher.settings.search);
        }
        assert_eq!(searcher.states.snapshot()[0].circuit, CircuitState::Open);

        // During a half-open trial, a fresh cache hit must not close the probe without origin I/O.
        tokio::time::sleep(Duration::from_millis(1020)).await;
        let failed_probe = run_search().await;
        assert!(failed_probe.results.is_empty());
        assert_eq!(
            failed_probe.unresponsive_engines[0].error_type,
            "parsing error"
        );
        assert_eq!(calls.load(Ordering::Relaxed), 4);
        assert_eq!(searcher.states.snapshot()[0].circuit, CircuitState::Open);

        let skipped = run_search().await;
        assert!(skipped.results.is_empty());
        assert_eq!(skipped.unresponsive_engines[0].error_type, "circuit open");
        assert_eq!(calls.load(Ordering::Relaxed), 4);

        // Failed trials double the open backoff from 1s to 2s.
        tokio::time::sleep(Duration::from_millis(2020)).await;
        let recovered_probe = run_search().await;
        assert_eq!(recovered_probe.results.len(), 1);
        assert_eq!(calls.load(Ordering::Relaxed), 5);
        assert_eq!(searcher.states.snapshot()[0].circuit, CircuitState::Closed);

        let after_recovery = run_search().await;
        assert_eq!(after_recovery.results.len(), 1);
        assert_eq!(calls.load(Ordering::Relaxed), 5);
        server.abort();
    }

    #[tokio::test]
    async fn a_panicking_trial_reopens_its_circuit() {
        let engine = FakeEngine::panicking("kaput", &["general"]);
        let mut searcher = searcher(vec![engine]);
        let settings = &mut Arc::make_mut(&mut searcher.settings).search;
        settings.ban_time_on_fail = 0;
        settings.circuit = crate::settings::CircuitSettings {
            window: 2,
            minimum_samples: 2,
            failure_ratio: 1.0,
            open_seconds: 1,
            ..Default::default()
        };
        for _ in 0..2 {
            searcher
                .states
                .record_failure("kaput", FailureKind::Other, settings);
        }
        tokio::time::sleep(Duration::from_millis(1_020)).await;
        let response = searcher
            .search(SearchRequest::new(query("needle", &searcher.registry)))
            .await;
        assert_eq!(
            response.unresponsive_engines[0].error_type,
            "engine panicked"
        );
        let snapshot = &searcher.states.snapshot()[0];
        assert_eq!(snapshot.circuit, crate::engine::state::CircuitState::Open);
        assert_eq!(snapshot.stats.errors, 3);
    }

    #[tokio::test]
    async fn a_panicking_engine_is_a_recorded_failure_not_a_dead_search() {
        let panic = FakeEngine::panicking("kaput", &["general"]);
        let good = FakeEngine::build("good", &["general"], 2, false);
        let searcher = searcher(vec![panic, good]);
        for round in 1..=2 {
            let response = searcher
                .search(SearchRequest::new(query("needle", &searcher.registry)))
                .await;
            assert!(response.error.is_none(), "round {round}: search answers");
            assert_eq!(
                response.results.len(),
                2,
                "round {round}: the healthy engine's results survive"
            );
            let dead = response
                .unresponsive_engines
                .iter()
                .find(|entry| entry.engine == "kaput")
                .expect("the panicking engine is listed as unresponsive");
            assert_eq!(dead.error_type, "engine panicked");
        }
        // The failure was recorded twice, so the breaker can see the engine:
        // without the isolation the panic unwound past `record_failure`.
        let snapshot = searcher
            .states
            .snapshot()
            .into_iter()
            .find(|s| s.engine == "kaput")
            .expect("the panicking engine has state");
        assert_eq!(snapshot.stats.errors, 2);
        assert_eq!(snapshot.consecutive_failures, 2);
    }

    #[tokio::test]
    async fn strict_engines_passes_when_all_names_exist() {
        let searcher = searcher(vec![FakeEngine::build("web engine", &["general"], 1, true)]);
        let mut request = SearchRequest::new(query("cats", &searcher.registry));
        request.engines = vec!["web engine".to_string()];
        request.strict_engines = true;
        let response = searcher.search(request).await;
        assert!(response.error.is_none());
    }

    #[tokio::test]
    async fn unknown_engine_names_fall_back_without_strict() {
        let searcher = searcher(vec![FakeEngine::build("web engine", &["general"], 1, true)]);
        let mut request = SearchRequest::new(query("cats", &searcher.registry));
        request.engines = vec!["nope".to_string()];
        let response = searcher.search(request).await;
        assert!(response.error.is_none());
    }

    #[tokio::test]
    async fn no_engine_selected_is_an_error() {
        let searcher = searcher(vec![FakeEngine::build(
            "image engine",
            &["images"],
            1,
            true,
        )]);
        let mut request = SearchRequest::new(query("cats", &searcher.registry));
        request.categories = vec!["videos".to_string()];
        let response = searcher.search(request).await;
        assert!(response.error.is_some());
    }

    #[tokio::test]
    async fn external_bangs_redirect() {
        let searcher = searcher(vec![FakeEngine::build("web engine", &["general"], 1, true)]);
        let request = SearchRequest::new(query("!!w cats", &searcher.registry));
        let response = searcher.search(request).await;
        assert_eq!(
            response.redirect_url.as_deref(),
            Some("https://en.wikipedia.org/wiki/Special:Search?search=cats")
        );
    }

    #[tokio::test]
    async fn suspended_engines_are_skipped() {
        let searcher = searcher(vec![FakeEngine::build("broken", &["general"], 0, true)]);
        searcher.states.record_failure(
            "broken",
            FailureKind::TooManyRequests,
            &searcher.settings.search,
        );
        let request = SearchRequest::new(query("cats", &searcher.registry));
        let response = searcher.search(request).await;
        assert_eq!(response.unresponsive_engines.len(), 1);
        assert!(response.unresponsive_engines[0].suspended);
        assert_eq!(
            response.unresponsive_engines[0].error_type,
            "too many requests"
        );
    }

    #[tokio::test]
    async fn an_open_circuit_skips_the_engine_with_a_reason() {
        let engine = FakeEngine::build("flaky", &["general"], 1, false);
        let mut searcher = searcher(vec![engine.clone()]);
        Arc::make_mut(&mut searcher.settings).search.circuit = crate::settings::CircuitSettings {
            window: 2,
            minimum_samples: 2,
            failure_ratio: 1.0,
            ..crate::settings::CircuitSettings::default()
        };
        // Two soft failures in a window of two open the circuit.
        searcher
            .states
            .record_failure("flaky", FailureKind::Timeout, &searcher.settings.search);
        searcher
            .states
            .record_failure("flaky", FailureKind::Timeout, &searcher.settings.search);

        let request = SearchRequest::new(query("cats", &searcher.registry));
        let response = searcher.search(request).await;

        assert!(response.results.is_empty(), "the engine never ran");
        assert!(
            engine.queries.lock().unwrap().is_empty(),
            "the circuit kept the request from being built"
        );
        let entry = response
            .unresponsive_engines
            .iter()
            .find(|entry| entry.engine == "flaky")
            .expect("the skipped engine is still reported");
        assert_eq!(entry.error_type, "circuit open");
        assert!(entry.suspended, "a skipped engine is reported as suspended");
    }
}
#[cfg(test)]
mod tests {
    #[test]
    fn unresponsive_labels_distinguish_resting_from_suspended() {
        assert_eq!(
            unresponsive_text("resting", true),
            "Resting: no results lately"
        );
        assert_eq!(
            unresponsive_text("parsing error", true),
            "Suspended: Parsing error"
        );
        assert_eq!(unresponsive_text("timeout", false), "Timeout");
        assert_eq!(
            unresponsive_text("engine panicked", false),
            "Engine panicked"
        );
        assert_eq!(
            unresponsive_text("circuit open", true),
            "Circuit open: skipped after repeated failures"
        );
        assert_eq!(
            unresponsive_text("circuit half-open", true),
            "Circuit half-open: trial in progress"
        );
        assert_eq!(
            unresponsive_text("anything else", false),
            "Unexpected error"
        );
    }

    use super::*;

    #[test]
    fn timeout_limit_validation_rejects_non_finite_and_out_of_range_values() {
        assert!(is_valid_timeout_limit(3.0));
        assert!(is_valid_timeout_limit(MAX_TIMEOUT_LIMIT));
        for value in [
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NAN,
            0.0,
            -1.0,
            MAX_TIMEOUT_LIMIT + 0.1,
            1e300,
        ] {
            assert!(
                !is_valid_timeout_limit(value),
                "timeout_limit {value} must be rejected"
            );
        }
    }

    #[test]
    fn invalid_timeout_limit_overrides_fall_back_to_the_configured_value() {
        assert_eq!(resolve_timeout_limit(Some(2.5), 3.0), 2.5);
        assert_eq!(resolve_timeout_limit(None, 3.0), 3.0);
        for value in [f64::INFINITY, f64::NEG_INFINITY, f64::NAN, 0.0, -1.0] {
            assert_eq!(
                resolve_timeout_limit(Some(value), 3.0),
                3.0,
                "timeout_limit {value} must fall back"
            );
        }
    }

    #[test]
    fn cosine_similarity_behaves_as_expected() {
        assert!((dot(&[1.0f32, 0.0], &[1.0f32, 0.0]) - 1.0).abs() < 1e-6);
        assert!((dot(&[1.0f32, 0.0], &[0.0f32, 1.0])).abs() < 1e-6);
        assert_eq!(dot(&[], &[1.0]), 0.0);
        assert_eq!(dot(&[1.0f32], &[1.0, 0.0]), 0.0);
    }

    #[test]
    fn local_answers_suffice_accepts_positive_hybrid_rrf_scores() {
        let mut settings = Settings::default();
        settings.search.local_first_min_results = 1;
        settings.search.local_first_min_score = 1.0;
        let searcher = Searcher::new(settings).unwrap();
        let request = SearchRequest::new(Query::parse("rust", &EngineRegistry::default(), &[]));
        let make_answers = |hybrid_rrf, score, semantic| {
            let mut answers = BTreeMap::new();
            answers.insert(
                "local_index",
                IndexAnswer {
                    elapsed: Duration::from_millis(1),
                    more: false,
                    hybrid_rrf,
                    hits: Ok(vec![Hit {
                        url: "https://example.test/rust".into(),
                        title: "Rust".into(),
                        snippet: "Systems programming".into(),
                        score,
                        semantic,
                    }]),
                },
            );
            answers
        };
        let close = |container: &mut ResultContainer| {
            container.close(|_| 1.0, &[], 0.0, "", 0.0);
        };
        assert!(!searcher.local_answers_suffice(
            &make_answers(false, 0.015, None),
            &request,
            close
        ));
        assert!(searcher.local_answers_suffice(
            &make_answers(true, 0.015, Some(0.4)),
            &request,
            close
        ));
        assert!(!searcher.local_answers_suffice(
            &make_answers(true, 0.015, Some(-0.1)),
            &request,
            close
        ));
    }

    #[tokio::test]
    async fn accepts_status_passes_non_2xx_response_to_engine_parse() {
        use crate::engine::{Engine, EngineItem, EngineMeta, EngineRequest, EngineResponse};

        struct StatusAwareEngine {
            meta: EngineMeta,
            url: String,
        }

        impl Engine for StatusAwareEngine {
            fn meta(&self) -> &EngineMeta {
                &self.meta
            }

            fn build_request(
                &self,
                _query: &Query,
                _pageno: u32,
            ) -> Result<EngineRequest, crate::engine::EngineError> {
                Ok(EngineRequest::get(self.url.clone()))
            }

            fn accepts_status(&self, status: u16) -> bool {
                status == 404
            }

            fn parse(
                &self,
                response: &EngineResponse,
                _query: &Query,
            ) -> Result<Vec<EngineItem>, crate::engine::EngineError> {
                assert_eq!(response.status, 404);
                Ok(Vec::new())
            }
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let app = axum::Router::new().route(
                "/empty",
                axum::routing::get(|| async {
                    (axum::http::StatusCode::NOT_FOUND, r#"{"code":"404001"}"#)
                }),
            );
            axum::serve(listener, app).await.unwrap();
        });

        let mut settings = Settings::defaults();
        settings.search.local_index_path.clear();
        settings.search.wikipedia_index_path.clear();
        let mut config =
            crate::settings::EngineConfig::new("status-aware", "status_aware", "sa", &["general"]);
        config.base_url = Some(format!("http://{addr}"));
        config.disabled = Some(false);
        settings.engines = vec![config.clone()];
        let searcher = Searcher::new(settings).unwrap();
        let engine: EngineHandle = Arc::new(StatusAwareEngine {
            meta: EngineMeta::from_config(
                &config,
                crate::engine::EngineDefaults {
                    categories: &["general"],
                    shortcut: "sa",
                    paging: false,
                    time_range_support: false,
                    safesearch: false,
                    language_support: false,
                    weight: 1.0,
                    timeout: 2.0,
                },
            ),
            url: format!("http://{addr}/empty"),
        });
        let request = SearchRequest::new(Query::parse("test", &searcher.registry, &[]));
        let outcome = searcher
            .run_engine_inner(
                &engine,
                &request,
                Duration::from_secs(2),
                Instant::now() + Duration::from_secs(2),
                false,
                &mut false,
            )
            .await;
        assert_eq!(outcome.unwrap().len(), 0);
        server.abort();
    }

    #[test]
    fn response_cache_returns_hits_until_cleared_and_skips_raw_content() {
        let registry = EngineRegistry::default();
        let req = SearchRequest::new(Query::parse("rust async", &registry, &[]));
        let key = response_cache_key(&req, SearchMode::Hybrid, false).expect("cacheable key");
        assert!(response_cache_key(&req, SearchMode::Hybrid, true).is_none());
        let mut short_req = req.clone();
        short_req.timeout_limit = Some(0.5);
        assert_ne!(
            Some(key.clone()),
            response_cache_key(&short_req, SearchMode::Hybrid, false)
        );
        let cache = ResponseCache::new(Duration::from_secs(60));
        assert!(cache.get(&key).is_none());
        let mut resp = SearchResponse::new(&req.query);
        resp.results
            .push(SearchResult::new("https://doc.rust-lang.org/", "Rust"));
        cache.insert(key.clone(), resp.clone());
        assert_eq!(cache.get(&key).unwrap().results.len(), 1);
        cache.clear();
        assert!(cache.get(&key).is_none());

        let mut raw_req = req.clone();
        raw_req.include_raw_content = true;
        assert!(response_cache_key(&raw_req, SearchMode::Hybrid, false).is_none());
        assert!(response_cache_key(&req, SearchMode::LocalOnly, false).is_none());
    }

    #[test]
    fn distill_nl_query_extracts_keywords_and_cross_lingual_aliases() {
        assert_eq!(distill_nl_query("rust tokio"), None);
        let en = distill_nl_query("how to read parquet files with duckdb in python efficiently")
            .expect("long EN NL question");
        assert!(en.contains("parquet") && en.contains("duckdb"));
        assert!(!en.contains("how"));

        let ja = distill_nl_query(
            "Rustで非同期処理のエラーハンドリングをどうやって設計するのが良いですか？",
        )
        .expect("long JA NL question");
        assert!(ja.contains("rust"));
        assert!(ja.contains("async") || ja.contains("error"));
    }

    #[test]
    fn url_semantic_hint_extracts_readable_path_words() {
        let hint =
            url_semantic_hint("https://doc.rust-lang.org/book/ch21-03-graceful-shutdown.html?q=1");
        assert!(hint.contains("doc.rust-lang.org"));
        assert!(hint.contains("graceful"));
        assert!(hint.contains("shutdown"));
        assert!(!hint.contains("q=1"));
        assert!(url_semantic_hint("not a url").is_empty());
    }
}
