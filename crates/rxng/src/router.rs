//! Pure-function query classifier, tiered engine router, and second-query generator.

use crate::types::{EngineId, FreshnessSupport, QueryCategory, SearchRequest, TimeRange};
use crate::words::Words;

const TECH_WORDS: &[&str] = &[
    "algorithm", "android", "ansible", "apache", "api", "astro", "async", "asyncio", "aws",
    "azure", "bash", "benchmark", "bun", "c#", "c++", "cargo", "clang", "cli", "cloudflare",
    "compiler", "cors", "crate", "css", "cuda", "curl", "deno", "django", "dns", "docker",
    "dockerfile", "docs", "dom", "electron", "emacs", "exception", "ffmpeg", "flutter", "gcc",
    "gcp", "git", "github", "gitlab", "glibc", "go", "golang", "goroutine", "graphql", "grpc",
    "helm", "html", "http", "http2", "http3", "https", "ide", "ios", "java", "javascript", "js",
    "json", "jwt", "k8s", "kernel", "kotlin", "kubectl", "kubernetes", "lambda", "laravel",
    "linker", "linux", "llm", "llvm", "mcp", "mongodb", "mutex", "mysql", "neovim", "next.js",
    "nextjs", "nginx", "node.js", "nodejs", "npm", "numpy", "oauth", "pandas", "php", "pip",
    "pnpm", "postgres", "postgresql", "python", "pytorch", "rails", "react", "redis", "regex",
    "ruby", "runtime", "rust", "rustc", "scala", "sdk", "segfault", "shell", "sql", "sqlite",
    "ssl", "stacktrace", "svelte", "swift", "systemd", "tailwind", "tauri", "tcp", "tensorflow",
    "terraform", "tls", "tokio", "toml", "ts", "typescript", "udp", "useeffect", "usestate",
    "venv", "vim", "vite", "vue", "wasm", "webassembly", "webpack", "websocket", "xml", "yaml",
    "yarn", "zig", "zsh",
];

const ACADEMIC_WORDS: &[&str] = &[
    "ablation", "alphafold", "arxiv", "biomedical", "citation", "crispr", "cvpr", "dissertation",
    "doi", "emnlp", "empirical", "genome", "iclr", "icml", "ieee", "journal", "literature",
    "meta-analysis", "microbiome", "neurips", "paper", "papers", "perovskite", "preprint",
    "proceedings", "proof", "springer", "superconductivity", "survey", "theorem", "tokamak",
];

const ACADEMIC_DOMAIN_WORDS: &[&str] = &[
    "ablation", "abstract", "algorithm", "alphafold", "arxiv", "biology", "biomedical",
    "citation", "clinical", "conference", "crispr", "cvpr", "dataset", "deep", "dissertation",
    "distributed", "dna", "doi", "emnlp", "empirical", "genetics", "genome", "iclr", "icml",
    "ieee", "inference", "journal", "learning", "literature", "machine", "mathematics",
    "meta-analysis", "microbiome", "molecular", "nature", "neural", "neurips", "optimization",
    "paper", "papers", "perovskite", "physics", "preprint", "proceedings", "proof", "protein",
    "quantum", "reinforcement", "rna", "science", "springer", "statistics", "superconductivity",
    "survey", "systems", "theorem", "tokamak", "training",
];

const NON_ACADEMIC_CUES: &[&str] = &["error", "fix", "how", "install", "what", "why"];

const DOCS_WORDS: &[&str] = &["docs", "documentation", "manual", "reference"];

const LEGAL_JA: &[&str] = &[
    "法令", "法律", "条文", "憲法", "民法", "刑法", "会社法", "基準法", "施行令", "施行規則",
    "政令", "省令", "著作権法", "保護法",
];

const ACADEMIC_JA: &[&str] = &["論文", "査読", "学会", "先行研究"];

const NEWS_JA: &[&str] = &[
    "ニュース", "最新", "速報", "今年", "令和8", "令和7", "2026", "2025", "選挙", "株価", "決算",
    "地震",
];

const NEWS_WORDS_EN: &[&str] = &[
    "2025", "2026", "breaking", "election", "latest", "news", "recent", "today",
];

const RUST_WORDS: &[&str] = &["cargo", "crate", "crates", "rust", "rustc", "tauri", "tokio"];

const HN_WORDS: &[&str] = &[
    "ai",
    "architecture",
    "benchmark",
    "benchmarks",
    "compiler",
    "database",
    "design",
    "distributed",
    "kernel",
    "linux",
    "llm",
    "performance",
    "release",
    "security",
    "system",
    "systems",
    "trend",
    "trends",
    "vs",
];

const HN_JA: &[&str] = &[
    "アーキテクチャ",
    "比較",
    "設計",
    "動向",
    "仕組み",
    "パフォーマンス",
];

#[derive(Debug, Clone)]
pub struct RoutePlan {
    pub category: QueryCategory,
    pub is_japanese: bool,
    pub primary: Vec<EngineId>,
    pub fallback: Vec<EngineId>,
}

pub fn contains_japanese(s: &str) -> bool {
    s.chars().any(|c| {
        let cp = c as u32;
        (0x3040..=0x309F).contains(&cp)
            || (0x30A0..=0x30FF).contains(&cp)
            || (0x4E00..=0x9FFF).contains(&cp)
            || (0xFF66..=0xFF9D).contains(&cp)
    })
}

fn has_word_in(sorted_list: &[&str], query: &str) -> bool {
    let bytes = query.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    while i <= bytes.len() {
        let in_word = i < bytes.len()
            && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'+' | b'#' | b'-' | b'.'));
        if in_word {
            i += 1;
            continue;
        }
        if i > start {
            let word = &query[start..i].trim_end_matches(['.', '-']);
            if !word.is_empty() && word.len() <= 24 {
                let lower = word.to_ascii_lowercase();
                if sorted_list.binary_search(&lower.as_str()).is_ok() {
                    return true;
                }
            }
        }
        i += 1;
        start = i;
    }
    false
}

pub fn looks_technical(query: &str) -> bool {
    if ["::", "->", "--", "std.", "()"]
        .iter()
        .any(|m| query.contains(m))
    {
        return true;
    }
    has_word_in(TECH_WORDS, query)
}

pub fn looks_academic(query: &str) -> bool {
    if ACADEMIC_JA.iter().any(|w| query.contains(w)) {
        return true;
    }
    if has_word_in(ACADEMIC_WORDS, query) {
        return true;
    }
    looks_academic_multiword(query)
}

fn looks_academic_multiword(query: &str) -> bool {
    if contains_japanese(query) || query.trim_end().ends_with('?') {
        return false;
    }
    let bytes = query.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    let mut total_words = 0usize;
    let mut domain_hits: Vec<usize> = Vec::new();
    while i <= bytes.len() {
        let in_word = i < bytes.len()
            && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'+' | b'#' | b'-' | b'.'));
        if in_word {
            i += 1;
            continue;
        }
        if i > start {
            let word = query[start..i].trim_end_matches(['.', '-']);
            if !word.is_empty() {
                total_words += 1;
                if word.len() <= 24 {
                    let lower = word.to_ascii_lowercase();
                    if NON_ACADEMIC_CUES.binary_search(&lower.as_str()).is_ok() {
                        return false;
                    }
                    if let Ok(idx) = ACADEMIC_DOMAIN_WORDS.binary_search(&lower.as_str())
                        && !domain_hits.contains(&idx)
                    {
                        domain_hits.push(idx);
                    }
                }
            }
        }
        i += 1;
        start = i;
    }
    total_words >= 6 && domain_hits.len() >= 2
}

pub fn looks_legal_ja(query: &str) -> bool {
    LEGAL_JA.iter().any(|w| query.contains(w))
}

fn looks_news_ja(query: &str) -> bool {
    NEWS_JA.iter().any(|w| query.contains(w))
}

fn looks_news_en(query: &str) -> bool {
    has_word_in(NEWS_WORDS_EN, query)
}

fn looks_rust_cue(query: &str) -> bool {
    has_word_in(RUST_WORDS, query)
}

const WEB_DEV_WORDS: &[&str] = &[
    "aria", "browser", "cors", "css", "dom", "ecmascript", "fetch", "flexbox", "grid", "html",
    "http", "http2", "http3", "https", "javascript", "js", "mdn", "next.js", "nextjs", "react",
    "subgrid", "svelte", "svg", "tailwind", "ts", "typescript", "vue", "wasm", "web",
    "webassembly", "websocket",
];

fn looks_web_dev_cue(query: &str) -> bool {
    has_word_in(WEB_DEV_WORDS, query)
}

fn looks_arch_trend_cue(query: &str) -> bool {
    HN_JA.iter().any(|w| query.contains(w)) || has_word_in(HN_WORDS, query)
}

fn push_unique(list: &mut Vec<EngineId>, engine: EngineId) {
    if !list.contains(&engine) {
        list.push(engine);
    }
}

pub fn has_site_operator(query: &str) -> bool {
    query.contains("site:")
}

pub fn plan(req: &SearchRequest) -> RoutePlan {
    let is_ja = match req.language.as_deref() {
        Some(lang) if !lang.is_empty() && lang != "auto" && lang != "all" => {
            lang.to_ascii_lowercase().starts_with("ja")
        }
        _ => contains_japanese(&req.query),
    };

    let category = if !req.include_domains.is_empty() || has_site_operator(&req.query) {
        QueryCategory::DomainScoped
    } else if looks_academic(&req.query) {
        QueryCategory::Academic
    } else if looks_technical(&req.query) {
        QueryCategory::Tech
    } else if is_ja {
        QueryCategory::JaGeneral
    } else {
        QueryCategory::EnGeneral
    };

    if !req.engines.is_empty() {
        return RoutePlan {
            category,
            is_japanese: is_ja,
            primary: req.engines.clone(),
            fallback: Vec::new(),
        };
    }

    let (mut primary, mut fallback) = match category {
        QueryCategory::JaGeneral => {
            let mut p = vec![
                EngineId::YahooJp,
                EngineId::Brave,
                EngineId::DocCatalog,
                EngineId::Wikipedia,
            ];
            if looks_legal_ja(&req.query) {
                push_unique(&mut p, EngineId::EgovLaws);
            }
            if looks_news_ja(&req.query) {
                push_unique(&mut p, EngineId::GoogleNews);
            }
            let mut f = vec![
                EngineId::Bing,
                EngineId::Startpage,
                EngineId::Ddg,
                EngineId::Mwmbl,
            ];
            if !p.contains(&EngineId::GoogleNews) {
                f.push(EngineId::GoogleNews);
            }
            (p, f)
        }
        QueryCategory::EnGeneral => {
            let mut p = vec![
                EngineId::YahooJp,
                EngineId::Brave,
                EngineId::Wikipedia,
                EngineId::DocCatalog,
            ];
            if looks_news_en(&req.query) {
                push_unique(&mut p, EngineId::GoogleNews);
            }
            let mut f = vec![
                EngineId::Bing,
                EngineId::Startpage,
                EngineId::Ddg,
                EngineId::Mwmbl,
            ];
            if !p.contains(&EngineId::GoogleNews) {
                f.push(EngineId::GoogleNews);
            }
            (p, f)
        }
        QueryCategory::Tech => {
            let mut p = vec![
                EngineId::YahooJp,
                EngineId::Brave,
                EngineId::DocCatalog,
                EngineId::StackExchange,
                EngineId::Github,
            ];
            if looks_web_dev_cue(&req.query) {
                push_unique(&mut p, EngineId::Mdn);
            }
            if is_ja {
                push_unique(&mut p, EngineId::Zenn);
            }
            if looks_rust_cue(&req.query) {
                push_unique(&mut p, EngineId::CratesIo);
            }
            if looks_arch_trend_cue(&req.query) {
                push_unique(&mut p, EngineId::HackerNews);
            }
            let mut f = Vec::new();
            for cand in [
                EngineId::Bing,
                EngineId::Startpage,
                EngineId::Ddg,
                EngineId::Mwmbl,
                EngineId::Qiita,
                EngineId::Mdn,
                EngineId::HackerNews,
                EngineId::Wikipedia,
            ] {
                if !p.contains(&cand) {
                    f.push(cand);
                }
            }
            (p, f)
        }
        QueryCategory::Academic => (
            vec![
                EngineId::YahooJp,
                EngineId::Brave,
                EngineId::Wikipedia,
                EngineId::Arxiv,
                EngineId::OpenAlex,
                EngineId::EuropePmc,
                EngineId::Dblp,
            ],
            vec![
                EngineId::Bing,
                EngineId::Startpage,
                EngineId::Ddg,
                EngineId::SemanticScholar,
                EngineId::Mwmbl,
            ],
        ),
        QueryCategory::DomainScoped => (
            vec![EngineId::YahooJp, EngineId::Brave],
            vec![
                EngineId::Bing,
                EngineId::Startpage,
                EngineId::Ddg,
                EngineId::GoogleNews,
                EngineId::Mwmbl,
            ],
        ),
    };

    if req.time_range != TimeRange::Any {
        primary.retain(|e| e.freshness() != FreshnessSupport::Unsupported);
        fallback.retain(|e| e.freshness() != FreshnessSupport::Unsupported);
        if category != QueryCategory::Academic && !primary.contains(&EngineId::GoogleNews) {
            fallback.retain(|e| *e != EngineId::GoogleNews);
            primary.push(EngineId::GoogleNews);
        }
    }

    RoutePlan {
        category,
        is_japanese: is_ja,
        primary,
        fallback,
    }
}

/// Generates an optional second query for Yahoo! JAPAN (documentation boost or long-query shortening).
pub fn second_query(
    req: &SearchRequest,
    category: QueryCategory,
    brave_is_asked: bool,
) -> Option<String> {
    if !req.second_query || !req.engines.is_empty() || category == QueryCategory::DomainScoped {
        return None;
    }
    let words = Words::of(&req.query);
    if words.is_long() {
        return (!brave_is_asked).then(|| words.key_query());
    }
    if category != QueryCategory::Tech || req.time_range != TimeRange::Any {
        return None;
    }
    if req.query.contains("ドキュメント") || req.query.contains("公式") {
        return None;
    }
    if has_word_in(DOCS_WORDS, &req.query) {
        return None;
    }
    let suffix = if contains_japanese(&req.query) {
        " 公式ドキュメント"
    } else {
        " documentation"
    };
    Some(format!("{}{}", req.query, suffix))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(query: &str) -> SearchRequest {
        SearchRequest {
            query: query.to_owned(),
            ..SearchRequest::default()
        }
    }

    #[test]
    fn tech_routing_combines_web_docs_qa_and_verticals() {
        let p_rust = plan(&req("cargo tokio async runtime benchmark"));
        assert_eq!(p_rust.category, QueryCategory::Tech);
        for eng in [
            EngineId::YahooJp,
            EngineId::Brave,
            EngineId::DocCatalog,
            EngineId::StackExchange,
            EngineId::Github,
            EngineId::CratesIo,
            EngineId::HackerNews,
        ] {
            assert!(p_rust.primary.contains(&eng), "missing {eng:?}");
        }
        assert!(!p_rust.primary.contains(&EngineId::Mdn));

        let p_web = plan(&req("css subgrid layout"));
        assert!(p_web.primary.contains(&EngineId::Mdn));

        let p_ja = plan(&req("Rustのエラー設計"));
        assert_eq!(p_ja.category, QueryCategory::Tech);
        assert!(p_ja.is_japanese);
        assert!(p_ja.primary.contains(&EngineId::Zenn));
        assert!(p_ja.primary.contains(&EngineId::StackExchange));
        assert!(p_ja.primary.contains(&EngineId::Github));
    }

    #[test]
    fn ja_and_en_general_add_multi_engine_and_cue_sources() {
        let p_ja = plan(&req("日本の世界遺産一覧"));
        assert_eq!(p_ja.category, QueryCategory::JaGeneral);
        assert!(p_ja.primary.contains(&EngineId::YahooJp));
        assert!(p_ja.primary.contains(&EngineId::Brave));
        assert!(p_ja.primary.contains(&EngineId::Wikipedia));
        assert!(p_ja.primary.contains(&EngineId::DocCatalog));

        let p_legal = plan(&req("著作権法 条文 引用"));
        assert!(p_legal.primary.contains(&EngineId::EgovLaws));

        let p_ja_news = plan(&req("令和8 予算 最新ニュース"));
        assert!(p_ja_news.primary.contains(&EngineId::GoogleNews));

        let p_en_news = plan(&req("latest solar eclipse news today"));
        assert_eq!(p_en_news.category, QueryCategory::EnGeneral);
        assert!(p_en_news.primary.contains(&EngineId::YahooJp));
        assert!(p_en_news.primary.contains(&EngineId::Brave));
        assert!(p_en_news.primary.contains(&EngineId::GoogleNews));
    }

    #[test]
    fn academic_routing_covers_papers_biomed_cs_and_encyclopedia() {
        for q in ["transformer attention paper arxiv", "日本語 論文 査読"] {
            let p = plan(&req(q));
            assert_eq!(p.category, QueryCategory::Academic);
            for eng in [
                EngineId::YahooJp,
                EngineId::Brave,
                EngineId::Wikipedia,
                EngineId::Arxiv,
                EngineId::OpenAlex,
                EngineId::EuropePmc,
                EngineId::Dblp,
            ] {
                assert!(p.primary.contains(&eng), "missing {eng:?} for {q}");
            }
        }
    }

    #[test]
    fn multiword_academic_heuristic_and_sorted_tables() {
        let p_acad = plan(&req("protein structure prediction using deep neural networks"));
        assert_eq!(p_acad.category, QueryCategory::Academic);

        let p_dist = plan(&req("scalable distributed systems consensus protocol under partitions"));
        assert_eq!(p_dist.category, QueryCategory::Academic);

        // Question / troubleshooting phrasing must not hijack to Academic.
        let p_fix = plan(&req("how to fix deep learning cuda training error"));
        assert_eq!(p_fix.category, QueryCategory::Tech);

        let p_what = plan(&req("what is machine learning and neural network training"));
        assert_ne!(p_what.category, QueryCategory::Academic);

        let tables: &[(&str, &[&str])] = &[
            ("TECH_WORDS", TECH_WORDS),
            ("ACADEMIC_WORDS", ACADEMIC_WORDS),
            ("ACADEMIC_DOMAIN_WORDS", ACADEMIC_DOMAIN_WORDS),
            ("NON_ACADEMIC_CUES", NON_ACADEMIC_CUES),
            ("DOCS_WORDS", DOCS_WORDS),
            ("NEWS_WORDS_EN", NEWS_WORDS_EN),
            ("RUST_WORDS", RUST_WORDS),
            ("HN_WORDS", HN_WORDS),
            ("WEB_DEV_WORDS", WEB_DEV_WORDS),
        ];
        for (name, table) in tables {
            for pair in table.windows(2) {
                assert!(pair[0] < pair[1], "{name} not strictly sorted: {:?}", pair);
            }
        }
    }
}
