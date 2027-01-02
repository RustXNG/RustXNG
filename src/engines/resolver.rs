//! Canonical pages of the identifiers a query names, resolved offline.
//!
//! "rfc 9110", "pep 8", "arxiv:2301.12345", "10.1038/nature12345",
//! "GHSA-jfh8-c2jp-5v3q", "npm:express", "tokio-rs/tokio github" or
//! "docs.rs serde" name an identifier whose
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
static RFC: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i-u)\brfc[- ]?(\d{1,5})").unwrap());
static CVE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i-u)\bCVE-\d{4}-\d{4,7}\b").unwrap());
static GHSA: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i-u)\bGHSA(?:-[23456789cfghjmpqrvwx]{4}){3}").unwrap());
/// RustSec and PyPA advisory ids.
static SEC_ADVISORY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i-u)\b(RUSTSEC-\d{4}-\d{4}|PYSEC-\d{4}-\d{1,6})").unwrap());
static CWE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i-u)\bCWE-([1-9]\d{0,4})").unwrap());
/// A registry prefix glued to a package name, e.g. `npm:@scope/pkg`.
static PACKAGE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i-u)\b(pypi|npm|gem|nuget|pub):((?:@[a-z0-9_.~-]+/)?[a-z0-9_][a-z0-9_.-]{0,213})",
    )
    .unwrap()
});
static RUST_ERROR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i-u)\b(?:error\[(E\d{4})\]|(?:rust|rustc)\s+(?:error\s+)?(E\d{4})\b)").unwrap()
});
static HTTP_STATUS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i-u)\b(?:http(?:\s+status)?(?:\s+code)?|status\s+code)\s+([1-5]\d{2})\b")
        .unwrap()
});
/// `pep 8`, `PEP-0008` (1-4 digits).
static PEP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i-u)\bpep[- ]?(\d{1,4})").unwrap());
static ARXIV: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i-u)(?:\barxiv:)?\b((?:\d{4}\.\d{4,5}|",
        r"(?:astro-ph|cond-mat|cs|gr-qc|hep-ex|hep-lat|hep-ph|hep-th|math|math-ph|",
        r"nlin|nucl-ex|nucl-th|physics|quant-ph|q-bio|q-fin|stat)/\d{7})(?:v\d+)?)\b"
    ))
    .unwrap()
});
/// A DOI `10.<registrant>/<suffix>`, optionally with a `doi:` prefix.
static DOI: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:doi:\s*)?(?-u:\b)10\.[0-9]{4,9}/[A-Za-z0-9\-._~:/?#@!$&()*+,;=%]+").unwrap()
});
/// A whole-token GitHub `owner/repo` pair (owner: 1-39 chars, repo: 1-100).
static GITHUB_PAIR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^([A-Za-z0-9](?:[A-Za-z0-9-]{0,37}[A-Za-z0-9])?)/([A-Za-z0-9][A-Za-z0-9_.-]{0,99})$",
    )
    .unwrap()
});
static CRATE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i-u)\b(?:docs\.rs|(?:rust(?u:\s+))?crate)\b").unwrap());
/// `pkg.go.dev <host/path>`.
static GO_MODULE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(?-u:\b)pkg\.go\.dev\s+([A-Za-z0-9._~/-]+)").unwrap());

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

// Prose and topic words can appear on either side of "rust crate".
const CRATE_STOPWORDS: &[&str] = &[
    "a",
    "all",
    "am",
    "an",
    "and",
    "any",
    "api",
    "are",
    "as",
    "async",
    "at",
    "auth",
    "be",
    "been",
    "bench",
    "benchmark",
    "best",
    "blog",
    "book",
    "but",
    "by",
    "can",
    "cargo",
    "cli",
    "client",
    "compiler",
    "could",
    "crate",
    "crates",
    "database",
    "db",
    "derive",
    "deserialize",
    "did",
    "do",
    "doc",
    "docs",
    "documentation",
    "does",
    "error",
    "errors",
    "example",
    "examples",
    "faq",
    "fast",
    "feature",
    "features",
    "find",
    "for",
    "framework",
    "from",
    "get",
    "github",
    "give",
    "guide",
    "guides",
    "had",
    "has",
    "have",
    "he",
    "help",
    "her",
    "him",
    "his",
    "how",
    "http",
    "https",
    "i",
    "if",
    "in",
    "into",
    "is",
    "it",
    "its",
    "json",
    "know",
    "lexer",
    "library",
    "like",
    "macro",
    "macros",
    "make",
    "manual",
    "me",
    "module",
    "my",
    "need",
    "new",
    "news",
    "no",
    "not",
    "oauth",
    "of",
    "on",
    "or",
    "orm",
    "our",
    "package",
    "parser",
    "perf",
    "performance",
    "please",
    "plugin",
    "plugins",
    "reference",
    "release",
    "runtime",
    "rust",
    "security",
    "see",
    "serialization",
    "server",
    "she",
    "should",
    "show",
    "so",
    "some",
    "sql",
    "tell",
    "test",
    "testing",
    "tests",
    "that",
    "the",
    "their",
    "them",
    "there",
    "these",
    "they",
    "think",
    "this",
    "those",
    "to",
    "tool",
    "tools",
    "tutorial",
    "us",
    "usage",
    "use",
    "using",
    "version",
    "want",
    "was",
    "we",
    "web",
    "what",
    "which",
    "who",
    "why",
    "wiki",
    "will",
    "with",
    "would",
    "you",
    "your",
];

fn valid_crate_name(name: &str, explicit: bool) -> bool {
    name.len() <= 64
        && name
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && name.bytes().any(|b| b.is_ascii_alphabetic())
        && (explicit || name.bytes().any(|b| !b.is_ascii_alphabetic()))
        && !CRATE_STOPWORDS.contains(&name.to_ascii_lowercase().as_str())
}

fn crate_name<'a>(
    query: &'a str,
    marker: regex::Match<'_>,
    mentions_rust: bool,
) -> Option<&'a str> {
    let separator = |c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_';
    let before = &query[..marker.start()];
    let after = &query[marker.end()..];
    // Prefer the named crate over a trailing topic in "serde rust crate serialization".
    if marker.as_str().contains(char::is_whitespace)
        && before.ends_with(char::is_whitespace)
        && !glued_after(query, marker.end(), &['-', '_'])
    {
        let prefix = before.trim_end();
        let name = prefix.rsplit(separator).next()?;
        if valid_crate_name(name, true) && !glued_before(prefix, prefix.len() - name.len()) {
            return Some(name);
        }
    }
    if !after.starts_with(char::is_whitespace) {
        return None;
    }
    let name = after.trim_start().split(separator).next()?;
    let explicit = mentions_rust || marker.as_str().eq_ignore_ascii_case("docs.rs");
    valid_crate_name(name, explicit).then_some(name)
}

/// Whether the char before `at` glues the match to a larger token (word,
/// URL or path), which would make it a fragment rather than an identifier.
fn glued_before(text: &str, at: usize) -> bool {
    text[..at]
        .chars()
        .next_back()
        .is_some_and(|c| c.is_ascii_alphanumeric() || "/.:@-_~".contains(c))
}

/// Whether the char at `at` continues an identifier token.
fn glued_after(text: &str, at: usize, extra: &[char]) -> bool {
    text[at..]
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric() || extra.contains(&c))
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

/// The registry page of `name`, unless `rest` shows it was cut short.
fn package_url(registry: &str, name: &str, rest: &str) -> Option<String> {
    // "@1.2.3" pins a version; anything else that continues the token is not a name.
    let cut = rest.starts_with(['/', '_', '\\', ':', '=', '+'])
        || (name.starts_with('@') != name.contains('/'));
    if cut || name.is_empty() {
        return None;
    }
    let lower = name.to_ascii_lowercase();
    Some(match registry {
        _ if name.starts_with('@') && registry != "npm" => return None,
        "pypi" => format!("https://pypi.org/project/{name}/"),
        // npm and pub names are lowercase by rule.
        "npm" => format!("https://www.npmjs.com/package/{lower}"),
        "gem" => format!("https://rubygems.org/gems/{name}"),
        "nuget" => format!("https://www.nuget.org/packages/{name}"),
        "pub"
            if lower
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_') =>
        {
            format!("https://pub.dev/packages/{lower}")
        }
        _ => return None,
    })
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

/// Recognizes explicit JavaScript built-in reference lookups.
fn js_builtin(query: &str) -> Option<&'static str> {
    const BUILTINS: &[&str] = &[
        "Array",
        "ArrayBuffer",
        "BigInt",
        "Boolean",
        "DataView",
        "Date",
        "Error",
        "Intl",
        "JSON",
        "Map",
        "Math",
        "Number",
        "Object",
        "Promise",
        "Proxy",
        "Reflect",
        "RegExp",
        "Set",
        "String",
        "Symbol",
        "WeakMap",
        "WeakSet",
    ];
    if query.len() > 160 {
        return None;
    }
    let mut words = query.split_whitespace();
    let lang = words.next()?;
    if !lang.eq_ignore_ascii_case("javascript") && !lang.eq_ignore_ascii_case("js") {
        return None;
    }
    let mut builtin = None;
    let mut reference = false;
    for token in words {
        if let Some(&name) = BUILTINS
            .iter()
            .find(|name| token.eq_ignore_ascii_case(name))
        {
            if builtin.replace(name).is_some() {
                return None;
            }
        } else if matches!(
            token.to_ascii_lowercase().as_str(),
            "methods"
                | "method"
                | "reference"
                | "docs"
                | "mdn"
                | "api"
                | "메서드"
                | "메소드"
                | "문서"
                | "참조"
                | "メソッド"
                | "リファレンス"
                | "一覧"
        ) {
            reference = true;
        } else {
            let alias = match token {
                "배열" | "配列" => "Array",
                "문자열" | "文字列" => "String",
                "객체" | "オブジェクト" => "Object",
                _ => return None,
            };
            if !query
                .split_whitespace()
                .any(|word| word.eq_ignore_ascii_case(alias))
            {
                return None;
            }
        }
    }
    builtin.filter(|name| reference || query.split_whitespace().any(|token| token == *name))
}

/// Resolve every identifier the query names to its canonical page.
pub fn resolve_identifiers(query: &str) -> Vec<SearchResult> {
    let mut hits: Vec<Hit> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    if let Some(name) = js_builtin(query) {
        push(
            &mut hits,
            &mut seen,
            0,
            format!(
                "https://developer.mozilla.org/en-US/docs/Web/JavaScript/Reference/Global_Objects/{name}"
            ),
            format!("{name} - JavaScript | MDN"),
            format!("JavaScript reference for the {name} built-in."),
        );
    }
    for m in CVE.find_iter(query) {
        let id = m.as_str().to_ascii_uppercase();
        push(
            &mut hits,
            &mut seen,
            m.start(),
            format!("https://nvd.nist.gov/vuln/detail/{id}"),
            id.clone(),
            format!("National Vulnerability Database entry for {id}."),
        );
    }
    for m in GHSA.find_iter(query) {
        if glued_before(query, m.start()) || glued_after(query, m.end(), &['-', '_']) {
            continue;
        }
        // The database spells the prefix in capitals and the rest in lowercase.
        let id = format!("GHSA{}", m.as_str()[4..].to_ascii_lowercase());
        push(
            &mut hits,
            &mut seen,
            m.start(),
            format!("https://github.com/advisories/{id}"),
            id.clone(),
            format!("GitHub Advisory Database entry for {id}."),
        );
    }
    for cap in SEC_ADVISORY.captures_iter(query) {
        let m = cap.get(1).unwrap();
        if glued_before(query, m.start()) || glued_after(query, m.end(), &['-', '_']) {
            continue;
        }
        let id = m.as_str().to_ascii_uppercase();
        let (url, source) = if id.starts_with("RUSTSEC") {
            (format!("https://rustsec.org/advisories/{id}"), "RustSec")
        } else {
            (format!("https://osv.dev/vulnerability/{id}"), "OSV")
        };
        push(
            &mut hits,
            &mut seen,
            m.start(),
            url,
            id.clone(),
            format!("{source} advisory {id}."),
        );
    }
    for cap in CWE.captures_iter(query) {
        let m = cap.get(0).unwrap();
        if glued_before(query, m.start()) || glued_after(query, m.end(), &['-', '_']) {
            continue;
        }
        let n = &cap[1];
        push(
            &mut hits,
            &mut seen,
            m.start(),
            format!("https://cwe.mitre.org/data/definitions/{n}.html"),
            format!("CWE-{n}"),
            format!("MITRE Common Weakness Enumeration definition of CWE-{n}."),
        );
    }
    for cap in PACKAGE.captures_iter(query) {
        let m = cap.get(0).unwrap();
        if glued_before(query, m.start()) {
            continue;
        }
        let registry = cap[1].to_ascii_lowercase();
        // A sentence period is not part of the name.
        let name = cap[2].trim_end_matches(['.', '-']);
        let end = cap.get(2).unwrap().end();
        let Some(url) = package_url(&registry, name, &query[end..]) else {
            continue;
        };
        push(
            &mut hits,
            &mut seen,
            m.start(),
            url,
            format!("{name} on {registry}"),
            format!("The {registry} registry page of the package {name}."),
        );
    }
    for cap in RUST_ERROR.captures_iter(query) {
        let m = cap.get(1).or_else(|| cap.get(2)).unwrap();
        let code = m.as_str().to_ascii_uppercase();
        push(
            &mut hits,
            &mut seen,
            m.start(),
            format!("https://doc.rust-lang.org/error_codes/{code}.html"),
            format!("Rust error {code}"),
            format!("Rust compiler explanation for {code}."),
        );
    }
    for cap in HTTP_STATUS.captures_iter(query) {
        let code = cap[1].parse::<u16>().unwrap();
        if matches!(code, 100..=103 | 200..=208 | 226 | 300..=308 | 400..=418 | 421..=426 | 428 | 429 | 431 | 451 | 500..=508 | 510 | 511)
        {
            push(
                &mut hits,
                &mut seen,
                cap.get(0).unwrap().start(),
                format!(
                    "https://developer.mozilla.org/en-US/docs/Web/HTTP/Reference/Status/{code}"
                ),
                format!("HTTP {code}"),
                format!("MDN reference for HTTP status code {code}."),
            );
        }
    }

    let mentions_rust = mentions(query, "rust");
    for cap in RFC.captures_iter(query) {
        // Rust and the IETF number their RFCs independently.
        if mentions_rust
            && !["ietf", "http", "tls", "oauth", "dns", "tcp", "udp", "smtp"]
                .iter()
                .any(|word| mentions(query, word))
        {
            break;
        }
        let m = cap.get(0).unwrap();
        if glued_before(query, m.start()) || glued_after(query, m.end(), &['-', '_']) {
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
        if next.is_some_and(|c| c.is_ascii_alphanumeric())
            || (next == Some('.') && rest[1..].chars().next().is_some_and(|c| c.is_ascii_digit()))
        {
            continue;
        }
        let id = cap[1].to_ascii_lowercase();
        let number = id.rsplit('/').next().unwrap();
        let Ok(month) = number[2..4].parse::<u8>() else {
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
        for token in query
            .split(|c: char| !c.is_ascii() || c.is_ascii_whitespace())
            .filter(|t| !t.is_empty())
        {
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

    for m in CRATE.find_iter(query) {
        if glued_before(query, m.start()) {
            continue;
        }
        let Some(name) = crate_name(query, m, mentions_rust) else {
            continue;
        };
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
    fn js_references_require_one_explicit_unambiguous_builtin() {
        for (q, name) in [
            ("JS WeakMap methods", "WeakMap"),
            ("javascript 배열 array 메서드", "Array"),
            ("JavaScript String 文字列", "String"),
        ] {
            assert_eq!(
                urls(q),
                [format!(
                    "https://developer.mozilla.org/en-US/docs/Web/JavaScript/Reference/Global_Objects/{name}"
                )]
            );
        }
        for q in [
            "JS",
            "JS Map vs Object",
            "JS array sort",
            "js error",
            "JS object",
            "js Array.pop",
            "JS Array 문자열",
            "json docs",
            "JavaScript object constructor prototype",
        ] {
            assert_eq!(js_builtin(q), None, "{q}");
        }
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
    fn resolves_cve_ids() {
        for id in ["CVE-2024-1234", "CVE-2024-1234567"] {
            assert_eq!(
                urls(&id.to_lowercase()),
                [format!("https://nvd.nist.gov/vuln/detail/{id}")]
            );
        }
        assert!(urls("CVE-2024-123 CVE-2024-12345678").is_empty());
    }

    #[test]
    fn resolves_security_advisory_ids() {
        for query in ["GHSA-jfh8-c2jp-5v3q", "ghsa-JFH8-C2JP-5V3Q details."] {
            assert_eq!(
                urls(query),
                ["https://github.com/advisories/GHSA-jfh8-c2jp-5v3q"],
                "{query}"
            );
        }
        assert_eq!(
            urls("rustsec-2021-0003 の影響"),
            ["https://rustsec.org/advisories/RUSTSEC-2021-0003"]
        );
        assert_eq!(
            urls("PYSEC-2021-19"),
            ["https://osv.dev/vulnerability/PYSEC-2021-19"]
        );
        for query in [
            "GHSA-jfh8-c2jp",
            "GHSA-aaaa-bbbb-cccc",
            "GHSA-jfh8-c2jp-5v3qx",
            "RUSTSEC-2021-003",
            "RUSTSEC-2021-00031",
            "xPYSEC-2021-19",
            "https://rustsec.org/advisories/RUSTSEC-2021-0003",
        ] {
            assert!(urls(query).is_empty(), "{query}");
        }
    }

    #[test]
    fn resolves_cwe_numbers() {
        for query in ["CWE-79", "what is cwe-79?"] {
            assert_eq!(
                urls(query),
                ["https://cwe.mitre.org/data/definitions/79.html"]
            );
        }
        for query in ["CWE-0", "CWE-079", "CWE-123456", "CWE 79"] {
            assert!(urls(query).is_empty(), "{query}");
        }
    }

    #[test]
    fn resolves_explicit_registry_prefixes() {
        for (query, url) in [
            ("pypi:requests", "https://pypi.org/project/requests/"),
            ("npm:express.", "https://www.npmjs.com/package/express"),
            (
                "npm:@types/node docs",
                "https://www.npmjs.com/package/@types/node",
            ),
            ("npm:react@19", "https://www.npmjs.com/package/react"),
            ("gem:rails", "https://rubygems.org/gems/rails"),
            (
                "NuGet:Newtonsoft.Json",
                "https://www.nuget.org/packages/Newtonsoft.Json",
            ),
            ("pub:flutter_bloc", "https://pub.dev/packages/flutter_bloc"),
            ("pypi:numpyとは", "https://pypi.org/project/numpy/"),
        ] {
            assert_eq!(urls(query), [url], "{query}");
        }
        for query in [
            "npm: command not found",
            "pub::struct",
            "npm:foo/bar",
            "npm:@types",
            "pypi:@scope/name",
            "pub:not-dart",
            "xnpm:express",
            "gem:",
        ] {
            assert!(urls(query).is_empty(), "{query}");
        }
    }

    #[test]
    fn requires_rust_error_context() {
        for query in ["error[E0382]", "rust e0382", "RUSTC error E0382"] {
            assert_eq!(
                urls(query),
                ["https://doc.rust-lang.org/error_codes/E0382.html"]
            );
        }
        assert!(urls("Intel E1000").is_empty());
    }

    #[test]
    fn resolves_only_anchored_known_http_codes() {
        for query in [
            "http 404",
            "HTTP status code 404",
            "status code 404",
            "HTTP code 404",
        ] {
            assert_eq!(
                urls(query),
                ["https://developer.mozilla.org/en-US/docs/Web/HTTP/Reference/Status/404"]
            );
        }
        for query in ["http 999", "http 419", "http 509", "my error 404"] {
            assert!(urls(query).is_empty());
        }
    }

    #[test]
    fn separates_rust_and_ietf_rfcs() {
        assert!(urls("rust rfc 1234").is_empty());
        assert_eq!(
            urls("ietf http rfc 9110 rust"),
            ["https://www.rfc-editor.org/rfc/rfc9110"]
        );
    }

    #[test]
    fn resolves_legacy_arxiv_ids() {
        for id in ["math/0309136", "hep-th/9901001v2", "cs/0601001"] {
            assert_eq!(urls(id), [format!("https://arxiv.org/abs/{id}")]);
        }
        assert!(urls("foo/0309136 math/0313136 cs/06010012").is_empty());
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
    fn japanese_text_delimits_ascii_identifiers() {
        for query in ["RFC9110とは", "HTTPのRFC9110", "rfc 9110について"] {
            assert_eq!(
                urls(query),
                ["https://www.rfc-editor.org/rfc/rfc9110"],
                "{query}"
            );
        }
        assert_eq!(urls("PEP8の使い方"), ["https://peps.python.org/pep-0008/"]);
        for query in ["tokio-rs/tokioのgithub", "githubでtokio-rs/tokioを探す"] {
            assert_eq!(
                urls(query),
                ["https://github.com/tokio-rs/tokio"],
                "{query}"
            );
        }
        for query in [
            "fooRFC9110",
            "RFC9110abc",
            "PEP8_extra",
            "githubでci/cdの説明",
            "tokio-rs/tokioのgithubusercontent",
        ] {
            assert!(urls(query).is_empty(), "{query}");
        }
    }

    #[test]
    fn resolves_crate_names_on_either_side_of_rust_crate() {
        for (query, name) in [
            ("serde rust crate serialization", "serde"),
            ("axum rust crate docs", "axum"),
            ("tokio rust crate", "tokio"),
            ("best rust crate serde", "serde"),
            ("serde_json RUST CRATE API", "serde_json"),
            ("rust crate\u{3000}serde", "serde"),
            ("crate foo-bar", "foo-bar"),
            ("crate foo_bar", "foo_bar"),
            ("crate sha2", "sha2"),
        ] {
            assert_eq!(urls(query), [format!("https://docs.rs/{name}")], "{query}");
        }
    }

    #[test]
    fn rejects_prose_and_invalid_crate_names_in_both_orders() {
        for word in [
            "my",
            "a",
            "the",
            "best",
            "new",
            "fast",
            "serialization",
            "docs",
            "JSON",
            "framework",
            "api",
            "rust",
            "2",
            "-foo",
            "_foo",
            &"x".repeat(65),
        ] {
            for query in [format!("{word} rust crate"), format!("rust crate {word}")] {
                assert!(urls(&query).is_empty(), "{query}");
            }
        }
        for query in [
            "serde rust crates",
            "serde rust crate-name",
            "path/serde rust crate",
            "crate\u{3000}serde",
            "crate training",
            "crate 2",
        ] {
            assert!(urls(query).is_empty(), "{query}");
        }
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
        assert!(urls("crate 5 stars").is_empty());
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
