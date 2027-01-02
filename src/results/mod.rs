//! Result collection, scoring and ordering, ported from `searx/results.py`
//! and `searx/result_types/`.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::canonical_host::{
    HostDecision, normalize_wikipedia_spaces, rewrite_bare_wikipedia_url,
    rewrite_url_with_decision, rewrite_wikipedia_title_query,
};
use crate::engine::EngineItem;

pub(crate) mod rank;

pub use rank::{
    ScoreBreakdown, canonical_host_for_query, diversify_by_host, page_language, query_terms,
    relevance_score,
};

/// Hasher for short-lived string keys (dedup keys, titles): the native
/// `hash64_fast` kernel (FNV-1a fallback) beats SipHash on every probe, and no
/// map here ever exposes its iteration order.
#[derive(Default)]
struct KeyHasher(u64);

impl std::hash::Hasher for KeyHasher {
    fn write(&mut self, bytes: &[u8]) {
        let hashed = key_hash64(bytes);
        self.0 = (self.0.rotate_left(5) ^ hashed).wrapping_mul(0x2545_F491_4F6C_DD1D);
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

fn key_hash64(bytes: &[u8]) -> u64 {
    #[cfg(feature = "native-kernels")]
    {
        crate::native_kernels::hash64_fast(bytes)
    }
    #[cfg(not(feature = "native-kernels"))]
    {
        bytes.iter().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3)
        })
    }
}

/// A `HashMap` keyed by strings with [`KeyHasher`].
type FastHashMap<V> = HashMap<String, V, std::hash::BuildHasherDefault<KeyHasher>>;

pub(crate) use rank::diversify_for_query;
use rank::order_results;

/// Result priority, upstream `MainResult.PriorityType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Priority {
    /// The engine explicitly marked the result as unimportant.
    Low,
    #[default]
    Medium,
    /// Answers / direct hits, always ranked first.
    High,
}

impl Priority {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }
}

/// Template used to render a result, upstream `result.template`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Template {
    #[default]
    Default,
    Images,
    Videos,
    Map,
    Music,
    Packages,
    /// Key/value rows from a database backed engine (upstream keyvalue.html).
    KeyValue,
}

impl Template {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Images => "images",
            Self::Videos => "videos",
            Self::Map => "map",
            Self::Music => "music",
            Self::Packages => "packages",
            Self::KeyValue => "keyvalue",
        }
    }
}

/// One search result, upstream `MainResult` / `LegacyResult`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SearchResult {
    pub url: String,
    pub title: String,
    #[serde(default)]
    pub content: String,
    /// The engine that produced the result (first one wins).
    pub engine: String,
    /// Every engine that produced this result.
    #[serde(default)]
    pub engines: Vec<String>,
    /// 1-based positions inside each engine's result list.
    #[serde(default)]
    pub positions: Vec<u32>,
    #[serde(default)]
    pub score: f64,
    #[serde(default)]
    pub category: String,
    #[serde(default, serialize_with = "serialize_template")]
    pub template: Template,
    #[serde(
        default,
        skip_serializing_if = "is_medium",
        serialize_with = "serialize_priority"
    )]
    pub priority: Priority,
    #[serde(
        rename = "publishedDate",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub published_date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumbnail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub img_src: Option<String>,
    /// Engine specific extra fields (length, views, licence, ...).
    ///
    /// Upstream serialises these as one `"key: value | key: value"` string in
    /// the JSON API, so we do the same.
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        serialize_with = "serialize_metadata"
    )]
    pub metadata: BTreeMap<String, String>,
    /// A short URL shown in the UI.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pretty_url: Option<String>,
    /// Which extra result page this came from (0 = page 1).
    #[serde(skip)]
    pub deep_page: u32,
    /// Readable page text, only when the request asked for raw content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_content: Option<String>,
    /// Whether optional raw content was cut at the configured character limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_content_truncated: Option<bool>,
    /// Why the body is missing or degraded, only when the request asked for
    /// raw content: `ok`, `not_requested`, `too_large`, `fetch_failed`,
    /// `robots_blocked`, `extract_failed`, `render_failed` or `unknown`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_content_status: Option<String>,
    /// Short reader message behind `raw_content_status`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_content_error: Option<String>,
    /// Query-focused passages extracted from `raw_content`, when requested.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub highlights: Vec<String>,
    /// 転載統合（distillation）でこの結果にまとめた転載元のタイトルと URL。
    ///
    /// SearXNG には無い上流超えの蒸留: 同じ原発表の転載（ベンダー公告 → 記事 → ミラー）を
    /// 1 件に統合し、独立した根拠を数え誤らせないようにする（D47）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub merged_sources: Vec<String>,
    /// Where the evidence came from: `local`, `external` or `hybrid` (both).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_family: Option<String>,
    /// 検索クエリとの関連性（0.0〜1.0）。蒸留の可視化と、転載統合時の代表選択に使う。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relevance_score: Option<f64>,
    /// Components of `score`, only when the request asked for an explanation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub score_breakdown: Option<ScoreBreakdown>,
}

fn is_medium(priority: &Priority) -> bool {
    *priority == Priority::Medium
}

/// Upstream renders `default.html`, `images.html`, ... in its JSON API.
fn serialize_template<S>(template: &Template, serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    serializer.serialize_str(&format!("{}.html", template.as_str()))
}

/// Upstream keeps the engine metadata as one human readable string.
fn serialize_metadata<S>(
    metadata: &BTreeMap<String, String>,
    serializer: S,
) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    let text = metadata
        .iter()
        .map(|(key, value)| format!("{key}: {value}"))
        .collect::<Vec<_>>()
        .join(" | ");
    serializer.serialize_str(&text)
}

/// Upstream uses an empty string for the default priority.
fn serialize_priority<S>(priority: &Priority, serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    serializer.serialize_str(match priority {
        Priority::Medium => "",
        other => other.as_str(),
    })
}

impl SearchResult {
    pub fn new(url: impl Into<String>, title: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            title: title.into(),
            ..Default::default()
        }
    }

    pub fn with_content(mut self, content: impl Into<String>) -> Self {
        self.content = content.into();
        self
    }

    pub fn with_template(mut self, template: Template) -> Self {
        self.template = template;
        self
    }

    pub fn with_metadata(mut self, key: &str, value: impl Into<String>) -> Self {
        self.metadata.insert(key.to_string(), value.into());
        self
    }
}

/// An infobox, upstream `Infobox`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Infobox {
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub img_src: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub urls: Vec<InfoboxUrl>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub attributes: BTreeMap<String, String>,
    #[serde(default)]
    pub engine: String,
}

/// A link of an infobox (`urls` in the infobox template).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct InfoboxUrl {
    pub title: String,
    pub url: String,
}

/// Engine timing, upstream `Timing`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Timing {
    pub engine: String,
    pub total: f64,
    pub load: f64,
}

/// An engine that did not answer, upstream `UnresponsiveEngine`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct UnresponsiveEngine {
    pub engine: String,
    #[serde(rename = "error_type")]
    pub error_type: String,
    pub suspended: bool,
}

/// Ranking coefficients blended into the position-fusion score.
///
/// The existing terms keep their meaning: relevance is the URL + title +
/// body coverage term and authority the canonical-site term. Consensus and
/// text_match are additive and default to zero for callers that use
/// ResultContainer::close, so the historical ranking API is unchanged.
#[derive(Debug, Clone, Copy, Default)]
pub struct RankingOptions {
    pub relevance: f64,
    pub authority: f64,
    /// Weight of multi-source agreement, discounted by reciprocal rank fusion.
    pub consensus: f64,
    /// Weight of title/snippet coverage and freshness/quality adjustments.
    pub text_match: f64,
}

/// How aggressively duplicate pages are collapsed while collecting results.
///
/// Both rules are conservative: a URL is only rewritten when it carries an
/// unmistakable copy marker, and a body match needs the same title and a
/// near-identical snippet. Turning them off restores the previous
/// URL-only deduplication, which is what the offline regression uses as its
/// baseline.
#[derive(Debug, Clone, Copy)]
pub struct DedupPolicy {
    /// Fold copy markers and known documentation aliases into one key.
    pub url_variants: bool,
    /// Merge same-host results whose title and body are nearly identical.
    pub near_duplicates: bool,
}

impl Default for DedupPolicy {
    fn default() -> Self {
        Self {
            url_variants: true,
            near_duplicates: true,
        }
    }
}

/// Collects, deduplicates and scores the results of all engines.
#[derive(Debug, Default)]
pub struct ResultContainer {
    main: Vec<SearchResult>,
    index: FastHashMap<usize>,
    source_ranks: Vec<Vec<SourceRank>>,
    /// Snippets that lost to a longer one before the query terms were known.
    other_snippets: Vec<Vec<String>>,
    dedup: DedupPolicy,
    explain: bool,
    include_domains: Vec<String>,
    exclude_domains: Vec<String>,
    pub infoboxes: Vec<Infobox>,
    pub suggestions: BTreeSet<String>,
    pub answers: Vec<String>,
    pub corrections: BTreeSet<String>,
    pub engine_data: BTreeMap<String, BTreeMap<String, String>>,
    pub unresponsive_engines: Vec<UnresponsiveEngine>,
    pub timings: Vec<Timing>,
    pub paging: bool,
    pub redirect_url: Option<String>,
    closed: bool,
}

#[derive(Debug, Clone, Copy)]
struct SourceRank {
    weight: f64,
    position: u32,
    deep_page: u32,
}

impl SourceRank {
    fn score(self, priority: Priority) -> f64 {
        let score = match priority {
            Priority::Low => 0.0,
            Priority::Medium => self.weight / f64::from(self.position),
            Priority::High => self.weight,
        };
        score * 0.5f64.powf(f64::from(self.deep_page))
    }
}

impl ResultContainer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Merge the results of one engine, weighting them with `weight`.
    pub fn extend(&mut self, engine_name: &str, weight: f64, items: Vec<EngineItem>) {
        self.extend_from_page(engine_name, weight, items, 0);
    }

    /// Merge one engine's results where every item carries its own weight.
    ///
    /// Weighting a whole source uniformly loses information a source itself
    /// already ranked by: the local index blends a semantic score into its
    /// order, and that score has to reach the merged number as well. Weights
    /// must not increase along the source's own order, or a later hit could
    /// outrank an earlier one after the position fusion.
    pub fn extend_weighted(&mut self, engine_name: &str, items: Vec<(f64, EngineItem)>) {
        self.extend_items(engine_name, items, 0);
    }

    /// Merge one engine's results that came from a deeper result page.
    ///
    /// Deeper pages score lower because their positions are shifted by
    /// PAGE_POSITION_STRIDE per extra page, so a page-2 hit never outranks the
    /// same engine's page-1 hits.
    pub fn extend_from_page(
        &mut self,
        engine_name: &str,
        weight: f64,
        items: Vec<EngineItem>,
        page_offset: u32,
    ) {
        let items = items.into_iter().map(|item| (weight, item)).collect();
        self.extend_items(engine_name, items, page_offset);
    }

    fn extend_items(&mut self, engine_name: &str, items: Vec<(f64, EngineItem)>, page_offset: u32) {
        if self.closed {
            return;
        }
        const PAGE_POSITION_STRIDE: u32 = 100;
        let mut position = page_offset.saturating_mul(PAGE_POSITION_STRIDE);
        let deep_page = page_offset;
        for (weight, item) in items {
            self.merge_item(engine_name, weight, item, deep_page, &mut position);
        }
    }

    /// Merge results at the positions the caller recorded.
    ///
    /// The regular extend renumbers positions from one. A recorded replay has
    /// to keep the recorded values (and their gaps), so a result an engine
    /// placed at 7 keeps 1/7 in the position fusion. This entry point exists
    /// for the offline regression, which is why it is test-only.
    #[cfg(test)]
    pub(crate) fn extend_at_positions(
        &mut self,
        engine_name: &str,
        weight: f64,
        items: Vec<(u32, EngineItem)>,
    ) {
        if self.closed {
            return;
        }
        for (position, item) in items {
            let mut position = position.max(1);
            self.merge_item(engine_name, weight, item, 0, &mut position);
        }
    }

    fn merge_item(
        &mut self,
        engine_name: &str,
        weight: f64,
        item: EngineItem,
        deep_page: u32,
        position: &mut u32,
    ) {
        match item {
            EngineItem::Suggestion(suggestion) => {
                if !suggestion.trim().is_empty() {
                    self.suggestions.insert(suggestion);
                }
            }
            EngineItem::Answer(answer) => self.answers.push(answer),
            EngineItem::Correction(correction) => {
                if !correction.trim().is_empty() {
                    self.corrections.insert(correction);
                }
            }
            EngineItem::Infobox(mut infobox) => {
                infobox.img_src = infobox.img_src.filter(|url| is_web_url(url));
                infobox.url = infobox.url.filter(|url| is_web_url(url));
                infobox.urls.retain(|link| is_web_url(&link.url));
                infobox.engine = engine_name.to_string();
                if infobox.id.is_empty() {
                    infobox.id = format!("{engine_name}-{}", self.infoboxes.len());
                }
                match self
                    .infoboxes
                    .iter_mut()
                    .find(|existing| existing.id == infobox.id)
                {
                    Some(existing) => merge_infobox(existing, &infobox),
                    None => self.infoboxes.push(infobox),
                }
            }
            EngineItem::EngineData { key, value } => {
                self.engine_data
                    .entry(engine_name.to_string())
                    .or_default()
                    .insert(key, value);
            }
            EngineItem::Result(mut result) => {
                result.deep_page = deep_page;
                // Unwrap engine redirectors; drop dead wrappers outright so
                // a redirector URL never reaches the user.
                match unwrap_redirect(&result.url) {
                    Some(url) => result.url = url,
                    None => return,
                }
                let keyvalue =
                    result.template == Template::KeyValue && result.url.starts_with("keyvalue:");
                if !keyvalue && !is_web_url(&result.url) {
                    return;
                }
                result.img_src = result.img_src.filter(|url| is_web_url(url));
                result.thumbnail = result.thumbnail.filter(|url| is_web_url(url));
                *position = position.saturating_add(1);
                // Cross-host aliases must not give an excluded source a vote.
                if !domain_allowed(&result.url, &self.include_domains, &self.exclude_domains) {
                    return;
                }
                result.positions = vec![*position];
                result.engine = engine_name.to_string();
                result.engines = vec![engine_name.to_string()];
                result.score = weight;
                let rank = SourceRank {
                    weight,
                    position: *position,
                    deep_page,
                };
                self.merge_ranked(result, vec![rank], Vec::new());
            }
        }
    }

    fn merge_ranked(
        &mut self,
        result: SearchResult,
        ranks: Vec<SourceRank>,
        snippets: Vec<String>,
    ) {
        let key = dedup_key_with(&result.url, self.dedup.url_variants);
        let existing = self.index.get(&key).copied().or_else(|| {
            if !self.dedup.url_variants {
                return None;
            }
            let alternate = www_variant_key(&result.url)?;
            let index = *self.index.get(&alternate)?;
            www_titles_match(&self.main[index], &result).then_some(index)
        });
        let Some(index) = existing else {
            self.index.insert(key, self.main.len());
            self.main.push(result);
            self.source_ranks.push(ranks);
            self.other_snippets.push(snippets);
            return;
        };

        self.index.insert(key, index);
        let merged = &mut self.main[index];
        let previous = &mut self.source_ranks[index];
        for (engine, rank) in result.engines.iter().zip(ranks) {
            if let Some(source) = merged.engines.iter().position(|known| known == engine) {
                let old = previous[source];
                let score = rank.score(merged.priority);
                let old_score = old.score(merged.priority);
                if score > old_score || (score == old_score && rank.position < old.position) {
                    previous[source] = rank;
                    merged.positions[source] = rank.position;
                }
            } else {
                previous.push(rank);
                merged.positions.push(rank.position);
            }
        }
        merged.deep_page = previous
            .iter()
            .map(|rank| rank.deep_page)
            .min()
            .unwrap_or(0);
        let alternatives = &mut self.other_snippets[index];
        alternatives.extend(snippets);
        if !result.content.is_empty() && result.content != merged.content {
            let loser = if result.content.chars().count() > merged.content.chars().count() {
                std::mem::take(&mut merged.content)
            } else {
                result.content.clone()
            };
            if !loser.is_empty() {
                alternatives.push(loser);
            }
        }
        merge_result(merged, &result);
    }

    pub(crate) fn observe_non_keenable_www_hosts(&self) -> Vec<String> {
        let mut seen = HashSet::new();
        self.main
            .iter()
            .filter(|result| {
                result
                    .engines
                    .iter()
                    .any(|engine| !matches!(engine.as_str(), "keenable" | "cited link"))
            })
            .filter_map(|result| {
                let parsed = url::Url::parse(&result.url).ok()?;
                let host = parsed.domain()?;
                (host.starts_with("www.") && seen.insert(host.to_owned())).then(|| host.to_owned())
            })
            .collect()
    }

    pub(crate) fn apply_keenable_host_decisions(
        &mut self,
        decide: impl Fn(&str) -> Option<HostDecision>,
        query_lang: &str,
        snippet_hosts: bool,
    ) {
        if self.closed {
            return;
        }
        let observed: HashSet<String> = self
            .observe_non_keenable_www_hosts()
            .into_iter()
            .filter_map(|host| host.strip_prefix("www.").map(str::to_owned))
            .collect();
        // Snippets are untrusted. Their evidence never enters the shared cache.
        let cited = if snippet_hosts {
            crate::canonical_host::cited_www_hosts(
                self.main
                    .iter()
                    .filter(|r| r.engines.as_slice() == ["keenable"])
                    .map(|r| (r.url.as_str(), r.content.as_str())),
            )
        } else {
            HashSet::new()
        };
        let mut changed = false;
        for result in &mut self.main {
            if result.engines.is_empty() || result.engines.iter().any(|engine| engine != "keenable")
            {
                continue;
            }
            // Fix broken Keenable repeated-host paths (e.g. esa.int/www.esa.int%20).
            let rewritten = canonicalize_repeated_host_path(&result.url).or_else(|| {
                rewrite_bare_wikipedia_url(&result.url, query_lang).or_else(|| {
                    let parsed = url::Url::parse(&result.url).ok()?;
                    let bare = parsed.domain()?;
                    if bare.starts_with("www.") {
                        return None;
                    }
                    let decision = if observed.contains(bare) {
                        HostDecision::PreferWww { https: true }
                    } else {
                        decide(bare).or_else(|| {
                            cited
                                .contains(bare)
                                .then_some(HostDecision::PreferWww { https: true })
                        })?
                    };
                    rewrite_url_with_decision(&result.url, decision)
                })
            });
            // Keenable's `%20` titles must match the underscore spelling.
            let rewritten = match rewritten {
                Some(url) => Some(normalize_wikipedia_spaces(&url).unwrap_or(url)),
                None => normalize_wikipedia_spaces(&result.url),
            };
            if let Some(url) = rewritten {
                result.url = url;
                changed = true;
            }
        }
        for result in &mut self.main {
            if let Some(url) = canonicalize_rust_stable_url(&result.url)
                .or_else(|| canonicalize_egov_law_url(&result.url))
                .or_else(|| canonicalize_mdn_url(&result.url, query_lang))
            {
                result.url = url;
                changed = true;
            }
        }
        changed |= restore_github_repo_casing(&mut self.main);
        changed |= restore_w3c_tr_casing(&mut self.main);
        changed |= restore_wikipedia_title_casing(&mut self.main);
        if changed {
            self.index.clear();
            let rows = std::mem::take(&mut self.main)
                .into_iter()
                .zip(std::mem::take(&mut self.source_ranks))
                .zip(std::mem::take(&mut self.other_snippets));
            for ((result, ranks), snippets) in rows {
                self.merge_ranked(result, ranks, snippets);
            }
        }
    }

    /// Rewrites cached Wikipedia redirect URLs to their canonical article URLs.
    pub(crate) fn apply_wikipedia_redirect_decisions(
        &mut self,
        resolve: impl Fn(&str) -> Option<String>,
    ) {
        if self.closed {
            return;
        }
        let mut changed = false;
        for result in &mut self.main {
            if let Some(canonical) = resolve(&result.url)
                && canonical != result.url
            {
                result.url = canonical;
                changed = true;
            }
        }
        if changed {
            self.index.clear();
            let rows = std::mem::take(&mut self.main)
                .into_iter()
                .zip(std::mem::take(&mut self.source_ranks))
                .zip(std::mem::take(&mut self.other_snippets));
            for ((result, ranks), snippets) in rows {
                self.merge_ranked(result, ranks, snippets);
            }
        }
    }

    /// True when any result URL is eligible for catalog-verified version upgrade.
    pub(crate) fn has_versioned_doc_candidate(&self, query: &str) -> bool {
        let query_lower = query.to_lowercase();
        self.main.iter().any(|result| {
            canonicalize_versioned_doc_url_with(&result.url, &query_lower, |_| true).is_some()
        })
    }

    /// Set how duplicate pages are collapsed. Call this before merging
    /// results; the defaults keep both conservative rules on.
    pub fn set_dedup(&mut self, policy: DedupPolicy) {
        self.dedup = policy;
    }

    /// Sets domain filters before collecting results and merging aliases.
    pub fn set_domain_filter(&mut self, include: &[String], exclude: &[String]) {
        self.include_domains = include.to_vec();
        self.exclude_domains = exclude.to_vec();
    }

    /// Keeps each result's [ScoreBreakdown] when the container closes.
    pub fn set_explain(&mut self, explain: bool) {
        self.explain = explain;
    }

    /// Score and freeze the container (upstream close).
    ///
    /// This keeps the historical signature: the consensus and title/snippet
    /// terms are disabled, so a caller that does not know about them sees the
    /// same scores as before. Use [ResultContainer::close_with] to enable them.
    pub fn close(
        &mut self,
        weight_of: impl Fn(&str) -> f64,
        query_terms: &[String],
        relevance_weight: f64,
        query_text: &str,
        authority_weight: f64,
    ) {
        let options = RankingOptions {
            relevance: relevance_weight,
            authority: authority_weight,
            ..RankingOptions::default()
        };
        self.close_with(weight_of, query_terms, query_text, &options);
    }

    /// Score and freeze the container with every configured ranking term.
    pub fn close_with(
        &mut self,
        weight_of: impl Fn(&str) -> f64,
        query_terms: &[String],
        query_text: &str,
        options: &RankingOptions,
    ) {
        self.close_with_explanations(weight_of, query_terms, query_text, options, |_, _| {});
    }

    /// Like [Self::close_with], reporting each scored candidate before duplicate
    /// consolidation. Breakdowns stay out of the results unless
    /// [Self::set_explain] enabled them.
    pub fn close_with_explanations(
        &mut self,
        weight_of: impl Fn(&str) -> f64,
        query_terms: &[String],
        query_text: &str,
        options: &RankingOptions,
        explain: impl FnMut(&SearchResult, ScoreBreakdown),
    ) {
        self.close_with_understanding(weight_of, query_terms, query_text, options, None, explain);
    }

    /// Like [Self::close_with_explanations], with the query analysis the search
    /// pipeline uses: recency, focus terms, concepts and subquestions.
    pub fn close_with_understanding(
        &mut self,
        weight_of: impl Fn(&str) -> f64,
        query_terms: &[String],
        query_text: &str,
        options: &RankingOptions,
        understanding: Option<&crate::query::QueryUnderstanding>,
        mut explain: impl FnMut(&SearchResult, ScoreBreakdown),
    ) {
        if self.closed {
            return;
        }
        self.closed = true;
        self.infoboxes
            .sort_by_key(|infobox| infobox.img_src.is_none());

        // Catalog-verified current doc pages fuse with archived copies before scoring.
        let query_lower = query_text.to_lowercase();
        let mut changed = false;
        for result in &mut self.main {
            if let Some(url) = canonicalize_versioned_doc_url(&result.url, &query_lower) {
                result.url = url;
                changed = true;
            }
        }
        if changed {
            self.index.clear();
            let rows = std::mem::take(&mut self.main)
                .into_iter()
                .zip(std::mem::take(&mut self.source_ranks))
                .zip(std::mem::take(&mut self.other_snippets));
            for ((result, ranks), snippets) in rows {
                self.merge_ranked(result, ranks, snippets);
            }
        }

        // Filter first: a copy on an excluded domain must not absorb an
        // eligible one. The prepared text is built once here and reused by
        // term weighing, scoring and the re-score after merges.
        let bounded = |weight: f64| {
            if (0.0..=1000.0).contains(&weight) {
                weight
            } else {
                0.0
            }
        };
        let wants_text = !query_terms.is_empty() || bounded(options.text_match) > 0.0;
        let mut candidates: Vec<Candidate> = std::mem::take(&mut self.main)
            .into_iter()
            .zip(std::mem::take(&mut self.source_ranks))
            .zip(std::mem::take(&mut self.other_snippets))
            .filter(|((result, _), _)| {
                domain_allowed(&result.url, &self.include_domains, &self.exclude_domains)
            })
            .map(|((mut result, ranks), snippets)| {
                let prepared = wants_text.then(|| {
                    let body = choose_snippet(&mut result, snippets, query_terms);
                    rank::PreparedText::with_body(&result.url, &result.title, body)
                });
                Candidate::with_prepared(result, ranks, prepared)
            })
            .collect();

        let mut signals = rank::RankingSignals::new(query_text, understanding);
        // Term weighing only runs with at least two terms, which also implies
        // every candidate was prepared, so nothing is dropped by the filter.
        signals.weigh_terms(
            query_terms,
            candidates.iter().filter_map(|copy| copy.prepared.as_ref()),
        );
        let now = chrono::Utc::now();
        let keep_breakdown = self.explain;
        let score = |candidate: &mut Candidate| {
            let votes = candidate.votes(&weight_of);
            let result = &mut candidate.result;
            let (relevance, breakdown, unmatched_mdn) = rank::score_candidate_with(
                result,
                candidate.prepared.as_ref(),
                rank::fused_position(&votes),
                query_terms,
                options,
                &signals,
                now,
            );
            result.relevance_score = Some(relevance);
            result.score = breakdown.total();
            result.score_breakdown = keep_breakdown.then_some(breakdown);
            (breakdown, unmatched_mdn)
        };
        candidates.retain_mut(|candidate| {
            let (breakdown, unmatched_mdn) = score(candidate);
            explain(&candidate.result, breakdown);
            !unmatched_mdn
        });

        // The URL key absorbs AMP, mobile and print copies. A page published
        // under two paths or hosts is only recognised by its title and body.
        if self.dedup.near_duplicates {
            merge_copies(&mut candidates, true);
        }
        merge_copies(&mut candidates, false);
        // The first pass chose the representatives; the copies' votes count now.
        for candidate in candidates.iter_mut().filter(|copy| copy.absorbed) {
            score(candidate);
        }
        self.main = candidates.into_iter().map(|copy| copy.result).collect();

        if understanding.is_some() {
            let wanted = crate::query::query_language(query_text);
            if matches!(wanted, "ja" | "ko" | "zh") {
                promote_localized_twins(&mut self.main, wanted);
            }
        }

        // Merging adds engines, so provenance is only known from here on.
        for result in &mut self.main {
            result.source_family = Some(source_family(&result.engines).to_string());
        }

        order_results(&mut self.main);
    }

    /// Results sorted the way the UI shows them (upstream
    /// `get_ordered_results`). After a close this is the merged, ranked
    /// order; before it, the collection order.
    pub fn ordered(&self) -> &[SearchResult] {
        &self.main
    }

    /// The ordered results, moved out of the container instead of cloned.
    pub fn into_ordered(mut self) -> Vec<SearchResult> {
        if !self.closed {
            order_results(&mut self.main);
        }
        self.main
    }

    /// Everything a finished search reports, moved out of the container
    /// instead of cloned.
    pub fn into_parts(mut self) -> ResultParts {
        if !self.closed {
            order_results(&mut self.main);
        }
        let number_of_results = self.number_of_results();
        ResultParts {
            results: std::mem::take(&mut self.main),
            number_of_results,
            paging: self.paging,
            infoboxes: std::mem::take(&mut self.infoboxes),
            suggestions: std::mem::take(&mut self.suggestions).into_iter().collect(),
            answers: std::mem::take(&mut self.answers),
            corrections: std::mem::take(&mut self.corrections).into_iter().collect(),
            engine_data: std::mem::take(&mut self.engine_data),
            unresponsive_engines: std::mem::take(&mut self.unresponsive_engines),
            timings: std::mem::take(&mut self.timings),
        }
    }

    /// The collected results in merge order; after a close the same ranked
    /// order as [`Self::ordered`].
    pub fn main_results(&self) -> &[SearchResult] {
        &self.main
    }

    /// Rough number of results (upstream reports the number of merged results).
    pub fn number_of_results(&self) -> u64 {
        self.main.len() as u64
    }

    pub fn add_unresponsive_engine(&mut self, engine: &str, error_type: &str, suspended: bool) {
        let entry = UnresponsiveEngine {
            engine: engine.to_string(),
            error_type: error_type.to_string(),
            suspended,
        };
        if !self.unresponsive_engines.contains(&entry) {
            self.unresponsive_engines.push(entry);
            self.unresponsive_engines.sort();
        }
    }

    pub fn add_timing(&mut self, engine: &str, total: f64, load: f64) {
        self.timings.push(Timing {
            engine: engine.to_string(),
            total,
            load,
        });
    }
}

/// A finished container's report parts, moved out by
/// [`ResultContainer::into_parts`].
#[derive(Debug, Default)]
pub struct ResultParts {
    pub results: Vec<SearchResult>,
    pub number_of_results: u64,
    pub paging: bool,
    pub infoboxes: Vec<Infobox>,
    pub suggestions: Vec<String>,
    pub answers: Vec<String>,
    pub corrections: Vec<String>,
    pub engine_data: BTreeMap<String, BTreeMap<String, String>>,
    pub unresponsive_engines: Vec<UnresponsiveEngine>,
    pub timings: Vec<Timing>,
}

/// Whether an engine name is one of this instance's own indexes.
pub(crate) fn is_local_source(name: &str) -> bool {
    name.eq_ignore_ascii_case("local_index")
        || name.eq_ignore_ascii_case("wikipedia_index")
        || name.eq_ignore_ascii_case("local_references")
}

impl SearchResult {
    pub(crate) fn merge_provenance(&mut self, other: Self) {
        for (engine, position) in other.engines.into_iter().zip(other.positions) {
            if !self.engines.contains(&engine) {
                self.engines.push(engine);
                self.positions.push(position);
            }
        }
        self.source_family = Some(source_family(&self.engines).to_string());
    }
}

/// The [SearchResult::source_family] of a result these engines returned.
fn source_family(engines: &[String]) -> &'static str {
    let local = engines.iter().any(|engine| is_local_source(engine));
    let external = engines.iter().any(|engine| !is_local_source(engine));
    match (local, external) {
        (true, true) => "hybrid",
        (true, false) => "local",
        _ => "external",
    }
}

/// Allow web links and relative Recoll paths.
fn is_web_url(value: &str) -> bool {
    // No scheme at all: the parser can only report a relative URL.
    if !value.bytes().any(|b| b == b':') {
        return !value.trim().is_empty();
    }
    // Schemes that never carry a web page, however engines spell them.
    for prefix in [
        "javascript:",
        "data:",
        "vbscript:",
        "file:",
        "mailto:",
        "blob:",
        "about:",
        "magnet:",
    ] {
        if value.len() >= prefix.len()
            && value.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
        {
            return false;
        }
    }
    // A plain http(s) host needs no parser; anything unusual still parses.
    if let Some(rest) = http_authority(value)
        && plain_web_authority(rest)
    {
        return true;
    }
    match url::Url::parse(value) {
        Ok(url) => matches!(url.scheme(), "http" | "https"),
        Err(url::ParseError::RelativeUrlWithoutBase) => !value.trim().is_empty(),
        Err(_) => false,
    }
}

/// The authority of a `http(s)://` URL, when the whole value is printable.
fn http_authority(value: &str) -> Option<&str> {
    let prefix = if value.len() >= 8 && value.as_bytes()[..8].eq_ignore_ascii_case(b"https://") {
        &value[..8]
    } else if value.len() >= 7 && value.as_bytes()[..7].eq_ignore_ascii_case(b"http://") {
        &value[..7]
    } else {
        return None;
    };
    let rest = &value[prefix.len()..];
    // Control characters and spaces fail the parser; anything printable goes on.
    if rest.is_empty() || !value.bytes().all(|b| b > b' ' && b != 0x7f) {
        return None;
    }
    Some(rest.split(['/', '?', '#']).next().unwrap_or(rest))
}

/// True only for authorities whose parse is guaranteed to stay a domain, so
/// the fast path never disagrees with `url::Url::parse`.
fn plain_web_authority(authority: &str) -> bool {
    if authority
        .bytes()
        .any(|b| matches!(b, b'@' | b'[' | b']' | b'%'))
    {
        return false;
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (authority, None),
    };
    let port_ok = match port {
        // Ports beyond u16 fail the parser.
        Some(port) => {
            !port.is_empty()
                && port.len() <= 5
                && port.bytes().all(|b| b.is_ascii_digit())
                && port.parse::<u32>().is_ok_and(|number| number <= 65535)
        }
        None => true,
    };
    port_ok && plain_host(host)
}

/// ASCII domain labels the IDNA rules always accept unchanged.
fn plain_host(host: &str) -> bool {
    if host.is_empty() || !host.is_ascii() {
        return false;
    }
    let labels: Vec<&str> = host.split('.').collect();
    // A numeric last label makes the parser try an IPv4 address instead.
    if labels
        .last()
        .is_some_and(|label| label.bytes().any(|b| b.is_ascii_digit()))
    {
        return false;
    }
    labels.iter().all(|label| {
        let bytes = label.as_bytes();
        !label.is_empty()
            && label.len() <= 63
            && bytes[0].is_ascii_alphanumeric()
            && bytes[bytes.len() - 1].is_ascii_alphanumeric()
            && bytes
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || *b == b'-')
            && !label.starts_with("xn--")
    })
}

fn doc_twin_key(url: &str) -> Option<(String, String)> {
    let parsed = url::Url::parse(url).ok()?;
    let host = parsed.host_str()?;
    let host = host.strip_prefix("www.").unwrap_or(host);
    let host = match host.split_once('.') {
        Some(("ja" | "ko" | "en" | "zh" | "zh-cn" | "zh-tw", rest)) => rest,
        _ => host,
    };
    let path = parsed.path().trim_end_matches('/');
    let localized = path
        .strip_prefix("/translations/")
        .or_else(|| path.strip_prefix('/'))
        .unwrap_or(path);
    let locale = localized.split('/').next()?;
    let path = if locale.len() <= 5
        && matches!(
            locale.to_ascii_lowercase().replace('_', "-").as_str(),
            "ja" | "ja-jp" | "ko" | "ko-kr" | "en" | "en-us" | "zh" | "zh-cn" | "zh-tw"
        ) {
        &localized[locale.len()..]
    } else {
        path
    };
    // Strip one leading version segment (e.g. `/6.1/` vs `/6.0/`, `/3.12/` vs `/3/`)
    // so localized doc editions match their English counterpart across minor versions.
    let path = if let Some(rest) = path.strip_prefix('/')
        && let Some((first, _)) = rest.split_once('/')
        && (matches!(first, "stable" | "latest" | "current")
            || (!first.is_empty()
                && first.bytes().next().is_some_and(|b| b.is_ascii_digit())
                && first
                    .bytes()
                    .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'x' | b'X'))))
    {
        &rest[first.len()..]
    } else {
        path
    };
    Some((host.to_owned(), path.to_owned()))
}

fn promote_localized_twins(results: &mut [SearchResult], wanted: &str) {
    let mut english = HashMap::new();
    let mut localized = Vec::new();
    for result in results {
        match page_language(&result.url) {
            None | Some("en") => {
                if let Some(key) = doc_twin_key(&result.url) {
                    let best = english.entry(key).or_insert(result.score);
                    *best = best.max(result.score);
                }
            }
            Some(language) if language == wanted => localized.push(result),
            _ => {}
        }
    }
    for result in localized {
        if let Some(key) = doc_twin_key(&result.url)
            && let Some(&score) = english.get(&key)
        {
            let gap = score - result.score;
            if gap > 0.0 && gap <= 3.5 {
                let lift = gap + 0.15;
                result.score += lift;
                if let Some(breakdown) = &mut result.score_breakdown {
                    breakdown.language += lift;
                }
            }
        }
    }
}

/// How strongly one spelling of a document is preferred for display when
/// merged copies keep a single URL: https beats http, the canonical host of
/// an alias group beats its aliases, and a page format beats a raw text file.
fn display_preference(url: &str) -> (bool, u8, u8) {
    let trimmed = url
        .split(['?', '#'])
        .next()
        .unwrap_or_default()
        .trim_end_matches('/');
    let format = match trimmed.rsplit_once('.') {
        _ if index_directory(trimmed).is_some() => 1,
        Some((_, "xml" | "txt")) => 0,
        Some((_, "html")) => 1,
        _ => 2,
    };
    let host = host_of(url).unwrap_or_default();
    let path = trimmed
        .split_once("://")
        .and_then(|(_, rest)| rest.find('/').map(|start| &rest[start..]))
        .unwrap_or("");
    (
        url.starts_with("https://"),
        alias_display_rank(&host, path),
        format,
    )
}

/// The RFC number shared by every publisher of one RFC, when the path is an
/// RFC document (`/rfc/rfc9110.txt`, `/doc/html/rfc9110`, `/html/rfc9110`).
fn rfc_number(stem: &str) -> Option<&str> {
    stem.strip_prefix("/doc/html/rfc")
        .or_else(|| stem.strip_prefix("/html/rfc"))
        .or_else(|| stem.strip_prefix("/rfc/rfc"))
        .filter(|number| !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()))
}

/// The zero-padded PEP number of a PEP path (`/pep-0020`, `/dev/peps/pep-0020`).
fn pep_number(stem: &str) -> Option<&str> {
    let number = stem
        .strip_prefix("/pep-")
        .or_else(|| stem.strip_prefix("/dev/peps/pep-"))?;
    (number.len() == 4 && number.bytes().all(|b| b.is_ascii_digit())).then_some(number)
}

/// The arXiv id of a paper path without its version suffix
/// (`/abs/1706.03762v2`, `/pdf/1706.03762.pdf`), else `None`.
fn arxiv_paper(path: &str) -> Option<&str> {
    let id = path.strip_prefix("/abs/").or_else(|| {
        path.strip_prefix("/pdf/")
            .map(|id| id.strip_suffix(".pdf").unwrap_or(id))
    })?;
    let unversioned = match id.rfind('v') {
        Some(position) if !id[position + 1..].is_empty() => {
            if id[position + 1..].bytes().all(|b| b.is_ascii_digit()) {
                &id[..position]
            } else {
                id
            }
        }
        _ => id,
    };
    (!unversioned.is_empty()).then_some(unversioned)
}

/// Where a URL sits inside its canonical-alias group. Merged copies keep the
/// highest-ranked spelling, so the canonical host beats its alias hosts and an
/// unversioned abstract page beats the versioned or PDF one.
fn alias_display_rank(host: &str, path: &str) -> u8 {
    if matches!(host, "github.com" | "www.github.com") && !path.ends_with(".git") {
        return 1;
    }
    if host == "docs.kernel.org" {
        return 3;
    }
    let stem = match path.rsplit_once('.') {
        Some((stem, "html" | "txt" | "xml" | "pdf")) => stem,
        _ => path,
    };
    match host {
        "rfc-editor.org" | "www.rfc-editor.org" if rfc_number(stem).is_some() => 3,
        "datatracker.ietf.org"
        | "www.datatracker.ietf.org"
        | "tools.ietf.org"
        | "www.tools.ietf.org"
        | "ietf.org"
        | "www.ietf.org"
            if rfc_number(stem).is_some() =>
        {
            1
        }
        "peps.python.org" | "www.peps.python.org" if pep_number(stem).is_some() => 3,
        "python.org" | "www.python.org" if pep_number(stem).is_some() => 1,
        "doi.org" | "www.doi.org" => 3,
        "dx.doi.org" | "www.dx.doi.org" => 1,
        "arxiv.org" | "www.arxiv.org" => {
            if let Some(id) = path.strip_prefix("/abs/") {
                if arxiv_paper(path) == Some(id) { 3 } else { 2 }
            } else if path.starts_with("/pdf/") {
                1
            } else {
                0
            }
        }
        _ => 0,
    }
}

/// github.com and its www alias name the same repository host.
fn github_repository_host(url: &str) -> bool {
    host_of(url)
        .as_deref()
        .is_some_and(|host| host.strip_prefix("www.").unwrap_or(host) == "github.com")
}

/// Merge `other` into `origin`, keeping the richer field of each pair.
fn merge_result(origin: &mut SearchResult, other: &SearchResult) {
    let origin_was_only_keenable = origin.engine == "keenable" && origin.engines.len() == 1;
    for engine in &other.engines {
        if !origin.engines.contains(engine) {
            origin.engines.push(engine.clone());
        }
    }
    if (origin.title.is_empty() || origin.title == origin.url) && !other.title.is_empty() {
        origin.title = other.title.clone();
    }
    // MCP authorization requires an exact URL returned by an engine.
    if origin.url != other.url {
        let current = display_preference(&origin.url);
        let incoming = display_preference(&other.url);
        let restores_www = || {
            host_of_cow(&other.url)
                .as_deref()
                .and_then(|host| host.strip_prefix("www."))
                .is_some_and(|bare| Some(bare) == host_of_cow(&origin.url).as_deref())
        };
        if incoming > current
            || (origin_was_only_keenable
                && other.engine != "keenable"
                && other.url.starts_with("https://")
                && (incoming == current || restores_www()))
            || (incoming == current
                && other.engine == "github"
                && origin.engine != "github"
                && github_repository_host(&other.url)
                && github_repository_host(&origin.url))
            || (other.engine == "official site"
                && origin.engine != "official site"
                && origin.url.starts_with("https://")
                && other.url.starts_with("https://")
                && restores_www())
        {
            origin.url.clone_from(&other.url);
        }
    }
    if origin.content.chars().count() < other.content.chars().count() {
        origin.content = other.content.clone();
    }
    if origin.category.is_empty() && !other.category.is_empty() {
        origin.category = other.category.clone();
    }
    let date_parseable = |value: &str| {
        chrono::DateTime::parse_from_rfc3339(value).is_ok()
            || chrono::DateTime::parse_from_rfc2822(value).is_ok()
            || chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d").is_ok()
    };
    if origin.published_date.is_none()
        || (other.published_date.as_deref().is_some_and(date_parseable)
            && !origin.published_date.as_deref().is_some_and(date_parseable))
    {
        if other.published_date.is_some() {
            origin.published_date = other.published_date.clone();
        }
    }
    if origin.thumbnail.is_none() {
        origin.thumbnail = other.thumbnail.clone();
    }
    if origin.img_src.is_none() {
        origin.img_src = other.img_src.clone();
    }
    if origin.author.is_none() {
        origin.author = other.author.clone();
    }
    for (key, value) in &other.metadata {
        origin
            .metadata
            .entry(key.clone())
            .or_insert_with(|| value.clone());
    }
}

fn merge_infobox(origin: &mut Infobox, other: &Infobox) {
    if origin.title.is_empty() {
        origin.title = other.title.clone();
    }
    if origin.content.is_empty() {
        origin.content = other.content.clone();
    }
    if origin.img_src.is_none() {
        origin.img_src = other.img_src.clone();
    }
    if origin.url.is_none() {
        origin.url = other.url.clone();
    }
    for url in &other.urls {
        if !origin.urls.iter().any(|existing| existing.url == url.url) {
            origin.urls.push(url.clone());
        }
    }
    for (key, value) in &other.attributes {
        origin
            .attributes
            .entry(key.clone())
            .or_insert_with(|| value.clone());
    }
}

/// タイトルを正規化する（転載判定用）。
///
/// NFKC 相当の大文字小文字・記号・空白の揺れを吸収する。ただし数字列は残す
/// （版番号・CVE 番号の違いは別の記事の目印なので）。
fn normalize_title_for_dedup(title: &str) -> String {
    // 空白・記号を除去して比較する。日本語は空白で区切らないので、
    // 空白を残すと「PHP の脆弱性」と「PHPの脆弱性」が別物になってしまう。
    let mut out = String::with_capacity(title.len());
    for ch in title.chars() {
        if ch.is_alphanumeric() {
            for lower in ch.to_lowercase() {
                out.push(lower);
            }
        }
    }
    out
}

/// タイトルから数字列だけを抜く（版番号・CVE 番号の照合用）。
fn title_numbers(title: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    for ch in title.chars() {
        if ch.is_ascii_digit() {
            current.push(ch);
        } else if !current.is_empty() {
            out.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

fn snippet_sentences(mut text: &str) -> impl Iterator<Item = &str> {
    std::iter::from_fn(move || {
        loop {
            text = text.trim_start();
            if text.is_empty() {
                return None;
            }
            let mut end = text.len();
            let mut next = end;
            for (i, ch) in text.char_indices() {
                let after = i + ch.len_utf8();
                if ch == ' ' && text[i..].starts_with(" ... ") {
                    end = i;
                    next = i + 5;
                    break;
                }
                if ch == '。' || (matches!(ch, '.' | '!' | '?') && text[after..].starts_with(' '))
                {
                    end = after;
                    next = after;
                    break;
                }
            }
            let sentence = text[..end].trim_end();
            text = &text[next..];
            if !sentence.is_empty() && sentence != "..." {
                return Some(sentence);
            }
        }
    })
}

fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut x = *state;
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

fn sentence_simhash(lower: &str) -> [u64; 4] {
    use crate::query::is_cjk;

    const MAX_CHARS: usize = 600;
    let lower = match lower.char_indices().nth(MAX_CHARS) {
        Some((end, _)) => &lower[..end],
        None => lower,
    };

    let mut votes = [[0i32; 64]; 4];
    let mut vote = |token: &str| {
        let mut state = key_hash64(token.as_bytes());
        for lane in &mut votes {
            let bits = splitmix64(&mut state);
            for (bit, count) in lane.iter_mut().enumerate() {
                *count += if bits & (1 << bit) != 0 { 1 } else { -1 };
            }
        }
    };
    for word in lower.split(|c: char| !c.is_alphanumeric() || is_cjk(c)) {
        if !word.is_empty() {
            vote(word);
        }
    }
    for run in lower.split(|c: char| !is_cjk(c)) {
        let mut starts = run.char_indices().map(|(i, _)| i);
        let Some(mut first) = starts.next() else {
            continue;
        };
        let Some(mut second) = starts.next() else {
            vote(run);
            continue;
        };
        let mut previous = None;
        for end in starts.chain([run.len()]) {
            vote(&run[first..end]);
            if let Some(start) = previous {
                vote(&run[start..end]);
            }
            previous = Some(first);
            first = second;
            second = end;
        }
    }
    votes.map(|lane| {
        lane.iter().enumerate().fold(0, |bits, (bit, &count)| {
            bits | (u64::from(count > 0) << bit)
        })
    })
}

fn sentence_distance(a: &[u64; 4], b: &[u64; 4]) -> u32 {
    #[cfg(feature = "native-kernels")]
    {
        crate::native_kernels::simhash_hamming_256(a, b)
    }
    #[cfg(not(feature = "native-kernels"))]
    {
        a.iter().zip(b).map(|(x, y)| (x ^ y).count_ones()).sum()
    }
}

/// Combines complementary sentences without repeating syndicated text.
fn choose_snippet(result: &mut SearchResult, others: Vec<String>, terms: &[String]) -> String {
    if others.is_empty() {
        return rank::lower_snippet(&result.content);
    }
    const LIMIT: usize = 500;
    const PER_SOURCE_SENTENCES: usize = 8;
    const MAX_SOURCES: usize = 4;

    // Remember the best single source snippet so synthesis never loses term coverage.
    let mut best_single_body = rank::lower_snippet(&result.content);
    let mut best_single_cov = terms
        .iter()
        .filter(|term| rank::matches_term(&best_single_body, term))
        .count();
    let mut best_single_text = result.content.clone();
    for snippet in &others {
        let body = rank::lower_snippet(snippet);
        let cov = terms
            .iter()
            .filter(|term| rank::matches_term(&body, term))
            .count();
        if cov > best_single_cov
            || (cov == best_single_cov
                && snippet.chars().count() > best_single_text.chars().count())
        {
            best_single_cov = cov;
            best_single_body = body;
            best_single_text = snippet.clone();
        }
    }

    let sentences = std::iter::once(&result.content)
        .chain(&others)
        .take(MAX_SOURCES)
        .enumerate()
        .flat_map(|(source, text)| {
            snippet_sentences(text)
                .take(PER_SOURCE_SENTENCES)
                .enumerate()
                .map(move |(index, sentence)| (source, index, sentence))
        });
    let mut seen: Vec<(String, [u64; 4])> = Vec::new();
    let mut pool: Vec<(Vec<usize>, usize, usize, usize, &str)> = Vec::new();
    for (source, index, sentence) in sentences {
        let lower = rank::lower_snippet(sentence);
        let hash = sentence_simhash(&lower);
        if seen.iter().any(|(other, fingerprint)| {
            *other == lower || sentence_distance(fingerprint, &hash) <= 28
        }) {
            continue;
        }
        let matched: Vec<usize> = terms
            .iter()
            .enumerate()
            .filter_map(|(idx, term)| rank::matches_term(&lower, term).then_some(idx))
            .collect();
        pool.push((matched, sentence.chars().count(), source, index, sentence));
        seen.push((lower, hash));
    }

    let mut covered = vec![false; terms.len()];
    let mut output = String::new();
    let mut remaining = LIMIT;
    let mut next = None;
    while !pool.is_empty() {
        let best_idx = pool
            .iter()
            .enumerate()
            .max_by_key(|&(_, (matched, len, source, index, _))| {
                let gain = matched.iter().filter(|&&t| !covered[t]).count();
                (
                    gain,
                    matched.len(),
                    *len,
                    std::cmp::Reverse((*source, *index)),
                )
            })
            .map(|(i, _)| i)
            .unwrap();
        let (matched, len, source, index, sentence) = pool.swap_remove(best_idx);
        // Without a matching sentence, keep only the longest excerpt.
        if matched.is_empty() && !output.is_empty() {
            break;
        }
        let separator = match next {
            None => "",
            Some(pair) if pair == (source, index) && output.ends_with(['.', '!', '?', '。']) => {
                " "
            }
            Some(_) => " ... ",
        };
        let sep_chars = separator.chars().count();
        if !output.is_empty() && sep_chars + len > remaining {
            continue;
        }
        for &t in &matched {
            covered[t] = true;
        }
        output.push_str(separator);
        remaining -= sep_chars;
        if len > remaining {
            output.extend(sentence.chars().take(remaining.saturating_sub(1)));
            output.push('…');
            break;
        }
        output.push_str(sentence);
        remaining -= len;
        next = Some((source, index + 1));
    }

    if !output.is_empty() {
        let synth_body = rank::lower_snippet(&output);
        let synth_cov = terms
            .iter()
            .filter(|term| rank::matches_term(&synth_body, term))
            .count();
        if synth_cov >= best_single_cov {
            result.content = output;
            return synth_body;
        }
    }
    result.content = best_single_text;
    best_single_body
}

/// A result being consolidated, with the votes behind its engines.
struct Candidate {
    result: SearchResult,
    /// Parallel to `result.engines` and `result.positions`.
    ranks: Vec<SourceRank>,
    host: String,
    /// Body 4-grams, built once a title matches; `None` inside is too short.
    grams: Option<Option<Vec<u128>>>,
    /// The result's prepared text, built once and reused by every scoring pass.
    prepared: Option<rank::PreparedText>,
    /// Normalized title and its digit runs, built once for both merge passes.
    dedup_title: Option<(String, Vec<String>)>,
    /// Another copy was merged in, so the score is out of date.
    absorbed: bool,
}

impl Candidate {
    #[cfg(test)]
    fn new(result: SearchResult, ranks: Vec<SourceRank>) -> Self {
        Self::with_prepared(result, ranks, None)
    }

    fn with_prepared(
        result: SearchResult,
        ranks: Vec<SourceRank>,
        prepared: Option<rank::PreparedText>,
    ) -> Self {
        Self {
            host: content_host(&result.url),
            result,
            ranks,
            grams: None,
            prepared,
            dedup_title: None,
            absorbed: false,
        }
    }

    /// The normalized title and its digit runs, computed once per candidate.
    fn dedup_title(&mut self) -> (&str, &[String]) {
        let (title, numbers) = self.dedup_title.get_or_insert_with(|| {
            (
                normalize_title_for_dedup(&self.result.title),
                title_numbers(&self.result.title),
            )
        });
        (title.as_str(), numbers.as_slice())
    }

    /// Each engine's weight over its position, or all of it for a direct hit.
    fn votes(&self, weight_of: impl Fn(&str) -> f64) -> Vec<f64> {
        let result = &self.result;
        let mut by_family: Vec<(&str, f64)> = Vec::with_capacity(result.engines.len());
        for (source, (engine, &position)) in
            result.engines.iter().zip(&result.positions).enumerate()
        {
            let weight = self
                .ranks
                .get(source)
                .map_or_else(|| weight_of(engine), |rank| rank.weight);
            let vote = match result.priority {
                Priority::Low => 0.0,
                Priority::Medium => weight / f64::from(position),
                Priority::High => weight,
            };
            let family = rank::consensus_family(engine);
            if let Some((_, best)) = by_family.iter_mut().find(|(fam, _)| *fam == family) {
                if vote > *best {
                    *best = vote;
                }
            } else {
                by_family.push((family, vote));
            }
        }
        by_family.into_iter().map(|(_, vote)| vote).collect()
    }

    fn body(&mut self) -> Option<&[u128]> {
        self.grams
            .get_or_insert_with(|| body_grams(&self.result.content))
            .as_deref()
    }

    /// Adds the votes and the address of a copy that was folded into this one.
    fn absorb(&mut self, copy: Candidate) {
        self.absorbed = true;
        let result = &mut self.result;
        result
            .merged_sources
            .push(format!("{} | {}", copy.result.title, copy.result.url));
        for source in copy.result.merged_sources {
            if !result.merged_sources.contains(&source) {
                result.merged_sources.push(source);
            }
        }
        let votes = copy.result.engines.into_iter().zip(copy.result.positions);
        for ((engine, position), rank) in votes.zip(copy.ranks) {
            match result.engines.iter().position(|known| *known == engine) {
                // An engine that listed both copies keeps its better vote.
                Some(source) => {
                    if rank.score(result.priority) > self.ranks[source].score(result.priority) {
                        self.ranks[source] = rank;
                        result.positions[source] = position;
                    }
                }
                None => {
                    result.engines.push(engine);
                    result.positions.push(position);
                    self.ranks.push(rank);
                }
            }
        }
        result.deep_page = result.deep_page.min(copy.result.deep_page);
    }
}

/// Merges copies of one page, either within a site or across sites.
///
/// A wrong merge destroys evidence, so a title alone never qualifies: pages of
/// unrelated projects share titles such as "Installation". The title and its
/// numbers (versions, CVE ids) must match, both normalized snippets must reach
/// 80 characters and their character 4-gram Dice coefficient must be >= 0.90.
/// The higher-scoring copy represents the group and keeps its own metadata.
fn merge_copies(candidates: &mut Vec<Candidate>, same_site: bool) {
    const MIN_DICE: f64 = 0.9;
    if candidates.len() < 2 {
        return;
    }
    // Only results with one title are compared, which keeps this near linear.
    let mut buckets: FastHashMap<Vec<usize>> = HashMap::default();
    let mut keep: Vec<Candidate> = Vec::with_capacity(candidates.len());
    'candidates: for mut candidate in candidates.drain(..) {
        if candidate.dedup_title().0.is_empty() || candidate.host.is_empty() {
            keep.push(candidate);
            continue;
        }
        let key = candidate.dedup_title().0.to_owned();
        let indices = buckets.entry(key).or_default();
        for &index in indices.iter() {
            let existing = &mut keep[index];
            if (existing.host == candidate.host) != same_site {
                continue;
            }
            // Drop both title borrows before the body grams are built.
            let same_numbers = existing.dedup_title().1 == candidate.dedup_title().1;
            if !same_numbers {
                continue;
            }
            let (Some(left), Some(right)) = (existing.body(), candidate.body()) else {
                continue;
            };
            let overlap = sorted_intersection_count(left, right);
            if 2.0 * overlap as f64 / ((left.len() + right.len()) as f64) < MIN_DICE {
                continue;
            }
            if candidate.result.score > existing.result.score {
                std::mem::swap(existing, &mut candidate);
            }
            existing.absorb(candidate);
            continue 'candidates;
        }
        indices.push(keep.len());
        keep.push(candidate);
    }
    *candidates = keep;
}

/// The host a result belongs to, ignoring a mobile or AMP subdomain prefix.
fn content_host(url: &str) -> String {
    let Ok(parsed) = url::Url::parse(url) else {
        return String::new();
    };
    let host = parsed
        .host_str()
        .unwrap_or_default()
        .trim_end_matches('.')
        .to_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host).to_string();
    for prefix in ["m.", "mobile.", "amp."] {
        if let Some(rest) = host.strip_prefix(prefix) {
            if rest.contains('.') {
                return rest.to_string();
            }
        }
    }
    host
}

/// Counts shared elements between two sorted, deduplicated slices in O(n + m).
fn sorted_intersection_count(left: &[u128], right: &[u128]) -> usize {
    let (mut i, mut j, mut count) = (0, 0, 0);
    while i < left.len() && j < right.len() {
        match left[i].cmp(&right[j]) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            std::cmp::Ordering::Equal => {
                count += 1;
                i += 1;
                j += 1;
            }
        }
    }
    count
}

/// Character 4-grams of a snippet packed losslessly into 84-bit keys.
///
/// Four Unicode scalar values (<= 21 bits each) fit exactly in one `u128`,
/// avoiding per-shingle `String` allocations while preserving exact equality.
fn body_grams(content: &str) -> Option<Vec<u128>> {
    const MIN_CHARS: usize = 80;
    const GRAM: usize = 4;
    const MASK: u128 = (1 << (21 * GRAM)) - 1;

    fn sorted<T: Ord>(mut keys: Vec<T>) -> Option<Vec<T>> {
        if keys.len() < MIN_CHARS - GRAM + 1 {
            return None;
        }
        keys.sort_unstable();
        keys.dedup();
        Some(keys)
    }

    let capacity = content.len().min(1024);
    if content.is_ascii() {
        if content.len() < MIN_CHARS {
            return None;
        }
        let mut bytes = content
            .bytes()
            .filter(u8::is_ascii_alphanumeric)
            .map(|b| b.to_ascii_lowercase());
        let mut key = u32::from_be_bytes([0, bytes.next()?, bytes.next()?, bytes.next()?]);
        let mut keys = Vec::with_capacity(capacity);
        for byte in bytes {
            key = (key << 8) | u32::from(byte);
            keys.push(key);
        }
        // Big-endian ASCII keys sort in Unicode order. Widen only the unique grams.
        return Some(
            sorted(keys)?
                .into_iter()
                .map(|key| {
                    let [a, b, c, d] = key.to_be_bytes().map(u128::from);
                    (a << 63) | (b << 42) | (c << 21) | d
                })
                .collect(),
        );
    }
    let mut normalized = content
        .chars()
        .filter(|character| character.is_alphanumeric())
        .flat_map(char::to_lowercase);
    let mut key = 0_u128;
    for _ in 1..GRAM {
        key = (key << 21) | u128::from(normalized.next()?);
    }
    let mut keys = Vec::with_capacity(capacity);
    normalized.for_each(|character| {
        key = ((key << 21) | u128::from(character)) & MASK;
        keys.push(key);
    });
    sorted(keys)
}

fn is_brave_relay(url: &url::Url) -> bool {
    url.host_str()
        .is_some_and(|host| host.trim_end_matches('.') == "search.brave.com")
        && url
            .path()
            .get(..4)
            .is_some_and(|path| path.eq_ignore_ascii_case("/go/"))
}

/// Search engines wrap outbound links in their own redirector
/// (\`google.com/goto?url=\`, \`duckduckgo.com/l/?uddg=\`, ...). Left alone, those
/// wrappers pollute the result set with links that are not the page at all.
///
/// Returns the real destination, \`None\` when the wrapper carries no usable
/// target (the result must be dropped), and the input unchanged otherwise.
pub fn unwrap_redirect(url: &str) -> Option<String> {
    let trimmed = url.trim();
    if !is_wrapper_url(trimmed) {
        // Only wrapper hosts have their own query parameter for the target;
        // every other URL is returned exactly as it came in.
        return Some(trimmed.to_string());
    }
    let Ok(parsed) = url::Url::parse(trimmed) else {
        return Some(trimmed.to_string());
    };
    let host = parsed.host_str().unwrap_or_default().to_lowercase();
    let path = parsed.path().to_lowercase();

    // Which query parameter carries the destination, per wrapper.
    let bing = domain_matches(&host, "bing.com") && path.starts_with("/ck/a");
    let wrapper = if (host.ends_with("google.") || host.contains(".google."))
        && (path.starts_with("/goto") || path.starts_with("/url"))
    {
        Some(&["url", "q", "continue"][..])
    } else if host.ends_with("duckduckgo.com") && path.starts_with("/l/") {
        Some(&["uddg"][..])
    } else if is_brave_relay(&parsed) {
        Some(&["url", "target"][..])
    } else if bing {
        Some(&["u", "url"][..])
    } else if host.ends_with("l.facebook.com") && path.starts_with("/l.php") {
        Some(&["u"][..])
    } else if (host.ends_with("link.zhihu.com") || host.ends_with("link.juejin.cn"))
        && path.starts_with("/")
    {
        Some(&["target"][..])
    } else {
        None
    };
    let Some(keys) = wrapper else {
        return Some(trimmed.to_string());
    };
    for (key, value) in parsed.query_pairs() {
        if !keys.contains(&key.as_ref()) {
            continue;
        }
        let target = if bing
            && key == "u"
            && let Some(encoded) = value.strip_prefix("a1")
        {
            use base64::Engine as _;
            use base64::engine::general_purpose::URL_SAFE_NO_PAD;

            let Ok(bytes) = URL_SAFE_NO_PAD.decode(encoded) else {
                continue;
            };
            let Ok(decoded) = String::from_utf8(bytes) else {
                continue;
            };
            decoded
        } else {
            value.into_owned()
        };
        if (target.starts_with("http://") || target.starts_with("https://"))
            && url::Url::parse(&target).is_ok_and(|url| !is_brave_relay(&url))
        {
            return Some(target);
        }
    }
    // A wrapper without a target is a dead end: drop the result rather than
    // showing the redirector itself.
    None
}

/// Host substrings of every redirector wrapper, case-insensitively. A URL
/// without any of them cannot be a wrapper, so it skips the parse entirely.
const WRAPPER_MARKERS: &[&str] = &[
    "google",
    "duckduckgo.com",
    "search.brave.com",
    "bing.com",
    "l.facebook.com",
    "link.zhihu.com",
    "link.juejin.cn",
];

fn is_wrapper_url(url: &str) -> bool {
    WRAPPER_MARKERS
        .iter()
        .any(|marker| rank::find_ci(url.as_bytes(), marker.as_bytes()).is_some())
}

/// The host of a URL, lowercased and without a port.
pub fn host_of(url: &str) -> Option<String> {
    host_of_cow(url).map(std::borrow::Cow::into_owned)
}

/// [host_of] borrowing the input when the host is already lowercase, which is
/// the common case; scoring probes this several times per result.
pub(crate) fn host_of_cow(url: &str) -> Option<std::borrow::Cow<'_, str>> {
    let rest = url.split_once("://").map(|(_, rest)| rest)?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let host = authority.rsplit('@').next()?.split(':').next()?;
    if host.is_empty() {
        return None;
    }
    Some(lower_cow(host))
}

/// Lowercase without allocating when the text is ASCII and already lowercase.
fn lower_cow(text: &str) -> std::borrow::Cow<'_, str> {
    // Only pure lowercase ASCII is safe to borrow; Unicode case mapping can
    // expand or change non-ASCII scalars.
    if text.is_ascii() && !text.bytes().any(|b| b.is_ascii_uppercase()) {
        std::borrow::Cow::Borrowed(text)
    } else {
        std::borrow::Cow::Owned(text.to_lowercase())
    }
}

/// Whether [host] is [domain] itself or one of its subdomains.
pub fn domain_matches(host: &str, domain: &str) -> bool {
    let stripped = strip_domain_wrapper(domain);
    if stripped.is_empty() {
        return false;
    }
    let normalized: std::borrow::Cow<'_, str> = if stripped
        .bytes()
        .all(|b| b.is_ascii() && !b.is_ascii_uppercase())
    {
        std::borrow::Cow::Borrowed(stripped)
    } else {
        std::borrow::Cow::Owned(stripped.to_lowercase())
    };
    host.strip_suffix(normalized.as_ref())
        .is_some_and(|prefix| prefix.is_empty() || prefix.ends_with('.'))
}

fn strip_domain_wrapper(domain: &str) -> &str {
    let domain = domain
        .trim()
        .trim_start_matches("http://")
        .trim_start_matches("https://");
    let domain = domain.split('/').next().unwrap_or(domain);
    let domain = domain.split(':').next().unwrap_or(domain);
    domain.trim_start_matches("www.")
}

pub(crate) fn domain_allowed(url: &str, include: &[String], exclude: &[String]) -> bool {
    if include.is_empty() && exclude.is_empty() {
        return true;
    }
    let Some(host) = host_of(url) else {
        return include.is_empty();
    };
    let matches = |domain: &String| domain_matches(&host, domain);
    (include.is_empty() || include.iter().any(matches)) && !exclude.iter().any(matches)
}

/// Apply the optional agent-facing result filters.
pub fn filter_results(
    results: &mut Vec<SearchResult>,
    include_domains: &[String],
    exclude_domains: &[String],
    max_results: Option<usize>,
) {
    if !include_domains.is_empty() || !exclude_domains.is_empty() {
        results.retain(|result| domain_allowed(&result.url, include_domains, exclude_domains));
    }
    if let Some(limit) = max_results {
        results.truncate(limit.max(1));
    }
}

/// The deduplication key of a URL: scheme independent, without an anchor
/// (`#section`, unlike the route `#/guide`), without the usual tracking parameters and without an unambiguous copy
/// marker (AMP or print variant of the same page).
///
/// The key is assembled from the parsed URL structure, not by concatenating
/// decoded text, so values and separators stay distinguishable:
///
/// - the host keeps its port, except the https default (443). The key always
///   assumes https, so `http://e.test/p`, `https://e.test/p` and
///   `https://e.test:443/p` share one key, while `:8443` and `:9443` differ;
/// - query pairs are re-encoded as pairs, so `?a=b%26c%3Dd` (one value holding
///   `&c=d`) never collapses into `?a=b&c=d` (two parameters);
/// - query order is preserved, since servers may treat it as significant.
///
/// A Wikipedia article has one key across equivalent title encodings.
///
/// Copy markers are stripped only when they are unmistakable: a dedicated AMP
/// or print query flag, a trailing `/amp` or `/print` segment that follows a
/// real page, or a `.amp.html` / `.print.html` suffix. A page such as
/// `/amp/settings` is untouched.
pub fn dedup_key(url: &str) -> String {
    dedup_key_with(url, true)
}

/// [dedup_key] with the copy-marker rules optionally disabled. The offline
/// regression replays the previous URL-only rules through this switch.
fn dedup_key_with(url: &str, strip_variants: bool) -> String {
    let trimmed = url.trim();
    let Ok(mut parsed) = url::Url::parse(trimmed) else {
        return trimmed.to_lowercase();
    };
    dedup_key_of(&mut parsed, strip_variants)
}

/// [dedup_key] from an already parsed URL, so variant lookups need no reparse.
fn dedup_key_of(parsed: &mut url::Url, strip_variants: bool) -> String {
    let route = parsed.fragment().and_then(hash_route);
    parsed.set_fragment(None);
    let _ = parsed.set_scheme("https");
    // `/w?title=` article links are the same page as the `/wiki/` path.
    rewrite_wikipedia_title_query(parsed);
    let wiki_title = parsed
        .host_str()
        .is_some_and(|host| lower_cow(host).ends_with(".wikipedia.org"))
        && parsed.path().starts_with("/wiki/");
    let wikipedia_host = parsed.host_str().is_some_and(|host| {
        let host = lower_cow(host);
        host.as_ref() == "wikipedia.org" || host.ends_with(".wikipedia.org")
    });
    let stackexchange_host = parsed.host_str().is_some_and(is_stackexchange_host);
    if strip_variants {
        strip_copy_markers(parsed, !wiki_title);
    }
    // Re-read after the marker strip; the host never changes there.
    let mut host = lower_cow(parsed.host_str().unwrap_or_default());
    let mut path = normalize_percent_encoding(parsed.path().trim_end_matches('/'));
    // Wikipedia titles spell spaces as `_`; keenable emits `%20`.
    if wikipedia_host && path.starts_with("/wiki/") && path.contains("%20") {
        path = std::borrow::Cow::Owned(path.replace("%20", "_"));
    }
    if strip_variants {
        normalize_document_key(&mut host, &mut path);
    }
    // `port()` keeps an explicit port unless it is the default for the current
    // scheme, and `set_scheme` does not renormalise, so compare explicitly.
    let authority = match parsed.port().filter(|port| *port != 443) {
        Some(port) => format!("{host}:{port}"),
        None => host.into_owned(),
    };
    let query = match parsed.query() {
        Some(query) if !query.is_empty() => {
            let mut serializer = url::form_urlencoded::Serializer::new(String::new());
            for (key, value) in parsed.query_pairs() {
                if is_tracking_param(&key)
                    || key.starts_with(":~:")
                    || wikipedia_host && is_wikipedia_presentation_param(&key)
                    || stackexchange_host && is_stackexchange_navigation_param(&key)
                {
                    continue;
                }
                serializer.append_pair(&key, &value);
            }
            serializer.finish()
        }
        _ => String::new(),
    };
    if strip_variants
        && query.is_empty()
        && route.is_none()
        && wiki_title
        && let Some(article) = crate::official::article_of(&format!("https://{authority}{path}"))
    {
        return crate::official::article_iri(&article).replacen("https://", "", 1);
    }
    let mut key = format!("{authority}{path}");
    for (mark, part) in [('?', Some(query)), ('#', route)] {
        if let Some(part) = part.filter(|part| !part.is_empty()) {
            key.push(mark);
            key.push_str(&part);
        }
    }
    key
}

/// The client-side route in a fragment (`#/guide`, `#!/guide`), if any.
fn hash_route(fragment: &str) -> Option<String> {
    let route = fragment.strip_prefix('!').unwrap_or(fragment);
    if !route.starts_with('/') && route.len() == fragment.len() {
        return None;
    }
    let route = route.trim_matches('/');
    // "#/" is the start page, which the bare URL opens too.
    (!route.is_empty()).then(|| format!("/{}", normalize_percent_encoding(route)))
}

fn index_directory(path: &str) -> Option<&str> {
    let (directory, file) = path.rsplit_once('/')?;
    (file.eq_ignore_ascii_case("index.html") || file.eq_ignore_ascii_case("index.htm"))
        .then_some(directory)
}

/// Strips the redundant `/stable/` channel prefix on official Rust doc sections.
fn strip_rust_stable_prefix(path: &str) -> Option<&str> {
    let rest = path.strip_prefix("/stable/")?;
    matches!(
        rest.split('/').next(),
        Some(
            "book"
                | "std"
                | "core"
                | "alloc"
                | "cargo"
                | "reference"
                | "rust-by-example"
                | "edition-guide"
                | "rustc"
        )
    )
    .then_some(rest)
}

/// Rewrites `https://doc.rust-lang.org/stable/<section>/...` to its canonical alias.
fn canonicalize_rust_stable_url(url: &str) -> Option<String> {
    if !url.contains("/stable/") {
        return None;
    }
    let mut parsed = url::Url::parse(url).ok()?;
    if !matches!(parsed.scheme(), "http" | "https")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.port().is_some_and(|port| port != 443)
    {
        return None;
    }
    let host = parsed.domain()?;
    if !host.eq_ignore_ascii_case("doc.rust-lang.org") {
        return None;
    }
    let rest = strip_rust_stable_prefix(parsed.path())?.to_owned();
    let _ = parsed.set_scheme("https");
    let _ = parsed.set_port(None);
    parsed.set_path(&format!("/{rest}"));
    Some(parsed.into())
}

/// Rewrites e-Gov Laws `/document?lawid=<LAW_ID>_...` viewer links to `/law/<LAW_ID>`.
fn canonicalize_egov_law_url(url: &str) -> Option<String> {
    if !url.contains("laws.e-gov.go.jp/document") {
        return None;
    }
    let parsed = url::Url::parse(url).ok()?;
    if !matches!(parsed.scheme(), "http" | "https")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.port().is_some_and(|port| port != 443)
        || !parsed
            .domain()
            .is_some_and(|host| host.eq_ignore_ascii_case("laws.e-gov.go.jp"))
        || parsed.path() != "/document"
    {
        return None;
    }
    let raw_id = parsed
        .query_pairs()
        .find_map(|(k, v)| k.eq_ignore_ascii_case("lawid").then(|| v.into_owned()))?;
    let law_id = raw_id.split('_').next().unwrap_or("");
    if !(10..=20).contains(&law_id.len()) || !law_id.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return None;
    }
    Some(format!("https://laws.e-gov.go.jp/law/{law_id}"))
}

/// Rewrites broken `/www.<host>` crawler path artifacts to `https://www.<host>/`.
fn canonicalize_repeated_host_path(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    if !matches!(parsed.scheme(), "http" | "https")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.port().is_some()
        || parsed.query().is_some()
    {
        return None;
    }
    let host = parsed.domain()?.to_ascii_lowercase();
    if host.starts_with("www.") {
        return None;
    }
    let raw_seg = parsed.path().trim_matches('/');
    let trimmed = raw_seg
        .trim_end_matches("%20")
        .trim_end_matches('/')
        .to_ascii_lowercase();
    if trimmed == format!("www.{host}") {
        return Some(format!("https://www.{host}/"));
    }
    None
}

/// Rewrites locale-less or legacy MDN URLs to canonical `/<locale>/docs/` paths.
fn canonicalize_mdn_url(url: &str, query_lang: &str) -> Option<String> {
    const MDN_LOCALES: &[&str] = &[
        "en-US", "en", "ja", "ko", "zh-CN", "zh-TW", "fr", "de", "es", "pt-BR", "ru", "pl",
    ];
    const WEB_SECTIONS: &[&str] = &["JavaScript", "HTML", "CSS", "HTTP", "API", "SVG", "MathML"];
    let mut parsed = url::Url::parse(url).ok()?;
    if !matches!(parsed.scheme(), "http" | "https")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.port().is_some_and(|p| p != 443)
    {
        return None;
    }
    let host = parsed.domain()?.to_ascii_lowercase();
    if host != "developer.mozilla.org" {
        return None;
    }
    let path = parsed.path();
    let new_path = if let Some(rest) = path.strip_prefix("/docs/") {
        let locale = if query_lang.eq_ignore_ascii_case("ja") {
            "ja"
        } else if query_lang.eq_ignore_ascii_case("ko") {
            "ko"
        } else {
            "en-US"
        };
        format!("/{locale}/docs/{rest}")
    } else if let Some(rest) = path.strip_prefix("/en/docs/") {
        format!("/en-US/docs/{rest}")
    } else {
        let trimmed = path.strip_prefix('/')?;
        let (loc, rest) = trimmed.split_once('/')?;
        let norm_loc = MDN_LOCALES
            .iter()
            .find(|known| known.eq_ignore_ascii_case(loc))
            .copied()?;
        let norm_loc = if norm_loc == "en" { "en-US" } else { norm_loc };
        let (section, _) = rest.split_once('/')?;
        if WEB_SECTIONS.contains(&section) {
            format!("/{norm_loc}/docs/Web/{rest}")
        } else if section == "Learn" {
            format!("/{norm_loc}/docs/{rest}")
        } else {
            return None;
        }
    };
    let _ = parsed.set_scheme("https");
    let _ = parsed.set_port(None);
    parsed.set_path(&new_path);
    Some(parsed.into())
}

/// Extracts `(owner, repo, is_authoritative_source)` from GitHub URLs.
fn github_owner_repo(url: &str) -> Option<(&str, &str, bool)> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let (host, path) = rest.split_once('/')?;
    let path = path.split(['?', '#']).next().unwrap_or(path);
    let mut segs = path.split('/').filter(|s| !s.is_empty());
    let (is_auth, owner, repo) = if host.eq_ignore_ascii_case("github.com") {
        (false, segs.next()?, segs.next()?)
    } else if (host.eq_ignore_ascii_case("api.github.com") && segs.next() == Some("repos"))
        || host.eq_ignore_ascii_case("raw.githubusercontent.com")
    {
        (true, segs.next()?, segs.next()?)
    } else {
        return None;
    };
    if crate::engines::github::valid_repository(owner, repo) {
        Some((owner, repo, is_auth))
    } else {
        None
    }
}

fn has_internal_uppercase(s: &str) -> bool {
    s.as_bytes()
        .get(1..)
        .is_some_and(|tail| tail.iter().any(u8::is_ascii_uppercase))
}

fn is_naive_title_case(s: &str) -> bool {
    let b = s.as_bytes();
    b.first().is_some_and(u8::is_ascii_uppercase)
        && b.get(1..)
            .is_some_and(|tail| !tail.iter().any(u8::is_ascii_uppercase))
}

/// Restores canonical `github.com/<Owner>/<Repo>` casing from sibling results.
fn restore_github_repo_casing(results: &mut [SearchResult]) -> bool {
    let mut auth_canonical: HashMap<(String, String), (String, String)> = HashMap::new();
    let mut camel_canonical: HashMap<(String, String), (String, String)> = HashMap::new();
    let mut lower_owner_repos: HashMap<String, HashSet<String>> = HashMap::new();
    for result in results.iter() {
        let Some((owner, repo, is_auth)) = github_owner_repo(&result.url) else {
            continue;
        };
        let key = (owner.to_ascii_lowercase(), repo.to_ascii_lowercase());
        if is_auth {
            auth_canonical
                .entry(key)
                .or_insert_with(|| (owner.to_owned(), repo.to_owned()));
        } else {
            if has_internal_uppercase(owner) || has_internal_uppercase(repo) {
                camel_canonical
                    .entry(key)
                    .or_insert_with(|| (owner.to_owned(), repo.to_owned()));
            }
            if !owner.bytes().any(|b| b.is_ascii_uppercase()) {
                lower_owner_repos
                    .entry(owner.to_owned())
                    .or_default()
                    .insert(repo.to_ascii_lowercase());
            }
        }
    }
    let mut changed = false;
    for result in results.iter_mut() {
        if result.engines.as_slice() != ["keenable"] {
            continue;
        }
        let Some((owner, repo, false)) = github_owner_repo(&result.url) else {
            continue;
        };
        let key = (owner.to_ascii_lowercase(), repo.to_ascii_lowercase());
        let target = if let Some(pair) = auth_canonical.get(&key) {
            Some(pair.clone())
        } else if !owner.bytes().any(|b| b.is_ascii_uppercase())
            && !repo.bytes().any(|b| b.is_ascii_uppercase())
        {
            camel_canonical.get(&key).cloned()
        } else if (is_naive_title_case(owner) || is_naive_title_case(repo))
            && !has_internal_uppercase(owner)
            && !has_internal_uppercase(repo)
            && lower_owner_repos
                .get(&key.0)
                .is_some_and(|repos| repos.len() >= 2)
        {
            let new_owner = key.0.clone();
            let new_repo = if key.0 == key.1 {
                key.1.clone()
            } else {
                repo.to_owned()
            };
            Some((new_owner, new_repo))
        } else {
            None
        };
        let Some((canon_owner, canon_repo)) = target else {
            continue;
        };
        if canon_owner == owner && canon_repo == repo {
            continue;
        }
        let Some(scheme_end) = result.url.find("://") else {
            continue;
        };
        let host_start = scheme_end + 3;
        let needle = format!("github.com/{owner}/{repo}");
        let rest = &result.url[host_start..];
        let boundary_ok = rest
            .as_bytes()
            .get(needle.len())
            .is_none_or(|b| matches!(b, b'/' | b'?' | b'#'));
        if rest.starts_with(&needle) && boundary_ok {
            let replacement = format!("github.com/{canon_owner}/{canon_repo}");
            let mut updated = String::with_capacity(result.url.len());
            updated.push_str(&result.url[..host_start]);
            updated.push_str(&replacement);
            updated.push_str(&result.url[host_start + needle.len()..]);
            result.url = updated;
            changed = true;
        }
    }
    changed
}

/// Restores lowercase `w3.org/TR/<spec>/` when a sibling confirms the shortname.
fn restore_w3c_tr_casing(results: &mut [SearchResult]) -> bool {
    let mut lower_specs: HashSet<String> = HashSet::new();
    for result in results.iter() {
        let Ok(parsed) = url::Url::parse(&result.url) else {
            continue;
        };
        if parsed.domain().is_some_and(|h| {
            h.eq_ignore_ascii_case("www.w3.org") || h.eq_ignore_ascii_case("w3.org")
        }) && let Some(rest) = parsed.path().strip_prefix("/TR/")
            && let Some(spec) = rest.split('/').next()
            && !spec.is_empty()
            && spec
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            lower_specs.insert(spec.to_owned());
        }
    }
    if lower_specs.is_empty() {
        return false;
    }
    let mut changed = false;
    for result in results.iter_mut() {
        if result.engines.as_slice() != ["keenable"] {
            continue;
        }
        let Ok(mut parsed) = url::Url::parse(&result.url) else {
            continue;
        };
        if parsed.domain().is_some_and(|h| {
            h.eq_ignore_ascii_case("www.w3.org") || h.eq_ignore_ascii_case("w3.org")
        }) && let Some(rest) = parsed.path().strip_prefix("/TR/")
        {
            let trimmed = rest.trim_end_matches('/');
            if !trimmed.contains('/')
                && trimmed.bytes().any(|b| b.is_ascii_uppercase())
                && lower_specs.contains(&trimmed.to_ascii_lowercase())
            {
                let lower = trimmed.to_ascii_lowercase();
                let _ = parsed.set_scheme("https");
                parsed.set_path(&format!("/TR/{lower}/"));
                result.url = parsed.into();
                changed = true;
            }
        }
    }
    changed
}

/// Strips standard Wikipedia suffixes from a result title, preserving exact case.
fn normalized_wiki_title(title: &str) -> &str {
    title
        .strip_suffix(" - Wikipedia")
        .or_else(|| title.strip_suffix(" – Wikipedia"))
        .or_else(|| title.strip_suffix(" — Wikipedia"))
        .unwrap_or(title)
        .trim()
}

/// Fuses Keenable-only Wikipedia URLs with exact-case matching titles.
fn restore_wikipedia_title_casing(results: &mut [SearchResult]) -> bool {
    let mut best: HashMap<(String, String, String), (usize, String)> = HashMap::new();
    for result in results.iter() {
        if result.engines.as_slice() != ["keenable"] {
            continue;
        }
        let Ok(parsed) = url::Url::parse(&result.url) else {
            continue;
        };
        if !matches!(parsed.scheme(), "http" | "https") {
            continue;
        }
        let Some(host) = parsed.domain().map(str::to_ascii_lowercase) else {
            continue;
        };
        if !host.ends_with(".wikipedia.org") {
            continue;
        }
        let Some(title) = parsed.path().strip_prefix("/wiki/") else {
            continue;
        };
        if title.is_empty() || title.contains('/') || title.contains(':') {
            continue;
        }
        let norm_title = normalized_wiki_title(&result.title);
        if norm_title.is_empty() {
            continue;
        }
        let upper = title.bytes().filter(u8::is_ascii_uppercase).count();
        let key = (host, title.to_ascii_lowercase(), norm_title.to_owned());
        best.entry(key)
            .and_modify(|(best_u, best_t)| {
                if upper > *best_u {
                    *best_u = upper;
                    *best_t = title.to_owned();
                }
            })
            .or_insert_with(|| (upper, title.to_owned()));
    }
    let mut changed = false;
    for result in results.iter_mut() {
        if result.engines.as_slice() != ["keenable"] {
            continue;
        }
        let Ok(mut parsed) = url::Url::parse(&result.url) else {
            continue;
        };
        if !matches!(parsed.scheme(), "http" | "https") {
            continue;
        }
        let Some(host) = parsed.domain().map(str::to_ascii_lowercase) else {
            continue;
        };
        if !host.ends_with(".wikipedia.org") {
            continue;
        }
        let Some(title) = parsed.path().strip_prefix("/wiki/").map(str::to_owned) else {
            continue;
        };
        let norm_title = normalized_wiki_title(&result.title);
        if let Some((_, canonical)) =
            best.get(&(host, title.to_ascii_lowercase(), norm_title.to_owned()))
            && canonical != &title
        {
            let _ = parsed.set_scheme("https");
            parsed.set_path(&format!("/wiki/{canonical}"));
            result.url = parsed.into();
            changed = true;
        }
    }
    changed
}

/// True for two-letter documentation locales such as `ja` or `pt-br`.
fn is_doc_locale(seg: &str) -> bool {
    seg.len() == 2 && seg.bytes().all(|b| b.is_ascii_lowercase())
        || seg.split_once('-').is_some_and(|(lang, region)| {
            lang.len() == 2
                && region.len() == 2
                && lang.bytes().all(|c| c.is_ascii_lowercase())
                && region.bytes().all(|c| c.is_ascii_lowercase())
        })
}

/// Joins the target path, keeping directory pages slash-terminated.
fn doc_target_path(prefix: &str, rest: &[&str], trailing_slash: bool) -> String {
    let mut path = String::from("/");
    path.push_str(prefix);
    if !rest.is_empty() {
        if !prefix.is_empty() {
            path.push('/');
        }
        path.push_str(&rest.join("/"));
    }
    if (trailing_slash || rest.is_empty()) && !path.ends_with('/') {
        path.push('/');
    }
    path
}

/// The current-page alias of a versioned documentation URL, when the query pins no version.
fn versioned_doc_alias(
    host: &str,
    segments: &[&str],
    trailing_slash: bool,
    query_lower: &str,
) -> Option<(String, String)> {
    if host == "doc.rust-lang.org" {
        let (ver, rest) = segments.split_first()?;
        let is_prerelease = matches!(*ver, "beta" | "nightly") && !query_lower.contains(*ver);
        let is_archived =
            rank::is_numeric_version(ver) && !rank::query_mentions_version(query_lower, ver);
        if !is_prerelease && !is_archived {
            return None;
        }
        return Some((host.to_owned(), doc_target_path("", rest, trailing_slash)));
    }
    if domain_matches(host, "numpy.org") {
        let (first, rest) = segments.split_first()?;
        if *first == "devdocs" {
            // The rolling build yields only when current docs are wanted.
            if rank::query_mentions_devdocs(query_lower) {
                return None;
            }
            return Some((
                "numpy.org".to_owned(),
                doc_target_path("doc/stable", rest, trailing_slash),
            ));
        }
        if let Some((ver, rest)) = rest.split_first()
            && *first == "doc"
            && rank::is_numeric_version(ver)
            && !rank::query_mentions_version(query_lower, ver)
        {
            return Some((
                "numpy.org".to_owned(),
                doc_target_path("doc/stable", rest, trailing_slash),
            ));
        }
        return None;
    }
    if host == "docs.python.org" {
        let (first, rest) = segments.split_first()?;
        let (locale, ver, rest) = if is_doc_locale(first) {
            let (ver, rest) = rest.split_first()?;
            (Some(*first), *ver, rest)
        } else {
            (None, *first, rest)
        };
        if !(ver.starts_with("3.") && rank::is_numeric_version(ver))
            || rank::query_mentions_version(query_lower, ver)
        {
            return None;
        }
        let prefix = match locale {
            Some(locale) => format!("{locale}/3"),
            None => "3".to_owned(),
        };
        return Some((
            host.to_owned(),
            doc_target_path(&prefix, rest, trailing_slash),
        ));
    }
    if domain_matches(host, "postgresql.org") {
        let (first, rest) = segments.split_first()?;
        if *first != "docs" {
            return None;
        }
        let (ver, rest) = rest.split_first()?;
        if !rank::is_numeric_version(ver) || rank::query_mentions_version(query_lower, ver) {
            return None;
        }
        // Old manuals mirror pages under a `static/` prefix.
        let rest = rest.strip_prefix(&["static"][..]).unwrap_or(rest);
        return Some((
            "www.postgresql.org".to_owned(),
            doc_target_path("docs/current", rest, trailing_slash),
        ));
    }
    if domain_matches(host, "pytest.org") {
        let (first, rest) = segments.split_first()?;
        if *first != "en" {
            return None;
        }
        let (ver, rest) = rest.split_first()?;
        let is_old = *ver == "latest"
            || ver.strip_suffix(".x").is_some_and(rank::is_numeric_version)
            || rank::is_numeric_version(ver);
        let ver_cmp = ver.strip_suffix(".x").unwrap_or(ver);
        if !is_old || rank::query_mentions_version(query_lower, ver_cmp) {
            return None;
        }
        return Some((
            "docs.pytest.org".to_owned(),
            doc_target_path("en/stable", rest, trailing_slash),
        ));
    }
    if domain_matches(host, "scikit-learn.org") {
        let (ver, rest) = segments.split_first()?;
        if !rank::is_numeric_version(ver) || rank::query_mentions_version(query_lower, ver) {
            return None;
        }
        return Some((
            "scikit-learn.org".to_owned(),
            doc_target_path("stable", rest, trailing_slash),
        ));
    }
    if domain_matches(host, "pytorch.org") {
        let (first, rest) = segments.split_first()?;
        if *first != "docs" {
            return None;
        }
        let (ver, rest) = rest.split_first()?;
        if !rank::is_numeric_version(ver) || rank::query_mentions_version(query_lower, ver) {
            return None;
        }
        return Some((
            "docs.pytorch.org".to_owned(),
            doc_target_path("docs/stable", rest, trailing_slash),
        ));
    }
    None
}

/// Upgrades archived doc URLs to current pages the doc catalog has verified.
fn canonicalize_versioned_doc_url(url: &str, query_lower: &str) -> Option<String> {
    canonicalize_versioned_doc_url_with(url, query_lower, crate::engines::doc_catalog::contains_url)
}

/// [canonicalize_versioned_doc_url] with the catalog probe injected for tests.
fn canonicalize_versioned_doc_url_with(
    url: &str,
    query_lower: &str,
    exists: impl Fn(&str) -> bool,
) -> Option<String> {
    let mut parsed = url::Url::parse(url).ok()?;
    if !matches!(parsed.scheme(), "http" | "https")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.port().is_some_and(|port| port != 443)
        || parsed.query().is_some()
    {
        return None;
    }
    let host = parsed.domain()?.to_ascii_lowercase();
    let fragment = parsed.fragment().map(str::to_owned);
    parsed.set_fragment(None);
    let path = parsed.path();
    let trailing_slash = path.len() > 1 && path.ends_with('/');
    let segments: Vec<&str> = path.split('/').filter(|seg| !seg.is_empty()).collect();
    let (target_host, target_path) =
        versioned_doc_alias(&host, &segments, trailing_slash, query_lower)?;
    let _ = parsed.set_scheme("https");
    let _ = parsed.set_port(None);
    parsed.set_host(Some(&target_host)).ok()?;
    parsed.set_path(&target_path);
    let mut upgraded = parsed.to_string();
    // Only catalog-verified URLs are ever named; a fragment rides along.
    if !exists(&upgraded) {
        return None;
    }
    if let Some(fragment) = fragment {
        upgraded.push('#');
        upgraded.push_str(&fragment);
    }
    Some(upgraded)
}

fn normalize_document_key(
    host: &mut std::borrow::Cow<'_, str>,
    path: &mut std::borrow::Cow<'_, str>,
) {
    if let Some(directory) = index_directory(path) {
        let end = directory.len();
        path.to_mut().truncate(end);
    }
    match host.as_ref() {
        // Every publisher of one RFC serves the same document, so their keys
        // fold onto the preferred spelling at rfc-editor.org.
        "rfc-editor.org"
        | "www.rfc-editor.org"
        | "datatracker.ietf.org"
        | "www.datatracker.ietf.org"
        | "tools.ietf.org"
        | "www.tools.ietf.org"
        | "ietf.org"
        | "www.ietf.org" => {
            let stem = match path.rsplit_once('.') {
                Some((stem, "html" | "txt" | "xml")) => stem,
                _ => path.as_ref(),
            };
            if let Some(number) = rfc_number(stem) {
                *path = format!("/rfc/rfc{number}").into();
                *host = "rfc-editor.org".into();
            }
        }
        // PEPs moved from python.org/dev/peps to their own host.
        "peps.python.org" | "www.peps.python.org" | "python.org" | "www.python.org" => {
            if let Some(number) = pep_number(path) {
                *path = format!("/pep-{number}").into();
                *host = "peps.python.org".into();
            }
        }
        // A paper's abstract, its versioned abstract and its PDF are one page.
        "arxiv.org" | "www.arxiv.org" => {
            *host = "arxiv.org".into();
            if let Some(id) = arxiv_paper(path) {
                *path = format!("/abs/{id}").into();
            }
        }
        // Rust docs alias `/stable/<section>/...` to `/<section>/...`.
        "doc.rust-lang.org" => {
            if let Some(rest) = strip_rust_stable_prefix(path) {
                *path = format!("/{rest}").into();
            }
        }
        // Blender redirects the apex host to www, including download pages.
        "blender.org" => *host = "www.blender.org".into(),
        // dx.doi.org is the historic resolver alias of doi.org.
        "doi.org" | "www.doi.org" | "dx.doi.org" | "www.dx.doi.org" => {
            *host = "doi.org".into();
        }
        // A GitHub repo root is case-insensitive upstream; deeper paths are not.
        "github.com" | "www.github.com" => {
            let rest = path.strip_prefix('/').unwrap_or_default();
            if let Some((owner, repo)) = rest.split_once('/')
                && !owner.is_empty()
                && !repo.is_empty()
                && !repo.contains('/')
            {
                *host = "github.com".into();
                let clone_root = crate::engines::github::clone_root(owner, repo);
                let path = path.to_mut();
                if clone_root {
                    path.truncate(path.len() - 4);
                }
                path.make_ascii_lowercase();
            }
        }
        "kernel.org" | "www.kernel.org" => {
            const PREFIX: &str = "/doc/html/latest";
            if path
                .strip_prefix(PREFIX)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
            {
                path.to_mut().replace_range(..PREFIX.len(), "");
                *host = "docs.kernel.org".into();
            }
        }
        "docs.kernel.org" => {}
        _ if host.starts_with("docs.")
            || host.starts_with("doc.")
            || host.ends_with(".readthedocs.io")
            || host.ends_with(".readthedocs.org")
            || matches!(host.as_ref(), "sphinx-doc.org" | "www.sphinx-doc.org") =>
        {
            // Numeric releases and language directories identify separate manuals.
            if path.starts_with("/en/latest/") || &**path == "/en/latest" {
                path.to_mut()
                    .replace_range(.."/en/latest".len(), "/en/stable");
            }
        }
        _ => {}
    }
}

/// Decodes escaped unreserved characters and uppercases the other escapes,
/// so providers that encode one path differently share a key (RFC 3986, 6.2.2).
fn normalize_percent_encoding(path: &str) -> std::borrow::Cow<'_, str> {
    if !path.contains('%') {
        return std::borrow::Cow::Borrowed(path);
    }
    let mut out = String::with_capacity(path.len());
    let mut rest = path;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let escape = rest[start + 1..]
            .get(..2)
            .filter(|hex| hex.bytes().all(|b| b.is_ascii_hexdigit()));
        let Some(hex) = escape else {
            out.push('%');
            rest = &rest[start + 1..];
            continue;
        };
        match u8::from_str_radix(hex, 16) {
            Ok(byte) if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) => {
                out.push(char::from(byte));
            }
            _ => {
                out.push('%');
                out.push_str(&hex.to_ascii_uppercase());
            }
        }
        rest = &rest[start + 3..];
    }
    out.push_str(rest);
    std::borrow::Cow::Owned(out)
}

// The same path on bare and www hosts can serve unrelated pages.
fn www_titles_match(left: &SearchResult, right: &SearchResult) -> bool {
    let mut engines = left.engines.iter().chain(&right.engines);
    if engines.clone().any(|engine| engine == "official site") {
        return true;
    }
    let title = normalize_title_for_dedup(&left.title);
    if !title.is_empty() && title == normalize_title_for_dedup(&right.title) {
        return true;
    }
    if !engines.any(|engine| engine == "keenable") {
        return false;
    }
    fn tokens(title: &str) -> impl Iterator<Item = &str> {
        const STOPWORDS: &[&str] = &[
            "the", "and", "for", "with", "from", "official", "home", "page", "site", "about", "of",
            "to", "in", "on", "is", "at", "an", "by", "or",
        ];
        title
            .split(|ch: char| !ch.is_alphanumeric())
            .filter(|token| token.chars().nth(1).is_some() && !STOPWORDS.contains(token))
    }
    let left = left.title.to_lowercase();
    let terms: HashSet<_> = tokens(&left).collect();
    tokens(&right.title.to_lowercase()).any(|token| terms.contains(token))
}

fn www_variant_key(url: &str) -> Option<String> {
    let mut parsed = url::Url::parse(url).ok()?;
    let host = parsed.domain()?;
    let alias = match host.strip_prefix("www.") {
        Some(bare) if bare.contains('.') => bare.to_string(),
        Some(_) => return None,
        None if host.contains('.') => format!("www.{host}"),
        None => return None,
    };
    parsed.set_host(Some(&alias)).ok()?;
    Some(dedup_key_of(&mut parsed, true))
}

/// Remove the copy markers a site adds to the same page.
///
/// Every rule needs a positive marker, so a genuine page whose path contains
/// the word amp or print (for example /amp/settings) is left alone.
fn strip_copy_markers(parsed: &mut url::Url, strip_path: bool) {
    // Query flags first: ?amp=1, ?print=1, ?output=amp. Only a URL that
    // carries one of them pays for the query re-serialization.
    let pairs: Vec<_> = parsed.query_pairs().collect();
    if pairs
        .iter()
        .any(|(key, value)| is_copy_marker_param(key, value))
    {
        let mut serializer = url::form_urlencoded::Serializer::new(String::new());
        for (key, value) in &pairs {
            if !is_copy_marker_param(key, value) {
                serializer.append_pair(key, value);
            }
        }
        let query = serializer.finish();
        parsed.set_query(if query.is_empty() { None } else { Some(&query) });
    }
    if !strip_path {
        return;
    }
    // Path suffixes: /a/amp, /a/amp/, /a/amp.html, /a.print.html.
    let mut segments: Vec<&str> = parsed
        .path_segments()
        .map(|segment| segment.collect())
        .unwrap_or_default();
    while segments.last().is_some_and(|segment| segment.is_empty()) {
        segments.pop();
    }
    let mut path_changed = false;
    if let Some(last) = segments.last().copied() {
        let stripped = [".amp.html", ".print.html", ".amp", ".print"]
            .iter()
            .find_map(|suffix| strip_suffix_ci(last, suffix).filter(|base| !base.is_empty()));
        if let Some(base) = stripped {
            *segments.last_mut().expect("the last segment exists") = base;
            path_changed = true;
        } else if segments.len() > 1
            && ["amp", "print", "printable"]
                .iter()
                .any(|marker| last.len() == marker.len() && last.eq_ignore_ascii_case(marker))
        {
            // A bare trailing segment marks a copy only when a page precedes
            // it; /amp on its own may be a real page and stays.
            segments.pop();
            path_changed = true;
        }
    }
    // Only rewrite a path that actually carried a marker; otherwise the URL
    // keeps the exact escaping it came with.
    if path_changed {
        let path = if segments.is_empty() {
            "/".to_string()
        } else {
            format!("/{}", segments.join("/"))
        };
        parsed.set_path(&path);
    }
}

/// Case-insensitive ASCII suffix strip, matching a lowercased comparison.
fn strip_suffix_ci<'a>(text: &'a str, suffix: &str) -> Option<&'a str> {
    if text.len() >= suffix.len() && text[text.len() - suffix.len()..].eq_ignore_ascii_case(suffix)
    {
        Some(&text[..text.len() - suffix.len()])
    } else {
        None
    }
}

/// Query parameters that only switch to a copy of the same page.
fn is_copy_marker_param(key: &str, value: &str) -> bool {
    // ASCII keys and values cover the wild; skip the lowercase allocations.
    if key.is_ascii() && value.is_ascii() {
        let ci = |expected: &str| key.eq_ignore_ascii_case(expected);
        if ci("amp") || ci("print") || ci("printable") {
            return ["", "1", "true", "yes"]
                .iter()
                .any(|expected| value.eq_ignore_ascii_case(expected));
        }
        if ci("amp_js_v") {
            return !value.is_empty();
        }
        return ci("output")
            && ["amp", "print", "printable"]
                .iter()
                .any(|expected| value.eq_ignore_ascii_case(expected));
    }
    let key = key.to_ascii_lowercase();
    let value = value.to_ascii_lowercase();
    match key.as_str() {
        "amp" | "print" | "printable" => matches!(value.as_str(), "" | "1" | "true" | "yes"),
        "amp_js_v" => !value.is_empty(),
        "output" => matches!(value.as_str(), "amp" | "print" | "printable"),
        _ => false,
    }
}

/// Wikipedia presentation switches render the same article, so they fold in
/// the dedup key like tracking parameters.
fn is_wikipedia_presentation_param(key: &str) -> bool {
    const KEYS: &[&str] = &[
        "useformat",
        "country",
        "banner",
        "useskin",
        "mobileaction",
        "wprov",
    ];
    KEYS.iter().any(|known| key.eq_ignore_ascii_case(known))
}

/// Whether the host belongs to the StackExchange network.
fn is_stackexchange_host(host: &str) -> bool {
    [
        "stackoverflow.com",
        "stackexchange.com",
        "superuser.com",
        "serverfault.com",
        "askubuntu.com",
        "mathoverflow.net",
    ]
    .iter()
    .any(|site| domain_matches(host, site))
}

/// StackExchange internal navigation links (`?lq=1`, `?noredirect=1`) point
/// at the same question, so they fold in the dedup key.
fn is_stackexchange_navigation_param(key: &str) -> bool {
    ["lq", "noredirect"]
        .iter()
        .any(|known| key.eq_ignore_ascii_case(known))
}

/// Tracking parameters removed when deduplicating (a subset of the ClearURLs
/// rules used by the tracker remover plugin).
pub fn is_tracking_param(key: &str) -> bool {
    // ASCII keys cover the wild and skip the per-parameter lowercase copy.
    if key.is_ascii() {
        let utm = key.len() >= 4 && key[..4].eq_ignore_ascii_case("utm_");
        return utm
            || TRACKING_PARAMS
                .iter()
                .any(|known| key.eq_ignore_ascii_case(known));
    }
    let key = key.to_lowercase();
    key.starts_with("utm_") || TRACKING_PARAMS.contains(&key.as_str())
}

const TRACKING_PARAMS: &[&str] = &[
    "fbclid",
    "gclid",
    "dclid",
    "msclkid",
    "yclid",
    "_openstat",
    "igshid",
    "mc_eid",
    "ad_content",
    "ps_partner_key",
    "ps_xid",
    "mkt_tok",
    "vero_id",
    "wickedid",
    "oly_anon_id",
    "oly_enc_id",
    "s_cid",
    "spm",
    "si",
    "ref",
    "trk",
    "srsltid",
    "ref_src",
    "ref_url",
    "cmpid",
    "campaign_id",
    "__ysp",
];

/// A short human readable URL for the UI.
pub fn pretty_url(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(parsed) => {
            let host = parsed.host_str().unwrap_or_default();
            let path = parsed.path().trim_end_matches('/');
            if path.is_empty() || path == "/" {
                host.to_string()
            } else {
                format!("{host}{path}")
            }
        }
        Err(_) => url.to_string(),
    }
}

#[cfg(test)]
mod quality;
#[cfg(test)]
mod tests {

    use super::*;
    use crate::engine::EngineItem;

    fn result(url: &str, title: &str) -> EngineItem {
        EngineItem::Result(SearchResult::new(url, title))
    }

    #[test]
    fn highlights_are_optional_in_both_directions() {
        let mut hit: SearchResult = serde_json::from_str(
            r#"{"url":"https://example.org/","title":"Example","engine":"web"}"#,
        )
        .unwrap();
        assert!(hit.highlights.is_empty());
        assert!(
            serde_json::to_value(&hit)
                .unwrap()
                .get("highlights")
                .is_none()
        );
        hit.highlights.push("A passage".into());
        assert_eq!(
            serde_json::to_value(&hit).unwrap()["highlights"][0],
            "A passage"
        );
    }

    #[test]
    fn wikipedia_merges_prefer_https_in_either_order() {
        let http = "http://en.wikipedia.org/wiki/TCP/IP";
        let https = "https://en.wikipedia.org/wiki/TCP/IP";
        for (first, second) in [(http, https), (https, http)] {
            let mut container = ResultContainer::new();
            container.extend("a", 1.0, vec![result(first, "TCP/IP")]);
            container.extend("b", 1.0, vec![result(second, "TCP/IP")]);
            let hits = container.main_results();
            assert_eq!(hits.len(), 1);
            assert_eq!(hits[0].url, https);
            assert_eq!(hits[0].engines.len(), 2);
        }
    }

    #[test]
    fn wikipedia_title_query_links_share_the_article_dedup_key() {
        let article = "https://en.wikipedia.org/wiki/List_of_most-liked_YouTube_videos";
        let grammy = "https://en.wikipedia.org/wiki/Grammy_Award";
        for (variant, twin) in [
            (
                "https://en.wikipedia.org/w?title=List_of_most-liked_YouTube_videos",
                article,
            ),
            (
                "https://en.wikipedia.org/w/index.php?title=List_of_most-liked_YouTube_videos",
                article,
            ),
            (
                "https://en.wikipedia.org/w/index.php?title=List%20of%20most-liked%20YouTube%20videos",
                article,
            ),
            (
                "https://en.wikipedia.org/w/index.php?title=Grammy%20Award#Top",
                grammy,
            ),
            ("https://en.wikipedia.org/wiki/Grammy_Award#Top", grammy),
        ] {
            assert_eq!(dedup_key(variant), dedup_key(twin), "{variant}");
        }
        // A pinned revision is a different page than the live article.
        for pinned in [
            "https://en.wikipedia.org/w/index.php?title=Google&oldid=1063104437",
            "https://en.wikipedia.org/w?title=Google&oldid=1063104437",
            "https://en.wikipedia.org/w/index.php?title=Google&action=history",
        ] {
            assert_ne!(
                dedup_key(pinned),
                dedup_key("https://en.wikipedia.org/wiki/Google"),
                "{pinned}"
            );
        }

        let w = "https://en.wikipedia.org/w?title=List_of_most-liked_YouTube_videos";
        let mut container = ResultContainer::new();
        container.extend("a", 1.0, vec![result(w, "Most-liked YouTube videos")]);
        container.extend("b", 1.0, vec![result(article, "Most-liked YouTube videos")]);
        container.close(|_| 1.0, &[], 0.0, "", 0.0);
        assert_eq!(container.ordered().len(), 1);
        assert_eq!(container.ordered()[0].engines.len(), 2);
    }

    #[test]
    fn duplicate_urls_are_merged() {
        let mut container = ResultContainer::new();
        container.extend("a", 1.0, vec![result("https://example.com/x", "one")]);
        container.extend("b", 1.0, vec![result("http://example.com/x#anchor", "one")]);
        assert_eq!(container.main_results().len(), 1);
        assert_eq!(container.main_results()[0].engines.len(), 2);
    }

    #[test]
    fn document_variants_share_votes_and_keep_a_returned_url_in_either_order() {
        for (alias, preferred) in [
            (
                "https://www.rfc-editor.org/rfc/rfc9110.txt",
                "https://rfc-editor.org/rfc/rfc9110.html",
            ),
            (
                "https://rfc-editor.org/rfc/rfc9110.xml#section-2",
                "https://www.rfc-editor.org/rfc/rfc9110",
            ),
            (
                "https://rfc-editor.org/rfc/rfc9110.html",
                "https://rfc-editor.org/rfc/rfc9110",
            ),
            (
                "https://www.kernel.org/doc/html/latest/admin-guide/index.html",
                "https://docs.kernel.org/admin-guide/index.html",
            ),
            (
                "https://kernel.org/doc/html/latest/",
                "https://docs.kernel.org/",
            ),
        ] {
            assert_eq!(dedup_key(alias), dedup_key(preferred));
            assert_ne!(
                dedup_key_with(alias, false),
                dedup_key_with(preferred, false)
            );
            for [first, second] in [[alias, preferred], [preferred, alias]] {
                let mut container = ResultContainer::new();
                container.extend(
                    "a",
                    1.0,
                    vec![result(first, "First"), result(second, "Copy")],
                );
                container.extend("b", 1.0, vec![result(second, "Second")]);
                container.close(|_| 1.0, &[], 0.0, "", 0.0);
                let [hit] = container.ordered() else {
                    panic!("unmerged: {first}, {second}")
                };
                assert_eq!(hit.url, preferred);
                assert_eq!(hit.engines, ["a", "b"]);
                assert_eq!(hit.positions, [1, 1]);
                assert_eq!(hit.score, 4.0);
            }
        }
    }

    #[test]
    fn english_manual_aliases_merge_only_for_the_same_page() {
        for host in [
            "docs.python.org",
            "project.readthedocs.io",
            "docs.example.org",
        ] {
            let mut container = ResultContainer::new();
            for (engine, path) in [
                ("a", "en/latest/library.html"),
                ("b", "en/stable/library.html"),
                ("c", "en/latest/tutorial.html"),
                ("d", "ja/stable/library.html"),
                ("e", "3.11/library.html"),
                ("f", "3.12/library.html"),
            ] {
                container.extend(
                    engine,
                    1.0,
                    vec![result(&format!("https://{host}/{path}"), "Manual")],
                );
            }
            container.close(|_| 1.0, &[], 0.0, "", 0.0);
            assert_eq!(container.ordered().len(), 5);
            assert_eq!(container.ordered()[0].engines, ["a", "b"]);
        }
    }

    #[test]
    fn document_keys_preserve_unrelated_paths_editions_and_queries() {
        for (left, right) in [
            (
                "rfc-editor.org/rfc/rfc9110.txt",
                "rfc-editor.org/rfc/rfc9111.xml",
            ),
            (
                "rfc-editor.org/rfc/rfc9110.pdf",
                "rfc-editor.org/rfc/rfc9110",
            ),
            (
                "rfc-editor.org/rfc/rfcindex.xml",
                "rfc-editor.org/rfc/rfcindex",
            ),
            ("example.org/rfc/rfc9110.txt", "example.org/rfc/rfc9110"),
            ("docs.kernel.org/a", "kernel.org/doc/html/6.1/a"),
            ("docs.kernel.org/a", "kernel.org/doc/html/latest/b"),
            (
                "docs.kernel.org/a",
                "kernel.org/doc/html/latest/a?edition=2",
            ),
            ("docs.kernel.org/a", "kernel.org/doc/html/latest-dev/a"),
            ("docs.kernel.org/a", "kernel.org:8443/doc/html/latest/a"),
            ("docs.python.org/en/latest/a", "docs.python.org/en/stable/b"),
            ("example.org/en/latest/news", "example.org/en/stable/news"),
        ] {
            assert_ne!(
                dedup_key(&format!("https://{left}")),
                dedup_key(&format!("https://{right}")),
                "{left} / {right}"
            );
        }
    }

    #[test]
    fn canonical_document_aliases_share_votes_and_prefer_the_canonical_spelling() {
        for (alias, preferred) in [
            (
                "https://datatracker.ietf.org/doc/html/rfc9110",
                "https://www.rfc-editor.org/rfc/rfc9110",
            ),
            (
                "https://tools.ietf.org/html/rfc9110.txt",
                "https://www.rfc-editor.org/rfc/rfc9110",
            ),
            (
                "https://www.ietf.org/rfc/rfc9110.txt",
                "https://www.rfc-editor.org/rfc/rfc9110",
            ),
            (
                "https://www.python.org/dev/peps/pep-0020/",
                "https://peps.python.org/pep-0020/",
            ),
            (
                "https://arxiv.org/pdf/1706.03762",
                "https://arxiv.org/abs/1706.03762",
            ),
            (
                "https://arxiv.org/pdf/1706.03762v2.pdf",
                "https://arxiv.org/abs/1706.03762",
            ),
            (
                "https://arxiv.org/abs/1706.03762v2",
                "https://arxiv.org/abs/1706.03762",
            ),
            (
                "https://arxiv.org/pdf/hep-ex/9901001",
                "https://arxiv.org/abs/hep-ex/9901001",
            ),
            (
                "https://dx.doi.org/10.1000/xyz123",
                "https://doi.org/10.1000/xyz123",
            ),
        ] {
            assert_eq!(dedup_key(alias), dedup_key(preferred), "{alias}");
            assert_ne!(
                dedup_key_with(alias, false),
                dedup_key_with(preferred, false),
                "alias folding follows DedupPolicy.url_variants"
            );
            for [first, second] in [[alias, preferred], [preferred, alias]] {
                let mut container = ResultContainer::new();
                container.extend(
                    "a",
                    1.0,
                    vec![result(first, "First"), result(second, "Copy")],
                );
                container.extend("b", 1.0, vec![result(second, "Second")]);
                container.close(|_| 1.0, &[], 0.0, "", 0.0);
                let [hit] = container.ordered() else {
                    panic!("unmerged: {first}, {second}")
                };
                assert_eq!(hit.url, preferred, "{first} / {second}");
                assert_eq!(hit.engines, ["a", "b"]);
                assert_eq!(hit.positions, [1, 1]);
                assert_eq!(hit.score, 4.0);
            }
        }
    }

    #[test]
    fn github_clone_roots_keep_the_returned_browser_url() {
        let web = "https://github.com/team/widget";
        let clone = "https://github.com/team/widget.git";
        for urls in [[web, clone], [clone, web]] {
            let mut container = ResultContainer::new();
            for (engine, url) in ["keenable", "github"].into_iter().zip(urls) {
                container.extend(engine, 1.0, vec![result(url, "Widget")]);
            }
            container.close(|_| 1.0, &[], 0.0, "", 0.0);
            assert_eq!(container.ordered().len(), 1);
            assert_eq!(container.ordered()[0].url, web);
        }
        assert_ne!(dedup_key_with(web, false), dedup_key_with(clone, false));
        for base in [
            "https://github.com/team/widget/tree/file",
            "https://github.com/topics/widget",
            "https://github.com/team/widget.git",
            "https://example.org/team/widget",
            "https://github.com/team/",
        ] {
            assert_ne!(dedup_key(base), dedup_key(&format!("{base}.git")));
        }
    }

    #[test]
    fn github_repo_roots_merge_across_owner_case() {
        let upper = "https://github.com/Tokio-RS/Tokio";
        let lower = "https://github.com/tokio-rs/tokio";
        assert_eq!(dedup_key(upper), dedup_key(lower));
        assert_ne!(dedup_key_with(upper, false), dedup_key_with(lower, false));
        for [first, second] in [[upper, lower], [lower, upper]] {
            let mut container = ResultContainer::new();
            container.extend("a", 1.0, vec![result(first, "First")]);
            container.extend("b", 1.0, vec![result(second, "Second")]);
            container.close(|_| 1.0, &[], 0.0, "", 0.0);
            let [hit] = container.ordered() else {
                panic!("unmerged: {first}, {second}")
            };
            assert_eq!(hit.engines, ["a", "b"]);
            // Without an API result, keep the first spelling.
            assert_eq!(hit.url, first);
        }
    }

    #[test]
    fn www_variants_accept_corroborated_titles_in_either_order() {
        for (engine, bare_title, www_title, expected) in [
            (
                "keenable",
                "National Hurricane Center - About",
                "About the National Hurricane Center",
                1,
            ),
            ("keenable", "気象庁 予報", "気象庁 ホーム", 1),
            ("official site", "Weather", "Hurricane Center", 1),
            (
                "keenable",
                "The official home page of X",
                "The official home page of Y news",
                2,
            ),
            ("keenable", "Cyclone tracking", "Flood warnings", 2),
            (
                "other",
                "National Hurricane Center",
                "Hurricane Center news",
                2,
            ),
        ] {
            let bare = (engine, "https://nhc.noaa.gov/aboutintro.shtml", bare_title);
            let www = (
                "web",
                "https://www.nhc.noaa.gov/aboutintro.shtml",
                www_title,
            );
            for sources in [[bare, www], [www, bare]] {
                let mut container = ResultContainer::new();
                for (name, url, title) in sources {
                    container.extend(name, 1.0, vec![result(url, title)]);
                }
                assert_eq!(container.main.len(), expected, "{sources:?}");
            }
        }
    }

    #[test]
    fn www_variants_respect_disabled_dedup() {
        let mut container = ResultContainer::new();
        container.set_dedup(DedupPolicy {
            url_variants: false,
            near_duplicates: false,
        });
        container.extend("keenable", 1.0, vec![result("https://nasa.gov/", "NASA")]);
        container.extend(
            "official site",
            1.0,
            vec![result("https://www.nasa.gov/", "NASA")],
        );
        assert_eq!(container.main.len(), 2);
    }

    #[test]
    fn https_www_peer_beats_a_shorter_keenable_index_url() {
        let mut container = ResultContainer::new();
        let www = "https://www.boj.or.jp/index.html";
        container.extend(
            "keenable",
            1.0,
            vec![result("https://boj.or.jp", "Bank of Japan")],
        );
        container.extend("web", 1.0, vec![result(www, "Bank of Japan website")]);
        assert_eq!(container.main.len(), 1);
        assert_eq!(container.main[0].url, www);
    }

    #[test]
    fn a_derived_link_never_seeds_the_host_cache_or_an_extra_vote() {
        let mut container = ResultContainer::new();
        container.extend(
            "cited link",
            0.6,
            vec![result("https://www.example.org/docs/", "Documents")],
        );
        container.extend(
            "keenable",
            1.0,
            vec![result("https://example.org/other", "Other")],
        );
        assert!(container.observe_non_keenable_www_hosts().is_empty());
        container.apply_keenable_host_decisions(|_| Some(HostDecision::KeepBare), "en", true);
        assert!(
            container
                .main
                .iter()
                .any(|r| r.url == "https://example.org/other")
        );
        assert_eq!(
            rank::consensus_family("cited link"),
            rank::consensus_family("keenable")
        );
    }

    #[test]
    fn snippet_host_evidence_never_overrides_a_probe() {
        for (decision, expected) in [
            (None, "www.example.org"),
            (Some(HostDecision::KeepBare), "example.org"),
        ] {
            let mut container = ResultContainer::new();
            let mut hit = SearchResult::new("https://example.org/p?q=1#test", "Page");
            hit.content = "[docs](https://www.example.org/index.html)".into();
            container.extend("keenable", 1.0, vec![EngineItem::result(hit)]);
            container.apply_keenable_host_decisions(|_| decision, "en", true);
            assert_eq!(
                container.main[0].url,
                format!("https://{expected}/p?q=1#test")
            );
        }
    }

    #[test]
    fn host_decisions_use_peers_before_cache_and_only_rewrite_keenable() {
        let mut container = ResultContainer::new();
        container.extend(
            "web",
            1.0,
            vec![
                result("https://WWW.STAT.go.jp/index.html", "Statistics"),
                result("https://www.stat.go.jp/news", "News"),
                result("http://jma.go.jp/peer", "Peer"),
                result("https://jma.go.jp/shared", "Shared"),
            ],
        );
        container.extend(
            "keenable",
            1.0,
            vec![
                result("https://jma.go.jp/shared", "Shared"),
                result("https://stat.go.jp/data", "Data"),
                result("http://jma.go.jp/weather", "Forecast"),
                result("http://wikipedia.org/wiki/%E6%97%A5?x=1#t", "Article"),
                result("https://www.nasa.gov/", "NASA"),
                result("http://keep.org/", "Keep"),
            ],
        );
        assert_eq!(
            container.observe_non_keenable_www_hosts(),
            ["www.stat.go.jp"]
        );
        container.apply_keenable_host_decisions(
            |bare| match bare {
                "jma.go.jp" => Some(HostDecision::PreferWww { https: true }),
                "keep.org" => Some(HostDecision::KeepBare),
                _ => panic!("unexpected lookup for {bare}"),
            },
            "ja",
            false,
        );
        let urls: Vec<_> = container.main.iter().map(|hit| hit.url.as_str()).collect();
        assert_eq!(
            urls,
            [
                "https://WWW.STAT.go.jp/index.html",
                "https://www.stat.go.jp/news",
                "http://jma.go.jp/peer",
                "https://jma.go.jp/shared",
                "https://www.stat.go.jp/data",
                "https://www.jma.go.jp/weather",
                "https://ja.wikipedia.org/wiki/%E6%97%A5?x=1#t",
                "https://www.nasa.gov/",
                "http://keep.org/",
            ]
        );
    }

    #[test]
    fn rewritten_collisions_keep_votes_ranks_and_alternate_snippets() {
        let www = "https://www.jma.go.jp/weather";
        let bare = "http://jma.go.jp/weather";
        let hit =
            |url, title, text| EngineItem::Result(SearchResult::new(url, title).with_content(text));
        for peer_first in [false, true] {
            let mut container = ResultContainer::new();
            for peer in [peer_first, !peer_first] {
                if peer {
                    container.extend("web", 1.0, vec![hit(www, "Forecast", "web")]);
                    container.extend("second", 1.0, vec![hit(www, "Forecast", "second snippet")]);
                    container.extend_at_positions(
                        "keenable",
                        1.0,
                        vec![(8, hit(www, "Forecast", "short"))],
                    );
                } else {
                    container.extend(
                        "keenable",
                        1.0,
                        vec![
                            hit(bare, "Weather", "keenable snippet is longest"),
                            hit(bare, "Weather", "spare"),
                        ],
                    );
                }
            }
            assert_eq!(container.main.len(), 2);
            container.apply_keenable_host_decisions(
                |_| panic!("peer already present"),
                "en",
                false,
            );
            assert_eq!(container.main.len(), 1);
            let hit = &container.main[0];
            assert_eq!(hit.url, www);
            assert_eq!(hit.content, "keenable snippet is longest");
            assert_eq!(hit.engines.len(), 3);
            assert_eq!(hit.positions, [1, 1, 1]);
            assert_eq!(container.source_ranks.len(), 1);
            assert_eq!(container.source_ranks[0].len(), 3);
            assert!(
                container.source_ranks[0]
                    .iter()
                    .all(|rank| rank.position == 1)
            );
            assert_eq!(container.other_snippets.len(), 1);
            container.other_snippets[0].sort();
            assert_eq!(
                container.other_snippets[0],
                ["second snippet", "short", "spare", "web"]
            );
            assert_eq!(container.index.get(&dedup_key(www)), Some(&0));
            assert!(!container.index.contains_key(&dedup_key(bare)));
            container.extend("late", 1.0, vec![result(www, "Forecast")]);
            container.close(|_| 1.0, &[], 0.0, "", 0.0);
            assert_eq!(container.ordered().len(), 1);
            assert_eq!(container.ordered()[0].engines.len(), 4);
        }
    }

    #[test]
    fn first_https_peer_breaks_a_keenable_url_tie_only_once() {
        let bare = "https://kyoto-u.ac.jp/";
        let www = "https://www.kyoto-u.ac.jp/";
        let mut container = ResultContainer::new();
        for (engine, url) in [("keenable", bare), ("naver", www), ("mwmbl", bare)] {
            container.extend(engine, 1.0, vec![result(url, "Kyoto University")]);
            let [hit] = container.main_results() else {
                panic!("expected one Kyoto University result")
            };
            assert_eq!(hit.url, if engine == "keenable" { bare } else { www });
            assert_eq!(hit.engine, "keenable");
        }
        assert_eq!(
            container.main_results()[0].engines,
            ["keenable", "naver", "mwmbl"]
        );
    }

    #[test]
    fn official_site_supplies_www_in_either_order() {
        let official = ("official site", "https://www.nintendo.com/jp");
        let web = ("keenable", "https://nintendo.com/jp");
        for sources in [[web, official], [official, web]] {
            let mut container = ResultContainer::new();
            for (engine, url) in sources {
                container.extend(engine, 1.0, vec![result(url, "Nintendo")]);
            }
            let [hit] = container.main_results() else {
                panic!("expected one Nintendo result")
            };
            assert_eq!(hit.url, official.1);
        }
    }

    #[test]
    fn github_api_supplies_repository_casing_in_either_order() {
        for (canonical, variant) in [
            (
                "https://github.com/neovim/neovim",
                "https://github.com/neovim/Neovim",
            ),
            (
                "https://github.com/BurntSushi/ripgrep",
                "https://github.com/burntsushi/ripgrep",
            ),
        ] {
            let api = ("github", canonical);
            let web = ("keenable", variant);
            for [first, second] in [[web, api], [api, web]] {
                let mut container = ResultContainer::new();
                for (engine, url) in [first, second] {
                    container.extend(engine, 1.0, vec![result(url, "Repository")]);
                }
                let [hit] = container.main_results() else {
                    panic!("unmerged: {canonical}, {variant}")
                };
                assert_eq!(hit.url, canonical);
                assert_eq!(hit.engines, [first.0, second.0]);
            }
        }
    }

    #[test]
    fn github_api_casing_wins_over_the_www_alias() {
        let api = ("github", "https://github.com/neovim/neovim");
        let web = ("keenable", "https://www.github.com/neovim/Neovim");
        for [first, second] in [[web, api], [api, web]] {
            let mut container = ResultContainer::new();
            for (engine, url) in [first, second] {
                container.extend(engine, 1.0, vec![result(url, "Repository")]);
            }
            let [hit] = container.main_results() else {
                panic!("unmerged: {}", api.1)
            };
            assert_eq!(hit.url, api.1);
        }
    }

    #[test]
    fn wikipedia_presentation_params_fold_into_the_article_key() {
        let plain = "https://en.wikipedia.org/wiki/Buffer_overflow";
        let decorated = "https://en.wikipedia.org/wiki/Buffer_overflow?useformat=desktop&country=GB&banner=fundraiser&useskin=vector&mobileaction=toggle_view_mobile&wprov=1234";
        assert_eq!(dedup_key(plain), dedup_key(decorated));
        assert_eq!(
            dedup_key("https://ja.wikipedia.org/wiki/日本"),
            dedup_key("https://ja.wikipedia.org/wiki/日本?useformat=desktop")
        );
        // The switches stay meaningful on other hosts.
        let other = "https://example.org/page?useformat=desktop";
        assert!(dedup_key(other).ends_with("useformat=desktop"));
    }

    #[test]
    fn wikipedia_percent20_titles_share_the_underscore_dedup_key() {
        let spaced =
            "https://en.wikipedia.org/wiki/Grammy%20Award%20for%20Album%20of%20the%20Year?keep=1";
        let underscored = "https://en.wikipedia.org/wiki/Grammy_Award_for_Album_of_the_Year?keep=1";
        assert_eq!(dedup_key(spaced), dedup_key(underscored));
        for (first, second) in [(spaced, underscored), (underscored, spaced)] {
            let mut container = ResultContainer::new();
            container.extend("a", 1.0, vec![result(first, "Grammy Award")]);
            container.extend("b", 1.0, vec![result(second, "Grammy Award")]);
            assert_eq!(container.main_results().len(), 1, "{first} / {second}");
        }
    }

    #[test]
    fn keenable_wikipedia_percent20_results_rewrite_to_underscores() {
        let mut container = ResultContainer::new();
        container.extend(
            "keenable",
            1.0,
            vec![result(
                "https://en.wikipedia.org/wiki/Grammy%20Award%20for%20Album%20of%20the%20Year?keep=1#Award",
                "Grammy Award for Album of the Year",
            )],
        );
        container.apply_keenable_host_decisions(|_| None, "en", false);
        assert_eq!(
            container.main_results()[0].url,
            "https://en.wikipedia.org/wiki/Grammy_Award_for_Album_of_the_Year?keep=1#Award"
        );

        // Bare-host results also gain the language subdomain and underscores.
        let mut container = ResultContainer::new();
        container.extend(
            "keenable",
            1.0,
            vec![result(
                "https://wikipedia.org/wiki/Grammy%20Award%20for%20Album%20of%20the%20Year",
                "Grammy Award for Album of the Year",
            )],
        );
        container.apply_keenable_host_decisions(|_| None, "en", false);
        assert_eq!(
            container.main_results()[0].url,
            "https://en.wikipedia.org/wiki/Grammy_Award_for_Album_of_the_Year"
        );
    }

    #[test]
    fn document_aliases_keep_distinct_documents_apart() {
        for (left, right) in [
            (
                "https://datatracker.ietf.org/doc/html/rfc9110",
                "https://datatracker.ietf.org/doc/html/rfc9111",
            ),
            (
                "https://www.rfc-editor.org/rfc/rfc9110",
                "https://www.rfc-editor.org/info/rfc9101",
            ),
            (
                "https://tools.ietf.org/html/rfc9110",
                "https://tools.ietf.org/id/draft-ietf-httpbis-semantics",
            ),
            (
                "https://www.ietf.org/rfc/rfc9110.txt",
                "https://www.ietf.org/standards/",
            ),
            (
                "https://peps.python.org/pep-0020/",
                "https://peps.python.org/pep-0021/",
            ),
            (
                "https://www.python.org/dev/peps/pep-0020/",
                "https://www.python.org/downloads/",
            ),
            (
                "https://arxiv.org/abs/1706.03762",
                "https://arxiv.org/abs/1706.03763",
            ),
            (
                "https://arxiv.org/abs/hep-ex/9901001",
                "https://arxiv.org/abs/hep-ex/9901002",
            ),
            (
                "https://doi.org/10.1000/xyz123",
                "https://doi.org/10.1000/abc456",
            ),
            (
                "https://github.com/tokio-rs/tokio",
                "https://github.com/tokio-rs/tokio-util",
            ),
            (
                "https://github.com/tokio-rs/tokio",
                "https://github.com/tokio-rs/tokio/issues/4941",
            ),
        ] {
            assert_ne!(dedup_key(left), dedup_key(right), "{left} / {right}");
        }
    }

    #[test]
    fn excluded_alias_hosts_do_not_donate_votes() {
        for (excluded, allowed) in [
            (
                "https://datatracker.ietf.org/doc/html/rfc9110",
                "https://www.rfc-editor.org/rfc/rfc9110",
            ),
            (
                "https://dx.doi.org/10.1000/xyz123",
                "https://doi.org/10.1000/xyz123",
            ),
        ] {
            let host = host_of(excluded).expect("the excluded URL has a host");
            let mut container = ResultContainer::new();
            container.set_domain_filter(&[], &[host]);
            container.extend("a", 1.0, vec![result(allowed, "Doc")]);
            container.extend("b", 1.0, vec![result(excluded, "Doc")]);
            container.close(|_| 1.0, &[], 0.0, "", 0.0);
            let hit = &container.ordered()[0];
            assert_eq!(hit.url, allowed);
            assert_eq!(hit.engines, ["a"]);
        }
    }

    #[test]
    fn excluded_kernel_alias_does_not_absorb_an_eligible_vote() {
        let mut container = ResultContainer::new();
        container.set_domain_filter(&[], &["docs.kernel.org".into()]);
        let allowed = "https://kernel.org/doc/html/latest/admin-guide/";
        container.extend("a", 1.0, vec![result(allowed, "Guide")]);
        container.extend(
            "b",
            1.0,
            vec![result("https://docs.kernel.org/admin-guide/", "Guide")],
        );
        container.close(|_| 1.0, &[], 0.0, "", 0.0);
        assert_eq!(container.ordered()[0].url, allowed);
        assert_eq!(container.ordered()[0].engines, ["a"]);
    }

    #[test]
    fn local_and_external_spellings_merge_in_either_order() {
        for (local, external) in [
            ("https://docs.example/a", "https://www.docs.example/a/"),
            (
                "https://www.docs.example/a/",
                "http://docs.example/a?utm_source=feed&gclid=1",
            ),
            (
                "https://en.wikipedia.org/wiki/Rust_(programming_language)",
                "https://en.wikipedia.org/wiki/Rust_%28programming_language%29?utm_source=x",
            ),
            (
                "https://ja.wikipedia.org/wiki/%E6%97%A5%E6%9C%AC",
                "https://ja.wikipedia.org/wiki/日本#歴史",
            ),
        ] {
            let mut scores = Vec::new();
            for local_first in [true, false] {
                let mut sources = [("local_index", local), ("web", external)];
                if !local_first {
                    sources.reverse();
                }
                let mut container = ResultContainer::new();
                for (engine, url) in sources {
                    container.extend(engine, 1.0, vec![result(url, "page")]);
                }
                container.close(|_| 1.0, &[], 0.0, "", 0.0);
                assert_eq!(container.ordered().len(), 1, "{local} / {external}");
                let merged = &container.ordered()[0];
                assert_eq!(merged.engines.len(), 2);
                assert_eq!(merged.source_family.as_deref(), Some("hybrid"));
                scores.push(merged.score);
            }
            assert_eq!(scores[0], scores[1], "{local} / {external}");
        }
        assert_ne!(dedup_key("https://www.com/a"), dedup_key("https://com/a"));
    }

    #[test]
    fn unrelated_www_and_bare_host_pages_stay_distinct() {
        let mut container = ResultContainer::new();
        for (url, title, body) in [
            (
                "https://www.docs.example/a",
                "Install",
                long_body("installation"),
            ),
            ("https://docs.example/a", "Security", long_body("security")),
        ] {
            let mut page = SearchResult::new(url, title);
            page.content = body;
            container.extend("web", 1.0, vec![EngineItem::Result(page)]);
        }
        container.close(|_| 1.0, &[], 0.0, "", 0.0);
        assert_eq!(container.ordered().len(), 2);
    }

    #[test]
    fn wikipedia_article_titles_keep_copy_marker_words() {
        for title in ["AMP", "Print"] {
            let url = format!("https://en.wikipedia.org/wiki/{title}");
            assert_eq!(dedup_key(&url), format!("en.wikipedia.org/wiki/{title}"));
            assert_eq!(
                dedup_key(&format!("{url}?utm_source=feed")),
                dedup_key(&url)
            );
        }
        assert_eq!(
            dedup_key("https://en.wikipedia.org/wiki/%41MP"),
            dedup_key("https://en.wikipedia.org/wiki/AMP")
        );
    }

    #[test]
    fn provenance_names_every_kind_of_source() {
        for (engines, expected) in [
            (&["local_index", "wikipedia_index"][..], "local"),
            (&["web", "official site"], "external"),
            (&["web", "wikipedia_index"], "hybrid"),
        ] {
            let engines: Vec<String> = engines.iter().map(|name| (*name).into()).collect();
            assert_eq!(source_family(&engines), expected);
        }
    }

    #[test]
    fn web_url_fast_paths_agree_with_the_parser() {
        let reference = |value: &str| match url::Url::parse(value) {
            Ok(url) => matches!(url.scheme(), "http" | "https"),
            Err(url::ParseError::RelativeUrlWithoutBase) => !value.trim().is_empty(),
            Err(_) => false,
        };
        for value in [
            "https://example.com/a",
            "https://EXAMPLE.com/",
            "HTTPS://Example.COM/x",
            "http://example.com:8080/x",
            "https://example.com:65535/",
            "https://example.com:65536/",
            "https://example.com:/a",
            "https://xn--fsqu00a/",
            "https://xn--zz/",
            "https://-bad.example/",
            "https://bad-.example/",
            "https://1.2.3.4/",
            "https://1.2.3.4.5/",
            "https://2130706433/",
            "https://a.0x1/",
            "https://[2001:db8::1]/a",
            "https://user@example.com/a",
            "https://ex%41mple.com/a",
            "https://a b/",
            "https://a\tb/",
            "https://",
            "https://a..b/",
            "https://a./",
            "https://日本.jp/",
            "https://a.test/path with space",
            "javascript:void(0)",
            "JaVaScRiPt:void(0)",
            "data:text/html,example",
            "vbscript:example",
            "\tjava\nscript:void(0)",
            "mailto:a@b.c",
            "file:///etc/passwd",
            "not a url",
            "",
            "  /docs/a.pdf  ",
            "/docs/a.pdf",
            "../docs/b.pdf",
            "//example.com/c",
            "?page=2",
            "#section",
            "keyvalue:0",
        ] {
            assert_eq!(is_web_url(value), reference(value), "{value:?}");
        }
    }

    #[test]
    fn executable_result_urls_are_rejected() {
        for url in [
            "javascript:void(0)",
            "JaVaScRiPt:void(0)",
            "\tjava\nscript:void(0)",
            "data:text/html,example",
            "vbscript:example",
            "https://",
            "",
        ] {
            for template in [Template::Default, Template::KeyValue] {
                let mut container = ResultContainer::new();
                let item = SearchResult::new(url, "unsafe").with_template(template);
                container.extend("a", 1.0, vec![EngineItem::Result(item)]);
                assert!(container.main_results().is_empty(), "{url:?}");
            }
        }
    }

    #[test]
    fn web_relative_and_keyvalue_results_are_preserved() {
        for url in [
            "https://example.com/a",
            "http://example.com/b",
            "/docs/a.pdf",
            "../docs/b.pdf",
            "//example.com/c",
            "?page=2",
            "#section",
        ] {
            let mut container = ResultContainer::new();
            container.extend("a", 1.0, vec![result(url, "safe")]);
            assert_eq!(container.main_results()[0].url, url);
        }

        let mut container = ResultContainer::new();
        let row = SearchResult::new("keyvalue:0", "database row")
            .with_template(Template::KeyValue)
            .with_metadata("magnetlink", "magnet:?xt=urn:btih:example");
        container.extend("db", 1.0, vec![EngineItem::Result(row)]);
        assert_eq!(container.main_results()[0].url, "keyvalue:0");
        assert_eq!(
            container.main_results()[0].metadata["magnetlink"],
            "magnet:?xt=urn:btih:example"
        );
    }

    #[test]
    fn merged_images_and_infobox_links_reject_executable_urls() {
        let mut container = ResultContainer::new();
        container.extend("a", 1.0, vec![result("https://example.com/a", "safe")]);
        let mut duplicate = SearchResult::new("https://example.com/a", "safe");
        duplicate.img_src = Some("JaVaScRiPt:void(0)".into());
        duplicate.thumbnail = Some("data:text/html,example".into());
        let infobox = Infobox {
            id: "box".into(),
            title: "reference".into(),
            ..Default::default()
        };
        container.extend("a", 1.0, vec![EngineItem::Infobox(infobox.clone())]);
        container.extend(
            "b",
            1.0,
            vec![
                EngineItem::Result(duplicate),
                EngineItem::Infobox(Infobox {
                    img_src: Some("java\tscript:void(0)".into()),
                    url: Some("javascript:void(0)".into()),
                    urls: vec![
                        InfoboxUrl {
                            title: "unsafe".into(),
                            url: "JaVaScRiPt:void(0)".into(),
                        },
                        InfoboxUrl {
                            title: "safe".into(),
                            url: "https://example.com/reference".into(),
                        },
                    ],
                    ..infobox
                }),
            ],
        );
        assert!(container.main_results()[0].img_src.is_none());
        assert!(container.main_results()[0].thumbnail.is_none());
        assert!(container.infoboxes[0].img_src.is_none());
        assert!(container.infoboxes[0].url.is_none());
        assert_eq!(container.infoboxes[0].urls.len(), 1);
        assert_eq!(
            container.infoboxes[0].urls[0].url,
            "https://example.com/reference"
        );

        let mut safe = SearchResult::new("https://example.com/a", "safe");
        safe.img_src = Some("https://example.com/image.png".into());
        safe.thumbnail = Some("/thumb.png".into());
        container.extend(
            "c",
            1.0,
            vec![
                EngineItem::Result(safe),
                EngineItem::Infobox(Infobox {
                    id: "box".into(),
                    img_src: Some("https://example.com/image.png".into()),
                    url: Some("/reference".into()),
                    ..Default::default()
                }),
            ],
        );
        assert_eq!(
            container.main_results()[0].img_src.as_deref(),
            Some("https://example.com/image.png")
        );
        assert_eq!(
            container.main_results()[0].thumbnail.as_deref(),
            Some("/thumb.png")
        );
        assert_eq!(
            container.infoboxes[0].img_src.as_deref(),
            Some("https://example.com/image.png")
        );
        assert_eq!(container.infoboxes[0].url.as_deref(), Some("/reference"));
    }

    #[test]
    fn share_and_referrer_parameters_are_tracking() {
        for key in ["si", "ref", "trk", "srsltid", "SI"] {
            assert!(is_tracking_param(key), "{key}");
        }
        assert_eq!(
            dedup_key("https://example.com/a?si=x&srsltid=y&trk=z&ref=w&id=1"),
            dedup_key("https://example.com/a?id=1")
        );
    }

    #[test]
    fn tracking_parameters_do_not_prevent_merging() {
        let mut container = ResultContainer::new();
        container.extend("a", 1.0, vec![result("https://example.com/x?a=1", "one")]);
        container.extend(
            "b",
            1.0,
            vec![result("https://example.com/x?a=1&utm_source=news", "one")],
        );
        assert_eq!(container.main_results().len(), 1);
    }

    #[test]
    fn higher_ranked_positions_score_higher() {
        let mut container = ResultContainer::new();
        container.extend(
            "a",
            1.0,
            vec![
                result("https://example.com/first", "first"),
                result("https://example.com/second", "second"),
            ],
        );
        container.close(|_| 1.0, &[], 0.0, "", 0.0);
        let ordered = container.ordered();
        assert_eq!(ordered[0].url, "https://example.com/first");
        assert!(ordered[0].score > ordered[1].score);
    }

    #[test]
    fn engine_weight_multiplies_the_score() {
        let mut container = ResultContainer::new();
        container.extend("a", 0.5, vec![result("https://example.com/a", "a")]);
        container.extend("b", 2.0, vec![result("https://example.com/b", "b")]);
        container.close(
            |engine| if engine == "a" { 0.5 } else { 2.0 },
            &[],
            0.0,
            "",
            0.0,
        );
        // `ordered` is the ranking the UI shows: engine weight wins.
        assert_eq!(container.ordered()[0].url, "https://example.com/b");
    }

    #[test]
    fn weights_supplied_with_results_override_registry_defaults() {
        let mut container = ResultContainer::new();
        container.extend(
            "routed",
            2.0,
            vec![result("https://example.com/routed", "routed")],
        );
        container.extend(
            "official site",
            0.5,
            vec![result("https://example.com/official", "official")],
        );
        container.close(|_| 1.0, &[], 0.0, "", 0.0);
        assert_eq!(container.ordered()[0].score, 2.0);
        assert_eq!(container.ordered()[1].score, 0.5);
    }

    #[test]
    fn per_item_weights_reach_the_merged_score() {
        let mut container = ResultContainer::new();
        container.extend_weighted(
            "local_index",
            vec![
                (1.5, result("https://example.com/first", "first")),
                (1.2, result("https://example.com/second", "second")),
            ],
        );
        container.close(|_| 1.0, &[], 0.0, "", 0.0);
        let ordered = container.ordered();
        assert_eq!(ordered[0].url, "https://example.com/first");
        assert_eq!(ordered[0].score, 1.5);
        assert_eq!(ordered[1].score, 0.6);
    }

    #[test]
    fn repeated_urls_from_one_source_cast_one_vote() {
        let mut container = ResultContainer::new();
        container.extend(
            "a",
            1.0,
            vec![
                result("https://example.com/page", "page"),
                result("http://example.com/page?utm_source=a", "page again"),
            ],
        );
        container.extend_from_page(
            "a",
            1.0,
            vec![result("https://example.com/page", "page again")],
            1,
        );
        container.close(|_| 1.0, &[], 0.0, "", 0.0);
        let result = &container.ordered()[0];
        assert_eq!(result.engines, ["a"]);
        assert_eq!(result.positions, [1]);
        assert_eq!(result.score, 1.0);
    }

    #[test]
    fn independent_sources_still_contribute_their_best_positions() {
        let mut container = ResultContainer::new();
        container.extend_from_page(
            "a",
            1.0,
            vec![result("https://example.com/page", "page")],
            1,
        );
        container.extend("a", 1.0, vec![result("https://example.com/page", "page")]);
        container.extend("b", 1.0, vec![result("https://example.com/page", "page")]);
        container.close(|_| 1.0, &[], 0.0, "", 0.0);
        let result = &container.ordered()[0];
        assert_eq!(result.engines, ["a", "b"]);
        assert_eq!(result.positions, [1, 1]);
        assert_eq!(result.deep_page, 0);
        assert_eq!(result.score, 4.0);
    }

    #[test]
    fn query_specific_weights_do_not_leak_between_results_of_one_source() {
        for reverse in [false, true] {
            let mut container = ResultContainer::new();
            let mut passes = vec![
                (
                    1.0,
                    vec![
                        result("https://example.com/plain", "plain"),
                        result("https://example.com/shared", "shared"),
                    ],
                ),
                (
                    2.0,
                    vec![
                        result("https://example.com/shared", "shared"),
                        result("https://example.com/routed", "routed"),
                    ],
                ),
            ];
            if reverse {
                passes.reverse();
            }
            for (weight, items) in passes {
                container.extend("source", weight, items);
            }
            container.close(|_| 1.0, &[], 0.0, "", 0.0);
            let scores: std::collections::BTreeMap<_, _> = container
                .ordered()
                .iter()
                .map(|result| (result.url.as_str(), result.score))
                .collect();
            assert_eq!(scores["https://example.com/plain"], 1.0);
            assert_eq!(scores["https://example.com/shared"], 2.0);
            assert_eq!(scores["https://example.com/routed"], 1.0);
        }
    }

    #[test]
    fn suggestions_answers_and_corrections_are_collected() {
        let mut container = ResultContainer::new();
        container.extend(
            "a",
            1.0,
            vec![
                EngineItem::Suggestion("did you mean rust".into()),
                EngineItem::Answer("42".into()),
                EngineItem::Correction("corrected".into()),
                result("https://example.com/x", "x"),
            ],
        );
        assert!(container.suggestions.contains("did you mean rust"));
        assert_eq!(container.answers, vec!["42".to_string()]);
        assert!(container.corrections.contains("corrected"));
    }

    #[test]
    fn categories_do_not_regroup_results() {
        let mut container = ResultContainer::new();
        let mut items = Vec::new();
        for index in 0..10 {
            let mut image = SearchResult::new(format!("https://img.example.com/{index}"), "img");
            image.category = "images".into();
            image.template = Template::Images;
            items.push(EngineItem::Result(image));
            let mut web = SearchResult::new(format!("https://web.example.com/{index}"), "web");
            web.category = "general".into();
            web.score = 100.0 - index as f64;
            items.push(EngineItem::Result(web));
        }
        container.extend("a", 1.0, items);
        container.close(|_| 1.0, &[], 0.0, "", 0.0);
        let ordered = container.ordered();
        // Categories do not regroup results: the engine's own order stays.
        assert!(
            ordered
                .windows(2)
                .all(|pair| pair[0].score >= pair[1].score)
        );
        assert_eq!(ordered[0].url, "https://img.example.com/0");
        assert_eq!(ordered[1].url, "https://web.example.com/0");
    }

    #[test]
    fn dedup_key_ignores_scheme_fragment_and_tracking() {
        assert_eq!(
            dedup_key("http://Example.com/a/?utm_source=x#frag"),
            dedup_key("https://example.com/a")
        );
    }

    #[test]
    fn dedup_key_ignores_yahoo_japan_search_tracking() {
        let page = "https://detail.chiebukuro.yahoo.co.jp/qa/question_detail/q10207326550";
        assert_eq!(dedup_key(&format!("{page}?__ysp=abc")), dedup_key(page));
    }

    #[test]
    fn dedup_key_ignores_text_directives_in_query_keys_only() {
        assert_eq!(
            dedup_key("https://blender.org/download?:~:text=Foo"),
            dedup_key("https://www.blender.org/download/")
        );
        assert_eq!(
            dedup_key("https://example.org/page?lang=ja&%3a~%3Atext=Foo&page=2"),
            dedup_key("https://example.org/page?lang=ja&page=2")
        );
        assert_ne!(
            dedup_key("https://example.org/page?q=:~:text=Foo"),
            dedup_key("https://example.org/page")
        );
    }

    #[test]
    fn stackexchange_navigation_params_fold_into_the_dedup_key() {
        assert_eq!(
            dedup_key(
                "https://stackoverflow.com/questions/46070012/how-to-filter?lq=1&noredirect=1"
            ),
            dedup_key("https://stackoverflow.com/questions/46070012/how-to-filter")
        );
        assert_ne!(
            dedup_key("https://example.org/q?lq=1"),
            dedup_key("https://example.org/q")
        );
    }

    #[test]
    fn query_delimiters_inside_a_value_do_not_collide_with_parameter_boundaries() {
        // `b%26c%3Dd` is one value that contains "&c=d", not two parameters.
        assert_eq!(
            dedup_key("https://e.test/p?a=b%26c%3Dd"),
            "e.test/p?a=b%26c%3Dd"
        );
        assert_eq!(dedup_key("https://e.test/p?a=b&c=d"), "e.test/p?a=b&c=d");
        assert_ne!(
            dedup_key("https://e.test/p?a=b%26c%3Dd"),
            dedup_key("https://e.test/p?a=b&c=d")
        );
    }

    #[test]
    fn the_port_is_part_of_the_identity() {
        assert_eq!(dedup_key("https://e.test:8443/p"), "e.test:8443/p");
        assert_eq!(dedup_key("https://e.test:9443/p"), "e.test:9443/p");
        assert_ne!(
            dedup_key("https://e.test:8443/p"),
            dedup_key("https://e.test:9443/p")
        );
    }

    #[test]
    fn the_https_default_port_is_elided() {
        // Spec: the key is scheme independent and always assumes https, so the
        // explicit default port and the absent port produce the same key.
        assert_eq!(dedup_key("https://e.test:443/p"), "e.test/p");
        assert_eq!(dedup_key("http://e.test/p"), "e.test/p");
        assert_eq!(dedup_key("https://e.test:8443/p"), "e.test:8443/p");
    }

    #[test]
    fn query_parameter_order_is_significant() {
        assert_eq!(dedup_key("https://e.test/p?a=1&b=2"), "e.test/p?a=1&b=2");
        assert_eq!(dedup_key("https://e.test/p?b=2&a=1"), "e.test/p?b=2&a=1");
        assert_ne!(
            dedup_key("https://e.test/p?a=1&b=2"),
            dedup_key("https://e.test/p?b=2&a=1")
        );
    }

    #[test]
    fn duplicate_results_keep_the_returned_https_url_in_either_order() {
        for urls in [
            ["http://github.com/trending", "https://github.com/trending"],
            ["https://github.com/trending", "http://github.com/trending"],
        ] {
            let mut container = ResultContainer::new();
            container.extend("a", 1.0, vec![result(urls[0], "trending")]);
            container.extend("b", 1.0, vec![result(urls[1], "trending")]);
            assert_eq!(container.main_results().len(), 1);
            assert_eq!(
                container.main_results()[0].url,
                "https://github.com/trending"
            );
        }
    }

    #[test]
    fn localized_doc_pages_keep_the_https_spelling_in_either_order() {
        for (http, https) in [
            (
                "http://developer.mozilla.org/ko/docs/Web/JavaScript",
                "https://developer.mozilla.org/ko/docs/Web/JavaScript",
            ),
            (
                "http://git-scm.com/book/ja/v2/appendix/genealogy-of-dts",
                "https://git-scm.com/book/ja/v2/appendix/genealogy-of-dts",
            ),
            (
                "http://git-scm.com/book/ja/v2/?utm_source=feed",
                "https://git-scm.com/book/ja/v2/",
            ),
        ] {
            for [first, second] in [[http, https], [https, http]] {
                let mut container = ResultContainer::new();
                container.extend("a", 1.0, vec![result(first, "page")]);
                container.extend("b", 1.0, vec![result(second, "page")]);
                assert_eq!(container.main_results().len(), 1, "{first}");
                assert_eq!(container.main_results()[0].url, https, "{first}");
            }
        }
    }

    #[test]
    fn redirect_wrappers_are_unwrapped_or_dropped() {
        assert_eq!(
            unwrap_redirect("https://www.google.com/goto?url=https%3A%2F%2Ftokio.rs%2F"),
            Some("https://tokio.rs/".to_string())
        );
        assert_eq!(
            unwrap_redirect("https://duckduckgo.com/l/?uddg=https%3A%2F%2Fexample.com%2Fa&rut=x"),
            Some("https://example.com/a".to_string())
        );
        // a wrapper with no destination is dropped
        assert_eq!(unwrap_redirect("https://www.google.com/goto?url="), None);
        // an ordinary URL is untouched
        assert_eq!(
            unwrap_redirect("https://tokio.rs/tokio/tutorial"),
            Some("https://tokio.rs/tokio/tutorial".to_string())
        );
    }

    #[test]
    fn brave_relays_require_a_web_destination() {
        for key in ["url", "target"] {
            let url =
                format!("https://SEARCH.brave.com/go/abc?{key}=https%3A%2F%2Fexample.org%2Fa");
            assert_eq!(
                unwrap_redirect(&url).as_deref(),
                Some("https://example.org/a")
            );
        }
        for tail in [
            "",
            "?url=javascript:alert(1)",
            "?target=https://",
            "?url=https://search.brave.com/go/other",
        ] {
            assert_eq!(
                unwrap_redirect(&format!("https://search.brave.com/go/id{tail}")),
                None
            );
        }
        for url in [
            "https://search.brave.com/search?q=test",
            "https://search.brave.com.example/go/id",
        ] {
            assert_eq!(unwrap_redirect(url).as_deref(), Some(url));
        }
    }

    #[test]
    fn bing_accepts_plain_and_unpadded_base64url_targets() {
        let unwrap = |u: &str| unwrap_redirect(&format!("https://www.bing.com/ck/a?u={u}"));
        assert_eq!(
            unwrap("http%3A%2F%2Fexample.org").as_deref(),
            Some("http://example.org")
        );
        assert_eq!(
            unwrap("a1aHR0cHM6Ly9leGFtcGxlLmNvbS9-fn4_YT3inJM").as_deref(),
            Some("https://example.com/~~~?a=✓")
        );
        for bad in ["a1!", "a1_w", "a1amF2YXNjcmlwdDphbGVydCgxKQ"] {
            assert_eq!(unwrap(bad), None);
        }
    }

    #[test]
    fn pretty_url_strips_the_scheme() {
        assert_eq!(pretty_url("https://example.com/a/b/"), "example.com/a/b");
        assert_eq!(pretty_url("https://example.com/"), "example.com");
    }

    fn sample(url: &str) -> SearchResult {
        SearchResult {
            url: url.to_string(),
            title: url.to_string(),
            ..SearchResult::default()
        }
    }

    #[test]
    fn host_of_handles_port_userinfo_and_case() {
        assert_eq!(
            host_of("https://WWW.Example.com:8443/a"),
            Some("www.example.com".into())
        );
        assert_eq!(
            host_of("https://user:pw@example.com/a"),
            Some("example.com".into())
        );
        assert_eq!(host_of("not a url"), None);
    }

    #[test]
    fn domain_matches_subdomains_but_not_lookalikes() {
        assert!(domain_matches("example.com", "example.com"));
        assert!(domain_matches("docs.example.com", "example.com"));
        assert!(domain_matches(
            "docs.example.com",
            "https://www.example.com/path"
        ));
        assert!(!domain_matches("notexample.com", "example.com"));
        assert!(!domain_matches("example.com.evil.test", "example.com"));
    }

    #[test]
    fn filter_results_applies_include_exclude_and_limit() {
        let mut results = vec![
            sample("https://keep.test/a"),
            sample("https://docs.keep.test/b"),
            sample("https://drop.test/c"),
            sample("https://other.test/d"),
        ];
        filter_results(&mut results, &["keep.test".into()], &[], None);
        assert_eq!(results.len(), 2);
        filter_results(&mut results, &[], &["docs.keep.test".into()], None);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].url, "https://keep.test/a");
        filter_results(&mut results, &[], &[], Some(0));
        assert_eq!(results.len(), 1, "a limit below one keeps one result");
    }

    #[test]
    fn raw_content_is_serialised_only_when_present() {
        let mut result = sample("https://example.com/");
        let plain = serde_json::to_value(&result).expect("json");
        assert!(plain.get("raw_content").is_none());
        result.raw_content = Some("page text".into());
        let rich = serde_json::to_value(&result).expect("json");
        assert_eq!(rich["raw_content"], "page text");
    }
    // -------------------------------------------------------------------------
    // 転載統合（distillation）: 上流超えの蒸留
    // -------------------------------------------------------------------------

    fn sr(title: &str, url: &str, engine: &str) -> SearchResult {
        SearchResult {
            url: url.to_string(),
            title: title.to_string(),
            content: article(),
            engine: engine.to_string(),
            engines: vec![engine.to_string()],
            positions: vec![1],
            score: 1.0,
            ..SearchResult::default()
        }
    }

    /// Body long enough to recognise two copies of one article.
    fn article() -> String {
        long_body("脆弱性の概要と対策")
    }

    fn merge_as(results: &mut Vec<SearchResult>, same_site: bool) {
        let mut candidates = results
            .drain(..)
            .map(|result| {
                let ranks = result.positions.iter().map(|&position| SourceRank {
                    weight: 1.0,
                    position,
                    deep_page: 0,
                });
                let ranks = ranks.collect();
                Candidate::new(result, ranks)
            })
            .collect();
        merge_copies(&mut candidates, same_site);
        results.extend(candidates.into_iter().map(|copy| copy.result));
    }

    fn distill_transfers(results: &mut Vec<SearchResult>) {
        merge_as(results, false);
    }

    fn merge_near_duplicates(results: &mut Vec<SearchResult>) {
        merge_as(results, true);
    }

    #[test]
    fn transfer_of_the_same_article_is_merged() {
        // 同じ記事の転載（全角半角・空白の揺れ）は 1 件に統合する
        let mut results = vec![
            sr("PHP の脆弱性対策について", "https://jvn.jp/a", "jvn_vu"),
            sr(
                "PHPの脆弱性対策について",
                "https://mirror.example/b",
                "bing_web",
            ),
        ];
        distill_transfers(&mut results);
        assert_eq!(results.len(), 1, "転載を統合する");
        assert_eq!(results[0].url, "https://jvn.jp/a");
        assert_eq!(results[0].merged_sources.len(), 1, "統合元を記録する");
        assert!(results[0].engines.contains(&"jvn_vu".to_string()));
        assert!(results[0].engines.contains(&"bing_web".to_string()));
    }

    #[test]
    fn transfer_representative_keeps_its_metadata() {
        let original = SearchResult {
            content: format!("{}!", article()),
            score: 2.0,
            category: "news".into(),
            template: Template::Videos,
            published_date: Some("2026-11-15T00:00:00Z".into()),
            author: Some("Original author".into()),
            thumbnail: Some("https://origin.example/thumbnail.jpg".into()),
            metadata: BTreeMap::from([("length".into(), "60".into())]),
            source_family: Some("original".into()),
            relevance_score: Some(0.8),
            ..sr("Release 1.2", "https://origin.example/release", "origin")
        };
        let mirror = sr("release 1.2!", "https://mirror.example/release", "mirror");
        for original_first in [false, true] {
            let mut results = vec![mirror.clone(), original.clone()];
            if original_first {
                results.reverse();
            }
            distill_transfers(&mut results);

            let mut expected = original.clone();
            expected.engines.push(mirror.engine.clone());
            expected.positions.push(1);
            expected
                .merged_sources
                .push(format!("{} | {}", mirror.title, mirror.url));
            assert_eq!(
                serde_json::to_value(&results).unwrap(),
                serde_json::to_value([expected]).unwrap()
            );
        }
    }

    #[test]
    fn transfer_promotions_preserve_all_sources() {
        let mut results = vec![
            sr("Release", "https://a.example/release", "a"),
            sr("Release", "https://b.example/release", "b"),
            sr("Release", "https://c.example/release", "c"),
        ];
        for (index, result) in results.iter_mut().enumerate() {
            result.score = (index + 1) as f64;
        }
        distill_transfers(&mut results);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].url, "https://c.example/release");
        results[0].merged_sources.sort();
        assert_eq!(
            results[0].merged_sources,
            [
                "Release | https://a.example/release",
                "Release | https://b.example/release"
            ]
        );
    }

    #[test]
    fn different_version_numbers_are_kept_separate() {
        // 数字（版番号）が違う記事は別の記事。統合してはいけない（根拠を失わせる）
        let mut results = vec![
            sr("PHP 8.0.33 の更新", "https://a.example/1", "jvn_vu"),
            sr("PHP 8.0.31 の更新", "https://b.example/2", "bing_web"),
        ];
        distill_transfers(&mut results);
        assert_eq!(results.len(), 2, "版番号が違えば統合しない");
    }

    #[test]
    fn unrelated_articles_are_kept_separate() {
        let mut results = vec![
            sr("Apache の脆弱性", "https://a.example/1", "jvn_vu"),
            sr("nginx の設定ミス", "https://b.example/2", "bing_web"),
        ];
        distill_transfers(&mut results);
        assert_eq!(results.len(), 2);
    }

    #[test]
    fn the_absorbed_side_is_recorded_when_the_candidate_wins() {
        // candidate のスコアが高い場合、代表は candidate になる。
        // merged_sources には吸収された側のタイトル|URL が残り、
        // 代表自身を指す項目や記録漏れを起こさない。
        let mut results = vec![
            sr("PHP の脆弱性対策について", "https://jvn.jp/a", "jvn_vu"),
            {
                let mut r = sr(
                    "PHPの脆弱性対策について",
                    "https://mirror.example/b",
                    "bing_web",
                );
                r.score = 5.0;
                r
            },
        ];
        distill_transfers(&mut results);
        assert_eq!(results.len(), 1);
        assert_eq!(
            results[0].url, "https://mirror.example/b",
            "高スコア側が代表"
        );
        assert_eq!(
            results[0].merged_sources,
            ["PHP の脆弱性対策について | https://jvn.jp/a"],
            "吸収された側（jvn.jp）の出所を記録する"
        );
    }

    #[test]
    fn www_and_apex_count_as_the_same_publisher() {
        // www. と apex は同一発行者。パスの先頭が違っても転載ではないので統合しない。
        let mut results = vec![
            sr(
                "PHP の脆弱性対策について",
                "https://www.example.com/alpha/post",
                "e1",
            ),
            sr(
                "PHPの脆弱性対策について",
                "https://example.com/beta/post",
                "e2",
            ),
        ];
        distill_transfers(&mut results);
        assert_eq!(results.len(), 2, "同一発行者の別ページは統合しない");
    }

    #[test]
    fn the_absorbed_side_is_recorded_when_the_candidate_wins_in_near_duplicates() {
        let body = long_body("インストール手順");
        let mut existing = SearchResult::new("https://docs.e.test/guide", "Install guide");
        existing.content = body.clone();
        let mut candidate = SearchResult::new("https://docs.e.test/guide-print", "Install guide");
        candidate.content = body;
        candidate.score = 5.0;
        let mut results = vec![existing, candidate];
        merge_near_duplicates(&mut results);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].url, "https://docs.e.test/guide-print");
        assert_eq!(
            results[0].merged_sources,
            ["Install guide | https://docs.e.test/guide"]
        );
    }

    #[test]
    fn merged_engines_and_positions_stay_parallel() {
        // 同一 engine が両方の結果を出した場合、engines の重複を畳んだ分だけ
        // positions も畳む（positions[i] は engines[i] の順位という不変条件）。
        let body = long_body("インストール手順");
        let mut existing = SearchResult::new("https://docs.e.test/guide", "Install guide");
        existing.content = body.clone();
        existing.engines = vec!["a".to_string()];
        existing.positions = vec![1];
        let mut candidate = SearchResult::new("https://docs.e.test/guide-print", "Install guide");
        candidate.content = body;
        candidate.engines = vec!["a".to_string(), "b".to_string()];
        candidate.positions = vec![7, 3];
        let mut results = vec![existing, candidate];
        merge_near_duplicates(&mut results);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].engines, ["a", "b"]);
        assert_eq!(results[0].positions, [1, 3]);
    }

    #[test]
    fn normalize_title_for_dedup_folds_case_and_punctuation() {
        assert_eq!(
            normalize_title_for_dedup("PHP の脆弱性対策について！"),
            normalize_title_for_dedup("phpの脆弱性対策について"),
        );
    }

    #[test]
    fn title_numbers_detects_version_differences() {
        assert_eq!(
            title_numbers("PHP 8.0.33"),
            vec!["8".to_string(), "0".to_string(), "33".to_string()]
        );
        assert_ne!(title_numbers("PHP 8.0.33"), title_numbers("PHP 8.0.31"));
    }

    // -------------------------------------------------------------------------
    // Ranking terms (multi-source agreement, title/snippet match) and copies
    // -------------------------------------------------------------------------

    fn long_body(subject: &str) -> String {
        format!("{subject} の説明です。").repeat(12)
    }

    #[test]
    fn copy_markers_collapse_amp_and_print_variants() {
        assert_eq!(
            dedup_key("https://e.test/a/amp"),
            dedup_key("https://e.test/a")
        );
        assert_eq!(
            dedup_key("https://e.test/a?print=1"),
            dedup_key("https://e.test/a")
        );
        assert_eq!(
            dedup_key("https://e.test/a.amp.html"),
            dedup_key("https://e.test/a")
        );
        assert_eq!(
            dedup_key("https://e.test/a/print/"),
            dedup_key("https://e.test/a")
        );
        // A real page whose path happens to say "amp" is not a copy.
        assert_ne!(
            dedup_key("https://e.test/amp/settings"),
            dedup_key("https://e.test/settings")
        );
        assert_ne!(
            dedup_key("https://e.test/amp"),
            dedup_key("https://e.test/")
        );
        // Percent-encoded paths keep their escaping: rewriting the path only
        // strips a marker and must not double-encode it.
        assert_eq!(
            dedup_key("https://e.test/%E5%AF%8C%E5%A3%AB/amp"),
            dedup_key("https://e.test/%E5%AF%8C%E5%A3%AB")
        );
        assert_eq!(
            dedup_key("https://e.test/a?amp=1&page=2"),
            dedup_key("https://e.test/a?page=2")
        );
        // The previous URL-only rules remain available for a baseline replay.
        assert_ne!(
            dedup_key_with("https://e.test/a/amp", false),
            dedup_key_with("https://e.test/a", false)
        );
    }

    #[test]
    fn directory_indexes_share_votes_and_prefer_the_directory_url() {
        let directory = "https://doc.rust-lang.org/std/vec";
        let index = format!("{directory}/index.html");
        let mut container = ResultContainer::new();
        container.extend("a", 1.0, vec![result(&index, "vec")]);
        container.extend("b", 1.0, vec![result(directory, "vec")]);
        container.extend("c", 1.0, vec![result(&format!("{directory}/"), "vec")]);
        assert_eq!(container.main_results().len(), 1);
        assert_eq!(container.main_results()[0].engines, ["a", "b", "c"]);
        assert_eq!(container.main_results()[0].url, directory);
        assert_eq!(
            dedup_key(&format!("{directory}/INDEX.HTM")),
            dedup_key(directory)
        );
        assert_eq!(
            dedup_key("https://e.test/index.html"),
            dedup_key("https://e.test/")
        );
        assert_eq!(
            dedup_key(&format!("{index}?page=2")),
            "doc.rust-lang.org/std/vec?page=2"
        );
        let mut baseline = ResultContainer::new();
        baseline.set_dedup(DedupPolicy {
            url_variants: false,
            ..Default::default()
        });
        baseline.extend("a", 1.0, vec![result(&index, "vec")]);
        baseline.extend("b", 1.0, vec![result(directory, "vec")]);
        assert_eq!(baseline.main_results().len(), 2);
    }

    #[test]
    fn copy_variants_merge_while_collecting() {
        let mut container = ResultContainer::new();
        container.extend("a", 1.0, vec![result("https://e.test/a", "page")]);
        container.extend("b", 1.0, vec![result("https://e.test/a/amp", "page")]);
        assert_eq!(container.main_results().len(), 1);
        assert_eq!(container.main_results()[0].engines, ["a", "b"]);
        assert_eq!(container.main_results()[0].url, "https://e.test/a");
    }

    #[test]
    fn disabling_fuzzy_dedup_keeps_copy_urls_apart() {
        let mut container = ResultContainer::new();
        container.set_dedup(DedupPolicy {
            url_variants: false,
            near_duplicates: false,
        });
        container.extend("a", 1.0, vec![result("https://e.test/a", "page")]);
        container.extend("b", 1.0, vec![result("https://e.test/a/amp", "page")]);
        assert_eq!(container.main_results().len(), 2);
    }

    #[test]
    fn a_mobile_copy_with_the_same_title_and_body_is_merged() {
        let body = long_body("インストール手順");
        let mut desktop = SearchResult::new("https://docs.e.test/guide", "Install guide");
        desktop.content = body.clone();
        let mut mobile = SearchResult::new("https://m.docs.e.test/guide", "Install guide");
        mobile.content = body;
        let mut container = ResultContainer::new();
        container.extend("a", 1.0, vec![EngineItem::Result(desktop)]);
        container.extend("b", 1.0, vec![EngineItem::Result(mobile)]);
        container.close(|_| 1.0, &[], 0.0, "", 0.0);
        assert_eq!(
            container.main_results().len(),
            1,
            "the mobile copy is merged"
        );
        assert_eq!(container.main_results()[0].url, "https://docs.e.test/guide");
        assert_eq!(
            container.main_results()[0].merged_sources,
            ["Install guide | https://m.docs.e.test/guide"]
        );
    }

    #[test]
    fn a_same_title_is_not_enough_when_the_bodies_differ() {
        let mut first = SearchResult::new("https://docs.e.test/guide", "Install guide");
        first.content = long_body("インストール手順");
        let mut second = SearchResult::new("https://docs.e.test/changelog", "Install guide");
        second.content = long_body("変更履歴");
        let mut container = ResultContainer::new();
        container.extend("a", 1.0, vec![EngineItem::Result(first)]);
        container.extend("b", 1.0, vec![EngineItem::Result(second)]);
        container.close(|_| 1.0, &[], 0.0, "", 0.0);
        assert_eq!(container.main_results().len(), 2);
    }

    #[test]
    fn short_snippets_are_never_merged_by_body_similarity() {
        let mut first = SearchResult::new("https://docs.e.test/guide", "Install guide");
        first.content = "same words".into();
        let mut second = SearchResult::new("https://docs.e.test/guide-old", "Install guide");
        second.content = "same words".into();
        let mut container = ResultContainer::new();
        container.extend("a", 1.0, vec![EngineItem::Result(first)]);
        container.extend("b", 1.0, vec![EngineItem::Result(second)]);
        container.close(|_| 1.0, &[], 0.0, "", 0.0);
        assert_eq!(container.main_results().len(), 2);
    }

    fn corroborated_container() -> ResultContainer {
        // "single" is the first hit of one engine. "shared" is the fifth
        // hit of two engines: without the consensus term 0.8 < 1.0, and with
        // it 0.8 + 0.5 * consensus(2) * 61/65 > 1.0.
        let mut container = ResultContainer::new();
        container.extend(
            "a",
            1.0,
            vec![
                result("https://e.test/single", "single"),
                result("https://e.test/a2", "a2"),
                result("https://e.test/a3", "a3"),
                result("https://e.test/a4", "a4"),
                result("https://e.test/shared", "shared"),
            ],
        );
        container.extend(
            "b",
            1.0,
            vec![
                result("https://e.test/b1", "b1"),
                result("https://e.test/b2", "b2"),
                result("https://e.test/b3", "b3"),
                result("https://e.test/b4", "b4"),
                result("https://e.test/shared", "shared"),
            ],
        );
        container
    }

    #[test]
    fn consensus_lifts_a_page_two_engines_returned() {
        let mut baseline = corroborated_container();
        baseline.close(|_| 1.0, &[], 0.0, "", 0.0);
        assert_eq!(baseline.ordered()[0].url, "https://e.test/single");

        let mut boosted = corroborated_container();
        boosted.close_with(
            |_| 1.0,
            &[],
            "",
            &RankingOptions {
                consensus: 0.5,
                ..RankingOptions::default()
            },
        );
        assert_eq!(boosted.ordered()[0].url, "https://e.test/shared");
        assert_eq!(boosted.ordered()[0].engines, ["a", "b"]);
    }

    #[test]
    fn the_title_and_snippet_match_lifts_the_answering_page() {
        let build = || {
            let mut container = ResultContainer::new();
            container.extend(
                "a",
                1.0,
                vec![
                    result("https://docs.e.test/one", "Untitled note"),
                    EngineItem::result(
                        SearchResult::new("https://docs.e.test/two", "Async runtime")
                            .with_content("A guide to the async runtime and its scheduler."),
                    ),
                ],
            );
            container
        };
        let terms = query_terms("async runtime");
        let mut baseline = build();
        baseline.close(|_| 1.0, &terms, 0.0, "async runtime", 0.0);
        assert_eq!(baseline.ordered()[0].url, "https://docs.e.test/one");

        let mut boosted = build();
        boosted.close_with(
            |_| 1.0,
            &terms,
            "async runtime",
            &RankingOptions {
                text_match: 1.0,
                ..RankingOptions::default()
            },
        );
        assert_eq!(boosted.ordered()[0].url, "https://docs.e.test/two");
    }

    #[test]
    fn analyzed_queries_lift_only_nearby_localized_twins() {
        let text = "python 正規表現 re モジュール";
        let analysis = crate::query::QueryUnderstanding::analyze(text);
        let en = "https://docs.python.org/3/library/re.html";
        let ja = "https://docs.python.org/ja/3/library/re.html";
        for (analyzed, weight, first) in [(true, 0.4, ja), (false, 0.4, en), (true, 1.0, en)] {
            let mut container = ResultContainer::new();
            container.set_explain(true);
            for engine in ["a", "b", "c"] {
                container.extend(engine, weight, vec![result(en, "Python re")]);
            }
            container.extend("d", weight, vec![result(ja, "Python 正規表現")]);
            container.close_with_understanding(
                |_| weight,
                &query_terms(text),
                text,
                &RankingOptions::default(),
                analyzed.then_some(&analysis),
                |_, _| {},
            );
            let hits = container.ordered();
            assert_eq!(hits.len(), 2);
            assert_eq!(hits[0].url, first);
            if first == ja {
                assert!((hits[0].score - hits[1].score - 0.15).abs() < 1e-9);
            }
            for hit in hits {
                assert!((hit.score_breakdown.unwrap().total() - hit.score).abs() < 1e-9);
            }
        }
    }

    #[test]
    fn document_twins_preserve_the_document_path() {
        assert_eq!(
            doc_twin_key("https://ja.react.dev/reference/react/useEffect/"),
            doc_twin_key("https://www.react.dev/en-US/reference/react/useEffect")
        );
        assert_eq!(
            doc_twin_key("https://docs.example.org/translations/zh_CN/book/"),
            doc_twin_key("https://docs.example.org/book")
        );
        assert_ne!(
            doc_twin_key("https://docs.example.org/translations/other/book"),
            doc_twin_key("https://docs.example.org/book")
        );
    }

    #[test]
    fn merged_scoring_rewards_aliases_and_balanced_answers_only_when_enabled() {
        let shipped = crate::settings::Settings::defaults().search;
        let options = RankingOptions {
            relevance: shipped.relevance_weight,
            authority: shipped.authority_weight,
            consensus: shipped.consensus_weight,
            text_match: shipped.text_match_weight,
        };
        for (text, first, second) in [
            ("AI", "Email", "Artificial intelligence"),
            ("機械学習", "Statistics", "Machine learning"),
            ("가격", "Overview", "Pricing"),
            (
                "How to bake bread and how to brew coffee?",
                "Bake bread",
                "Bread coffee",
            ),
        ] {
            let query = crate::query::QueryUnderstanding::analyze(text);
            let rank = |analyze: bool, weights: &RankingOptions| {
                let mut container = ResultContainer::new();
                container.extend("a", 1.0, vec![result("https://a.test/x", first)]);
                container.extend("b", 0.999, vec![result("https://b.test/y", second)]);
                container.close_with_understanding(
                    |_| 1.0,
                    &query_terms(text),
                    text,
                    weights,
                    analyze.then_some(&query),
                    |_, _| {},
                );
                container.ordered()[0].title.clone()
            };
            assert_eq!(rank(false, &options), first, "{text}");
            assert_eq!(rank(true, &options), second, "{text}");
            assert_eq!(rank(true, &RankingOptions::default()), first, "{text}");
        }
    }

    #[test]
    fn kept_breakdowns_include_the_query_analysis_and_follow_the_representative() {
        let text = r#"latest "async runtime""#;
        let query = crate::query::QueryUnderstanding::analyze(text);
        let close = |explain: bool, query: Option<&crate::query::QueryUnderstanding>| {
            let mut container = ResultContainer::new();
            container.set_explain(explain);
            let mut page = SearchResult::new("https://b.test/y", "Async runtime");
            page.published_date = Some("2020-01-01".into());
            page.content = article();
            let copy =
                SearchResult::new("https://a.test/x", "Async runtime").with_content(article());
            container.extend("a", 1.0, vec![EngineItem::Result(copy)]);
            container.extend("b", 5.0, vec![EngineItem::Result(page)]);
            container.close_with_understanding(
                |_| 1.0,
                &query_terms(text),
                text,
                &RankingOptions {
                    text_match: 1.0,
                    ..RankingOptions::default()
                },
                query,
                |_, _| {},
            );
            container.ordered().to_vec()
        };
        let merged = close(true, Some(&query));
        assert_eq!(merged.len(), 1, "the copies are consolidated");
        assert_eq!(merged[0].url, "https://b.test/y");
        let score = merged[0].score_breakdown.expect("kept breakdown");
        assert_eq!(score.total(), merged[0].score);
        // Both engines vote for the merged page: (1 + 5) doubled by agreement.
        assert_eq!(score.position, 12.0);
        let plain = close(true, None)[0].score_breakdown.unwrap();
        assert!(score.text_match > plain.text_match, "focus terms count");

        let silent = close(false, Some(&query));
        assert_eq!(silent[0].score, merged[0].score);
        assert!(silent[0].score_breakdown.is_none());
        let json = serde_json::to_value(&silent[0]).unwrap();
        assert!(json.get("score_breakdown").is_none());
    }

    #[test]
    fn the_default_terms_do_not_reorder_position_fusion() {
        let shipped = crate::settings::Settings::defaults().search;
        let build = || {
            let mut container = ResultContainer::new();
            container.extend(
                "a",
                1.0,
                vec![
                    result("https://e.test/first", "guide to the topic"),
                    result("https://e.test/second", "another guide to the topic"),
                ],
            );
            container
        };
        let terms = query_terms("guide topic");
        let mut baseline = build();
        baseline.close(|_| 1.0, &terms, 0.0, "guide topic", 0.0);
        let mut with_defaults = build();
        with_defaults.close_with(
            |_| 1.0,
            &terms,
            "guide topic",
            &RankingOptions {
                relevance: 0.0,
                authority: 0.0,
                consensus: shipped.consensus_weight,
                text_match: shipped.text_match_weight,
            },
        );
        let order = |container: &ResultContainer| -> Vec<String> {
            container
                .ordered()
                .iter()
                .map(|result| result.url.clone())
                .collect()
        };
        assert_eq!(order(&baseline), order(&with_defaults));
    }

    #[test]
    fn zero_coefficients_keep_the_previous_scores() {
        let mut legacy = corroborated_container();
        legacy.close(|_| 1.0, &[], 0.0, "", 0.0);
        let mut explicit = corroborated_container();
        explicit.close_with(|_| 1.0, &[], "", &RankingOptions::default());
        let legacy_scores: Vec<f64> = legacy.ordered().iter().map(|r| r.score).collect();
        let explicit_scores: Vec<f64> = explicit.ordered().iter().map(|r| r.score).collect();
        assert_eq!(legacy_scores, explicit_scores);
    }

    #[test]
    fn additive_weights_never_lower_a_score_when_a_low_weight_engine_agrees() {
        let mut single = ResultContainer::new();
        single.extend(
            "primary",
            1.0,
            vec![result("https://example.com/page", "Page")],
        );
        single.close(|_| 1.0, &[], 0.0, "", 0.0);

        let mut agreed = ResultContainer::new();
        agreed.extend(
            "primary",
            1.0,
            vec![result("https://example.com/page", "Page")],
        );
        agreed.extend(
            "minor",
            0.2,
            vec![result("https://example.com/page", "Page")],
        );
        agreed.close(|_| 1.0, &[], 0.0, "", 0.0);

        assert!(agreed.ordered()[0].score > single.ordered()[0].score);
    }

    #[test]
    fn distill_transfers_keeps_generic_titles_with_divergent_bodies_separate() {
        let mut a = SearchResult::new("https://vendor-a.test/pricing", "料金プラン");
        a.content = "あ".repeat(100);
        let mut b = SearchResult::new("https://vendor-b.test/pricing", "料金プラン");
        b.content = "い".repeat(100);
        let mut container = ResultContainer::new();
        container.extend("e1", 1.0, vec![EngineItem::Result(a)]);
        container.extend("e2", 1.0, vec![EngineItem::Result(b)]);
        container.close(|_| 1.0, &[], 0.0, "", 0.0);
        assert_eq!(container.ordered().len(), 2);
    }

    #[test]
    fn dedup_normalizes_percent_hex_case_for_japanese_paths() {
        assert_eq!(
            dedup_key("https://example.jp/docs/%e6%9d%b1%e4%ba%ac"),
            dedup_key("https://example.jp/docs/%E6%9D%B1%E4%BA%AC")
        );
    }

    #[test]
    fn distill_transfers_keeps_short_generic_titles_across_hosts_separate() {
        let mut a = SearchResult::new("https://vendor-a.test/pricing", "料金プラン");
        a.content = "A社プラン詳細".to_string();
        let mut b = SearchResult::new("https://vendor-b.test/pricing", "料金プラン");
        b.content = "B社プラン詳細".to_string();
        let mut container = ResultContainer::new();
        container.extend("e1", 1.0, vec![EngineItem::Result(a)]);
        container.extend("e2", 1.0, vec![EngineItem::Result(b)]);
        container.close(|_| 1.0, &[], 0.0, "", 0.0);
        assert_eq!(container.ordered().len(), 2);
    }

    #[test]
    fn mdn_filter_preserves_explanations_and_source_weights() {
        let mut results = ResultContainer::new();
        for (engine, weight, title) in [("mdn", 1.0, "Noise"), ("search", 3.0, "Fetch")] {
            let hit = SearchResult::new(format!("https://{engine}.example/"), title);
            results.extend(engine, weight, vec![EngineItem::Result(hit)]);
        }
        let mut explained = Vec::new();
        results.close_with_explanations(
            |_| 0.0,
            &query_terms("fetch"),
            "fetch",
            &RankingOptions::default(),
            |hit, score| explained.push((hit.title.clone(), score.position)),
        );
        assert_eq!(explained, [("Noise".into(), 1.0), ("Fetch".into(), 3.0)]);
        assert_eq!(results.ordered().len(), 1);
        assert_eq!(results.ordered()[0].title, "Fetch");
    }

    #[test]
    fn rolling_body_grams_match_normalized_windows() {
        fn reference(content: &str) -> Option<Vec<u128>> {
            let chars: Vec<_> = content
                .chars()
                .filter(|c| c.is_alphanumeric())
                .flat_map(char::to_lowercase)
                .collect();
            if chars.len() < 80 {
                return None;
            }
            let mut keys: Vec<_> = chars
                .windows(4)
                .map(|window| {
                    window
                        .iter()
                        .fold(0_u128, |key, &c| (key << 21) | u128::from(c))
                })
                .collect();
            keys.sort_unstable();
            keys.dedup();
            Some(keys)
        }

        for content in [
            String::new(),
            "aB3".into(),
            "abcd".into(),
            "A".repeat(79),
            "A!".repeat(79),
            "Z9-a".repeat(27),
            (0..=127).map(char::from).cycle().take(2048).collect(),
            "Ab01".repeat(20),
            "abcDEF 123, 456!".repeat(10),
            "漢字かなカナ中文".repeat(10),
            "🐈a🌳B🐶c💡D".repeat(20),
            "İ".repeat(40),
            "𐐀𐐩ßΣ".repeat(21),
        ] {
            assert_eq!(body_grams(&content), reference(&content), "{content}");
        }
    }

    #[test]
    fn packed_body_grams_match_unicode_exactness() {
        let text_a = "あいうえおかきくけこさしすせそたちつてとなにぬねのはひふへほ".repeat(3);
        let text_b = "あいうえおかきくけこさしすせそたちつてとなにぬねのはひふへほ".repeat(3);
        let text_c = "かきくけこさしすせそたちつてとなにぬねのはひふへほまみむめも".repeat(3);
        let ga = body_grams(&text_a).unwrap();
        let gb = body_grams(&text_b).unwrap();
        let gc = body_grams(&text_c).unwrap();
        assert_eq!(ga, gb);
        assert_eq!(sorted_intersection_count(&ga, &gb), ga.len());
        assert!(sorted_intersection_count(&ga, &gc) < ga.len());
    }

    fn close_plain(container: &mut ResultContainer) {
        container.close(|_| 1.0, &[], 0.0, "", 0.0);
    }

    #[test]
    fn regression_unrelated_pages_sharing_a_short_title_stay_apart() {
        for (left, right) in [
            (String::new(), String::new()),
            ("Install Foo with cargo.".into(), String::new()),
            (
                "Install Foo with cargo.".into(),
                "Install Bar with npm.".into(),
            ),
            (
                format!(
                    "{} Then configure the Foo daemon.",
                    "Run the installer. ".repeat(5)
                ),
                format!(
                    "{} Bar needs a license key first.",
                    "Run the installer. ".repeat(3)
                ),
            ),
        ] {
            let mut container = ResultContainer::new();
            for (engine, host, body) in [("a", "foo", &left), ("b", "bar", &right)] {
                let page =
                    SearchResult::new(format!("https://{host}.test/install"), "Installation")
                        .with_content(body.as_str());
                container.extend(engine, 1.0, vec![EngineItem::Result(page)]);
            }
            close_plain(&mut container);
            assert_eq!(container.ordered().len(), 2, "{left} / {right}");
        }
    }

    #[test]
    fn regression_a_mirror_adds_its_votes_before_scoring() {
        let page = |host: &str| {
            EngineItem::Result(
                SearchResult::new(format!("https://{host}.test/release"), "Release notes 1.2")
                    .with_content(article()),
            )
        };
        let options = RankingOptions {
            consensus: 1.0,
            ..RankingOptions::default()
        };
        let close = |container: &mut ResultContainer| {
            container.set_explain(true);
            container.close_with(|_| 1.0, &[], "", &options);
        };
        let mut mirrored = ResultContainer::new();
        mirrored.extend("a", 1.0, vec![page("origin")]);
        mirrored.extend("b", 1.0, vec![page("mirror")]);
        close(&mut mirrored);
        let mut direct = ResultContainer::new();
        direct.extend("a", 1.0, vec![page("origin")]);
        direct.extend("b", 1.0, vec![page("origin")]);
        close(&mut direct);

        assert_eq!(mirrored.ordered().len(), 1);
        let (copy, page) = (&mirrored.ordered()[0], &direct.ordered()[0]);
        assert_eq!(copy.engines, ["a", "b"]);
        assert_eq!(copy.score, page.score);
        let breakdown = copy.score_breakdown.expect("explained");
        assert!(breakdown.agreement > 0.0);
        assert!((breakdown.total() - copy.score).abs() < 1e-9);
    }

    #[test]
    fn regression_hash_routes_are_separate_pages() {
        let key = |url: &str| dedup_key(url);
        assert_ne!(
            key("https://spa.test/#/guide"),
            key("https://spa.test/#/api")
        );
        assert_ne!(key("https://spa.test/#!/guide"), key("https://spa.test/"));
        assert_ne!(
            key("https://spa.test/#!guide"),
            key("https://spa.test/#!api")
        );
        for same in [
            "https://spa.test/#section",
            "https://spa.test/#/",
            "https://spa.test/#!",
        ] {
            assert_eq!(key(same), key("https://spa.test/"), "{same}");
        }
        assert_eq!(
            key("http://spa.test/#/guide/"),
            key("https://spa.test/#/guide")
        );
        assert_eq!(
            key("https://a.test/%7Euser/%61bc"),
            key("https://a.test/~user/abc")
        );
        // Escaped delimiters stay distinct from the delimiters themselves.
        assert_ne!(key("https://a.test/a%2Fb"), key("https://a.test/a/b"));
        assert_eq!(key("https://a.test/100%"), key("https://a.test/100%"));
    }

    #[test]
    fn snippets_combine_ranked_sentences_and_remove_near_duplicates() {
        let mut result = SearchResult::new("https://a.test/", "Rust")
            .with_content("Cookie policy. Ownership prevents data races! Borrowing helps.");
        let body = choose_snippet(
            &mut result,
            vec![
                "OWNERSHIP prevents data races! Data races ownership prevents. 借用を学ぶ。".into(),
            ],
            &query_terms("ownership races borrowing 借用"),
        );
        assert_eq!(
            result.content,
            "Ownership prevents data races! Borrowing helps. ... 借用を学ぶ。"
        );
        assert_eq!(body, result.content.to_lowercase());
        assert_eq!(sentence_distance(&[0; 4], &[u64::MAX; 4]), 256);
        assert_ne!(sentence_simhash("所有権"), sentence_simhash("権所有"));
        assert_eq!(
            snippet_sentences("One ... Two? 三。四。").collect::<Vec<_>>(),
            ["One", "Two?", "三。", "四。"]
        );
    }

    #[test]
    fn synthesis_bounds_work_and_preserves_single_sources() {
        let mut result =
            SearchResult::new("https://a.test/", "Page").with_content("配列".repeat(300));
        let terms = query_terms("配列");
        choose_snippet(&mut result, vec![], &terms);
        assert_eq!(result.content, "配列".repeat(300));
        choose_snippet(&mut result, vec!["別の説明。".into()], &terms);
        assert_eq!(result.content.chars().count(), 500);
        assert!(result.content.ends_with('…'));
        result.content = "First. ".repeat(10);
        choose_snippet(&mut result, vec!["配列。".into()], &terms);
        assert_eq!(result.content, "配列。");
    }

    #[test]
    fn regression_the_snippet_answering_the_query_is_kept() {
        let answer = "The borrow checker enforces ownership.";
        let long = "Welcome to our site. Accept cookies to continue browsing this page today.";
        for swap in [false, true] {
            let mut snippets = [answer, long];
            if swap {
                snippets.reverse();
            }
            let mut container = ResultContainer::new();
            for (engine, snippet) in ["a", "b"].into_iter().zip(snippets) {
                let page = SearchResult::new("https://a.test/p", "Page").with_content(snippet);
                container.extend(engine, 1.0, vec![EngineItem::Result(page)]);
            }
            let query = "borrow checker";
            container.close(|_| 1.0, &query_terms(query), 1.0, query, 0.0);
            assert_eq!(container.ordered()[0].content, answer);
        }
        // Equal coverage falls back to the longer snippet.
        let mut container = ResultContainer::new();
        for (engine, snippet) in [("a", "short"), ("b", "a longer text"), ("c", "")] {
            let page = SearchResult::new("https://a.test/p", "Page").with_content(snippet);
            container.extend(engine, 1.0, vec![EngineItem::Result(page)]);
        }
        container.close(|_| 1.0, &query_terms("absent"), 1.0, "absent", 0.0);
        assert_eq!(container.ordered()[0].content, "a longer text");
    }

    #[test]
    fn breakdowns_sum_to_the_score_after_every_merge() {
        let shipped = crate::settings::Settings::defaults().search;
        let query = "release notes 1.2";
        let analysis = crate::query::QueryUnderstanding::analyze(query);
        let mut container = ResultContainer::new();
        container.set_explain(true);
        for (index, engine) in ["a", "b", "c", "d"].into_iter().enumerate() {
            let mut items = vec![EngineItem::Result(
                SearchResult::new(
                    format!("https://host{index}.test/release"),
                    "Release notes 1.2",
                )
                .with_content(article()),
            )];
            items.extend((0..4).map(|page| {
                result(
                    &format!("https://other.test/{index}/{page}"),
                    "Release notes",
                )
            }));
            container.extend(engine, 0.5 + index as f64, items);
        }
        container.close_with_understanding(
            |_| 1.0,
            &query_terms(query),
            query,
            &RankingOptions {
                relevance: shipped.relevance_weight,
                authority: shipped.authority_weight,
                consensus: shipped.consensus_weight,
                text_match: shipped.text_match_weight,
            },
            Some(&analysis),
            |_, _| {},
        );
        let ordered = container.ordered();
        assert_eq!(ordered[0].engines.len(), 4, "the four copies are one page");
        for hit in ordered {
            assert_eq!(hit.engines.len(), hit.positions.len());
            let breakdown = hit.score_breakdown.expect("explained");
            assert!((breakdown.total() - hit.score).abs() < 1e-9);
            assert!((0.0..=1.0).contains(&hit.relevance_score.unwrap()));
        }
    }

    #[test]
    fn github_repo_casing_restores_from_mixed_case_sibling_without_touching_others() {
        let mut r1 = SearchResult::new("https://github.com/burntsushi/ripgrep", "ripgrep");
        r1.engines = vec!["keenable".into()];
        let mut r2 = SearchResult::new(
            "https://github.com/BurntSushi/ripgrep/blob/master/GUIDE.md",
            "guide",
        );
        r2.engines = vec!["keenable".into()];
        let mut r3 = SearchResult::new("https://github.com/other/repo", "other");
        r3.engines = vec!["keenable".into()];
        let mut rows = [r1, r2, r3];
        assert!(restore_github_repo_casing(&mut rows));
        assert_eq!(rows[0].url, "https://github.com/BurntSushi/ripgrep");
        assert_eq!(rows[2].url, "https://github.com/other/repo");

        // Authoritative raw.githubusercontent.com restores lowercase over TitleCase.
        let mut nv1 = SearchResult::new("https://github.com/neovim/Neovim", "neovim");
        nv1.engines = vec!["keenable".into()];
        let mut nv2 = SearchResult::new(
            "https://raw.githubusercontent.com/neovim/neovim/master/README.md",
            "readme",
        );
        nv2.engines = vec!["keenable".into()];
        let mut nv_rows = [nv1, nv2];
        assert!(restore_github_repo_casing(&mut nv_rows));
        assert_eq!(nv_rows[0].url, "https://github.com/neovim/neovim");

        // Two lowercase owner siblings fix Keenable TitleCase on owner/owner repos.
        let mut ol1 = SearchResult::new("https://github.com/Ollama/Ollama", "ollama");
        ol1.engines = vec!["keenable".into()];
        let mut ol2 = SearchResult::new("https://github.com/ollama/ollama-python", "py");
        ol2.engines = vec!["keenable".into()];
        let mut ol3 = SearchResult::new("https://github.com/ollama/ollama-js", "js");
        ol3.engines = vec!["keenable".into()];
        let mut ol_rows = [ol1, ol2, ol3];
        assert!(restore_github_repo_casing(&mut ol_rows));
        assert_eq!(ol_rows[0].url, "https://github.com/ollama/ollama");

        // MDN locale-less, repeated-host path, and W3C TR shortname canonicalization.
        assert_eq!(
            canonicalize_mdn_url(
                "https://developer.mozilla.org/docs/Web/JavaScript/Reference/Global_Objects/Array",
                "en"
            )
            .as_deref(),
            Some(
                "https://developer.mozilla.org/en-US/docs/Web/JavaScript/Reference/Global_Objects/Array"
            )
        );
        assert_eq!(
            canonicalize_mdn_url(
                "https://developer.mozilla.org/en/docs/Web/JavaScript/Reference/Global_Objects/Promise",
                "en"
            )
            .as_deref(),
            Some(
                "https://developer.mozilla.org/en-US/docs/Web/JavaScript/Reference/Global_Objects/Promise"
            )
        );
        assert_eq!(
            canonicalize_repeated_host_path("https://esa.int/www.esa.int%20").as_deref(),
            Some("https://www.esa.int/")
        );
        assert_eq!(
            canonicalize_repeated_host_path("https://esa.int/www.evil.com%20"),
            None
        );
        let mut w1 = SearchResult::new("https://www.w3.org/TR/WebGPU", "WebGPU");
        w1.engines = vec!["keenable".into()];
        let mut w2 = SearchResult::new("https://www.w3.org/TR/webgpu/all", "WebGPU all");
        w2.engines = vec!["keenable".into()];
        let mut w_rows = [w1, w2];
        assert!(restore_w3c_tr_casing(&mut w_rows));
        assert_eq!(w_rows[0].url, "https://www.w3.org/TR/webgpu/");
    }

    #[test]
    fn egov_document_viewer_links_canonicalize_to_law_permalinks() {
        assert_eq!(
            canonicalize_egov_law_url(
                "https://laws.e-gov.go.jp/document?lawid=415AC0000000057_20281223_508AC0000000046"
            )
            .as_deref(),
            Some("https://laws.e-gov.go.jp/law/415AC0000000057")
        );
        for bad in [
            "https://laws.e-gov.go.jp/document?lawid=../../etc/passwd",
            "https://laws.e-gov.go.jp/document?lawid=short",
            "https://laws.e-gov.go.jp/other?lawid=415AC0000000057",
            "https://user:pass@laws.e-gov.go.jp/document?lawid=415AC0000000057",
            "https://evil.example/document?lawid=415AC0000000057",
        ] {
            assert_eq!(canonicalize_egov_law_url(bad), None, "{bad}");
        }
    }

    #[test]
    fn rust_stable_doc_aliases_canonicalize_and_deduplicate() {
        assert_eq!(
            canonicalize_rust_stable_url(
                "https://doc.rust-lang.org/stable/book/ch15-04-rc.html#top"
            )
            .as_deref(),
            Some("https://doc.rust-lang.org/book/ch15-04-rc.html#top")
        );
        assert_eq!(
            canonicalize_rust_stable_url(
                "https://user:pass@doc.rust-lang.org/stable/book/ch15-04-rc.html"
            ),
            None
        );
        assert_eq!(
            canonicalize_rust_stable_url("https://doc.rust-lang.org/beta/std/rc/index.html"),
            None
        );
        assert_eq!(
            canonicalize_rust_stable_url(
                "https://DOC.RUST-LANG.ORG:443/stable/book/ch15-04-rc.html#top"
            )
            .as_deref(),
            Some("https://doc.rust-lang.org/book/ch15-04-rc.html#top")
        );
        assert_eq!(
            dedup_key("https://doc.rust-lang.org/stable/book/ch15-04-rc.html"),
            dedup_key("https://doc.rust-lang.org/book/ch15-04-rc.html")
        );
    }

    #[test]
    fn versioned_doc_urls_upgrade_to_verified_current_pages() {
        let any = |_: &str| true;
        let upgrade = |url: &str, query: &str| canonicalize_versioned_doc_url_with(url, query, any);
        assert_eq!(
            upgrade(
                "https://doc.rust-lang.org/1.38.0/book/ch15-04-rc.html",
                "rust rc book"
            )
            .as_deref(),
            Some("https://doc.rust-lang.org/book/ch15-04-rc.html")
        );
        assert_eq!(
            upgrade(
                "https://numpy.org/doc/1.15/reference/generated/numpy.trace.html",
                "numpy trace"
            )
            .as_deref(),
            Some("https://numpy.org/doc/stable/reference/generated/numpy.trace.html")
        );
        assert_eq!(
            upgrade(
                "https://numpy.org/devdocs/reference/generated/numpy.trace.html",
                "numpy trace"
            )
            .as_deref(),
            Some("https://numpy.org/doc/stable/reference/generated/numpy.trace.html")
        );
        assert_eq!(
            upgrade(
                "https://docs.python.org/3.12/library/html.parser.html",
                "python html parser"
            )
            .as_deref(),
            Some("https://docs.python.org/3/library/html.parser.html")
        );
        assert_eq!(
            upgrade(
                "https://docs.python.org/ja/3.12/library/html.parser.html",
                "python html parser"
            )
            .as_deref(),
            Some("https://docs.python.org/ja/3/library/html.parser.html")
        );
        assert_eq!(
            upgrade(
                "https://postgresql.org/docs/7.1/static/app-createuser.html",
                "postgresql createuser"
            )
            .as_deref(),
            Some("https://www.postgresql.org/docs/current/app-createuser.html")
        );
        assert_eq!(
            upgrade(
                "https://www.postgresql.org/docs/18/app-createuser.html",
                "postgresql createuser"
            )
            .as_deref(),
            Some("https://www.postgresql.org/docs/current/app-createuser.html")
        );
    }

    #[test]
    fn versioned_doc_upgrades_honor_requested_versions() {
        let any = |_: &str| true;
        assert_eq!(
            canonicalize_versioned_doc_url_with(
                "https://www.postgresql.org/docs/14/app-createuser.html",
                "postgresql 14 createuser",
                any
            ),
            None
        );
        assert_eq!(
            canonicalize_versioned_doc_url_with(
                "https://docs.python.org/3.10/library/html.parser.html",
                "python 3.10",
                any
            ),
            None
        );
        assert_eq!(
            canonicalize_versioned_doc_url_with(
                "https://numpy.org/doc/1.26/reference/generated/numpy.trace.html",
                "numpy 1.26",
                any
            ),
            None
        );
        // The rolling build stays when the query names it.
        assert_eq!(
            canonicalize_versioned_doc_url_with(
                "https://numpy.org/devdocs/reference/generated/numpy.trace.html",
                "numpy devdocs trace",
                any
            ),
            None
        );
        assert_eq!(
            canonicalize_versioned_doc_url_with(
                "https://numpy.org/devdocs/reference/generated/numpy.trace.html",
                "numpy nightly trace",
                any
            ),
            None
        );
    }

    #[test]
    fn versioned_doc_upgrades_need_verification_and_safe_urls() {
        let none = |_: &str| false;
        assert_eq!(
            canonicalize_versioned_doc_url_with(
                "https://www.postgresql.org/docs/18/app-createuser.html",
                "postgresql createuser",
                none
            ),
            None
        );
        let any = |_: &str| true;
        assert_eq!(
            canonicalize_versioned_doc_url_with(
                "https://user:pass@postgresql.org/docs/14/app-createuser.html",
                "postgresql createuser",
                any
            ),
            None
        );
        assert_eq!(
            canonicalize_versioned_doc_url_with(
                "https://postgresql.org:8443/docs/14/app-createuser.html",
                "postgresql createuser",
                any
            ),
            None
        );
        assert_eq!(
            canonicalize_versioned_doc_url_with(
                "https://postgresql.org/docs/14/app-createuser.html?from=archive",
                "postgresql createuser",
                any
            ),
            None
        );
        // Verification sees the page URL without the fragment, which rides along.
        let verified = |url: &str| {
            assert!(!url.contains('#'));
            url == "https://docs.python.org/3/library/html.parser.html"
        };
        assert_eq!(
            canonicalize_versioned_doc_url_with(
                "https://docs.python.org/3.12/library/html.parser.html#examples",
                "python html parser",
                verified
            )
            .as_deref(),
            Some("https://docs.python.org/3/library/html.parser.html#examples")
        );
    }

    #[test]
    fn versioned_doc_urls_fuse_with_canonical_hits_on_close() {
        let mut container = ResultContainer::new();
        container.extend(
            "a",
            1.0,
            vec![result(
                "https://www.postgresql.org/docs/18/app-createuser.html",
                "app createuser",
            )],
        );
        container.extend(
            "b",
            1.0,
            vec![result(
                "https://www.postgresql.org/docs/current/app-createuser.html",
                "PostgreSQL: createuser",
            )],
        );
        container.close(
            |_| 1.0,
            &query_terms("postgresql createuser"),
            4.0,
            "postgresql createuser",
            8.0,
        );
        let hits = container.ordered();
        assert_eq!(hits.len(), 1, "archived and current copies are one page");
        assert_eq!(
            hits[0].url,
            "https://www.postgresql.org/docs/current/app-createuser.html"
        );
        assert_eq!(hits[0].engines.len(), 2);
    }

    #[test]
    fn correlated_wikipedia_adapters_do_not_inflate_position_score() {
        let score_for = |engines: &[&str]| {
            let mut container = ResultContainer::new();
            for &engine in engines {
                container.extend(
                    engine,
                    1.0,
                    vec![result(
                        "https://en.wikipedia.org/wiki/Rust_(programming_language)",
                        "Rust (programming language)",
                    )],
                );
            }
            container.close(|_| 1.0, &query_terms("rust"), 4.0, "rust", 8.0);
            container.ordered()[0].score
        };
        let one_wiki = score_for(&["wikipedia"]);
        let three_wikis = score_for(&["wikipedia", "wikipedia entities", "wikipedia any words"]);
        let two_independent = score_for(&["wikipedia", "keenable"]);
        assert!((three_wikis - one_wiki).abs() < 1e-9);
        assert!(two_independent > three_wikis + 1.0);
    }

    #[test]
    fn canonicalizes_legacy_mdn_paths_and_strips_ad_tracking_params() {
        assert_eq!(
            canonicalize_mdn_url(
                "https://developer.mozilla.org/ja/JavaScript/Reference/Global_Objects/Array",
                "ja"
            )
            .as_deref(),
            Some(
                "https://developer.mozilla.org/ja/docs/Web/JavaScript/Reference/Global_Objects/Array"
            )
        );
        assert_eq!(
            canonicalize_mdn_url(
                "https://developer.mozilla.org/en/Learn/JavaScript/First_steps",
                "en"
            )
            .as_deref(),
            Some("https://developer.mozilla.org/en-US/docs/Learn/JavaScript/First_steps")
        );
        assert_eq!(
            canonicalize_mdn_url(
                "https://developer.mozilla.org/ja/docs/Web/JavaScript/Reference/Global_Objects/Array",
                "ja"
            ),
            None
        );
        assert_eq!(
            dedup_key("https://stripe.com/jp/pricing?ad_content=643624446387"),
            dedup_key("https://stripe.com/jp/pricing")
        );
        assert_eq!(
            dedup_key("https://platform.openai.com/pricing?ps_partner_key=abc&ps_xid=xyz"),
            dedup_key("https://platform.openai.com/pricing")
        );
        let mut a = SearchResult::new("https://en.wikipedia.org/wiki/Mount_fuji", "Mount Fuji");
        a.engines.push("keenable".into());
        let mut b = SearchResult::new(
            "https://en.wikipedia.org/wiki/Mount_Fuji",
            "Mount Fuji - Wikipedia",
        );
        b.engines.push("keenable".into());
        let mut wiki_rows = vec![a, b];
        assert!(restore_wikipedia_title_casing(&mut wiki_rows));
        assert_eq!(wiki_rows[0].url, "https://en.wikipedia.org/wiki/Mount_Fuji");

        // Distinct Wikipedia articles (even differing only in title case) or non-Keenable sources must not merge.
        let mut device = SearchResult::new(
            "https://en.wikipedia.org/wiki/Iron_maiden",
            "Iron maiden - Wikipedia",
        );
        device.engines.push("keenable".into());
        let mut band = SearchResult::new(
            "https://en.wikipedia.org/wiki/Iron_Maiden",
            "Iron Maiden - Wikipedia",
        );
        band.engines.push("keenable".into());
        let mut distinct = vec![device, band];
        assert!(!restore_wikipedia_title_casing(&mut distinct));
        assert_eq!(distinct[0].url, "https://en.wikipedia.org/wiki/Iron_maiden");

        let mut k_row = SearchResult::new("https://en.wikipedia.org/wiki/Mount_fuji", "Mount Fuji");
        k_row.engines.push("keenable".into());
        let mut w_row = SearchResult::new("https://en.wikipedia.org/wiki/Mount_Fuji", "Mount Fuji");
        w_row.engines.push("wikipedia".into());
        let mut mixed_src = vec![k_row, w_row];
        assert!(!restore_wikipedia_title_casing(&mut mixed_src));
        assert_eq!(mixed_src[0].url, "https://en.wikipedia.org/wiki/Mount_fuji");

        assert_eq!(
            canonicalize_mdn_url("https://developer.mozilla.org/docs/Web/API/Fetch_API", "ko")
                .as_deref(),
            Some("https://developer.mozilla.org/ko/docs/Web/API/Fetch_API")
        );
        assert_eq!(
            versioned_doc_alias(
                "pytest.org",
                &["en", "7.4.x", "reference", "fixtures.html"],
                false,
                "pytest 7.4 fixtures"
            ),
            None
        );
        assert_eq!(
            versioned_doc_alias(
                "pytest.org",
                &["en", "7.4.x", "reference", "fixtures.html"],
                false,
                "pytest fixtures"
            ),
            Some((
                "docs.pytest.org".to_owned(),
                "/en/stable/reference/fixtures.html".to_owned()
            ))
        );
        assert_eq!(
            versioned_doc_alias(
                "doc.rust-lang.org",
                &["beta", "std", "process", "struct.ExitCode.html"],
                false,
                "rust exitcode"
            ),
            Some((
                "doc.rust-lang.org".to_owned(),
                "/std/process/struct.ExitCode.html".to_owned()
            ))
        );
        assert_eq!(
            versioned_doc_alias(
                "doc.rust-lang.org",
                &["beta", "std", "process", "struct.ExitCode.html"],
                false,
                "rust beta exitcode"
            ),
            None
        );
        assert_eq!(
            versioned_doc_alias(
                "scikit-learn.org",
                &["1.3", "modules", "cross_validation.html"],
                false,
                "scikit-learn cross validation"
            ),
            Some((
                "scikit-learn.org".to_owned(),
                "/stable/modules/cross_validation.html".to_owned()
            ))
        );
        assert_eq!(
            versioned_doc_alias(
                "scikit-learn.org",
                &["1.3", "modules", "cross_validation.html"],
                false,
                "scikit-learn 1.3 cross validation"
            ),
            None
        );
        assert_eq!(
            versioned_doc_alias(
                "pytorch.org",
                &["docs", "2.1", "data.html"],
                false,
                "pytorch dataloader documentation"
            ),
            Some((
                "docs.pytorch.org".to_owned(),
                "/docs/stable/data.html".to_owned()
            ))
        );
        assert_eq!(
            versioned_doc_alias(
                "pytorch.org",
                &["docs", "2.1", "data.html"],
                false,
                "pytorch 2.1 dataloader"
            ),
            None
        );
    }
}
