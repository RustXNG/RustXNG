//! Search query parsing, ported from `searx/query.py`.
//!
//! Supported syntax (all of it is upstream behaviour):
//!
//! * `!engine` / `!shortcut` — search a single engine,
//! * `!category` — search every engine of a category,
//! * `!!` — "feeling lucky": redirect to the first result,
//! * `!!bang` — hand the query over to an external service,
//! * `:<lang>` — force a language (`:ja`, `:japanese`, `:japan`),
//! * `<3` — force a timeout of 3 seconds (`<850` = 850 ms),
//! * everything else is kept as search terms.
//!
//! On top of the parsing, [`Query::understanding`] derives LLM-independent
//! query metadata (intent, freshness, normalized terms, entities) from the
//! search terms alone.

use std::collections::BTreeSet;
use std::sync::LazyLock;

use regex::Regex;
use rmcp::schemars::{self, JsonSchema};
use serde::{Deserialize, Serialize};

use crate::categories;
use crate::engine::EngineRegistry;
use crate::external_bangs;
use crate::locales;

/// Bounds query analysis and upstream request sizes.
pub(crate) const MAX_QUERY_CHARS: usize = 2048;

/// Time ranges understood by the `time_range` request parameter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TimeRange {
    Day,
    Week,
    Month,
    Year,
}

impl TimeRange {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_lowercase().as_str() {
            "day" => Some(Self::Day),
            "week" => Some(Self::Week),
            "month" => Some(Self::Month),
            "year" => Some(Self::Year),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Day => "day",
            Self::Week => "week",
            Self::Month => "month",
            Self::Year => "year",
        }
    }

    /// The window length in seconds (engines with epoch based filters).
    pub fn seconds(range: Option<TimeRange>) -> Option<i64> {
        range.map(|range| match range {
            Self::Day => 86_400,
            Self::Week => 604_800,
            Self::Month => 2_592_000,
            Self::Year => 31_536_000,
        })
    }

    /// The oldest instant a date based filter may return.
    pub fn since(range: Option<TimeRange>) -> Option<chrono::DateTime<chrono::Utc>> {
        Self::seconds(range).map(|seconds| chrono::Utc::now() - chrono::Duration::seconds(seconds))
    }
}

/// A reference to an engine (optionally in the context of a category bang).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct EngineRef {
    pub name: String,
    pub category: Option<String>,
}

/// Parsed raw text query.
#[derive(Debug, Clone)]
pub struct Query {
    /// The raw query as typed by the user.
    pub raw: String,
    /// Special parts (`!bang`, `:lang`, `<3`, `!!`).
    pub query_parts: Vec<String>,
    /// The search terms.
    pub user_query_parts: Vec<String>,
    /// Languages requested with `:lang` (normalised, e.g. `ja`, `en-US`).
    pub languages: Vec<String>,
    /// Timeout limit requested with `<n`, in seconds.
    pub timeout_limit: Option<f64>,
    /// External bang requested with `!!name`.
    pub external_bang: Option<String>,
    /// True when at least one `!engine` / `!category` bang was used.
    pub specific: bool,
    /// Engines selected with `!engine` bangs.
    pub engine_refs: Vec<EngineRef>,
    /// Autocompletion candidates collected while parsing.
    pub autocomplete_list: Vec<String>,
    /// `!!` was used: redirect to the first result.
    pub redirect_to_first_result: bool,
    /// Engines disabled in the user preferences.
    pub disabled_engines: Vec<String>,

    // ----- request parameters (filled by the web layer) -----
    /// UI locale, used for engine region/language selection.
    pub locale: String,
    /// 1-based page number.
    pub pageno: u32,
    /// Time range filter.
    pub time_range: Option<TimeRange>,
    /// Safe search level, 0-2.
    pub safesearch: u8,
    /// Categories selected in the UI.
    pub categories: Vec<String>,
    /// Engines selected in the UI.
    pub engines: Vec<String>,
    /// `search.max_page`.
    pub max_page: u32,
}

impl Query {
    /// Parse `raw` and return the query with default request parameters.
    pub fn parse(raw: &str, registry: &EngineRegistry, disabled_engines: &[String]) -> Query {
        let mut query = Query {
            raw: raw.to_string(),
            query_parts: Vec::new(),
            user_query_parts: Vec::new(),
            languages: Vec::new(),
            timeout_limit: None,
            external_bang: None,
            specific: false,
            engine_refs: Vec::new(),
            autocomplete_list: Vec::new(),
            redirect_to_first_result: false,
            disabled_engines: disabled_engines.to_vec(),
            locale: String::new(),
            pageno: 1,
            time_range: None,
            safesearch: 0,
            categories: Vec::new(),
            engines: Vec::new(),
            max_page: 0,
        };
        query.parse_query(raw, registry);
        query
    }

    fn parse_query(&mut self, raw: &str, registry: &EngineRegistry) {
        // Split on whitespace but keep empty parts out: upstream splits with a
        // capturing group to preserve the original spacing, which we only need
        // for `full_query`.
        let parts: Vec<&str> = raw.split_whitespace().collect();
        let last_index = parts.len().saturating_sub(1);

        for (index, part) in parts.iter().enumerate() {
            let enable_autocomplete = index == last_index;
            let special = self.parse_part(part, enable_autocomplete, registry);
            if special {
                self.query_parts.push((*part).to_string());
            } else {
                self.user_query_parts.push((*part).to_string());
            }
        }
    }

    fn parse_part(&mut self, part: &str, autocomplete: bool, registry: &EngineRegistry) -> bool {
        if part == "!!" {
            self.redirect_to_first_result = true;
            return true;
        }
        if let Some(rest) = part.strip_prefix("!!") {
            if !rest.is_empty() {
                let value = rest.to_lowercase();
                if external_bangs::lookup(&value).is_some() {
                    self.external_bang = Some(value);
                    return true;
                }
                if autocomplete {
                    for bang in external_bangs::autocomplete(&value) {
                        self.add_autocomplete(format!("!!{bang}"));
                    }
                }
            }
            return false;
        }
        if let Some(rest) = part.strip_prefix('<') {
            if self.parse_timeout(rest) {
                return true;
            }
            if autocomplete && rest.is_empty() {
                self.add_autocomplete("<3".to_string());
                self.add_autocomplete("<850".to_string());
            }
            return false;
        }
        if let Some(rest) = part.strip_prefix(':') {
            let value = rest.to_lowercase().replace('_', "-");
            if self.parse_language(&value) {
                return true;
            }
            if autocomplete {
                self.autocomplete_languages(&value);
            }
            return false;
        }
        if let Some(rest) = part.strip_prefix('!') {
            let value = rest.replace(['-', '_'], " ").to_lowercase();
            if self.parse_bang(&value, registry) {
                self.specific = true;
                return true;
            }
            if autocomplete {
                self.autocomplete_bangs(&value, registry);
            }
        }
        false
    }

    fn parse_timeout(&mut self, value: &str) -> bool {
        if value.is_empty() || !value.chars().all(|c| c.is_ascii_digit()) {
            return false;
        }
        let raw: u64 = match value.parse() {
            Ok(raw) => raw,
            Err(_) => return false,
        };
        // below 100 the unit is seconds, 100 and above it is milliseconds
        self.timeout_limit = Some(if raw < 100 {
            raw as f64
        } else {
            raw as f64 / 1000.0
        });
        true
    }

    fn parse_bang(&mut self, value: &str, registry: &EngineRegistry) -> bool {
        if value.is_empty() {
            return false;
        }
        // !engine (name or shortcut)
        if let Some(engine) = registry.get(value).or_else(|| registry.by_shortcut(value)) {
            self.engine_refs.push(EngineRef {
                name: engine.name().to_string(),
                category: None,
            });
            return true;
        }
        if matches!(
            value,
            "local index" | "wikipedia index" | "local references"
        ) {
            self.engine_refs.push(EngineRef {
                name: value.replace(' ', "_"),
                category: None,
            });
            return true;
        }
        // !category
        let category = categories::normalize(value);
        if registry.has_category(&category) {
            for name in registry.engines_in_category(&category) {
                if !self.disabled_engines.contains(&name) {
                    self.engine_refs.push(EngineRef {
                        name,
                        category: Some(category.clone()),
                    });
                }
            }
            return true;
        }
        false
    }

    fn autocomplete_bangs(&mut self, value: &str, registry: &EngineRegistry) {
        if value.is_empty() {
            for suggestion in ["images", "wikipedia", "osm"] {
                if !self.disabled_engines.iter().any(|d| d == suggestion) {
                    self.add_autocomplete(format!("!{suggestion}"));
                }
            }
            return;
        }
        for category in registry.categories() {
            if category.starts_with(value) {
                self.add_autocomplete(format!("!{}", category.replace(' ', "_")));
            }
        }
        for engine in registry.names() {
            if engine.to_lowercase().starts_with(value) {
                self.add_autocomplete(format!("!{}", engine.replace(' ', "_")));
            }
        }
        for shortcut in registry.shortcuts() {
            if shortcut.starts_with(value) {
                self.add_autocomplete(format!("!{shortcut}"));
            }
        }
    }

    fn parse_language(&mut self, value: &str) -> bool {
        if value.is_empty() {
            return false;
        }
        let mut found = false;
        for locale in locales::LOCALES {
            let id = locale.id.to_lowercase();
            let english = locale.english.to_lowercase();
            let native = locale.native.to_lowercase();
            let country = locale.country.to_lowercase();
            let matches = value == id
                || value == english
                || value == native
                || (!country.is_empty() && value.replace('-', " ") == country);
            if matches && !self.languages.contains(&normalise_locale(&id)) {
                self.languages.push(normalise_locale(&id));
                found = true;
                if value == id {
                    break;
                }
            }
        }
        if let Some(normalised) = bang_language_code(value)
            && !self.languages.contains(&normalised)
        {
            self.languages.push(normalised);
            found = true;
        }
        found
    }

    fn autocomplete_languages(&mut self, value: &str) {
        if value.is_empty() {
            for tag in [":en", ":en_us", ":english", ":united_kingdom"] {
                self.add_autocomplete(tag.to_string());
            }
            return;
        }
        for locale in locales::LOCALES.iter().take(2000) {
            let id = locale.id.to_lowercase();
            let english = locale.english.to_lowercase();
            if id.starts_with(value) {
                let suggestion = if value.len() <= 2 {
                    id.split('-').next().unwrap_or(&id).to_string()
                } else {
                    id.clone()
                };
                self.add_autocomplete(format!(":{suggestion}"));
            }
            if english.starts_with(value) {
                self.add_autocomplete(format!(":{}", english.replace('-', "_")));
            }
            let country = locale.country.to_lowercase();
            if !country.is_empty() && country.starts_with(&value.replace('-', " ")) {
                self.add_autocomplete(format!(":{}", country.replace(' ', "_")));
            }
        }
    }

    fn add_autocomplete(&mut self, value: String) {
        if !self.autocomplete_list.contains(&value) {
            self.autocomplete_list.push(value);
        }
    }

    /// The search terms, without the special parts.
    pub fn query_text(&self) -> String {
        self.user_query_parts.join(" ")
    }

    /// The full query, special parts first (upstream `getFullQuery`).
    pub fn full_query(&self) -> String {
        format!("{} {}", self.query_parts.join(" "), self.query_text())
            .trim()
            .to_string()
    }

    /// A copy of this query with different search terms, keeping the bangs.
    pub fn with_query(&self, text: &str) -> Query {
        let mut clone = self.clone();
        clone.user_query_parts = text.split_whitespace().map(str::to_string).collect();
        clone.raw = clone.full_query();
        clone.autocomplete_list.clear();
        clone
    }

    /// Engines referenced by `!engine` bangs.
    pub fn engine_ref_names(&self) -> Vec<String> {
        self.engine_refs
            .iter()
            .map(|reference| reference.name.clone())
            .collect()
    }

    /// The language sent to the engines: the first requested language, or the
    /// UI locale when nothing was requested.
    pub fn engine_language(&self) -> String {
        // "all" asks for no language filter; where one language is needed
        // (which Wikipedia to ask, a translation target) it behaves like "auto".
        let automatic = self
            .languages
            .first()
            .is_some_and(|language| language == "auto" || language == "all");
        if let Some(language) = self
            .languages
            .first()
            .and_then(|value| bang_language_code(value))
            && !automatic
        {
            return language;
        }
        if !automatic
            && let Some(locale) = language_code_value(&self.locale)
            && !matches!(locale.as_str(), "auto" | "all")
        {
            return locale;
        }
        // Neither the UI nor the request chose a language: follow the query.
        // Japanese and Korean engines answer queries in their own language
        // far better than "all" does.
        query_language(&self.query_text()).to_string()
    }

    /// With no language chosen ("auto"), a Japanese query searches in
    /// Japanese even when the locale only came from the UI language: the UI
    /// locale says how to show the page, not what the query is written in.
    /// `explicit_locale` is true when the request itself named a locale.
    pub fn follow_query_script(&mut self, explicit_locale: bool) {
        if explicit_locale || !self.languages.iter().all(|language| language == "auto") {
            return;
        }
        let ui_locale = std::mem::take(&mut self.locale);
        let detected = self.engine_language();
        self.locale = if matches!(detected.as_str(), "ja" | "ko") {
            detected
        } else {
            ui_locale
        };
    }

    /// Apply the `language` request parameter, following upstream's
    /// `parse_lang` (`searx/webadapter.py`): a `:lang` bang in the query
    /// wins over the parameter, and a value that is neither a language
    /// code nor `auto` is an error (upstream answers 400).
    pub fn apply_language_param(&mut self, value: &str) -> Result<(), String> {
        let value = value.trim();
        if value.is_empty() || !self.languages.is_empty() {
            return Ok(());
        }
        match language_code_value(value) {
            Some(language) => {
                self.languages.push(language);
                Ok(())
            }
            None => Err(format!("invalid language code: {value}")),
        }
    }

    /// Fill the language from the preferences when neither a bang nor the
    /// `language` parameter chose one (upstream's last resort in
    /// `parse_lang`). Invalid values and `auto` are ignored: `auto` is
    /// the seeded default, and honouring it here would suppress the
    /// locale / query-language fallback in [`Query::engine_language`].
    pub fn apply_language_preference(&mut self, value: &str) {
        if !self.languages.is_empty() {
            return;
        }
        if let Some(language) = language_code_value(value) {
            if language != "auto" && language != "all" {
                self.languages.push(language);
            }
        }
    }

    /// The categories used for this search (UI selection or bang categories).
    pub fn selected_categories(&self) -> Vec<String> {
        if !self.categories.is_empty() {
            return self.categories.clone();
        }
        let bang_categories: BTreeSet<String> = self
            .engine_refs
            .iter()
            .filter_map(|reference| reference.category.clone())
            .collect();
        if !bang_categories.is_empty() {
            return bang_categories.into_iter().collect();
        }
        vec![categories::GENERAL.to_string()]
    }

    /// LLM-independent understanding of the search terms (roadmap 5.2):
    /// intent, freshness requirement, normalized terms and entity-like
    /// tokens. Bangs, `:lang` and `<n` parts are not search terms, so they
    /// never reach the analysis. Routing (5.1) and ranking (5.3) consume this
    /// instead of re-parsing the raw text.
    pub fn understanding(&self) -> QueryUnderstanding {
        QueryUnderstanding::analyze(&self.query_text())
    }
}

// ---------------------------------------------------------------------------
// Query understanding (roadmap 5.2). Everything here is lexical: no model,
// no network, and the only external input is the clock for relative years
// ("last year"). Analysis always runs on the search terms alone, never on the
// bang / `:lang` / `<n` syntax, so existing query parsing is untouched.
// ---------------------------------------------------------------------------

/// The estimated search intent of a query, derived from lexical signals.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SearchIntent {
    /// Broad topic exploration ("rust async runtime").
    Informational,
    /// The user wants a specific site or page ("example.com", "github ログイン").
    Navigational,
    /// A direct question or fact lookup ("what is ownership", "富士山とは").
    Factual,
    /// Code and technical problem solving ("rust エラー 解決", "tokio::runtime").
    CodeTechnical,
    /// News and current events ("breaking news", "最新ニュース").
    News,
}

impl SearchIntent {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Informational => "informational",
            Self::Navigational => "navigational",
            Self::Factual => "factual",
            Self::CodeTechnical => "code_technical",
            Self::News => "news",
        }
    }
}

/// The freshness / recency requirement detected in a query.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Freshness {
    /// No recency signal: results of any age are acceptable.
    Any,
    /// Recency words ("latest", "today", "最新", "今日", ...): prefer very recent results.
    Recent,
    /// An explicit or relative year: prefer results from that year or later.
    Year(u16),
}

impl Freshness {
    /// The oldest acceptable publication year, when the query names one.
    pub fn min_year(self) -> Option<u16> {
        match self {
            Self::Year(year) => Some(year),
            _ => None,
        }
    }

    /// True when the query carries any freshness signal at all.
    pub fn is_time_sensitive(self) -> bool {
        !matches!(self, Self::Any)
    }

    /// An advisory window for recency. Never apply this as a provider filter
    /// without an explicit user selection.
    pub fn suggested_time_range(self) -> Option<TimeRange> {
        match self {
            Self::Recent => Some(TimeRange::Week),
            _ => None,
        }
    }
}

/// One search term with its estimated importance.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct QueryTerm {
    /// Lowercased, edge-punctuation-trimmed token (quoted phrases keep their words).
    pub text: String,
    /// Importance in 0.0..=1.0: stopwords low, quoted phrases / entities high.
    pub weight: f64,
    /// Entity-like token (proper noun, identifier, domain, number, quoted phrase).
    pub is_entity: bool,
}

/// Structured, LLM-independent understanding of a query's search terms.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct QueryUnderstanding {
    /// The search terms with whitespace collapsed (bangs excluded by the caller).
    pub normalized: String,
    /// Script-based language of the terms: `ja`, `ko` or `en`.
    pub language: String,
    /// The dominant estimated intent.
    pub intent: SearchIntent,
    /// Lexical score of `intent`: 0 without a signal, 1 for recency or a question
    /// mark alone, 2 or more for an explicit domain signal.
    #[serde(default)]
    pub intent_confidence: u8,
    /// The detected freshness / recency requirement.
    pub freshness: Freshness,
    /// The terms in order of appearance, with importance weights.
    pub terms: Vec<QueryTerm>,
    /// Entity-like tokens, deduplicated, in order of appearance.
    pub entities: Vec<String>,
}

impl QueryUnderstanding {
    /// Analyze raw search terms in one pass: normalization, language, intent,
    /// freshness and term importance.
    pub fn analyze(text: &str) -> Self {
        let normalized = normalize_query(text);
        let lower = normalized.to_lowercase();
        let mut terms = Vec::new();
        let mut lower_tokens = Vec::new();
        let mut has_code = false;
        let mut parts = normalized.split('"').enumerate().peekable();
        while let Some((index, part)) = parts.next() {
            // A final unmatched quote leaves its contents as ordinary text.
            if index % 2 == 1 && parts.peek().is_some() {
                let phrase = part.trim();
                if !phrase.is_empty() {
                    has_code |= phrase
                        .split_whitespace()
                        .any(|word| is_code_token(word, &word.to_lowercase()));
                    terms.push(QueryTerm {
                        text: phrase.to_lowercase(),
                        weight: 0.9,
                        is_entity: true,
                    });
                }
                continue;
            }
            for original in part.split_whitespace().filter_map(clean_token) {
                let text = original.to_lowercase();
                has_code |= is_code_token(&original, &text);
                let (weight, is_entity) = term_weight(&original, &text);
                lower_tokens.push(text.clone());
                terms.push(QueryTerm {
                    text,
                    weight,
                    is_entity,
                });
            }
        }
        let mut entities = Vec::new();
        for term in &terms {
            if term.is_entity && !entities.contains(&term.text) {
                entities.push(term.text.clone());
            }
        }
        let freshness = detect_freshness(&lower, &lower_tokens);
        let (intent, intent_confidence) =
            classify_intent(&lower, &lower_tokens, has_code, freshness);

        Self {
            language: query_language(&normalized).to_string(),
            normalized,
            intent,
            intent_confidence,
            freshness,
            terms,
            entities,
        }
    }

    /// Returns true when an explicit domain signal, not recency alone, set the intent.
    pub fn has_strong_intent(&self) -> bool {
        self.intent_confidence >= 2
    }

    /// Terms at or above `min_weight`, most important first (stable for ties).
    pub fn important_terms(&self, min_weight: f64) -> Vec<&str> {
        let mut kept: Vec<&QueryTerm> = self
            .terms
            .iter()
            .filter(|term| term.weight >= min_weight)
            .collect();
        kept.sort_by(|a, b| b.weight.total_cmp(&a.weight));
        kept.into_iter().map(|term| term.text.as_str()).collect()
    }
}

/// Local ranking hints only. Never substitute these terms into an engine request.
#[derive(Default, Debug, PartialEq)]
pub(crate) struct RankingHints {
    pub aliases: Vec<&'static [&'static str]>,
    pub questions: Vec<Vec<String>>,
}

// One vote per concept, regardless of the number of translations on a page.
pub(crate) const CONCEPTS: &[&[&str]] = &[
    &["ai", "artificial intelligence", "人工知能", "인공지능"],
    &["ml", "machine learning", "機械学習", "머신러닝"],
    &[
        "llm",
        "large language model",
        "large language models",
        "大規模言語モデル",
        "대규모 언어 모델",
    ],
    &[
        "gpu",
        "graphics processing unit",
        "graphics processing units",
        "画像処理装置",
        "그래픽 처리 장치",
    ],
    &[
        "cpu",
        "central processing unit",
        "central processing units",
        "中央処理装置",
        "중앙 처리 장치",
    ],
    &["database", "databases", "データベース", "데이터베이스"],
    &["documentation", "docs", "ドキュメント", "문서화"],
    &["installation", "install", "インストール", "설치"],
    &["configuration", "configure", "設定", "설정"],
    &["price", "pricing", "価格", "料金", "가격"],
];

// Technical bilingual groups used for CJK/Hangul cross-lingual ranking and
// doc_catalog bridging without double-counting plain English terms.
pub(crate) const TECH_CONCEPTS: &[&[&str]] = &[
    &["ownership", "所有権", "소유권"],
    &["borrowing", "borrow", "借用", "빌림"],
    &["trait", "traits", "トレイト", "트레이트"],
    &["generics", "generic", "ジェネリクス", "제네릭"],
    &[
        "concurrency",
        "concurrent",
        "並行",
        "並行処理",
        "並列処理",
        "동시성",
    ],
    &["scheduler", "スケジューラ", "스케줄러"],
    &["async", "asyncio", "asynchronous", "非同期", "비동기"],
    &["dependencies", "dependency", "依存性注入", "의존성"],
    &["networking", "network", "ネットワーク", "네트워크"],
    &["service", "services", "サービス", "서비스"],
    &["manifest", "マニフェスト", "매니페스트"],
    &["container", "containers", "コンテナ", "컨테이너"],
    &["deployment", "deploy", "デプロイ", "배포"],
    &["index", "indexes", "インデックス", "인덱스"],
    &["queryset", "querysets", "クエリセット", "쿼리셋"],
    &["branch", "ブランチ", "브랜치"],
    &["rebase", "リベース", "리베이스"],
    &["computed", "算出プロパティ", "계산된"],
    &["array", "arrays", "配列", "배열"],
    &[
        "broadcast",
        "broadcasting",
        "ブロードキャスト",
        "브로드캐스팅",
    ],
    &["dict", "dictionary", "辞書", "딕셔너리"],
    &["regex", "正規表現", "정규표현식"],
    &["typing", "型ヒント", "타입"],
    &["hook", "hooks", "フック", "훅"],
    &["grid", "グリッド", "그리드"],
    &["flexbox", "フレックスボックス", "플렉스박스"],
    &["coroutine", "コルーチン", "코루틴"],
    &["tutorial", "使い方", "入門", "튜토리얼"],
    &["redirect", "redirects", "リダイレクト", "리다이렉트"],
    &[
        "proxy",
        "reverse proxy",
        "reverse-proxy",
        "リバースプロキシ",
        "プロキシ",
        "프록시",
        "中継",
    ],
    &["automatic", "自動", "자동"],
    &[
        "expire",
        "expiration",
        "有効期限",
        "期限",
        "만료",
        "自動的に削除",
        "自動削除",
    ],
    &["ttl", "time to live"],
    &["mapping", "マッピング", "매핑"],
    &[
        "utility",
        "ユーティリティ型",
        "유틸리티",
        "utility types",
        "partial",
        "optional",
        "省略可能",
        "선택적",
    ],
    &["builtin", "組み込み型", "내장"],
    &["defer", "cleanup", "後始末", "지연", "遅延実行"],
    &["certificate", "証明書", "인증서"],
    &["persistence", "永続化", "영속성"],
    &["specification", "spec", "仕様", "명세"],
    &["fixture", "fixtures", "フィクスチャ", "픽스처"],
    &["rollout", "ロールアウト", "롤아웃"],
    &["directive", "directives", "ディレクティブ", "지시어"],
    &["release", "releases", "リリース", "新機能", "릴리스"],
    &["quantization", "量子化", "양자화"],
    &["lazy", "遅延評価", "지연 평가"],
    &["typesetting", "組版", "조판"],
    &["package", "パッケージ管理", "패키지"],
    &["スライス", "slice", "slices"],
    &["内部可変", "内部可変性", "interior mutability", "refcell"],
    &["参照カウント", "reference counting"],
    &["ワークスペース", "workspace", "workspaces"],
    &["コマンドライン引数", "command line arguments", "argv"],
    &["終了コード", "状態番号", "exit code", "exitcode"],
    &["unit test", "単体テスト", "単体検査", "단위 테스트"],
    &[
        "integration test",
        "結合テスト",
        "統合テスト",
        "통합 테스트",
    ],
    &["single precision", "単精度", "f32", "단정밀도"],
    &["epsilon", "イプシロン", "機械イプシロン", "엡실론"],
    &["脆弱性", "vulnerability", "vulnerabilities"],
    &["debugger", "デバッガ", "デバッガー", "디버거"],
    &["sandbox", "サンドボックス", "샌드박스"],
    &["governance", "ガバナンス", "거버넌스"],
    &["shadow dom", "シャドウdom", "シャドウ dom", "섀도우 dom"],
    &["gui", "ウィンドウ", "グラフィカルユーザーインターフェース"],
    &["image map", "画像マップ", "이미지 맵"],
    &["xslt", "スタイルシート変換"],
    &["bfcache", "バックフォワードキャッシュ"],
];

/// Do not match short Latin aliases inside words such as "email" or "html".
pub(crate) fn contains_concept(text: &str, term: &str) -> bool {
    if !term.is_ascii() {
        return text.contains(term);
    }
    // Japanese attaches particles without a space, as in "AIとは".
    let boundary = |c: char| (!c.is_alphanumeric() && c != '_') || is_cjk(c);
    text.match_indices(term).any(|(start, _)| {
        text[..start].chars().next_back().is_none_or(boundary)
            && text[start + term.len()..]
                .chars()
                .next()
                .is_none_or(boundary)
    })
}

impl QueryUnderstanding {
    pub(crate) fn ranking_hints(&self) -> RankingHints {
        // Decline the entire rewrite for literal, negated, structured or code
        // queries. Allow benign intra-token punctuation (e.g. Next.js, e-gov, C++).
        if self.normalized.len() > 512 || has_disallowed_hint_punctuation(&self.normalized) {
            return RankingHints::default();
        }
        let text = self.normalized.to_lowercase();
        if text
            .split_whitespace()
            .any(|word| matches!(word, "not" | "or" | "without" | "except"))
            || self.normalized.split_whitespace().any(|word| word == "AND")
        {
            return RankingHints::default();
        }
        let has_cjk = text.chars().any(is_cjk);
        let groups = CONCEPTS.iter().chain(if has_cjk {
            TECH_CONCEPTS.iter()
        } else {
            [].iter()
        });
        let aliases = groups
            .copied()
            .filter(|group| group.iter().any(|term| contains_concept(&text, term)))
            .take(4)
            .collect();
        RankingHints {
            aliases,
            questions: subquestions(&text),
        }
    }
}

/// Detects operators/syntax that forbid safe local query expansion.
fn has_disallowed_hint_punctuation(text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    for (idx, &ch) in chars.iter().enumerate() {
        if ch.is_alphanumeric() || matches!(ch, ' ' | '?' | '？' | ',' | '、') {
            continue;
        }
        let prev_alnum = idx > 0 && chars[idx - 1].is_alphanumeric();
        let next_alnum = idx + 1 < chars.len() && chars[idx + 1].is_alphanumeric();
        let allowed = match ch {
            // Allow compound words (e-gov, self-hosted) and dotted names (Next.js)
            // while rejecting leading negation (-term) or stray dots.
            '-' | '.' => prev_alnum && next_alnum,
            // Allow tech names like C++ or C#.
            '+' | '#' => prev_alnum || (ch == '+' && idx > 0 && chars[idx - 1] == '+'),
            _ => false,
        };
        if !allowed {
            return true;
        }
    }
    false
}

/// Only split explicit questions or coordinated interrogatives. Shared subjects
/// cannot by themselves prove that both parts of a question were answered.
fn subquestions(text: &str) -> Vec<Vec<String>> {
    let text = text.trim_end_matches(['?', '？']);
    let parts: Vec<_> = if text.contains(['?', '？']) {
        text.split(['?', '？']).take(5).collect()
    } else {
        text.split(" and ").take(5).collect()
    };
    if !(2..=4).contains(&parts.len()) {
        return vec![];
    }
    let mut questions = Vec::new();
    for part in parts {
        let part = part.trim().trim_start_matches("and ");
        let first = part.split_whitespace().next().unwrap_or_default();
        let interrogative = matches!(
            first,
            "how" | "what" | "where" | "when" | "why" | "which" | "who"
        );
        let mut terms = Vec::new();
        if interrogative {
            for word in part.split([' ', ',']) {
                if word.len() >= 3 && !is_stopword(word) && !terms.iter().any(|t| t == word) {
                    terms.push(word.to_owned());
                }
            }
        } else if text.contains(['?', '？']) && part.chars().any(is_cjk) {
            // Keep the head of short Japanese and Korean topic questions.
            let topic = ["とは", "は", "ですか", "인가요", "은", "는"]
                .iter()
                .find_map(|suffix| part.strip_suffix(suffix))
                .unwrap_or(part);
            if topic.chars().count() >= 2 {
                terms.push(topic.to_owned());
            }
        }
        if terms.is_empty() || terms.len() > 8 {
            return vec![];
        }
        questions.push(terms);
    }
    let mut distinct = questions.clone();
    for (index, terms) in distinct.iter_mut().enumerate() {
        terms.retain(|term| {
            !questions
                .iter()
                .enumerate()
                .any(|(i, other)| i != index && other.contains(term))
        });
        if terms.is_empty() {
            return vec![];
        }
    }
    distinct
}

/// Collapse every whitespace run into a single space.
fn normalize_query(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Trim punctuation from the edges of a whitespace token; `None` when nothing
/// alphanumeric remains. Inner punctuation (`tokio::runtime`, `site:...`,
/// `node.js`) is kept on purpose: it carries the code / domain signals.
fn clean_token(token: &str) -> Option<String> {
    let edge = |c: char| !c.is_alphanumeric();
    let core = token.trim_start_matches(edge);
    let mut start = token.len() - core.len();
    let mut end = start + core.trim_end_matches(edge).len();
    if start == end {
        return None;
    }
    // "C++", "C#" and ".NET" differ from "C" and "net" only in punctuation.
    let name = &token[start..end];
    if token[end..].starts_with("++") {
        end += 2;
    } else if token[end..].starts_with('#') && name.len() <= 2 {
        end += 1;
    }
    if token[..start].ends_with('.') && name.eq_ignore_ascii_case("net") {
        start -= 1;
    }
    Some(token[start..end].to_string())
}

pub(crate) fn is_cjk(c: char) -> bool {
    matches!(
        c as u32,
        0x1100..=0x11ff
            | 0x3005..=0x3007
            | 0x3040..=0x30ff
            | 0x3130..=0x318f
            | 0x3400..=0x9fff
            | 0xac00..=0xd7af
            | 0xf900..=0xfaff
            | 0x20000..=0x323af
    )
}

fn is_katakana(c: char) -> bool {
    matches!(c as u32, 0x30a1..=0x30fa | 0x30fc)
}

/// Hiragana runs that only connect or end the words around them.
pub(crate) const JA_PARTICLES: &[&str] = &[
    "の",
    "を",
    "は",
    "が",
    "に",
    "で",
    "と",
    "も",
    "へ",
    "や",
    "な",
    "から",
    "まで",
    "より",
    "とは",
    "では",
    "には",
    "でも",
    "との",
    "への",
    "での",
    "からの",
    "として",
    "という",
    "について",
    "における",
    "に関する",
    "による",
    "によって",
    "です",
    "ですか",
    "でしょうか",
    "ます",
    "ますか",
    "ください",
    "する",
    "した",
    "して",
    "される",
    "できる",
    "ある",
    "いる",
    "こと",
];

/// Endings cut from a hiragana run that completes a word, longest first.
pub(crate) const JA_ENDINGS: &[&str] = &[
    "でしょうか",
    "ください",
    "について",
    "における",
    "ですか",
    "ますか",
    "とは",
    "には",
    "では",
    "から",
    "まで",
    "より",
    "です",
    "ます",
    "は",
    "が",
    "を",
    "に",
];

/// Particles attached to the end of a Korean word, longest first.
pub(crate) const KO_PARTICLES: &[&str] = &[
    "에서는",
    "으로는",
    "에서",
    "에게",
    "으로",
    "까지",
    "부터",
    "처럼",
    "보다",
    "이란",
    "은",
    "는",
    "이",
    "가",
    "을",
    "를",
    "의",
    "에",
    "로",
    "와",
    "과",
    "도",
    "만",
];

/// Question and filler words that say nothing about the topic.
pub(crate) const CJK_STOP_TERMS: &[&str] = &[
    "何",
    "誰",
    "なぜ",
    "どう",
    "どこ",
    "いつ",
    "教えて",
    "무엇",
    "무엇인가",
    "무엇인가요",
    "인가",
    "인가요",
    "입니까",
    "대해",
    "어떻게",
    "왜",
    "및",
    "또는",
    "그리고",
];

/// Names and abbreviations whose final "s" is not a plural.
const NOT_PLURAL: &[&str] = &[
    "alias",
    "analytics",
    "atlas",
    "aws",
    "bias",
    "canvas",
    "css",
    "dns",
    "gas",
    "https",
    "ios",
    "jenkins",
    "kubernetes",
    "lens",
    "macos",
    "mathematics",
    "news",
    "pandas",
    "physics",
    "postgres",
    "rails",
    "series",
    "tls",
    "windows",
];

/// Returns the singular of a regular lowercase English plural.
pub(crate) fn singular(word: &str) -> Option<String> {
    if word.len() < 4
        || !word.bytes().all(|b| b.is_ascii_lowercase())
        || NOT_PLURAL.contains(&word)
        || ["ss", "us", "is", "js"]
            .iter()
            .any(|ending| word.ends_with(ending))
    {
        return None;
    }
    if let Some(stem) = word.strip_suffix("ies")
        && stem.len() >= 3
    {
        return Some(format!("{stem}y"));
    }
    if !matches!(word, "caches" | "niches")
        && ["sses", "xes", "ches", "shes", "liases", "tuses"]
            .iter()
            .any(|ending| word.ends_with(ending))
    {
        return word.strip_suffix("es").map(str::to_owned);
    }
    word.strip_suffix('s').map(str::to_owned)
}

/// Whether the query asks for a formula, which Japanese also calls 公式.
pub(crate) fn asks_for_formula(lower: &str) -> bool {
    const SUBJECTS: &[&str] = &[
        "方程式",
        "関数",
        "面積",
        "体積",
        "積分",
        "微分",
        "定理",
        "数列",
        "行列式",
        "正弦",
        "余弦",
        "円周",
        "加速度",
        "導出",
        "証明",
        "解の",
    ];
    lower.contains("公式") && SUBJECTS.iter().any(|subject| lower.contains(subject))
}

/// Whether the query uses 公式 in its sense of "official".
pub(crate) fn mentions_official_ja(lower: &str) -> bool {
    const SITES: &[&str] = &[
        "サイト",
        "ページ",
        "ホームページ",
        "ウェブ",
        "hp",
        "ストア",
        "アカウント",
        "ドキュメント",
    ];
    lower.match_indices("公式").any(|(start, word)| {
        let rest = &lower[start + word.len()..];
        let names_site = SITES.iter().any(|site| rest.starts_with(site));
        match lower[..start].chars().next_back() {
            Some('非') => false,
            // "Xの公式" alone usually names a formula of X.
            Some('の') => names_site,
            _ => names_site || !asks_for_formula(lower),
        }
    })
}

/// Whether the query mentions プラン as a word, not inside "プランク".
pub(crate) fn mentions_plan_ja(lower: &str) -> bool {
    lower.match_indices("プラン").any(|(start, word)| {
        !lower[start + word.len()..]
            .chars()
            .next()
            .is_some_and(is_katakana)
    })
}

pub(crate) fn is_stopword(lower: &str) -> bool {
    const EN: &[&str] = &[
        "a", "an", "the", "and", "or", "but", "of", "to", "in", "on", "for", "with", "at", "by",
        "from", "as", "is", "are", "was", "were", "be", "been", "it", "its", "this", "that",
        "these", "those", "there", "here", "what", "why", "how", "who", "whom", "whose", "when",
        "where", "which", "do", "does", "did", "not", "no", "if", "then", "than", "so", "can",
        "could", "will", "would", "should", "may", "might", "must", "also", "into", "about",
        "over", "under", "you", "your", "we", "our", "they", "their", "he", "she", "i", "me", "my",
        "him", "us", "them", "all", "any", "both", "each", "more", "most", "other", "some", "only",
        "own", "same", "too", "very", "just", "up", "down", "out", "off", "per", "via",
    ];
    const JA: &[&str] = &[
        "の", "に", "は", "を", "が", "で", "と", "も", "から", "まで", "より", "や", "か", "ね",
        "よ", "わ", "ぞ", "さ", "て", "し", "た",
    ];
    const KO: &[&str] = &[
        "의", "에", "에서", "가", "이", "은", "는", "을", "를", "과", "와", "도", "로", "으로",
        "부터", "까지", "만",
    ];
    EN.contains(&lower) || JA.contains(&lower) || KO.contains(&lower)
}

/// Code / technical shape of a token: `::` paths, `fn()` calls, source-file
/// extensions, snake_case and camelCase identifiers.
fn is_code_token(original: &str, lower: &str) -> bool {
    if original.contains("::") || lower.ends_with("()") || file_extension(lower) {
        return true;
    }
    let letters = lower.chars().filter(|c| c.is_alphabetic()).count();
    if letters >= 3 && lower.contains('_') {
        return true;
    }
    let mut prev_lowercase = false;
    for c in original.chars() {
        if c.is_uppercase() && prev_lowercase {
            return true;
        }
        prev_lowercase = c.is_lowercase();
    }
    false
}

fn file_extension(lower: &str) -> bool {
    const EXTENSIONS: &[&str] = &[
        "rs", "py", "js", "ts", "jsx", "tsx", "go", "c", "h", "cpp", "hpp", "java", "rb", "php",
        "swift", "kt", "toml", "yaml", "yml", "json", "xml", "html", "htm", "css", "sh", "sql",
        "md",
    ];
    match lower.rsplit_once('.') {
        Some((_, ext)) => EXTENSIONS.contains(&ext),
        None => false,
    }
}

/// Domain-like token: a bare host (`docs.rs`), a URL, or a `site:` target.
fn is_domain_like(lower_token: &str) -> bool {
    // A numeric or one-letter final label is a version or an abbreviation.
    static DOMAIN_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^[a-z0-9][a-z0-9_-]*(\.[a-z0-9_-]+)*\.([a-z]{2,}|xn--[a-z0-9-]+)$")
            .expect("valid domain regex")
    });
    const PRODUCTS: &[&str] = &["asp.net", "ado.net", "vb.net", "ml.net", "socket.io"];
    if lower_token.contains("://")
        || lower_token.starts_with("www.")
        || lower_token.starts_with("site:")
    {
        return true;
    }
    let product = PRODUCTS.contains(&lower_token)
        || lower_token
            .rsplit_once('.')
            .is_some_and(|(_, suffix)| matches!(suffix, "js" | "ts" | "json" | "html" | "css"));
    !product && DOMAIN_RE.is_match(lower_token)
}

/// Dotted number such as `3.12` or `v1.2.3`.
fn is_version(lower: &str) -> bool {
    let number = lower.strip_prefix('v').unwrap_or(lower);
    number.starts_with(|c: char| c.is_ascii_digit())
        && number
            .split_once('.')
            .is_some_and(|(_, rest)| rest.starts_with(|c: char| c.is_ascii_digit()))
}

/// Entity-like token: a capitalized word (proper noun), a number, a domain,
/// or a code identifier.
fn is_entity_token(original: &str, lower: &str) -> bool {
    if let Some(first) = original.chars().next() {
        if first.is_ascii_uppercase() && original.chars().count() > 1 {
            return true;
        }
    }
    if !lower.is_empty() && lower.chars().all(|c| c.is_ascii_digit()) {
        return true;
    }
    is_domain_like(lower) || is_version(lower) || is_code_token(original, lower)
}

/// Importance of one term in 0.0..=1.0 plus whether it is entity-like.
fn term_weight(original: &str, lower: &str) -> (f64, bool) {
    if is_stopword(lower) {
        return (0.1, false);
    }
    let mut weight = 0.5f64;
    if is_code_token(original, lower) {
        weight += 0.2;
    }
    let entity = is_entity_token(original, lower);
    if entity {
        weight += 0.25;
    }
    let chars = lower.chars().count();
    if lower.chars().any(is_cjk) {
        if chars >= 2 {
            weight += 0.1;
        }
    } else if chars >= 4 {
        weight += 0.05;
    } else if chars == 1 {
        weight -= 0.2;
    }
    (weight.clamp(0.0, 1.0), entity)
}

/// Every standalone 4-digit run in 1900..=2100 ("2026", "2026年"), ignoring
/// digit runs glued to other digits ("covid19", "12026").
fn explicit_years(text: &str) -> Vec<u16> {
    let mut years = Vec::new();
    let mut run = String::new();
    let flush = |run: &mut String, years: &mut Vec<u16>| {
        if run.len() == 4 {
            if let Ok(year) = run.parse::<u32>() {
                if (1900..=2100).contains(&year) {
                    years.push(year as u16);
                }
            }
        }
        run.clear();
    };
    for c in text.chars() {
        if c.is_ascii_digit() {
            run.push(c);
        } else {
            flush(&mut run, &mut years);
        }
    }
    flush(&mut run, &mut years);
    years
}

/// Whether "current" means "present-day" rather than a flow or a program state.
fn current_means_now(tokens: &[String]) -> bool {
    const FLOWS: &[&str] = &[
        "ac",
        "alternating",
        "amp",
        "amps",
        "ampere",
        "amperes",
        "circuit",
        "dc",
        "density",
        "directory",
        "eddy",
        "electric",
        "electrical",
        "electricity",
        "element",
        "formula",
        "gulf",
        "induced",
        "ocean",
        "resistance",
        "resistor",
        "rip",
        "sensor",
        "thread",
        "transformer",
        "voltage",
        "wire",
    ];
    const TOPICS: &[&str] = &[
        "affairs",
        "ceo",
        "events",
        "news",
        "president",
        "price",
        "prices",
        "rate",
        "rates",
        "status",
        "version",
        "weather",
    ];
    if tokens.iter().any(|token| FLOWS.contains(&token.as_str())) {
        return false;
    }
    tokens.iter().enumerate().any(|(index, token)| {
        token == "current"
            && (index == 0
                || is_stopword(&tokens[index - 1])
                || tokens
                    .get(index + 1)
                    .is_some_and(|next| TOPICS.contains(&next.as_str())))
    })
}

/// Explicit or relative years, then recency words, else no requirement.
fn detect_freshness(lower: &str, lower_tokens: &[String]) -> Freshness {
    let current_year = chrono::Datelike::year(&chrono::Utc::now()) as u16;
    let mut years = explicit_years(lower);
    const THIS_YEAR: &[&str] = &["this year", "今年", "올해"];
    const LAST_YEAR: &[&str] = &["last year", "昨年", "작년"];
    const NEXT_YEAR: &[&str] = &["next year", "来年", "내년"];
    if THIS_YEAR.iter().any(|p| lower.contains(p)) {
        years.push(current_year);
    }
    if LAST_YEAR.iter().any(|p| lower.contains(p)) {
        years.push(current_year.saturating_sub(1));
    }
    if NEXT_YEAR.iter().any(|p| lower.contains(p)) {
        years.push(current_year.saturating_add(1));
    }
    // Several years ("2024 vs 2026"): the largest one is the freshest floor.
    if let Some(year) = years.iter().max() {
        return Freshness::Year(*year);
    }
    const RECENT_TOKENS: &[&str] = &[
        "latest",
        "recent",
        "recently",
        "today",
        "tonight",
        "breaking",
        "now",
        "currently",
    ];
    const RECENT_PHRASES: &[&str] = &[
        "this week",
        "this month",
        "just now",
        "right now",
        "今週",
        "今月",
        "最近",
        "新着",
        "最新",
        "現在",
        "今日",
        "昨日",
        "이번 주",
        "최근",
        "속보",
        "오늘",
        "어제",
    ];
    if lower_tokens
        .iter()
        .any(|token| RECENT_TOKENS.contains(&token.as_str()))
        || current_means_now(lower_tokens)
        || RECENT_PHRASES.iter().any(|p| lower.contains(p))
    {
        return Freshness::Recent;
    }
    Freshness::Any
}

/// Detects the Japanese/Korean word for "code" in its programming sense.
///
/// The bare word also ends postal, genetic, bar and power-cord compounds, so it
/// needs a programming compound or a language name next to it.
fn mentions_program_code(lower: &str) -> bool {
    const COMPOUNDS: &[&str] = &[
        "ソースコード",
        "サンプルコード",
        "プログラムコード",
        "ソース コード",
        "소스코드",
        "소스 코드",
        "샘플 코드",
        "예제 코드",
    ];
    const CODE_PREFIXES: &[&str] = &[
        "コード例",
        "コード補完",
        "コードレビュー",
        "コードベース",
        "コードを書",
        "コードの書",
        "코드 예제",
        "코드 리뷰",
        "코드리뷰",
        "코드 작성",
    ];
    // "c", "go" and "swift" are left out: they also name guitar chords, games
    // and bank codes.
    const LANGUAGES: &[&str] = &[
        "bash",
        "c#",
        "c++",
        "css",
        "golang",
        "html",
        "java",
        "javascript",
        "kotlin",
        "php",
        "python",
        "ruby",
        "rust",
        "shell",
        "sql",
        "typescript",
    ];
    if COMPOUNDS.iter().any(|compound| lower.contains(compound)) {
        return true;
    }
    if CODE_PREFIXES.iter().any(|prefix| {
        lower.match_indices(prefix).any(|(start, _)| {
            lower[..start]
                .chars()
                .next_back()
                .is_none_or(|character| !character.is_alphanumeric())
        })
    }) {
        return true;
    }
    // Japanese glues the language to the noun ("pythonコード"), so split on script.
    (lower.contains("コード") || lower.contains("코드"))
        && lower
            .split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '+' | '#')))
            .any(|word| LANGUAGES.contains(&word))
}

/// Score each intent from lexical signals and pick the winner with its score;
/// ties resolve in the declaration order below, informational is the zero-score
/// default.
fn classify_intent(
    lower: &str,
    lower_tokens: &[String],
    has_code: bool,
    freshness: Freshness,
) -> (SearchIntent, u8) {
    const NEWS_TOKENS: &[&str] = &[
        "news",
        "breaking",
        "headline",
        "headlines",
        "bulletin",
        "press",
    ];
    const NEWS_SUBSTRINGS: &[&str] = &["ニュース", "速報", "報道", "뉴스", "속보"];
    const CODE_TOKENS_EN: &[&str] = &[
        "error",
        "errors",
        "exception",
        "exceptions",
        "traceback",
        "bug",
        "bugs",
        "fix",
        "fixes",
        "patch",
        "debug",
        "debugging",
        "compile",
        "compiler",
        "compiling",
        "implementation",
        "implement",
        "source",
        "code",
        "api",
        "sdk",
        "crate",
        "library",
        "module",
        "function",
        "method",
        "panic",
        "segfault",
        "crash",
        "syntax",
        "lint",
    ];
    const CODE_SUBSTRINGS_JA_KO: &[&str] = &[
        "エラー",
        "例外",
        "バグ",
        "コンパイル",
        "トレースバック",
        "実装",
        "関数",
        "クラス",
        "버그",
        "에러",
        "구현",
        "예외",
        "컴파일",
        "함수",
    ];
    const QUESTION_STARTERS: &[&str] = &[
        "what",
        "why",
        "how",
        "who",
        "whom",
        "whose",
        "when",
        "where",
        "which",
        "define",
        "explain",
        "meaning",
        "difference",
    ];
    const QUESTION_SUBSTRINGS: &[&str] = &[
        "とは",
        "って何",
        "ってなに",
        "何ですか",
        "ですか",
        "でしょうか",
        "いつ",
        "どこ",
        "誰が",
        "なぜ",
        "どうやって",
        "무엇인가",
        "뭐야",
        "정의",
        "인가요",
        "언제",
        "어디",
        "누가",
        "왜",
        "어떻게",
        "meaning of",
        "difference between",
    ];
    const NAV_TOKENS: &[&str] = &[
        "login",
        "homepage",
        "website",
        "official",
        "download",
        "ダウンロード",
        "公式サイト",
        "ホームページ",
        "ログイン",
        "로그인",
        "다운로드",
    ];

    let token_in = |list: &[&str]| lower_tokens.iter().any(|t| list.contains(&t.as_str()));
    let contains = |list: &[&str]| list.iter().any(|p| lower.contains(p));

    let mut news = 0u8;
    if token_in(NEWS_TOKENS) || contains(NEWS_SUBSTRINGS) {
        news += 2;
    }
    // Recency words alone nudge towards news ("latest rust release").
    if freshness == Freshness::Recent {
        news += 1;
    }

    let mut code = 0u8;
    // Count English code words (capped): "fix a borrow error" beats a lone "how".
    let code_hits = lower_tokens
        .iter()
        .filter(|t| CODE_TOKENS_EN.contains(&t.as_str()))
        .count();
    code += 2 * code_hits.min(2) as u8;
    if contains(CODE_SUBSTRINGS_JA_KO) || mentions_program_code(lower) {
        code += 2;
    }
    if has_code {
        code += 2;
    }

    let mut factual = 0u8;
    if lower_tokens
        .first()
        .is_some_and(|t| QUESTION_STARTERS.contains(&t.as_str()))
    {
        factual += 3;
    } else if lower_tokens.iter().skip(1).any(|t| {
        matches!(
            t.as_str(),
            "what" | "why" | "how" | "who" | "when" | "where" | "which"
        )
    }) {
        factual += 2;
    }
    if lower.contains('?') || lower.contains('？') {
        factual += 1;
    }
    if contains(QUESTION_SUBSTRINGS) {
        factual += 3;
    }

    let mut navigational = 0u8;
    if lower_tokens.iter().any(|t| is_domain_like(t)) {
        navigational += 2;
    }
    if token_in(NAV_TOKENS) {
        navigational += 2;
    }
    if lower_tokens.first().is_some_and(|t| t.starts_with("site:")) {
        navigational += 2;
    }

    let scored = [
        (SearchIntent::News, news),
        (SearchIntent::CodeTechnical, code),
        (SearchIntent::Factual, factual),
        (SearchIntent::Navigational, navigational),
    ];
    let mut best = SearchIntent::Informational;
    let mut best_score = 0u8;
    for (intent, score) in scored {
        if score > best_score {
            best = intent;
            best_score = score;
        }
    }
    (best, best_score)
}

// Strictly PRC-simplified characters absent from Japanese JIS X 0208/0213
// (retaining `么` from the baseline set for phrases like "为什么").
const SIMPLIFIED_ZH_CHARS: &str = concat!(
    "这们说为还过进对问现产经动么样让给吗",
    "优库语编发页电视频图书习华东车马风龙飞长门间时实统软计设录览资讯户标选择测试错误导载备维络终处块节传输协议认证权钥码锁链",
    "储盘驱显键译释调报监压缩归删创辑读查询检滤联务练预评损词义类识别仅层团头变办卖员场尔岁岛带应张强归怀态总恶战换摆晓暂术杀杂",
    "杨栋栏树桥樱欢汉汤济浓涨渐满滥灭灿炼烂热烦烧爱牵牺狮狱猎环疗疯睁砸稳穷竞篮签简紧纠红纤约级纪纯纲纳纵纷纸纹纺纽线组绅细织",
    "绍结绕绘绝继绩绪续绵综绿缀缘缚缝缴罗罚罢翘职聪肠胜脏脑脸腾舰艳艺苍苏药莲获营萧萨蓝虾蚁蚂虽裤见观规觉订讨训记讲许论访诉诗",
    "诚话诞该详请诸课谁谈谅谋谓谜谢谨谱贝贞负贡财责贤败货质贪购贯贱贴贵贷贸费贺贼贾贿赋赌赏赐赔赖赚赛赞赢趋躲轨军轩轻较辅辆辈",
    "辉辩农远违连迟逊递遗邓邮邻郑鉴针钉钙钟钢钦钩钮钱钻铁铃铅铆铜铝银销锋锡锦镁镇镜闪闭闲闷闸闹闻阀阁阅阵阶际陆陈险隐难雾顶项",
    "顺须顽顾顿颁颂领颇颈颗题额颜颠飘饥饭饮饰饱饼饵饿馆驴驶驻驼驾骂骄验鱼鲁鲜鲤鲸鸟鸡鸣鸭鸿鹅鹰齐齿龄龟卫诊护债润审币汇惩师奖",
    "毕业硕单乐专剧戏浇墙砖",
);

/// The language a query's script implies: Japanese kana/CJK, Korean hangul,
/// or English for everything else. Used when neither the request nor the UI
/// chose a language.
pub(crate) fn query_language(query: &str) -> &'static str {
    let has_kana = query
        .chars()
        .any(|c| matches!(c as u32, 0x3040..=0x30ff | 0xff61..=0xff9f));
    let has_simplified_zh = !has_kana && query.chars().any(|c| SIMPLIFIED_ZH_CHARS.contains(c));
    // 没 is also Japanese ("沈没"), so it needs a Chinese phrase around it.
    let has_simplified_zh = has_simplified_zh
        || (!has_kana && ["没有", "没什", "没关"].iter().any(|p| query.contains(p)));
    let has_hangul = query.chars().any(|c| {
        matches!(
            c as u32,
            0x1100..=0x11ff | 0x3130..=0x318f | 0xa960..=0xa97f | 0xac00..=0xd7af | 0xd7b0..=0xd7ff
        )
    });
    if has_simplified_zh {
        "zh"
    } else if has_kana {
        "ja"
    } else if has_hangul {
        "ko"
    } else if query.chars().any(|c| {
        matches!(
            c as u32,
            0x3400..=0x4dbf | 0x4e00..=0x9fff | 0xf900..=0xfaff | 0x20000..=0x323af
        )
    }) {
        "ja"
    } else {
        "en"
    }
}

/// A request language value normalised like a `:lang` code, or `None`
/// when the value is not a language code (and not `auto` or `all`; upstream
/// accepts `all` as "every language").
pub(crate) fn language_code_value(value: &str) -> Option<String> {
    let lowered = value.trim().to_lowercase().replace('_', "-");
    if lowered == "auto" || lowered == "all" {
        return Some(lowered);
    }
    let normalized = normalise_locale(&lowered);
    if locales::LOCALES
        .iter()
        .any(|locale| locale.id.eq_ignore_ascii_case(&normalized))
    {
        return Some(normalized);
    }
    None
}

fn normalise_locale(value: &str) -> String {
    let parts: Vec<&str> = value.split('-').collect();
    if parts.len() == 2 {
        format!("{}-{}", parts[0].to_lowercase(), parts[1].to_uppercase())
    } else {
        value.to_lowercase()
    }
}

fn bang_language_code(value: &str) -> Option<String> {
    language_code_value(value)
        .or_else(|| is_valid_language_code(value).then(|| normalise_locale(value)))
}

fn is_valid_language_code(value: &str) -> bool {
    let mut parts = value.split('-');
    match (parts.next(), parts.next(), parts.next()) {
        (Some(language), None, None) => {
            (2..=3).contains(&language.len()) && language.chars().all(|c| c.is_ascii_alphabetic())
        }
        (Some(language), Some(region), None) => {
            (2..=3).contains(&language.len())
                && language.chars().all(|c| c.is_ascii_alphabetic())
                && (2..=4).contains(&region.len())
                && region.chars().all(|c| c.is_ascii_alphabetic())
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn local_index_bangs_are_explicit_sources_without_remote_engines() {
        for source in ["local_index", "wikipedia_index", "local_references"] {
            let query = super::Query::parse(
                &format!("!{source} rust ownership"),
                &crate::engine::EngineRegistry::default(),
                &[],
            );
            assert!(query.specific);
            assert_eq!(query.engine_ref_names(), [source]);
            assert_eq!(query.query_text(), "rust ownership");
        }
    }

    #[test]
    fn a_japanese_query_searches_in_japanese_unless_a_locale_was_asked_for() {
        let mut query = Query::parse("気象庁 天気予報", &registry(), &[]);
        query.locale = "en".into();
        query.follow_query_script(false);
        assert_eq!(query.locale, "ja");

        let mut query = Query::parse("weather forecast", &registry(), &[]);
        query.locale = "en".into();
        query.follow_query_script(false);
        assert_eq!(query.locale, "en");

        let mut query = Query::parse("気象庁", &registry(), &[]);
        query.locale = "en-US".into();
        query.follow_query_script(true);
        assert_eq!(query.locale, "en-US");
    }

    #[test]
    fn a_korean_query_searches_in_korean() {
        let mut query = Query::parse("서울 날씨 예보", &registry(), &[]);
        query.locale = "en".into();
        query.follow_query_script(false);
        assert_eq!(query.locale, "ko");
        assert_eq!(query.engine_language(), "ko");

        // Hangul jamo and compatibility jamo count too, not only syllables.
        assert_eq!(query_language("한글"), "ko");
        assert_eq!(query_language("한국어"), "ko");
        assert_eq!(query_language("rust async"), "en");
        assert_eq!(query_language("気象庁"), "ja");
    }

    use super::*;
    use crate::engine::EngineRegistry;
    use crate::settings::Settings;

    fn registry() -> EngineRegistry {
        EngineRegistry::from_settings(&Settings::defaults()).expect("default registry")
    }

    #[test]
    fn plain_query_has_no_special_parts() {
        let query = Query::parse("rust async runtime", &registry(), &[]);
        assert_eq!(query.query_text(), "rust async runtime");
        assert!(query.query_parts.is_empty());
        assert!(!query.specific);
        assert_eq!(query.full_query(), "rust async runtime");
    }

    #[test]
    fn engine_bang_selects_engine() {
        let query = Query::parse("!wikipedia rust", &registry(), &[]);
        assert_eq!(query.query_text(), "rust");
        assert_eq!(query.engine_ref_names(), vec!["wikipedia".to_string()]);
        assert!(query.specific);
    }

    #[test]
    fn shortcut_bang_selects_engine() {
        let query = Query::parse("!wp async rust", &registry(), &[]);
        assert_eq!(query.engine_ref_names(), vec!["wikipedia".to_string()]);
    }

    #[test]
    fn category_bang_expands_to_engines() {
        let query = Query::parse("!images cats", &registry(), &[]);
        assert!(query.engine_refs.len() > 1);
        assert!(
            query
                .engine_refs
                .iter()
                .all(|reference| reference.category.as_deref() == Some("images"))
        );
        assert_eq!(query.selected_categories(), vec!["images".to_string()]);
    }

    #[test]
    fn disabled_engines_are_skipped_in_category_bangs() {
        let disabled = vec!["bing images".to_string()];
        let query = Query::parse("!images cats", &registry(), &disabled);
        assert!(
            !query
                .engine_ref_names()
                .contains(&"bing images".to_string())
        );
    }

    #[test]
    fn language_bang_accepts_code_and_name() {
        let query = Query::parse(":ja 猫", &registry(), &[]);
        assert_eq!(query.languages, vec!["ja".to_string()]);
        // A language name matches the language and its region variant, exactly
        // like upstream's LanguageParser.
        let query = Query::parse(":japanese 猫", &registry(), &[]);
        assert_eq!(query.languages[0], "ja");
        assert!(query.languages.contains(&"ja-JP".to_string()));
        let query = Query::parse(":en-us test", &registry(), &[]);
        assert_eq!(query.languages, vec!["en-US".to_string()]);
    }

    #[test]
    fn language_parameter_sets_the_engine_language() {
        let mut query = Query::parse("rust async", &registry(), &[]);
        query.apply_language_param("fr").expect("valid code");
        assert_eq!(query.languages, vec!["fr".to_string()]);
        assert_eq!(query.engine_language(), "fr");
    }

    #[test]
    fn language_all_means_every_language() {
        let mut query = Query::parse("rust", &EngineRegistry::default(), &[]);
        assert!(query.apply_language_param("all").is_ok());
        assert_eq!(query.languages, vec!["all".to_string()]);
        // Where one language is needed, it follows the query like "auto".
        assert_eq!(query.engine_language(), "en");
        let mut japanese = Query::parse("富士山", &EngineRegistry::default(), &[]);
        japanese.apply_language_param("ALL").unwrap();
        assert_eq!(japanese.engine_language(), "ja");
        assert!(query.apply_language_param("nonsense").is_ok()); // already chosen
        let mut fresh = Query::parse("rust", &EngineRegistry::default(), &[]);
        assert!(fresh.apply_language_param("nonsense").is_err());
    }

    #[test]
    fn language_parameter_is_normalised() {
        let mut query = Query::parse("rust", &registry(), &[]);
        query.apply_language_param("en-us").expect("valid code");
        assert_eq!(query.languages, vec!["en-US".to_string()]);
        let mut query = Query::parse("rust", &registry(), &[]);
        query.apply_language_param(" auto ").expect("auto is valid");
        assert_eq!(query.languages, vec!["auto".to_string()]);
    }

    #[test]
    fn auto_language_keeps_query_detection_and_overrides_preferences() {
        let mut query = Query::parse("日本語のエラー", &registry(), &[]);
        query.locale = "en".into();
        query.apply_language_param("auto").unwrap();
        query.apply_language_preference("fr");
        assert_eq!(query.engine_language(), "ja");
        let mut query = Query::parse(":auto 日本語", &registry(), &[]);
        query.locale = "en".into();
        assert_eq!(query.engine_language(), "ja");
    }

    #[test]
    fn language_bang_wins_over_the_parameter() {
        let mut query = Query::parse(":ja 猫", &registry(), &[]);
        query
            .apply_language_param("fr")
            .expect("bang wins, no error");
        assert_eq!(query.languages, vec!["ja".to_string()]);
    }

    #[test]
    fn invalid_language_parameter_is_rejected() {
        let mut query = Query::parse("rust", &registry(), &[]);
        assert!(query.apply_language_param("not-a-language").is_err());
        assert!(query.apply_language_param("xyz").is_err());
        assert!(query.apply_language_param("zz-ZZ").is_err());
        assert!(query.languages.is_empty());
        // An empty parameter counts as absent.
        query.apply_language_param("").expect("empty is ignored");
        assert!(query.languages.is_empty());
    }

    #[test]
    fn language_preference_is_the_last_resort() {
        let mut query = Query::parse("rust", &registry(), &[]);
        query.apply_language_preference("ja");
        assert_eq!(query.languages, vec!["ja".to_string()]);
        // A bang already chose: the preference changes nothing.
        let mut query = Query::parse(":fr chat", &registry(), &[]);
        query.apply_language_preference("ja");
        assert_eq!(query.languages, vec!["fr".to_string()]);
        // `auto` and junk never enter the language list.
        let mut query = Query::parse("rust", &registry(), &[]);
        query.apply_language_preference("auto");
        query.apply_language_preference("not-a-language");
        assert!(query.languages.is_empty());
    }

    #[test]
    fn time_ranges_are_convertible() {
        assert_eq!(TimeRange::seconds(Some(TimeRange::Day)), Some(86_400));
        assert_eq!(TimeRange::seconds(None), None);
        let since = TimeRange::since(Some(TimeRange::Week)).expect("a date");
        assert!(since < chrono::Utc::now());
        assert!((chrono::Utc::now() - since).num_days() >= 6);
    }

    #[test]
    fn timeout_bang_uses_seconds_below_100() {
        let query = Query::parse("rust <3", &registry(), &[]);
        assert_eq!(query.timeout_limit, Some(3.0));
        let query = Query::parse("rust <850", &registry(), &[]);
        assert_eq!(query.timeout_limit, Some(0.85));
    }

    #[test]
    fn double_bang_redirects_to_first_result() {
        let query = Query::parse("!! rust", &registry(), &[]);
        assert!(query.redirect_to_first_result);
    }

    #[test]
    fn external_bang_is_recognised() {
        let query = Query::parse("!!w cats", &registry(), &[]);
        assert_eq!(query.external_bang.as_deref(), Some("w"));
    }

    #[test]
    fn autocomplete_lists_bangs_and_languages() {
        let query = Query::parse("!wikip", &registry(), &[]);
        assert!(query.autocomplete_list.contains(&"!wikipedia".to_string()));
        // ":jap" is a valid language code, so it is parsed instead of being
        // autocompleted; ":engl" is not.
        let query = Query::parse(":engl", &registry(), &[]);
        assert!(query.autocomplete_list.contains(&":english".to_string()));
    }

    #[test]
    fn unknown_bang_stays_a_search_term() {
        let query = Query::parse("!nosuchengine rust", &registry(), &[]);
        assert!(query.engine_refs.is_empty());
        assert_eq!(query.query_text(), "!nosuchengine rust");
    }

    // ----- query understanding (roadmap 5.2) -----

    fn understand(text: &str) -> QueryUnderstanding {
        QueryUnderstanding::analyze(text)
    }

    #[test]
    fn concept_aliases_are_unique() {
        let mut seen = std::collections::HashSet::new();
        for group in CONCEPTS.iter().chain(TECH_CONCEPTS) {
            for &alias in *group {
                assert!(seen.insert(alias), "duplicate alias: {alias}");
            }
        }
    }

    #[test]
    fn technical_concepts_bridge_japanese_and_korean() {
        for (english, japanese, korean) in [
            ("quantization", "量子化", "양자화"),
            ("lazy", "遅延評価", "지연 평가"),
            ("concurrency", "並列処理", "동시성"),
            ("typesetting", "組版", "조판"),
            ("package", "パッケージ管理", "패키지"),
        ] {
            for term in [japanese, korean] {
                assert!(
                    understand(term)
                        .ranking_hints()
                        .aliases
                        .iter()
                        .any(|group| group.contains(&english)),
                    "{term}"
                );
            }
        }
    }

    #[test]
    fn technical_aliases_work_for_cjk_cross_lingual_queries() {
        for (english, japanese, korean) in [
            ("ownership", "所有権", "소유권"),
            ("borrowing", "借用", "빌림"),
            ("generics", "ジェネリクス", "제네릭"),
            ("concurrency", "並行処理", "동시성"),
            ("concurrent", "並行", "동시성"),
            ("scheduler", "スケジューラ", "스케줄러"),
            ("dependencies", "依存性注入", "의존성"),
            ("networking", "ネットワーク", "네트워크"),
            ("services", "サービス", "서비스"),
            ("manifest", "マニフェスト", "매니페스트"),
            ("containers", "コンテナ", "컨테이너"),
            ("deploy", "デプロイ", "배포"),
            ("querysets", "クエリセット", "쿼리셋"),
            ("broadcasting", "ブロードキャスト", "브로드캐스팅"),
            ("hooks", "フック", "훅"),
        ] {
            // Plain English queries avoid double-counting single terms in text_match.
            assert!(understand(english).ranking_hints().aliases.is_empty());
            for term in [japanese, korean] {
                let aliases = understand(term).ranking_hints().aliases;
                assert_eq!(aliases.len(), 1, "{term}");
                assert!(aliases[0].contains(&english), "{term}");
            }
        }
    }

    #[test]
    fn multilingual_concepts_are_bounded_and_do_not_rewrite_literals() {
        for text in [
            "AI",
            "Artificial intelligence",
            "人工知能とは？",
            "인공지능은",
        ] {
            let query = understand(text);
            assert_eq!(query.ranking_hints().aliases, [CONCEPTS[0]]);
            assert_eq!(query.normalized, text);
        }
        for text in [
            "email html",
            r#""artificial intelligence""#,
            "「人工知能」",
            "install -configuration",
            "docs NOT install",
            "docs OR install",
            "site:docs.example install",
            "!wiki AI",
            "AI::install()",
            "install_config",
        ] {
            assert_eq!(
                understand(text).ranking_hints(),
                RankingHints::default(),
                "{text}"
            );
        }
        let query = understand("AI ai ML llm GPU CPU installation");
        assert_eq!(query.ranking_hints().aliases, &CONCEPTS[..4]);
        assert_eq!(query.ranking_hints(), query.ranking_hints());
        assert_eq!(
            understand(&"ai ".repeat(200)).ranking_hints(),
            RankingHints::default()
        );
    }

    #[test]
    fn decomposition_requires_distinct_questions_and_drops_shared_subjects() {
        for (text, left, right) in [
            (
                "How to install Rust and how to update Rust?",
                "install",
                "update",
            ),
            (
                "What is latency? What is bandwidth?",
                "latency",
                "bandwidth",
            ),
            ("価格は？発売日は？", "価格", "発売日"),
            ("가격은? 출시일은?", "가격", "출시일"),
        ] {
            assert_eq!(
                understand(text).ranking_hints().questions,
                [vec![left], vec![right]],
                "{text}"
            );
        }
        for text in [
            "rock and roll",
            "How to buy bread and butter?",
            "What is Rust and why?",
            "What is latency? What is latency?",
            "https://example.org/?x=y",
            r#""What is latency? What is bandwidth?""#,
            "What is Rust? -what is cargo?",
            "価格と発売日は？",
            "What one? What two? What three? What four? What five?",
        ] {
            assert!(
                understand(text).ranking_hints().questions.is_empty(),
                "{text}"
            );
        }
    }

    fn weight_of(understanding: &QueryUnderstanding, term: &str) -> f64 {
        understanding
            .terms
            .iter()
            .find(|t| t.text == term)
            .unwrap_or_else(|| panic!("term {term} missing"))
            .weight
    }

    #[test]
    fn intent_defaults_to_informational() {
        let u = understand("rust async runtime");
        assert_eq!(u.intent, SearchIntent::Informational);
        assert_eq!(u.intent.as_str(), "informational");
        assert_eq!(u.language, "en");
    }

    #[test]
    fn intent_navigational_for_domains_and_site_words() {
        assert_eq!(understand("example.com").intent, SearchIntent::Navigational);
        assert_eq!(
            understand("www.rust-lang.org").intent,
            SearchIntent::Navigational
        );
        assert_eq!(
            understand("github ログイン").intent,
            SearchIntent::Navigational
        );
        assert_eq!(
            understand("site:doc.rust-lang.org async traits").intent,
            SearchIntent::Navigational
        );
    }

    #[test]
    fn intent_factual_for_questions() {
        assert_eq!(
            understand("what is ownership in rust").intent,
            SearchIntent::Factual
        );
        assert_eq!(understand("富士山とは").intent, SearchIntent::Factual);
        assert_eq!(
            understand("2026年に何があった？").intent,
            SearchIntent::Factual
        );
        assert_eq!(
            understand("price of bitcoin?").intent,
            SearchIntent::Factual
        );
    }

    #[test]
    fn intent_code_technical_for_code_signals() {
        assert_eq!(
            understand("rust コンパイルエラー の 直し方").intent,
            SearchIntent::CodeTechnical
        );
        assert_eq!(
            understand("tokio::runtime panics on drop").intent,
            SearchIntent::CodeTechnical
        );
        assert_eq!(
            understand("parseJson is not a function").intent,
            SearchIntent::CodeTechnical
        );
        // A how-to question with code words stays technical, not factual.
        assert_eq!(
            understand("how to fix a borrow error in rust").intent,
            SearchIntent::CodeTechnical
        );
        assert_eq!(
            understand("main.rs does not compile").intent,
            SearchIntent::CodeTechnical
        );
    }

    #[test]
    fn intent_news_for_news_and_recency_signals() {
        assert_eq!(
            understand("breaking news about rust").intent,
            SearchIntent::News
        );
        assert_eq!(understand("最新ニュース").intent, SearchIntent::News);
        // No news word, but a recency word nudges towards news.
        assert_eq!(understand("latest rust release").intent, SearchIntent::News);
        assert_eq!(understand("오늘 속보").intent, SearchIntent::News);
    }

    #[test]
    fn intent_confidence_separates_explicit_signals_from_weak_hints() {
        for (text, confidence) in [
            ("rust async runtime", 0),
            ("latest rust release", 1),
            ("price of bitcoin?", 1),
            ("breaking waves", 3),
            ("what is gravity", 3),
            ("コンパイルエラー", 2),
            ("example.com", 2),
        ] {
            let u = understand(text);
            assert_eq!(u.intent_confidence, confidence, "{text}");
            assert_eq!(u.has_strong_intent(), confidence >= 2, "{text}");
        }
    }

    #[test]
    fn cjk_code_needs_a_programming_context() {
        for text in [
            "遺伝コード",
            "郵便コード",
            "郵便コード例",
            "バーコード",
            "バーコード生成",
            "電源コード",
            "QRコード",
            "QRコード例",
            "コードレス掃除機",
            "ギター コード",
            "SWIFTコード",
            "pokemon go 招待コード",
            "世界レコード",
            "우편 코드",
            "바코드",
            "바코드 예제",
            "유전 코드",
        ] {
            let u = understand(text);
            assert_eq!(u.intent, SearchIntent::Informational, "{text}");
            assert_eq!(u.intent_confidence, 0, "{text}");
        }
        for text in [
            "コンパイルエラー",
            "ソースコード",
            "ソース コード",
            "コード例",
            "コードの書き方",
            "エラーコード",
            "pythonコード",
            "c++ コード",
            "소스 코드",
            "코드리뷰",
            "rust 코드",
        ] {
            let u = understand(text);
            assert_eq!(u.intent, SearchIntent::CodeTechnical, "{text}");
            assert!(u.has_strong_intent(), "{text}");
        }
    }

    #[test]
    fn understanding_round_trips_and_accepts_records_without_confidence() {
        let u = understand("rust 2026 release news");
        let mut value = serde_json::to_value(&u).unwrap();
        assert_eq!(value["intent"], "news");
        assert_eq!(value["freshness"]["year"], 2026);
        assert_eq!(
            serde_json::from_value::<QueryUnderstanding>(value.clone()).unwrap(),
            u
        );
        value.as_object_mut().unwrap().remove("intent_confidence");
        let old: QueryUnderstanding = serde_json::from_value(value).unwrap();
        assert_eq!(old.intent_confidence, 0);
    }

    #[test]
    fn ambiguous_new_does_not_imply_recency() {
        for text in ["new york hotels", "New Zealand flights"] {
            let u = understand(text);
            assert_eq!(u.freshness, Freshness::Any);
            assert_eq!(u.intent, SearchIntent::Informational);
        }
        assert_eq!(
            understand("new york hotels today").freshness,
            Freshness::Recent
        );
    }

    #[test]
    fn freshness_any_without_signals() {
        let u = understand("rust async runtime");
        assert_eq!(u.freshness, Freshness::Any);
        assert!(!u.freshness.is_time_sensitive());
        assert_eq!(u.freshness.min_year(), None);
        assert_eq!(u.freshness.suggested_time_range(), None);
    }

    #[test]
    fn freshness_explicit_year_wins_and_uses_the_largest() {
        let u = understand("rust 2026");
        assert_eq!(u.freshness, Freshness::Year(2026));
        assert_eq!(u.freshness.min_year(), Some(2026));
        assert!(u.freshness.is_time_sensitive());
        // An explicit year has no fixed window; filtering stays engine-side.
        assert_eq!(u.freshness.suggested_time_range(), None);
        assert_eq!(
            understand("2024年と2026年の比較").freshness,
            Freshness::Year(2026)
        );
        // Years inside words are not years.
        assert_eq!(understand("covid19 pandemic").freshness, Freshness::Any);
    }

    #[test]
    fn freshness_recency_words_in_three_languages() {
        for text in [
            "latest rust release",
            "rust today",
            "recently published papers",
            "今日の天気",
            "最新情報",
            "이번 주 소식",
        ] {
            assert_eq!(
                understand(text).freshness,
                Freshness::Recent,
                "text: {text}"
            );
        }
        let u = understand("latest news");
        assert_eq!(u.freshness.suggested_time_range(), Some(TimeRange::Week));
        assert!(u.freshness.is_time_sensitive());
        assert_eq!(u.freshness.min_year(), None);
    }

    #[test]
    fn freshness_relative_years_resolve_against_the_clock() {
        let year = chrono::Datelike::year(&chrono::Utc::now()) as u16;
        assert_eq!(
            understand("this year in rust").freshness,
            Freshness::Year(year)
        );
        assert_eq!(
            understand("last year in review").freshness,
            Freshness::Year(year - 1)
        );
        assert_eq!(understand("今年の出来事").freshness, Freshness::Year(year));
        assert_eq!(understand("작년 회고").freshness, Freshness::Year(year - 1));
    }

    #[test]
    fn normalization_collapses_whitespace_and_terms_are_lowercased() {
        let u = understand("  Rust   Async\tRuntime  ");
        assert_eq!(u.normalized, "Rust Async Runtime");
        let texts: Vec<&str> = u.terms.iter().map(|t| t.text.as_str()).collect();
        assert_eq!(texts, ["rust", "async", "runtime"]);
    }

    #[test]
    fn stopwords_rank_below_content_terms() {
        let u = understand("the what of rust");
        assert!((weight_of(&u, "the") - 0.1).abs() < 1e-9);
        assert!(weight_of(&u, "the") < weight_of(&u, "rust"));
        assert!(weight_of(&u, "what") < weight_of(&u, "rust"));
        assert!(!u.terms.iter().any(|t| t.is_entity && t.text == "the"));
    }

    #[test]
    fn quoted_code_preserves_intent_and_entity_order() {
        let u = understand(r#"Tokio "std::io" example.com "Tokio""#);
        assert_eq!(u.intent, SearchIntent::CodeTechnical);
        assert_eq!(u.entities, ["tokio", "std::io", "example.com"]);
        assert_eq!(
            u.terms.iter().map(|t| t.text.as_str()).collect::<Vec<_>>(),
            ["tokio", "std::io", "example.com", "tokio"]
        );
        assert_eq!(
            understand(r#""parseJson()""#).intent,
            SearchIntent::CodeTechnical
        );
    }

    #[test]
    fn quoted_phrases_are_top_weight_entities() {
        let u = understand("rust \"borrow checker\" rules");
        let phrase = u
            .terms
            .iter()
            .find(|t| t.text == "borrow checker")
            .expect("phrase term");
        assert!(phrase.is_entity);
        assert!((phrase.weight - 0.9).abs() < 1e-9);
        assert!(u.entities.contains(&"borrow checker".to_string()));
        // An unterminated quote stays ordinary text.
        let u = understand("rust \"borrow checker");
        assert!(!u.entities.contains(&"borrow checker".to_string()));
    }

    #[test]
    fn entity_like_tokens_are_extracted_in_order() {
        let u = understand("Tokio parse_json example.com 404 released");
        assert_eq!(u.entities, ["tokio", "parse_json", "example.com", "404"]);
        assert!(weight_of(&u, "tokio") > weight_of(&u, "released"));
        assert!(weight_of(&u, "parse_json") > weight_of(&u, "released"));
        assert!(weight_of(&u, "404") > weight_of(&u, "released"));
        assert!(u.terms.iter().all(|t| (0.0..=1.0).contains(&t.weight)));
    }

    #[test]
    fn cjk_terms_get_a_bonus_and_the_script_language_is_detected() {
        let u = understand("気象庁 の 天気予報");
        assert_eq!(u.language, "ja");
        assert!(weight_of(&u, "天気予報") > weight_of(&u, "の"));
        assert_eq!(understand("서울 날씨 예보").language, "ko");
        assert_eq!(understand("rust async").language, "en");
    }

    #[test]
    fn important_terms_are_sorted_by_weight_descending() {
        let u = understand("the rust \"tokio runtime\" error");
        let top = u.important_terms(0.5);
        assert_eq!(top[0], "tokio runtime");
        assert!(top.contains(&"error"));
        assert!(top.contains(&"rust"));
        assert!(!top.contains(&"the"));
    }

    #[test]
    fn understanding_ignores_bangs_languages_and_timeouts() {
        let query = Query::parse("!wikipedia :ja rust エラー <3", &registry(), &[]);
        // Existing parsing is untouched.
        assert_eq!(query.query_text(), "rust エラー");
        assert_eq!(query.languages, vec!["ja".to_string()]);
        assert_eq!(query.timeout_limit, Some(3.0));
        assert_eq!(query.engine_ref_names(), vec!["wikipedia".to_string()]);
        // The understanding only ever sees the search terms.
        let u = query.understanding();
        assert_eq!(u.normalized, "rust エラー");
        assert_eq!(u.intent, SearchIntent::CodeTechnical);
        assert_eq!(u.language, "ja");
        let texts: Vec<&str> = u.terms.iter().map(|t| t.text.as_str()).collect();
        assert_eq!(texts, ["rust", "エラー"]);

        let query = Query::parse("!!w cats", &registry(), &[]);
        assert_eq!(query.understanding().normalized, "cats");
        let query = Query::parse("!nosuchengine rust", &registry(), &[]);
        assert_eq!(query.understanding().normalized, "!nosuchengine rust");
        let query = Query::parse("rust async", &registry(), &[]).with_query("tokio");
        assert_eq!(query.understanding().normalized, "tokio");
    }

    #[test]
    fn understanding_of_an_empty_query_is_inert() {
        let query = Query::parse("", &EngineRegistry::default(), &[]);
        let u = query.understanding();
        assert_eq!(u.normalized, "");
        assert!(u.terms.is_empty());
        assert!(u.entities.is_empty());
        assert_eq!(u.intent, SearchIntent::Informational);
        assert_eq!(u.freshness, Freshness::Any);
        assert_eq!(u.language, "en");
    }

    #[test]
    fn query_language_distinguishes_simplified_chinese_without_breaking_japanese() {
        assert_eq!(query_language("气象厅"), "ja");
        assert_eq!(query_language("気象庁"), "ja");
        assert_eq!(query_language("什么是向量检索"), "zh");
        assert_eq!(query_language("为什么需要索引"), "zh");
        assert_eq!(query_language("数据库 索引 优化"), "zh");
        assert_eq!(query_language("编程语言 教程"), "zh");
        assert_eq!(query_language("これは何ですか"), "ja");
        assert_eq!(query_language("한국어 검색"), "ko");
        for query in [
            "東京大学 図書館",
            "沈没船 引揚",
            "確定申告 必要書類",
            "気象庁 天気予報",
        ] {
            assert_eq!(query_language(query), "ja", "{query}");
        }
    }

    #[test]
    fn ranking_hints_allow_benign_name_punctuation_and_reject_operators() {
        let next = Query::parse("Next.js 料金", &EngineRegistry::default(), &[]);
        assert!(!next.understanding().ranking_hints().aliases.is_empty());
        let egov = Query::parse("e-gov 料金", &EngineRegistry::default(), &[]);
        assert!(!egov.understanding().ranking_hints().aliases.is_empty());
        let cpp = Query::parse("C++ 料金", &EngineRegistry::default(), &[]);
        assert!(!cpp.understanding().ranking_hints().aliases.is_empty());

        let negated = Query::parse("pricing -stripe", &EngineRegistry::default(), &[]);
        assert!(negated.understanding().ranking_hints().aliases.is_empty());
        let scoped = Query::parse("site:stripe.com pricing", &EngineRegistry::default(), &[]);
        assert!(scoped.understanding().ranking_hints().aliases.is_empty());
    }

    #[test]
    fn factual_intent_detects_japanese_korean_and_mid_sentence_questions() {
        for q in [
            "Rustはいつ登場しましたか",
            "tokio는 언제 출시되었나요",
            "in 2024 who won the award",
        ] {
            let query = Query::parse(q, &EngineRegistry::default(), &[]);
            assert_eq!(
                query.understanding().intent,
                SearchIntent::Factual,
                "query={q}"
            );
        }
    }

    #[test]
    fn regression_shared_kanji_do_not_make_a_query_chinese() {
        for query in ["沈没船 引揚", "没収 手続", "埋没 林 富山"] {
            assert_eq!(query_language(query), "ja", "{query}");
        }
        for query in ["有没有向量数据库", "这是什么", "没关系 意思"] {
            assert_eq!(query_language(query), "zh", "{query}");
        }
        assert_eq!(query_language("京都大学 한국어"), "ko");
        assert_eq!(query_language("한국어 とは"), "ja");
    }

    #[test]
    fn regression_versions_and_abbreviations_are_not_domains() {
        for query in [
            "python 3.12 features",
            "tools e.g. ripgrep",
            "v1.2.3 changelog",
            "next.js routing",
            "asp.net routing",
            "meeting at 9 a.m. tokyo",
        ] {
            assert_ne!(
                understand(query).intent,
                SearchIntent::Navigational,
                "{query}"
            );
        }
        for query in [
            "example.com",
            "crates.io",
            "https://a.test/x",
            "site:docs.rs tokio",
            "例え xn--r8jz45g.jp",
        ] {
            assert_eq!(
                understand(query).intent,
                SearchIntent::Navigational,
                "{query}"
            );
        }
        assert!(
            understand("python 3.12")
                .entities
                .contains(&"3.12".to_string())
        );
    }

    #[test]
    fn regression_electric_current_is_not_news() {
        for query in [
            "electric current formula",
            "alternating current",
            "current density equation",
            "linux print current directory",
        ] {
            let u = understand(query);
            assert_eq!(u.freshness, Freshness::Any, "{query}");
            assert_ne!(u.intent, SearchIntent::News, "{query}");
        }
        for query in [
            "current events",
            "who is the current president",
            "tokyo current weather",
        ] {
            assert_eq!(understand(query).freshness, Freshness::Recent, "{query}");
        }
    }

    #[test]
    fn names_with_symbols_survive_token_cleaning() {
        let texts = |query: &str| -> Vec<String> {
            understand(query)
                .terms
                .into_iter()
                .map(|t| t.text)
                .collect()
        };
        assert_eq!(texts("(C++) C# .NET, end."), ["c++", "c#", ".net", "end"]);
        assert_eq!(texts("rust! #tag"), ["rust", "tag"]);
    }

    #[test]
    fn plurals_fold_without_touching_names() {
        for (plural, one) in [
            ("queries", "query"),
            ("classes", "class"),
            ("branches", "branch"),
            ("caches", "cache"),
            ("indexes", "index"),
            ("databases", "database"),
            ("traits", "trait"),
        ] {
            assert_eq!(singular(plural).as_deref(), Some(one));
        }
        for word in [
            "kubernetes",
            "redis",
            "class",
            "status",
            "nextjs",
            "css",
            "rust",
            "c++s",
        ] {
            assert_eq!(singular(word), None, "{word}");
        }
    }

    #[test]
    fn concepts_are_found_next_to_japanese_particles() {
        assert!(contains_concept("aiとは", "ai"));
        assert!(!contains_concept("email", "ai"));
    }
}
