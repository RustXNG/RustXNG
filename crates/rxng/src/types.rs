//! Core domain types for engines, routing, typed failures, and ranked results.

#![allow(dead_code)]

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EngineId {
    YahooJp,
    Brave,
    Startpage,
    Ddg,
    Bing,
    Google,
    GoogleNews,
    Mwmbl,
    Mojeek,
    Marginalia,
    DocCatalog,
    Mdn,
    Zenn,
    Qiita,
    StackExchange,
    Github,
    HackerNews,
    CratesIo,
    Arxiv,
    OpenAlex,
    EuropePmc,
    Dblp,
    SemanticScholar,
    Wikipedia,
    EgovLaws,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FreshnessSupport {
    Native,
    ByDate,
    Unsupported,
}

impl EngineId {
    pub const ALL: &'static [EngineId] = &[
        Self::YahooJp,
        Self::Brave,
        Self::Startpage,
        Self::Ddg,
        Self::Bing,
        Self::Google,
        Self::GoogleNews,
        Self::Mwmbl,
        Self::Mojeek,
        Self::Marginalia,
        Self::DocCatalog,
        Self::Mdn,
        Self::Zenn,
        Self::Qiita,
        Self::StackExchange,
        Self::Github,
        Self::HackerNews,
        Self::CratesIo,
        Self::Arxiv,
        Self::OpenAlex,
        Self::EuropePmc,
        Self::Dblp,
        Self::SemanticScholar,
        Self::Wikipedia,
        Self::EgovLaws,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::YahooJp => "yahoo_jp",
            Self::Brave => "brave",
            Self::Startpage => "startpage",
            Self::Ddg => "ddg",
            Self::Bing => "bing",
            Self::Google => "google",
            Self::GoogleNews => "google_news",
            Self::Mwmbl => "mwmbl",
            Self::Mojeek => "mojeek",
            Self::Marginalia => "marginalia",
            Self::DocCatalog => "doc_catalog",
            Self::Mdn => "mdn",
            Self::Zenn => "zenn",
            Self::Qiita => "qiita",
            Self::StackExchange => "stackexchange",
            Self::Github => "github",
            Self::HackerNews => "hackernews",
            Self::CratesIo => "crates_io",
            Self::Arxiv => "arxiv",
            Self::OpenAlex => "openalex",
            Self::EuropePmc => "europepmc",
            Self::Dblp => "dblp",
            Self::SemanticScholar => "semantic_scholar",
            Self::Wikipedia => "wikipedia",
            Self::EgovLaws => "egov_laws",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        let lower = s.trim().to_ascii_lowercase();
        match lower.as_str() {
            "yahoo_jp" | "yahoo_japan" | "yahoo" | "yj" => Some(Self::YahooJp),
            "brave" => Some(Self::Brave),
            "startpage" | "sp" => Some(Self::Startpage),
            "ddg" | "duckduckgo" => Some(Self::Ddg),
            "bing" => Some(Self::Bing),
            "google" => Some(Self::Google),
            "google_news" | "gnews" | "news" => Some(Self::GoogleNews),
            "mwmbl" => Some(Self::Mwmbl),
            "mojeek" => Some(Self::Mojeek),
            "marginalia" => Some(Self::Marginalia),
            "doc_catalog" | "docs" | "catalog" => Some(Self::DocCatalog),
            "mdn" => Some(Self::Mdn),
            "zenn" => Some(Self::Zenn),
            "qiita" => Some(Self::Qiita),
            "stackexchange" | "stackoverflow" | "so" => Some(Self::StackExchange),
            "github" | "gh" => Some(Self::Github),
            "hackernews" | "hn" => Some(Self::HackerNews),
            "crates_io" | "crates.io" | "crates" => Some(Self::CratesIo),
            "arxiv" => Some(Self::Arxiv),
            "openalex" => Some(Self::OpenAlex),
            "europepmc" | "epmc" => Some(Self::EuropePmc),
            "dblp" => Some(Self::Dblp),
            "semantic_scholar" | "s2" => Some(Self::SemanticScholar),
            "wikipedia" | "wiki" => Some(Self::Wikipedia),
            "egov_laws" | "egov" => Some(Self::EgovLaws),
            _ => None,
        }
    }

    pub fn category_str(self) -> &'static str {
        match self {
            Self::YahooJp
            | Self::Brave
            | Self::Startpage
            | Self::Ddg
            | Self::Bing
            | Self::Google
            | Self::Mwmbl
            | Self::Mojeek
            | Self::Marginalia => "general",
            Self::GoogleNews => "news",
            Self::DocCatalog
            | Self::Mdn
            | Self::Zenn
            | Self::Qiita
            | Self::StackExchange
            | Self::Github
            | Self::HackerNews
            | Self::CratesIo => "it",
            Self::Arxiv | Self::OpenAlex | Self::EuropePmc | Self::Dblp | Self::SemanticScholar => {
                "science"
            }
            Self::Wikipedia | Self::EgovLaws => "reference",
        }
    }

    pub fn searches_web(self) -> bool {
        matches!(
            self,
            Self::YahooJp
                | Self::Brave
                | Self::Startpage
                | Self::Ddg
                | Self::Bing
                | Self::Google
                | Self::Mojeek
        )
    }

    pub fn uses_browser_identity(self) -> bool {
        matches!(
            self,
            Self::YahooJp
                | Self::Brave
                | Self::Startpage
                | Self::Ddg
                | Self::Bing
                | Self::Google
                | Self::GoogleNews
                | Self::Mojeek
        )
    }

    pub fn supports_site_op(self) -> bool {
        matches!(
            self,
            Self::YahooJp | Self::Brave | Self::Startpage | Self::Ddg | Self::Bing | Self::Google
        )
    }

    pub fn freshness(self) -> FreshnessSupport {
        match self {
            Self::YahooJp
            | Self::Brave
            | Self::Startpage
            | Self::Ddg
            | Self::Google
            | Self::GoogleNews => FreshnessSupport::Native,
            Self::Arxiv
            | Self::OpenAlex
            | Self::EuropePmc
            | Self::Zenn
            | Self::Qiita
            | Self::HackerNews
            | Self::SemanticScholar => FreshnessSupport::ByDate,
            _ => FreshnessSupport::Unsupported,
        }
    }

    pub fn weight(self) -> f64 {
        match self {
            Self::YahooJp | Self::Startpage | Self::Google | Self::Brave | Self::Ddg | Self::Bing => {
                1.0
            }
            Self::Arxiv | Self::OpenAlex | Self::EuropePmc | Self::Dblp | Self::SemanticScholar => {
                0.5
            }
            _ => 0.25,
        }
    }

    /// Guard policy: (min_spacing_ms, window_secs, window_max).
    pub fn guard_policy(self) -> (u32, u32, u32) {
        match self {
            Self::Google => (5_000, 60, 4),
            Self::Brave => (5_000, 60, 5),
            Self::GoogleNews | Self::Arxiv | Self::Mojeek | Self::Marginalia => (3_000, 0, 0),
            Self::Startpage => (2_000, 60, 3),
            Self::Ddg => (1_500, 0, 0),
            Self::Mwmbl | Self::Dblp | Self::CratesIo => (1_100, 0, 0),
            Self::Qiita => (1_000, 3600, 45),
            Self::Bing
            | Self::Wikipedia
            | Self::StackExchange
            | Self::OpenAlex
            | Self::EuropePmc
            | Self::SemanticScholar => (1_000, 0, 0),
            Self::Github | Self::Mdn | Self::Zenn | Self::HackerNews | Self::EgovLaws => {
                (500, 0, 0)
            }
            Self::YahooJp => (200, 10, 10),
            Self::DocCatalog => (0, 0, 0),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueryCategory {
    JaGeneral,
    EnGeneral,
    Tech,
    Academic,
    DomainScoped,
}

impl QueryCategory {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::JaGeneral => "ja_general",
            Self::EnGeneral => "en_general",
            Self::Tech => "tech",
            Self::Academic => "academic",
            Self::DomainScoped => "domain_scoped",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimeRange {
    Any,
    Day,
    Week,
    Month,
    Year,
}

impl TimeRange {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "" | "any" | "all" => Some(Self::Any),
            "day" | "d" | "1d" => Some(Self::Day),
            "week" | "w" | "7d" => Some(Self::Week),
            "month" | "m" | "30d" => Some(Self::Month),
            "year" | "y" | "1y" => Some(Self::Year),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Any => "any",
            Self::Day => "day",
            Self::Week => "week",
            Self::Month => "month",
            Self::Year => "year",
        }
    }

    pub fn max_age_secs(self) -> Option<i64> {
        match self {
            Self::Any => None,
            Self::Day => Some(86_400 * 2),
            Self::Week => Some(86_400 * 8),
            Self::Month => Some(86_400 * 32),
            Self::Year => Some(86_400 * 370),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputFormat {
    Json,
    Jsonl,
    Urls,
    Text,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EngineErrorKind {
    Blocked,
    RateLimited,
    ParserBroken,
    Empty,
    Timeout,
    Network,
    Cooldown,
    Unsupported,
}

impl EngineErrorKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Blocked => "blocked",
            Self::RateLimited => "rate_limited",
            Self::ParserBroken => "parser_broken",
            Self::Empty => "empty",
            Self::Timeout => "timeout",
            Self::Network => "network",
            Self::Cooldown => "cooldown",
            Self::Unsupported => "unsupported",
        }
    }
}

#[derive(Clone, Debug)]
pub struct RawResult {
    pub url: String,
    pub title: String,
    pub content: String,
    pub engine: EngineId,
    pub position: usize,
    pub published_date: Option<String>,
    pub host_hint: String,
    pub is_second_query: bool,
}

#[derive(Clone, Debug)]
pub struct EngineFailure {
    pub engine: EngineId,
    pub kind: EngineErrorKind,
    pub detail: String,
    pub http_status: i32,
    pub elapsed_ms: u32,
    pub retry_after_secs: u32,
}

#[derive(Clone, Debug)]
pub struct RankedResult {
    pub rank: usize,
    pub url: String,
    pub title: String,
    pub content: String,
    pub engine: EngineId,
    pub engines: Vec<EngineId>,
    pub positions: Vec<usize>,
    pub score: f64,
    pub category: &'static str,
    pub domain: String,
    pub published_date: Option<String>,
    pub relayed: bool,
}

#[derive(Clone, Debug)]
pub struct SearchRequest {
    pub query: String,
    pub max_results: usize,
    pub max_per_domain: usize,
    pub max_chars: usize,
    pub time_range: TimeRange,
    pub include_domains: Vec<String>,
    pub exclude_domains: Vec<String>,
    pub engines: Vec<EngineId>,
    pub language: Option<String>,
    pub second_query: bool,
    pub no_cache: bool,
    pub timeout_ms: u32,
    pub proxy: Option<String>,
    pub explain: bool,
}

impl Default for SearchRequest {
    fn default() -> Self {
        Self {
            query: String::new(),
            max_results: 10,
            max_per_domain: 2,
            max_chars: 0,
            time_range: TimeRange::Any,
            include_domains: Vec::new(),
            exclude_domains: Vec::new(),
            engines: Vec::new(),
            language: None,
            second_query: true,
            no_cache: false,
            timeout_ms: 10_000,
            proxy: None,
            explain: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct InstantAnswer {
    pub kind: &'static str,
    pub title: String,
    pub value: String,
    pub source: String,
    pub url: Option<String>,
}

#[derive(Clone, Debug)]
pub struct SearchReport {
    pub query: String,
    pub category: QueryCategory,
    pub elapsed_ms: u32,
    pub results: Vec<RankedResult>,
    pub engines_ok: Vec<EngineId>,
    pub failures: Vec<EngineFailure>,
    pub instant_answers: Vec<InstantAnswer>,
}
