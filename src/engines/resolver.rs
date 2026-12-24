//! Canonical pages of the identifiers a query names, resolved offline.
//!
//! "rfc 9110", "pep 8", "arxiv:2301.12345", "10.1038/nature12345",
//! "tokio-rs/tokio github" or "docs.rs serde" name an identifier whose
//! official page is known without any request. Only strict, unambiguous
//! matches resolve, so prose never produces a false positive.

// engine-id: resolver

use std::collections::HashSet;
use std::sync::{Arc, LazyLock};

use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};
use regex::Regex;

/// Characters that would act as URL delimiters or invalid path bytes in a DOI.
const DOI_PATH_ENCODE: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'#')
    .add(b'%')
    .add(b'<')
    .add(b'>')
    .add(b'?')
    .add(b'`')
    .add(b'{')
    .add(b'}');

use crate::engine::{
    Engine, EngineDefaults, EngineError, EngineItem, EngineMeta, EngineRequest, EngineResponse,
};
use crate::query::Query;
use crate::results::SearchResult;
use crate::settings::EngineConfig;

const DEFAULTS: EngineDefaults = EngineDefaults {
    categories: &["general", "it"],
    shortcut: "id",
    paging: false,
    time_range_support: false,
    safesearch: false,
    language_support: false,
    weight: 1.0,
    timeout: 2.0,
};

/// `rfc 9110`, `RFC-9110`, `rfc9110` (1-5 digits).
static RFC: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\brfc[- ]?(\d{1,5})").unwrap());
/// `pep 8`, `PEP-0008` (1-4 digits).
static PEP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\bpep[- ]?(\d{1,4})").unwrap());
/// arXiv ID `2301.12345` / `2301.12345v2`, optionally with an `arxiv:` prefix.
static ARXIV: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(?:\barxiv:)?\b(\d{4}\.\d{4,5}(?:v\d+)?)").unwrap());
/// A DOI `10.<registrant>/<suffix>`, optionally with a `doi:` prefix.
static DOI: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:doi:\s*)?\b10\.\d{4,9}/[A-Za-z0-9\-._~:/?#@!$&()*+,;=%]+").unwrap()
});
/// A whole-token GitHub `owner/repo` pair (owner: 1-39 chars, repo: 1-100).
static GITHUB_PAIR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^([A-Za-z0-9](?:[A-Za-z0-9-]{0,37}[A-Za-z0-9])?)/([A-Za-z0-9][A-Za-z0-9_.-]{0,99})$",
    )
    .unwrap()
});
/// `docs.rs <crate>` or `crate <name>` with strict crate-name syntax.
static CRATE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:docs\.rs|crate)\s+([A-Za-z0-9][A-Za-z0-9_-]{0,63})").unwrap()
});
/// `pkg.go.dev <host/path>`.
static GO_MODULE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\bpkg\.go\.dev\s+([A-Za-z0-9._~/-]+)").unwrap());

/// `owner/repo` pairs that are ordinary English, not repositories.
const COMMON_PAIRS: &[&str] = &[
    "and/or",
    "or/and",
    "yes/no",
    "no/yes",
    "ci/cd",
    "cd/ci",
    "i/o",
    "in/out",
    "out/in",
    "up/down",
    "down/up",
    "on/off",
    "off/on",
    "true/false",
    "false/true",
    "black/white",
    "white/black",
    "read/write",
    "write/read",
    "pro/con",
    "e.g/i.e",
];

/// English words that pass crate-name syntax but never name a crate after
/// the word "crate" in prose.
const CRATE_STOPWORDS: &[&str] = &[
    "a", "all", "am", "an", "and", "any", "are", "as", "at", "be", "been", "but", "by", "can",
    "could", "did", "do", "does", "find", "for", "from", "get", "give", "had", "has", "have", "he",
    "her", "him", "his", "how", "i", "if", "in", "into", "is", "it", "its", "know", "like", "make",
    "me", "my", "need", "no", "not", "of", "on", "or", "our", "please", "see", "she", "should",
    "show", "so", "some", "tell", "that", "the", "their", "them", "there", "these", "they", "this",
    "those", "think", "to", "us", "use", "using", "want", "was", "we", "what", "which", "who",
    "why", "will", "with", "would", "you", "your",
];

/// Whether the char before `at` glues the match to a larger token (word,
/// URL or path), which would make it a fragment rather than an identifier.
fn glued_before(text: &str, at: usize) -> bool {
    text[..at]
        .chars()
        .next_back()
        .is_some_and(|c| c.is_alphanumeric() || "/.:@-_~".contains(c))
}

/// Whether the char at `at` continues an identifier token.
fn glued_after(text: &str, at: usize, extra: &[char]) -> bool {
    text[at..]
        .chars()
        .next()
        .is_some_and(|c| c.is_alphanumeric() || extra.contains(&c))
}

/// Whether `text` mentions `word` as a standalone ASCII word (so "tokioのgithub"
/// counts but "githubusercontent" does not).
fn mentions(text: &str, word: &str) -> bool {
    let lower = text.to_lowercase();
    let mut from = 0;
    while let Some(offset) = lower[from..].find(word) {
        let start = from + offset;
        let end = start + word.len();
        let left_ok = lower[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_');
        let right_ok = lower[end..]
            .chars()
            .next()
            .is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_');
        if left_ok && right_ok {
            return true;
        }
        from = end;
    }
    false
}

/// A Go module path is host-like: a dotted first segment, then non-empty
/// segments of `[A-Za-z0-9._~-]`, joined by `/`.
fn valid_go_path(path: &str) -> bool {
    if !path.contains('/') || path.starts_with('/') || path.ends_with('/') {
        return false;
    }
    let mut segments = path.split('/');
    let host = segments.next().unwrap_or_default();
    host.contains('.')
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
        && segments.all(|segment| !segment.is_empty() && segment != "." && segment != "..")
}

type Hit = (usize, String, String, String);

fn push(
    hits: &mut Vec<Hit>,
    seen: &mut HashSet<String>,
    pos: usize,
    url: String,
    title: String,
    content: String,
) {
    // One result per canonical URL, in the order the query names them.
    if seen.insert(url.clone()) {
        hits.push((pos, url, title, content));
    }
}

/// Resolve every identifier the query names to its canonical page.
pub fn resolve_identifiers(query: &str) -> Vec<SearchResult> {
    let mut hits: Vec<Hit> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    for cap in RFC.captures_iter(query) {
        let m = cap.get(0).unwrap();
        if glued_before(query, m.start()) || glued_after(query, m.end(), &['-', '_']) {
            continue;
        }
        if !cap[1].bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(n) = cap[1].parse::<u32>() else {
            continue;
        };
        push(
            &mut hits,
            &mut seen,
            m.start(),
            format!("https://www.rfc-editor.org/rfc/rfc{n}"),
            format!("RFC {n}"),
            format!("The canonical RFC {n} document on rfc-editor.org."),
        );
    }

    for cap in PEP.captures_iter(query) {
        let m = cap.get(0).unwrap();
        if glued_before(query, m.start()) || glued_after(query, m.end(), &['-', '_']) {
            continue;
        }
        if !cap[1].bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(n) = cap[1].parse::<u32>() else {
            continue;
        };
        push(
            &mut hits,
            &mut seen,
            m.start(),
            format!("https://peps.python.org/pep-{n:04}/"),
            format!("PEP {n:04}"),
            format!("Python Enhancement Proposal {n} on peps.python.org."),
        );
    }

    for cap in ARXIV.captures_iter(query) {
        let m = cap.get(0).unwrap();
        if glued_before(query, m.start()) {
            continue;
        }
        // A trailing ".<digit>" would be a longer number, not an arXiv ID.
        let rest = &query[m.end()..];
        let next = rest.chars().next();
        if next.is_some_and(|c| c.is_alphanumeric())
            || (next == Some('.') && rest[1..].chars().next().is_some_and(|c| c.is_ascii_digit()))
        {
            continue;
        }
        let id = &cap[1];
        // Modern arXiv IDs encode YYMM.NNNN[N][vM], so month must be 01..=12.
        let Ok(month) = id[2..4].parse::<u8>() else {
            continue;
        };
        if !(1..=12).contains(&month) {
            continue;
        }
        push(
            &mut hits,
            &mut seen,
            m.start(),
            format!("https://arxiv.org/abs/{id}"),
            format!("arXiv:{id}"),
            format!("The arXiv abstract page of {id}."),
        );
    }

    for cap in DOI.captures_iter(query) {
        let m = cap.get(0).unwrap();
        if glued_before(query, m.start()) {
            continue;
        }
        let raw = m.as_str();
        // An optional "doi:" prefix is part of the match but not of the DOI.
        let body = raw
            .get(..4)
            .filter(|prefix| prefix.eq_ignore_ascii_case("doi:"))
            .map_or(raw, |_| raw[4..].trim_start());
        // Strip outer sentence punctuation while keeping balanced `)` inside valid DOIs.
        let mut doi = body.trim_end_matches(|c: char| ".,;:!?]}\"'`".contains(c));
        while doi.ends_with(')')
            && doi.bytes().filter(|&b| b == b')').count()
                > doi.bytes().filter(|&b| b == b'(').count()
        {
            doi = &doi[..doi.len() - 1];
            doi = doi.trim_end_matches(|c: char| ".,;:!?]}\"'`".contains(c));
        }
        let Some(slash) = doi.find('/') else { continue };
        if doi[slash + 1..].is_empty() {
            continue;
        }
        let encoded = utf8_percent_encode(doi, DOI_PATH_ENCODE).to_string();
        push(
            &mut hits,
            &mut seen,
            m.start(),
            format!("https://doi.org/{encoded}"),
            format!("DOI {doi}"),
            format!("The publication registered as {doi}, resolved via doi.org."),
        );
    }

    if mentions(query, "github") {
        let mut offset = 0;
        for token in query.split_whitespace() {
            let start = offset + query[offset..].find(token).unwrap_or(0);
            offset = start + token.len();
            let trimmed = token.trim_matches(|c: char| ".,;:!?()[]{}<>\"'".contains(c));
            let Some(cap) = GITHUB_PAIR.captures(trimmed) else {
                continue;
            };
            if COMMON_PAIRS.contains(&trimmed.to_lowercase().as_str()) {
                continue;
            }
            let (owner, repo) = (&cap[1], &cap[2]);
            push(
                &mut hits,
                &mut seen,
                start,
                format!("https://github.com/{owner}/{repo}"),
                format!("{owner}/{repo} on GitHub"),
                format!("The GitHub repository {owner}/{repo}."),
            );
        }
    }

    let mentions_rust = mentions(query, "rust");
    for cap in CRATE.captures_iter(query) {
        let m = cap.get(0).unwrap();
        if glued_before(query, m.start()) || glued_after(query, m.end(), &['-', '_']) {
            continue;
        }
        let name = &cap[1];
        if CRATE_STOPWORDS.contains(&name.to_lowercase().as_str()) {
            continue;
        }
        // Bare `crate <word>` needs a Rust signal or crate-like punctuation/digit
        // so phrases like "crate training" or "crate 2" never resolve to docs.rs.
        let is_docs_rs = m
            .as_str()
            .as_bytes()
            .get(..7)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"docs.rs"));
        let has_letter = name.bytes().any(|b| b.is_ascii_alphabetic());
        let looks_like_crate = has_letter
            && name
                .bytes()
                .any(|b| b == b'_' || b == b'-' || b.is_ascii_digit());
        if !is_docs_rs && !mentions_rust && !looks_like_crate {
            continue;
        }
        push(
            &mut hits,
            &mut seen,
            m.start(),
            format!("https://docs.rs/{name}"),
            format!("crate {name} on docs.rs"),
            format!("Documentation of the Rust crate {name} on docs.rs."),
        );
    }

    for cap in GO_MODULE.captures_iter(query) {
        let m = cap.get(0).unwrap();
        if glued_before(query, m.start()) {
            continue;
        }
        let path = cap[1].trim_end_matches(|c: char| ".,;:!?".contains(c));
        if !valid_go_path(path) {
            continue;
        }
        push(
            &mut hits,
            &mut seen,
            m.start(),
            format!("https://pkg.go.dev/{path}"),
            format!("{path} on pkg.go.dev"),
            format!("Documentation of the Go module {path} on pkg.go.dev."),
        );
    }

    hits.sort_by_key(|(pos, ..)| *pos);
    hits.into_iter()
        .map(|(_, url, title, content)| SearchResult::new(url, title).with_content(content))
        .collect()
}

/// The built-in canonical identifier resolver.
pub struct Resolver {
    meta: EngineMeta,
}

impl Resolver {
    pub fn from_config(config: &EngineConfig) -> Result<Arc<Self>, String> {
        Ok(Arc::new(Self {
            meta: EngineMeta::from_config(config, DEFAULTS),
        }))
    }
}

impl Engine for Resolver {
    fn meta(&self) -> &EngineMeta {
        &self.meta
    }

    fn build_request(&self, _query: &Query, _pageno: u32) -> Result<EngineRequest, EngineError> {
        Err(EngineError::Message("resolver is an offline engine".into()))
    }

    fn parse(
        &self,
        _response: &EngineResponse,
        _query: &Query,
    ) -> Result<Vec<EngineItem>, EngineError> {
        Ok(Vec::new())
    }

    fn is_applicable(&self, query: &Query) -> bool {
        !resolve_identifiers(&query.query_text()).is_empty()
    }

    fn is_offline(&self) -> bool {
        true
    }

    fn search_offline(&self, query: &Query, _pageno: u32) -> Result<Vec<EngineItem>, EngineError> {
        Ok(resolve_identifiers(&query.query_text())
            .into_iter()
            .map(EngineItem::Result)
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::EngineRegistry;

    fn urls(query: &str) -> Vec<String> {
        resolve_identifiers(query)
            .into_iter()
            .map(|result| result.url)
            .collect()
    }

    #[test]
    fn resolves_rfc_numbers() {
        assert_eq!(urls("rfc 9110"), ["https://www.rfc-editor.org/rfc/rfc9110"]);
        assert_eq!(urls("RFC-793"), ["https://www.rfc-editor.org/rfc/rfc793"]);
        assert_eq!(
            urls("see rfc9110."),
            ["https://www.rfc-editor.org/rfc/rfc9110"]
        );
        assert_eq!(
            urls("what is RFC 9110?"),
            ["https://www.rfc-editor.org/rfc/rfc9110"]
        );
    }

    #[test]
    fn resolves_pep_numbers_padded_to_four_digits() {
        assert_eq!(urls("pep 8"), ["https://peps.python.org/pep-0008/"]);
        assert_eq!(urls("PEP-0008"), ["https://peps.python.org/pep-0008/"]);
        assert_eq!(urls("pep 496"), ["https://peps.python.org/pep-0496/"]);
    }

    #[test]
    fn resolves_arxiv_ids_with_and_without_version() {
        assert_eq!(urls("2301.12345"), ["https://arxiv.org/abs/2301.12345"]);
        assert_eq!(
            urls("arxiv:2301.12345v2"),
            ["https://arxiv.org/abs/2301.12345v2"]
        );
        assert_eq!(
            urls("arXiv:2301.12345."),
            ["https://arxiv.org/abs/2301.12345"]
        );
    }

    #[test]
    fn resolves_dois_and_strips_trailing_punctuation() {
        assert_eq!(
            urls("10.1038/nature12345"),
            ["https://doi.org/10.1038/nature12345"]
        );
        assert_eq!(
            urls("doi:10.1038/nature12345, please"),
            ["https://doi.org/10.1038/nature12345"]
        );
        assert_eq!(
            urls("(DOI: 10.1145/3290605.3300233)"),
            ["https://doi.org/10.1145/3290605.3300233"]
        );
    }

    #[test]
    fn resolves_github_pairs_only_when_github_is_named() {
        assert_eq!(
            urls("tokio-rs/tokio github"),
            ["https://github.com/tokio-rs/tokio"]
        );
        assert_eq!(
            urls("github rust-lang/rust"),
            ["https://github.com/rust-lang/rust"]
        );
        assert_eq!(
            urls("(serde-rs/serde) on GitHub"),
            ["https://github.com/serde-rs/serde"]
        );
        // No "github" in the query: a bare pair is not resolved.
        assert!(urls("tokio-rs/tokio").is_empty());
    }

    #[test]
    fn resolves_crate_and_go_module_lookups() {
        assert_eq!(urls("docs.rs serde"), ["https://docs.rs/serde"]);
        assert_eq!(urls("rust crate serde"), ["https://docs.rs/serde"]);
        assert_eq!(
            urls("pkg.go.dev github.com/spf13/cobra"),
            ["https://pkg.go.dev/github.com/spf13/cobra"]
        );
    }

    #[test]
    fn several_identifiers_resolve_in_query_order_without_duplicates() {
        assert_eq!(
            urls("rfc 9110, pep 8 and rfc-9110 with doi:10.1038/nature12345"),
            [
                "https://www.rfc-editor.org/rfc/rfc9110",
                "https://peps.python.org/pep-0008/",
                "https://doi.org/10.1038/nature12345"
            ]
        );
    }

    #[test]
    fn prose_and_common_pairs_never_resolve() {
        assert!(urls("ci/cd github").is_empty());
        assert!(urls("and/or github").is_empty());
        assert!(urls("yes/no github").is_empty());
        assert!(urls("i/o github").is_empty());
        assert!(urls("rfc 99999999").is_empty());
        assert!(urls("rfc 123456").is_empty());
        assert!(urls("my pep talk").is_empty());
        assert!(urls("pepper 8").is_empty());
        assert!(urls("https://example.com/a/b github").is_empty());
        assert!(urls("https://doi.org/10.1038/nature12345").is_empty());
        assert!(urls("version 1.2.3 released").is_empty());
        assert!(urls("2301.123").is_empty());
        assert!(urls("what crate should i use").is_empty());
        assert!(urls("crate training").is_empty());
        assert!(urls("crate 2").is_empty());
        assert!(urls("crate 5 stars").is_empty());
        assert!(urls("crate\u{3000}serde").is_empty());
        assert_eq!(urls("rust crate\u{3000}serde"), ["https://docs.rs/serde"]);
        assert!(urls("pkg.go.dev foo/bar").is_empty());
        assert!(urls("pkg.go.dev example.com/../secret").is_empty());
        assert!(urls("pkg.go.dev example.com/./pkg").is_empty());
        assert!(urls("rfc ٩١١٠").is_empty());
        assert!(urls("pep ٨").is_empty());
        assert!(urls("arxiv:2300.12345").is_empty());
        assert!(urls("arxiv:2313.12345").is_empty());
        assert!(urls("富士山の高さはどれくらいですか").is_empty());
        assert!(urls("").is_empty());
    }

    #[test]
    fn doi_preserves_balanced_parens_and_encodes_delimiters() {
        assert_eq!(
            urls("10.1000/abc(def)"),
            ["https://doi.org/10.1000/abc(def)"]
        );
        assert_eq!(urls("(10.1000/xyz)"), ["https://doi.org/10.1000/xyz"]);
        assert_eq!(urls("10.1000/a#b?c"), ["https://doi.org/10.1000/a%23b%3Fc"]);
    }

    #[test]
    fn the_engine_runs_offline_like_doc_catalog() {
        let config = EngineConfig::new("resolver", "resolver", "id", &["general", "it"]);
        let engine = Resolver::from_config(&config).unwrap();
        assert_eq!(engine.name(), "resolver");
        assert!(engine.is_offline());
        let query = Query::parse("rfc 9110", &EngineRegistry::default(), &[]);
        assert!(engine.is_applicable(&query));
        let items = engine.search_offline(&query, 1).unwrap();
        assert_eq!(items.len(), 1);
        let plain = Query::parse("mount fuji height", &EngineRegistry::default(), &[]);
        assert!(!engine.is_applicable(&plain));
        assert!(engine.search_offline(&plain, 1).unwrap().is_empty());
    }
}
