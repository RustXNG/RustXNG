//! Ranking and policy for merged results: query-term relevance, source
//! authority, page-language preference and de-duplication grouping.
//!
//! Everything here is a pure function over a result (or a slice of results):
//! no I/O, configuration lookup or container state. The caller supplies one
//! reference time for the entire batch.

use std::collections::HashMap;

use super::{RankingOptions, SearchResult, content_host, domain_matches, host_of};
use crate::query::{
    Freshness, QueryUnderstanding, RankingHints, SearchIntent, contains_concept, query_language,
};
use chrono::{DateTime, NaiveDate, NaiveDateTime, Utc};
use rmcp::schemars::{self, JsonSchema};
use serde::{Deserialize, Serialize};

/// Lowercase query terms (latin words of 3+ plus common 2-char tech tokens,
/// and CJK bigrams split at whitespace, punctuation, and script boundaries).
pub fn query_terms(text: &str) -> Vec<String> {
    let lower = text.to_lowercase();
    let terms = terms_of(&strip_official_filler(&lower));
    // A bare "公式" query has nothing else to rank by.
    if terms.is_empty() {
        terms_of(&lower)
    } else {
        terms
    }
}

/// Drops official-site intent words, which third-party titles repeat freely.
fn strip_official_filler(lower: &str) -> String {
    let mut kept = Vec::new();
    let mut after_official = false;
    for word in lower.split(|c: char| !c.is_alphanumeric()) {
        if word.is_empty() {
            continue;
        }
        if after_official
            && matches!(
                word,
                "site" | "website" | "homepage" | "サイト" | "ページ" | "ホームページ" | "hp"
            )
        {
            after_official = false;
            continue;
        }
        let compound = ["公式ホームページ", "公式サイト", "公式ページ", "公式hp"]
            .iter()
            .find_map(|suffix| word.strip_suffix(suffix));
        // "の公式" usually means a formula, and "非公式" means unofficial.
        let stem = compound.or_else(|| {
            word.strip_suffix("公式")
                .filter(|stem| !stem.ends_with(['の', '非']))
        });
        after_official = word == "official" || stem.is_some();
        let word = match stem {
            Some(stem) if !stem.ends_with('非') => stem.strip_suffix('の').unwrap_or(stem),
            _ if word == "official" => "",
            _ => word,
        };
        if !word.is_empty() {
            kept.push(word);
        }
    }
    kept.join(" ")
}

fn terms_of(lower: &str) -> Vec<String> {
    let mut terms: Vec<String> = Vec::new();
    for word in lower.split(|character: char| !character.is_alphanumeric()) {
        if word.is_empty() {
            continue;
        }
        // A title like "Rust" still matches the topic in "Rustとは".
        let topic = word.find(|ch: char| !ch.is_ascii()).and_then(|i| {
            let (prefix, suffix) = word.split_at(i);
            matches!(suffix, "とは" | "入門" | "使い方" | "の使い方").then_some(prefix)
        });
        for term in std::iter::once(word).chain(topic) {
            if term.chars().count() >= 3
                || matches!(
                    term,
                    "go" | "js" | "ts" | "jr" | "ai" | "ml" | "db" | "ui" | "os"
                )
            {
                terms.push(term.to_string());
            }
        }
        // Keep CJK bigrams within each non-ASCII run so spaces, punctuation,
        // and Latin tokens never produce cross-boundary phantom bigrams.
        let mut cjk_run: Vec<char> = Vec::new();
        for ch in word.chars() {
            if !ch.is_ascii() && ch.is_alphanumeric() {
                cjk_run.push(ch);
            } else {
                for window in cjk_run.windows(2) {
                    terms.push(window.iter().collect());
                }
                cjk_run.clear();
            }
        }
        for window in cjk_run.windows(2) {
            terms.push(window.iter().collect());
        }
    }
    terms.sort();
    terms.dedup();
    // Preserve lone CJK queries (e.g. "鉄", "雪") so they do not score zero relevance.
    if terms.is_empty() {
        for ch in lower.chars() {
            if !ch.is_ascii() && ch.is_alphanumeric() {
                terms.push(ch.to_string());
                break;
            }
        }
    }
    terms
}

/// Match 2-char ASCII tech terms (and "git" away from "github") at token boundaries.
fn matches_term(text: &str, term: &str) -> bool {
    if term.is_ascii() && (term.len() == 2 || term == "git") {
        if term == "git" {
            return contains_concept(text, "git")
                || (text.contains("git") && !text.contains("github"));
        }
        contains_concept(text, term)
    } else {
        text.contains(term)
    }
}

fn is_pricing_query(lower: &str) -> bool {
    const PRICING_JA: &[&str] = &["料金", "価格", "値段", "費用", "プラン"];
    const PRICING_EN: &[&str] = &["pricing", "price", "prices", "cost", "costs", "billing"];
    PRICING_JA.iter().any(|word| lower.contains(word))
        || lower
            .split(|c: char| !c.is_alphanumeric())
            .any(|word| PRICING_EN.contains(&word))
}

fn introductory_query(lower: &str) -> bool {
    [
        "how to",
        "intro",
        "introduction",
        "basics",
        "getting started",
        "tutorial",
        "とは",
        "入門",
        "使い方",
    ]
    .iter()
    .any(|term| contains_concept(lower, term))
}

fn guide_page(text: &PreparedText) -> bool {
    let url = &text.heading[..text.url_len];
    let path = url
        .split(['?', '#'])
        .next()
        .unwrap_or_default()
        .split_once("://")
        .and_then(|(_, rest)| rest.split_once('/'))
        .map_or("", |(_, path)| path);
    [path, text.title()].iter().any(|part| {
        introductory_query(part)
            || [
                "guide",
                "guides",
                "tutorials",
                "concept",
                "concepts",
                "getting-started",
                "book",
            ]
            .iter()
            .any(|term| contains_concept(part, term))
    })
}

struct PreparedText {
    heading: String,
    url_len: usize,
    body: String,
}

impl PreparedText {
    fn new(url: &str, title: &str, content: &str) -> Self {
        let mut heading = percent_encoding::percent_decode_str(url)
            .decode_utf8_lossy()
            .to_lowercase();
        let url_len = heading.len();
        heading.reserve(1 + title.len());
        heading.push(' ');
        heading.push_str(&title.to_lowercase());
        // Truncate before case conversion, which can expand a Unicode scalar.
        let snippet = if content.len() <= 600 {
            content
        } else {
            let end = content
                .char_indices()
                .nth(600)
                .map_or(content.len(), |(i, _)| i);
            &content[..end]
        };
        Self {
            heading,
            url_len,
            body: snippet.to_lowercase(),
        }
    }

    fn title(&self) -> &str {
        &self.heading[self.url_len + 1..]
    }
}

fn relevance(url: &str, title: &str, content: &str, terms: &[String]) -> f64 {
    if terms.is_empty() {
        return 0.0;
    }
    prepared_relevance(url, &PreparedText::new(url, title, content), terms, false)
}

fn prepared_relevance(
    url: &str,
    text: &PreparedText,
    terms: &[String],
    official_site: bool,
) -> f64 {
    if terms.is_empty() {
        return 0.0;
    }
    let heading = text.heading.as_str();
    let decoded_url = &heading[..text.url_len];
    let body = text.body.as_str();
    // A bare homepage is rarely the answer to a specific query; its path has no
    // depth and it repeats none of the query in its URL. Deep pages win ties.
    let path_depth = {
        let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
        rest.split(['?', '#'])
            .next()
            .unwrap_or(rest)
            .split('/')
            .skip(1)
            .filter(|segment| !segment.is_empty())
            .count()
    };
    let heading_hits = terms
        .iter()
        .filter(|term| matches_term(heading, term.as_str()))
        .count();
    // An official site is normally a homepage, so depth must not count against it.
    let depth_bonus = if path_depth == 0 && !(official_site && heading_hits > 0) {
        0.0
    } else {
        0.35
    };
    let heading_coverage = heading_hits as f64 / terms.len() as f64;
    // The snippet is what the agent actually reads. A page whose text talks
    // about the query is a better answer than a page that only mentions it in
    // the URL, so blend the body coverage in at a lower weight.
    let body_hits = terms
        .iter()
        .filter(|term| matches_term(body, term.as_str()))
        .count();
    let body_coverage = body_hits as f64 / terms.len() as f64;
    // Bridge Japanese pricing queries ("料金"/"価格") to English URLs/titles (/pricing, /plans).
    let pricing_bonus = if terms
        .iter()
        .any(|t| matches!(t.as_str(), "料金" | "価格" | "pricing" | "price"))
        && (decoded_url.contains("/pricing")
            || decoded_url.contains("/plans")
            || decoded_url.contains("/price")
            || heading.contains("料金")
            || heading.contains("価格"))
    {
        0.15
    } else {
        0.0
    };
    // Do not award depth credit to pages matching zero query terms.
    let depth_bonus = if heading_hits == 0 && body_hits == 0 {
        0.0
    } else {
        depth_bonus
    };
    // An identifier in the query (rfc 9110, oauth 6749, python 3.12) is the most
    // discriminating token there is: when the URL carries it, the page really is
    // the one being asked for.
    let id_bonus = if terms
        .iter()
        .filter(|term| term.chars().any(|c| c.is_ascii_digit()) && term.chars().count() >= 3)
        .any(|term| decoded_url.contains(term.as_str()))
    {
        0.25
    } else {
        0.0
    };
    let raw =
        (0.62 * heading_coverage + 0.30 * body_coverage + depth_bonus + id_bonus + pricing_bonus)
            .min(1.0);
    // In mixed-script queries (e.g. CJK boilerplate + Latin product name), a page
    // matching zero Latin terms is almost always a generic stop-word hit.
    let mixed_script_miss = terms.iter().any(|t| !t.is_ascii())
        && terms.iter().any(|t| t.is_ascii())
        && terms
            .iter()
            .filter(|t| t.is_ascii())
            .all(|t| !matches_term(heading, t) && !matches_term(body, t));
    if mixed_script_miss { raw * 0.15 } else { raw }
}

/// Relevance of one result to the query terms, for callers outside this
/// module (the site-scoped second pass picks a site's best page with this).
pub fn relevance_score(result: &SearchResult, terms: &[String]) -> f64 {
    relevance(&result.url, &result.title, &result.content, terms)
}

/// Drop MDN-only results whose URL, title, and snippet match no content terms
/// (or no ASCII terms in a mixed-script query).
fn is_unmatched_mdn_result(result: &SearchResult, text: &PreparedText, terms: &[String]) -> bool {
    if result.engines.len() != 1 || !result.engines[0].eq_ignore_ascii_case("mdn") {
        return false;
    }
    let content_terms = terms.iter().filter(|t| t.as_str() != "mdn");
    let require_ascii = content_terms.clone().any(|t| t.is_ascii());
    let mut required = content_terms
        .filter(|t| !require_ascii || t.is_ascii())
        .peekable();
    required.peek().is_some()
        && !required.any(|term| text.heading.contains(term) || text.body.contains(term))
}

/// Prepared once per result set. Explicit years do not imply a preference
/// for pages published near today's date.
#[derive(Default)]
pub(super) struct RankingSignals<'a> {
    recent: bool,
    introductory: bool,
    focus: Vec<&'a str>,
    hints: RankingHints,
    page_intent: Option<PageIntent>,
}

impl<'a> RankingSignals<'a> {
    pub(super) fn new(text: &str, understanding: Option<&'a QueryUnderstanding>) -> Self {
        let lower = text.to_lowercase();
        let introductory = introductory_query(&lower);
        let Some(query) = understanding else {
            return Self {
                introductory,
                ..Self::default()
            };
        };
        let mut focus = query.important_terms(0.7);
        focus.extend(query.entities.iter().map(String::as_str));
        focus.sort_unstable();
        focus.dedup();
        Self {
            recent: query.freshness == Freshness::Recent,
            introductory,
            focus,
            hints: query.ranking_hints(),
            page_intent: Some(PageIntent::new(lower)),
        }
    }
}

/// Title and snippet coverage plus at most 0.2 for focus terms and 0.15
/// each for equivalent concepts and balanced coverage of subquestions.
fn text_match(title: &str, snippet: &str, terms: &[String], signals: &RankingSignals) -> f64 {
    let coverage = |term: &str| {
        let heading = if matches_term(title, term) { 0.7 } else { 0.0 };
        let body = if matches_term(snippet, term) {
            0.3
        } else {
            0.0
        };
        heading + body
    };
    let base = terms.iter().map(|term| coverage(term)).sum::<f64>() / terms.len().max(1) as f64;
    // Match each concept once, including the original spelling (especially
    // two-letter abbreviations omitted by query_terms). Credit the least
    // covered question so repeated evidence for one cannot cover another.
    let hints = &signals.hints;
    let evidence = |term: &str| {
        0.7 * f64::from(contains_concept(title, term))
            + 0.3 * f64::from(contains_concept(snippet, term))
    };
    // A focus match on "AI" in "email" would outweigh a real synonym.
    let bonus = signals
        .focus
        .iter()
        .map(|term| {
            if term.len() == 2 && hints.aliases.iter().any(|group| group.contains(term)) {
                evidence(term)
            } else {
                coverage(term)
            }
        })
        .sum::<f64>()
        / signals.focus.len().max(1) as f64;
    let expansion = hints
        .aliases
        .iter()
        .map(|group| group.iter().map(|term| evidence(term)).fold(0.0, f64::max))
        .sum::<f64>()
        / hints.aliases.len().max(1) as f64;
    let balance = hints
        .questions
        .iter()
        .map(|terms| terms.iter().map(|term| evidence(term)).sum::<f64>() / terms.len() as f64)
        .reduce(f64::min)
        .unwrap_or_default();
    base + 0.2 * bonus + 0.15 * expansion + 0.15 * balance
}

/// Agreement of independent sources, in 0.0 ..= 1.0.
///
/// One source is 0.0, two are 0.5, three are 0.67: the value grows with every
/// additional engine but never reaches 1.0, so engine count cannot outweigh
/// the position fusion on its own.
pub(crate) fn consensus(source_count: usize) -> f64 {
    if source_count <= 1 {
        return 0.0;
    }
    (source_count as f64 - 1.0) / source_count as f64
}

/// RRF with k=60, normalized by the maximum sum for this many sources.
/// The consensus term already rewards more votes, so only discount late hits.
fn normalized_rrf(positions: &[u32]) -> f64 {
    if positions.is_empty() {
        return 0.0;
    }
    positions
        .iter()
        .map(|&p| 61.0 / (60.0 + f64::from(p.max(1))))
        .sum::<f64>()
        / positions.len() as f64
}

/// UTC for dates without a zone. Unknown, future and partial dates are neutral.
fn freshness(date: Option<&str>, now: DateTime<Utc>) -> f64 {
    let Some(raw) = date else { return 0.0 };
    let published = DateTime::parse_from_rfc3339(raw)
        .or_else(|_| DateTime::parse_from_rfc2822(raw))
        .map(|date| date.to_utc())
        .or_else(|_| {
            NaiveDateTime::parse_from_str(raw, "%Y-%m-%dT%H:%M:%S").map(|date| date.and_utc())
        })
        .or_else(|_| {
            NaiveDate::parse_from_str(raw, "%Y-%m-%d")
                .map(|date| date.and_time(chrono::NaiveTime::MIN).and_utc())
        });
    let Ok(date) = published else { return 0.0 };
    if date > now {
        return 0.0;
    }
    // Thirty-day half-life.
    (-((now - date).num_seconds() as f64) / (30.0 * 86400.0)).exp2()
}

/// Four consecutive copies of a word, ignoring case and punctuation.
/// Restrict host checks to a single hyphenated label to spare normal subdomains.
fn stuffed(text: &str) -> bool {
    let mut previous = "";
    let mut run = 0;
    for word in text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
    {
        run = if word == previous { run + 1 } else { 1 };
        if run >= 4 && word.chars().count() >= 3 {
            return true;
        }
        previous = word;
    }
    false
}

fn spam_penalty(title: &str, snippet: &str, url: &str) -> f64 {
    let content = stuffed(title) || stuffed(snippet);
    let domain = host_of(url).is_some_and(|host| {
        host.split('.')
            .any(|label| !label.starts_with("xn--") && stuffed(label))
    });
    f64::from(content) + 0.5 * f64::from(domain)
}

/// Weighted contributions before duplicate consolidation. The page factor
/// discounts the first six terms, including adjustments to text coverage.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ScoreBreakdown {
    /// Engine weights fused with the result's position in each engine.
    pub position: f64,
    /// Query-term coverage adjusted for introductory guides.
    pub relevance: f64,
    /// Agreement between independent engines.
    pub agreement: f64,
    /// Query-term, concept and question coverage of the title and snippet.
    pub text_match: f64,
    /// Recency bonus, scaled by `text_match`.
    pub freshness: f64,
    /// Subtracted for repeated-word stuffing.
    pub spam_penalty: f64,
    /// Multiplier for deeper result pages; 1 on the first page.
    pub page_factor: f64,
    /// Canonical-site lift, negative for mirrors and glossary stub pages.
    pub authority: f64,
    /// Page-language adjustment.
    pub language: f64,
    /// Semantic re-ranking contribution; omitted when 0.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub embedding: f64,
    /// Lift from the site-scoped second pass; omitted when 0.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub site_promotion: f64,
}

fn is_zero(value: &f64) -> bool {
    *value == 0.0
}

impl ScoreBreakdown {
    pub fn total(&self) -> f64 {
        (self.position + self.relevance + self.agreement + self.text_match + self.freshness
            - self.spam_penalty)
            * self.page_factor
            + self.authority
            + self.language
            + self.embedding
            + self.site_promotion
    }
}

pub(super) fn score_candidate(
    result: &SearchResult,
    position: f64,
    terms: &[String],
    query: &str,
    options: &RankingOptions,
    signals: &RankingSignals,
    now: DateTime<Utc>,
) -> (f64, ScoreBreakdown, bool) {
    let bounded = |weight: f64| {
        if (0.0..=1000.0).contains(&weight) {
            weight
        } else {
            0.0
        }
    };
    let relevance = bounded(options.relevance);
    let consensus_weight = bounded(options.consensus);
    let text_weight = bounded(options.text_match);
    let authority_weight = bounded(options.authority);
    let text = (!terms.is_empty() || text_weight > 0.0)
        .then(|| PreparedText::new(&result.url, &result.title, &result.content));
    let rel = text.as_ref().map_or(0.0, |text| {
        let official = result.engines.iter().any(|e| e == "official site");
        prepared_relevance(&result.url, text, terms, official)
    });
    // Scale existing coverage so a guide with no matches earns nothing.
    let guide_factor = if signals.introductory && text.as_ref().is_some_and(guide_page) {
        1.02
    } else {
        1.0
    };
    let mut score = ScoreBreakdown {
        position: if position.is_finite() { position } else { 0.0 },
        relevance: relevance * rel * guide_factor,
        agreement: 0.0,
        text_match: 0.0,
        freshness: 0.0,
        spam_penalty: 0.0,
        page_factor: 0.5f64.powf(f64::from(result.deep_page)),
        authority: 0.0,
        language: 0.0,
        embedding: 0.0,
        site_promotion: 0.0,
    };
    if consensus_weight > 0.0 {
        score.agreement =
            consensus_weight * consensus(result.engines.len()) * normalized_rrf(&result.positions);
    }
    if text_weight > 0.0
        && let Some(text) = &text
    {
        score.text_match = text_weight * text_match(text.title(), &text.body, terms, signals);
        let recency_weight = if signals.recent { 1.0 } else { 0.5 };
        score.freshness =
            recency_weight * score.text_match * freshness(result.published_date.as_deref(), now);
        score.spam_penalty = text_weight * spam_penalty(text.title(), &text.body, &result.url);
    }
    if authority_weight > 0.0 {
        let mut raw = if let Some(intent) = &signals.page_intent {
            intent.adjust_authority(result, authority(query, &result.url))
        } else {
            // Unanalyzed ranking preserves the original host set for offline replay.
            authority_with(query, &result.url, |host, domain| {
                domain != "postgresql.jp" && exact_site_matches(host, domain)
            })
        };
        // Apply the page-type demotion before the resolver floor: a resolver
        // URL is the page the query named, so it keeps the full canonical lift.
        raw += glossary_stub_penalty(query, &result.url);
        if let Some(floor) = official_authority_floor(query, result, rel) {
            raw = raw.max(floor);
        }
        raw += mdn_off_topic_penalty(query, &result.url)
            + tag_archive_penalty(query, &result.url)
            + generic_wikipedia_penalty(query, &result.url, &result.title);
        if result.engines.iter().any(|engine| engine == "resolver") {
            raw = raw.max(1.0);
        }
        score.authority = authority_weight * (raw - 0.5);
    }
    let adjustment = page_language_adjustment(query, &result.url);
    let language = wikipedia_language_penalty(query, &result.url)
        + if adjustment > 0.0 {
            // The lift must stay meaningful even when URL/title coverage is
            // imperfect, so a matching page keeps at least half of it.
            adjustment * rel.max(0.5)
        } else {
            adjustment
        };
    score.language = relevance * language;
    let unmatched_mdn = text
        .as_ref()
        .is_some_and(|text| is_unmatched_mdn_result(result, text, terms));
    (rel, score, unmatched_mdn)
}

/// A brand/site the user names in the query, with its canonical hosts.
struct Authority {
    /// Query substrings that name the site (lowercase).
    names: &'static [&'static str],
    /// Hosts that are the real, canonical source.
    canonical: &'static [&'static str],
}

/// Sites people name explicitly in a search query. Naming one is a request for
/// that site's own documentation, not for a mirror or a tutorial about it.
///
/// The list stays small and conservative: each entry is a site whose name is
/// unambiguous enough to act on.
const AUTHORITIES: &[Authority] = &[
    Authority {
        names: &["arxiv"],
        canonical: &["arxiv.org"],
    },
    Authority {
        names: &["mdn"],
        canonical: &["developer.mozilla.org"],
    },
    Authority {
        names: &["python", "python3"],
        canonical: &["docs.python.org", "python.org"],
    },
    Authority {
        names: &["python japan"],
        canonical: &["python.jp", "python.org"],
    },
    Authority {
        names: &["rust", "rustlang"],
        canonical: &["doc.rust-lang.org", "rust-lang.org"],
    },
    Authority {
        names: &["rust japan", "rust-jp"],
        canonical: &["rust-jp.rs", "doc.rust-lang.org"],
    },
    Authority {
        names: &["postgres", "postgresql"],
        canonical: &["postgresql.jp", "postgresql.org"],
    },
    Authority {
        names: &["docker"],
        canonical: &["docs.docker.com", "docker.com"],
    },
    Authority {
        names: &["docker hub", "dockerhub"],
        canonical: &["hub.docker.com"],
    },
    Authority {
        names: &["linux", "kernel"],
        canonical: &["docs.kernel.org", "kernel.org"],
    },
    Authority {
        names: &["numpy"],
        canonical: &["numpy.org"],
    },
    Authority {
        names: &["react"],
        canonical: &["react.dev", "reactjs.org", "ja.react.dev"],
    },
    Authority {
        names: &["npm"],
        canonical: &["npmjs.com"],
    },
    Authority {
        names: &["crates", "crates.io"],
        canonical: &["crates.io", "docs.rs"],
    },
    Authority {
        names: &["wikipedia"],
        canonical: &["wikipedia.org"],
    },
    Authority {
        names: &["kubernetes", "k8s"],
        canonical: &["kubernetes.io"],
    },
    Authority {
        names: &["git"],
        canonical: &["git-scm.com"],
    },
    Authority {
        names: &["nginx"],
        canonical: &["nginx.org", "docs.nginx.com"],
    },
    Authority {
        names: &["fastapi"],
        canonical: &["fastapi.tiangolo.com"],
    },
    Authority {
        names: &["django"],
        canonical: &["docs.djangoproject.com", "djangoproject.com"],
    },
    Authority {
        names: &["flask"],
        canonical: &["flask.palletsprojects.com"],
    },
    Authority {
        names: &["rfc"],
        canonical: &["rfc-editor.org", "ietf.org"],
    },
    Authority {
        names: &["json schema"],
        canonical: &["json-schema.org"],
    },
    Authority {
        names: &["oauth"],
        canonical: &["rfc-editor.org", "oauth.net"],
    },
    Authority {
        names: &["man page", "man7"],
        canonical: &["man7.org", "linux.die.net"],
    },
    Authority {
        names: &["tokio"],
        canonical: &["tokio.rs"],
    },
    Authority {
        names: &["serde"],
        canonical: &["serde.rs", "crates.io", "docs.rs"],
    },
    Authority {
        names: &["sqlite"],
        canonical: &["sqlite.org"],
    },
    Authority {
        names: &["redis"],
        canonical: &["redis.io"],
    },
    Authority {
        names: &["golang"],
        canonical: &["go.dev", "pkg.go.dev"],
    },
    Authority {
        names: &["nodejs", "node.js"],
        canonical: &["nodejs.org"],
    },
    Authority {
        names: &["typescript"],
        canonical: &["typescriptlang.org"],
    },
    Authority {
        names: &["tailwind", "tailwindcss"],
        canonical: &["tailwindcss.com"],
    },
    Authority {
        names: &["terraform", "hashicorp"],
        canonical: &["developer.hashicorp.com", "terraform.io"],
    },
    Authority {
        names: &["pytest"],
        canonical: &["docs.pytest.org", "pytest.org"],
    },
    Authority {
        names: &["sqlalchemy"],
        canonical: &["docs.sqlalchemy.org", "sqlalchemy.org"],
    },
    Authority {
        names: &["prometheus"],
        canonical: &["prometheus.io"],
    },
    Authority {
        names: &["cve", "nvd"],
        canonical: &["nvd.nist.gov", "cve.org"],
    },
    Authority {
        names: &["国税庁"],
        canonical: &["nta.go.jp"],
    },
    Authority {
        names: &["vite"],
        canonical: &["vitejs.dev", "vite.dev"],
    },
    Authority {
        names: &["pytorch"],
        canonical: &["pytorch.org", "docs.pytorch.org"],
    },
    Authority {
        names: &["tensorflow"],
        canonical: &["tensorflow.org"],
    },
    Authority {
        names: &["huggingface", "hugging face"],
        canonical: &["huggingface.co"],
    },
    Authority {
        names: &["aws", "ec2"],
        canonical: &["docs.aws.amazon.com", "aws.amazon.com"],
    },
    Authority {
        names: &["google cloud", "gcp"],
        canonical: &["cloud.google.com"],
    },
    Authority {
        names: &["azure"],
        canonical: &["learn.microsoft.com", "azure.microsoft.com"],
    },
    Authority {
        names: &["openai"],
        canonical: &["openai.com", "platform.openai.com"],
    },
    Authority {
        names: &["anthropic", "claude"],
        canonical: &[
            "anthropic.com",
            "claude.com",
            "docs.anthropic.com",
            "docs.claude.com",
        ],
    },
    Authority {
        names: &["cloudflare"],
        canonical: &["cloudflare.com", "developers.cloudflare.com"],
    },
    // Require doc-specific phrases so repository queries keep github.com neutral.
    Authority {
        names: &[
            "github actions",
            "github docs",
            "github workflow",
            "github pages",
            "github packages",
            "github copilot",
        ],
        canonical: &["docs.github.com"],
    },
    Authority {
        names: &["gitlab"],
        canonical: &["docs.gitlab.com", "gitlab.com"],
    },
    Authority {
        names: &["stripe"],
        canonical: &["stripe.com", "docs.stripe.com"],
    },
    Authority {
        names: &["vercel"],
        canonical: &["vercel.com"],
    },
    Authority {
        names: &["supabase"],
        canonical: &["supabase.com"],
    },
    Authority {
        names: &["netlify"],
        canonical: &["netlify.com", "docs.netlify.com"],
    },
    Authority {
        names: &["datadog"],
        canonical: &["datadoghq.com", "docs.datadoghq.com"],
    },
    Authority {
        names: &["sentry"],
        canonical: &["sentry.io", "docs.sentry.io"],
    },
    Authority {
        names: &["next.js", "nextjs"],
        canonical: &["nextjs.org"],
    },
    Authority {
        names: &["deno"],
        canonical: &["deno.com", "docs.deno.com", "deno.land"],
    },
    Authority {
        names: &["cppreference"],
        canonical: &["en.cppreference.com", "cppreference.com"],
    },
    Authority {
        names: &["arch wiki", "archlinux"],
        canonical: &["wiki.archlinux.org", "archlinux.org"],
    },
    Authority {
        names: &["whatwg"],
        canonical: &["whatwg.org"],
    },
    Authority {
        names: &["jquery"],
        canonical: &["jquery.com"],
    },
    Authority {
        names: &["気象庁"],
        canonical: &["jma.go.jp"],
    },
    Authority {
        names: &["国立国会図書館"],
        canonical: &["ndlsearch.ndl.go.jp", "ndl.go.jp"],
    },
    Authority {
        names: &["gotokyo"],
        canonical: &["gotokyo.org"],
    },
    Authority {
        names: &["jr東日本", "jreast"],
        canonical: &["jreast.co.jp"],
    },
    Authority {
        names: &["e-gov", "法令"],
        canonical: &["elaws.e-gov.go.jp", "e-gov.go.jp"],
    },
];

/// Hosts that host a stale copy of another site's documentation. They are
/// mirrors of the original and must never outrank it.
const MIRRORS: &[&str] = &[
    "docker-docs.uclv.cu",
    "docker-docs.netlify.app",
    "docs.docker.com.cn",
    "postgrespro.com",
    "readthedocs.org",
    "gitmemory.com",
    "devdocs.io",
    "manpages.ubuntu.com",
];

/// Queries that genuinely ask for a definition keep glossary pages neutral.
const DEFINITION_MARKERS: &[&str] = &[
    "what is",
    "glossary",
    "definition",
    "意味",
    "用語",
    "定義",
    "とは",
    "용어",
    "정의",
];

struct PageIntent {
    github_query: Option<String>,
    list: bool,
    faq: bool,
    c_api: bool,
    tutorial: bool,
}

impl PageIntent {
    fn new(lower: String) -> Self {
        let asks = |terms: &[&str]| terms.iter().any(|term| contains_concept(&lower, term));
        Self {
            list: asks(&["list", "一覧", "목록"]),
            faq: asks(&["faq", "frequently asked", "よくある質問"]),
            c_api: asks(&["c api", "c-api", "cpython", "extension", "c拡張"]),
            tutorial: asks(&[
                "tutorial",
                "入門",
                "チュートリアル",
                "입문",
                "튜토리얼",
                "getting started",
            ]),
            github_query: lower
                .split_whitespace()
                .any(|word| word == "github")
                .then_some(lower),
        }
    }

    fn adjust_authority(&self, result: &SearchResult, mut raw: f64) -> f64 {
        let url = &result.url;
        let path = url
            .split(['?', '#'])
            .next()
            .unwrap_or_default()
            .split_once("://")
            .and_then(|(_, rest)| rest.find('/').map(|start| &rest[start..]))
            .unwrap_or("");
        if let Some(lower) = &self.github_query
            && host_of(url).as_deref() == Some("github.com")
            && let Some((owner, repo)) = path
                .trim_start_matches('/')
                .trim_end_matches('/')
                .split_once('/')
            && !matches!(
                owner,
                "topics"
                    | "orgs"
                    | "users"
                    | "collections"
                    | "marketplace"
                    | "features"
                    | "settings"
                    | "sponsors"
            )
            && crate::engines::github::valid_repository(owner, repo)
            && (contains_concept(lower, &repo.to_ascii_lowercase())
                || contains_concept(lower, &owner.to_ascii_lowercase()))
        {
            return 1.0;
        }

        if (path.starts_with("/wiki/List_of_") || result.title.starts_with("List of "))
            && host_of(url).is_some_and(|host| domain_matches(&host, "wikipedia.org"))
            && !self.list
        {
            raw -= 0.1;
        }
        if path.contains("/faq/") && !self.faq {
            raw -= 0.08;
        }
        if path.contains("/c-api/") && !self.c_api {
            raw -= 0.08;
        }
        if path.contains("/tutorial/") && self.tutorial {
            raw += 0.06;
        }
        raw
    }
}

/// Demotion for glossary stub pages (`/glossary/` in the path): they are short
/// definitions, not the reference or API material a documentation query wants.
/// Definition-seeking queries (per [`DEFINITION_MARKERS`]) pay nothing.
fn glossary_stub_penalty(query: &str, url: &str) -> f64 {
    let lower_url = url.to_lowercase();
    let path = lower_url
        .split_once("://")
        .map_or(lower_url.as_str(), |(_, rest)| {
            rest.split(['?', '#']).next().unwrap_or(rest)
        });
    if !path.contains("/glossary/") {
        return 0.0;
    }
    let lower_query = query.to_lowercase();
    if DEFINITION_MARKERS
        .iter()
        .any(|marker| lower_query.contains(marker))
    {
        return 0.0;
    }
    -0.08
}

/// ASCII alphanumeric words of a lowercase query.
fn ascii_words(lower: &str) -> impl Iterator<Item = &str> {
    lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
}

fn is_cjk_or_hangul(c: char) -> bool {
    matches!(c,
        '\u{3040}'..='\u{30ff}' | '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}'
        | '\u{ac00}'..='\u{d7af}' | '\u{1100}'..='\u{11ff}')
}

const WEB_DEV_WORDS: &[&str] = &[
    "mdn",
    "html",
    "css",
    "js",
    "javascript",
    "typescript",
    "dom",
    "svg",
    "mathml",
    "canvas",
    "webgl",
    "webgpu",
    "wasm",
    "web",
    "http",
    "https",
    "fetch",
    "promise",
    "array",
    "json",
    "cors",
    "aria",
    "api",
    "django",
    "express",
    "react",
    "url",
    "cookie",
    "regex",
    "worker",
    "storage",
    "flexbox",
    "grid",
    "selector",
    "element",
    "event",
    "input",
    "form",
    "table",
    "video",
    "audio",
    "header",
    "status",
    "node",
    "python",
    "rust",
    "code",
    "error",
];

const WEB_DEV_CJK: &[&str] = &[
    "配列",
    "要素",
    "タグ",
    "関数",
    "非同期",
    "スタイル",
    "ブラウザ",
    "ウェブ",
    "スクリプト",
    "正規表現",
    "イベント",
    "セレクタ",
    "フォーム",
    "クッキー",
    "ヘッダー",
    "ステータス",
    "開発",
    "フロントエンド",
    "배열",
    "함수",
    "요소",
    "웹",
    "브라우저",
    "스타일",
    "비동기",
];

const NON_TECH_WORDS: &[&str] = &[
    "観光",
    "図書館",
    "営業時間",
    "時刻表",
    "そば",
    "うどん",
    "ラーメン",
    "カフェ",
    "ランチ",
    "レストラン",
    "駐輪場",
    "駐車場",
    "入園料",
    "運賃",
    "確定申告",
    "手数料",
    "料金",
    "価格",
    "旅行",
    "ホテル",
    "温泉",
    "桜",
    "紅葉",
    "天気",
    "맛집",
    "관광",
    "도서관",
    "요금",
    "영업시간",
];

/// MDN matches on incidental words (公式, library, time) of regional or
/// pricing queries; demote it unless the query shows any web-dev signal.
fn mdn_off_topic_penalty(query: &str, url: &str) -> f64 {
    if host_of(url).as_deref() != Some("developer.mozilla.org") {
        return 0.0;
    }
    let lower = query.to_lowercase();
    let tech = ascii_words(&lower).any(|word| WEB_DEV_WORDS.contains(&word))
        || WEB_DEV_CJK.iter().any(|word| lower.contains(word));
    if tech {
        return 0.0;
    }
    // CJK queries are allow-listed: any web-dev signal is required to keep MDN.
    let cjk = lower.chars().any(is_cjk_or_hangul);
    let non_tech = NON_TECH_WORDS.iter().any(|word| lower.contains(word));
    if cjk || non_tech { -0.8 } else { 0.0 }
}

/// Demotes `/tag/`, `/tags/` and `/category/` archive pages unless asked for.
fn tag_archive_penalty(query: &str, url: &str) -> f64 {
    let lower_url = url.to_lowercase();
    let rest = lower_url
        .split_once("://")
        .map_or(lower_url.as_str(), |(_, rest)| rest);
    let path = rest.split(['?', '#']).next().unwrap_or(rest);
    let path = path.find('/').map_or("", |at| &path[at..]);
    if !["/tag/", "/tags/", "/category/"]
        .iter()
        .any(|segment| path.contains(segment))
    {
        return 0.0;
    }
    let lower = query.to_lowercase();
    if ascii_words(&lower).any(|word| matches!(word, "tag" | "tags" | "category"))
        || lower.contains("タグ")
        || lower.contains("カテゴリ")
    {
        return 0.0;
    }
    -0.25
}

const OFFICIAL_INTENT: &[&str] = &[
    "公式",
    "official",
    "料金",
    "価格",
    "手数料",
    "プラン",
    "pricing",
    "price",
    "fees",
    "確定申告",
    "営業時間",
    "時刻表",
    "入園料",
    "運賃",
];

fn official_intent(lower: &str) -> bool {
    OFFICIAL_INTENT.iter().any(|word| lower.contains(word))
        && !ascii_words(lower).any(|word| matches!(word, "github" | "arxiv" | "wikipedia"))
}

/// Raw authority floor for official-site and public-agency hits on
/// official, pricing or facility queries.
fn official_authority_floor(query: &str, result: &SearchResult, rel: f64) -> Option<f64> {
    let lower = query.to_lowercase();
    if !official_intent(&lower) {
        return None;
    }
    let official = result
        .engines
        .iter()
        .any(|engine| engine == "official site");
    // Hosts the query names via AUTHORITIES keep the plain relevance guard.
    let named = canonical_host_for_query(query).is_some() && authority(query, &result.url) >= 1.0;
    let min_rel = if named { 0.0 } else { 0.25 };
    let public = rel > min_rel
        && host_of(&result.url).is_some_and(|host| {
            [".go.jp", ".gov", ".lg.jp"]
                .iter()
                .any(|suffix| host.ends_with(suffix))
        });
    (official || public).then_some(0.95)
}

const GENERIC_SUBJECT_FILLER: &[&str] = &[
    "api",
    "sdk",
    "cli",
    "web",
    "app",
    "doc",
    "docs",
    "documentation",
    "guide",
    "manual",
    "tutorial",
    "quickstart",
    "official",
    "pricing",
    "price",
    "plan",
    "plans",
    "fee",
    "fees",
    "cost",
    "how",
    "the",
    "for",
    "and",
    "with",
    "what",
    "from",
    "pro",
    "max",
    "free",
    "new",
];

/// Demotes Wikipedia articles that mention none of the Latin subject words of
/// the query (generic topic hits, not the named product).
fn generic_wikipedia_penalty(query: &str, url: &str, title: &str) -> f64 {
    if !host_of(url).is_some_and(|host| host.ends_with(".wikipedia.org")) {
        return 0.0;
    }
    let lower = query.to_lowercase();
    if lower.contains("wikipedia") || ascii_words(&lower).any(|word| word == "wiki") {
        return 0.0;
    }
    let intent = [
        "料金",
        "価格",
        "手数料",
        "プラン",
        "pricing",
        "price",
        "公式",
        "official",
    ]
    .iter()
    .any(|word| lower.contains(word));
    // Mixed-language queries without pricing intent often want the localized article.
    if !intent && !lower.is_ascii() {
        return 0.0;
    }
    let subjects: Vec<&str> = ascii_words(&lower)
        .filter(|word| word.len() >= 3 && !GENERIC_SUBJECT_FILLER.contains(word))
        .collect();
    if subjects.is_empty() {
        return 0.0;
    }
    let haystack = format!("{url} {title}").to_lowercase();
    if subjects.iter().any(|word| haystack.contains(word)) {
        0.0
    } else {
        -0.35
    }
}

/// Penalty for a Wikipedia edition that does not match the query language.
///
/// A Czech or Gan Wikipedia article is almost never the answer to an English,
/// Japanese or Korean query; those editions only add noise to the merged
/// results.
pub(crate) fn wikipedia_language_penalty(query: &str, url: &str) -> f64 {
    let Some(host) = host_of(url) else { return 0.0 };
    let Some(subdomain) = host.strip_suffix(".wikipedia.org") else {
        return 0.0;
    };
    // Strip the mobile marker so `en.m.wikipedia.org` is still language-checked.
    let subdomain = subdomain.strip_suffix(".m").unwrap_or(subdomain);
    if subdomain.contains('.') {
        return 0.0;
    }
    let matches = match query_language(query) {
        "ja" => matches!(subdomain, "ja"),
        "ko" => matches!(subdomain, "ko"),
        "zh" => matches!(subdomain, "zh"),
        _ => matches!(subdomain, "en" | "simple"),
    };
    if matches { 0.0 } else { -0.45 }
}

/// Language codes that documentation sites put in their URLs.
const PAGE_LANGUAGES: &[&str] = &[
    "ar", "bg", "bn", "ca", "cs", "da", "de", "el", "en", "es", "et", "fa", "fi", "fr", "he", "hi",
    "hr", "hu", "id", "it", "ja", "ko", "lt", "lv", "ms", "nb", "nl", "no", "pl", "pt", "ro", "ru",
    "sk", "sl", "sr", "sv", "ta", "th", "tr", "uk", "ur", "vi", "zh",
];

/// The language a URL marks its page as being in, if any: a leading path
/// segment (`/ja/`, `/ja-jp/`, `/zh_CN/`), a `translations/<lang>` segment, or
/// a language subdomain (`ja.react.dev`). Wikipedia is handled on its own.
pub fn page_language(url: &str) -> Option<&'static str> {
    let parsed = url::Url::parse(url).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    if host.ends_with(".wikipedia.org") {
        return None;
    }
    let code = |segment: &str| -> Option<&'static str> {
        let lower = segment.to_ascii_lowercase();
        let (language, region) = match lower.split_once(['-', '_']) {
            Some((language, region)) => (language.to_string(), Some(region.to_string())),
            None => (lower, None),
        };
        // A region or script is short ("jp", "hans"); anything longer is a word.
        if region
            .as_ref()
            .is_some_and(|region| !(2..=4).contains(&region.len()))
        {
            return None;
        }
        // GitHub and similar doc sites use /cn/ for Simplified Chinese.
        if language == "cn" {
            return Some("zh");
        }
        PAGE_LANGUAGES
            .iter()
            .find(|known| **known == language)
            .copied()
    };
    let segments: Vec<&str> = parsed.path_segments()?.filter(|s| !s.is_empty()).collect();
    if let Some(found) = segments.first().and_then(|segment| code(segment)) {
        return Some(found);
    }
    if let Some(index) = segments
        .iter()
        .position(|segment| *segment == "translations")
    {
        if let Some(found) = segments.get(index + 1).and_then(|segment| code(segment)) {
            return Some(found);
        }
    }
    let labels: Vec<&str> = host.split('.').collect();
    if labels.len() >= 3 {
        // Skip short ambiguous subdomains that commonly identify services rather than locales.
        if let Some(found) =
            code(labels[0]).filter(|code| !matches!(*code, "hi" | "id" | "it" | "no"))
        {
            return Some(found);
        }
    }
    None
}

/// Score adjustment for a page whose URL names its language: a page in the
/// query's language is lifted, one in a third language pushed down. English
/// pages are neutral (the usual fallback for documentation). CJK queries get
/// the stronger lift: their localized docs are the rare pages engines rank
/// below the English original, and a smaller lift does not close that gap.
pub(crate) fn page_language_adjustment(query: &str, url: &str) -> f64 {
    let Some(language) = page_language(url) else {
        return 0.0;
    };
    let wanted = query_language(query);
    if language == wanted {
        if wanted == "en" {
            0.0
        } else if matches!(wanted, "ja" | "ko" | "zh") {
            0.45
        } else {
            0.3
        }
    } else if language == "en" {
        0.0
    } else {
        -0.45
    }
}

fn without_locale(host: &str) -> &str {
    const LOCALES: &[&str] = &[
        "en", "ja", "ko", "zh", "zh-cn", "zh-tw", "fr", "de", "es", "pt", "it", "ru", "pl", "nl",
        "sv", "tr", "vi", "id", "uk", "cs",
    ];
    match host.split_once('.') {
        Some((label, rest)) if LOCALES.contains(&label) => rest,
        _ => host,
    }
}

fn exact_site_matches(host: &str, domain: &str) -> bool {
    host == domain
        || host.strip_prefix("www.") == Some(domain)
        || (domain == "wikipedia.org" && domain_matches(host, domain))
}

fn canonical_matches(host: &str, domain: &str) -> bool {
    // A preferred host may itself be localized, as with ja.react.dev.
    exact_site_matches(host, domain) || without_locale(host) == without_locale(domain)
}

/// The canonical host the query asks for, when it names a known site.
///
/// \`"python dict get method"\` -> \`Some("docs.python.org")\`. Used to run a
/// site-scoped second pass when the site's own page did not surface.
pub fn canonical_host_for_query(query: &str) -> Option<&'static str> {
    let lower = query.to_lowercase();
    let (_, preferred) = named_canonical(&lower)?;
    Some(preferred)
}

fn split_authority_words(lower: &str) -> Vec<&str> {
    let mut words = Vec::new();
    for chunk in lower.split(|c: char| !c.is_alphanumeric() && c != '.' && c != '-') {
        if chunk.is_empty() {
            continue;
        }
        words.push(chunk);
        // Also split at ASCII/non-ASCII boundaries so "react公式" matches "react".
        let mut start = 0;
        let mut prev_ascii = chunk.chars().next().is_some_and(|c| c.is_ascii());
        for (idx, ch) in chunk.char_indices() {
            let is_ascii = ch.is_ascii();
            if idx > start && is_ascii != prev_ascii {
                words.push(&chunk[start..idx]);
                start = idx;
                prev_ascii = is_ascii;
            }
        }
        if start > 0 && start < chunk.len() {
            words.push(&chunk[start..]);
        }
    }
    words
}

/// Length of the longest name of `authority` the query mentions.
fn name_match_length(lower: &str, words: &[&str], authority: &Authority) -> Option<usize> {
    // Short ASCII names require a whole word; CJK names (>=2 chars) and longer names match substrings.
    authority
        .names
        .iter()
        .filter(|name| {
            words.contains(name)
                || (name.chars().count() >= 6 && lower.contains(*name))
                || (!name.is_ascii() && name.chars().count() >= 2 && lower.contains(*name))
        })
        .map(|name| name.chars().count())
        .max()
}

const PARENT_LANGUAGES: &[&str] = &[
    "python",
    "python3",
    "rust",
    "rustlang",
    "javascript",
    "node",
    "nodejs",
];

fn is_parent_language(authority: &Authority) -> bool {
    authority
        .names
        .iter()
        .all(|name| PARENT_LANGUAGES.contains(name))
}

/// Canonical hosts of every matched authority when a parent-language entry
/// won over a more specific library (`python pytest` names pytest.org).
fn specific_library_hosts(lower: &str, winner: &Authority) -> Vec<&'static str> {
    if !is_parent_language(winner) {
        return Vec::new();
    }
    let words = split_authority_words(lower);
    let others: Vec<&Authority> = AUTHORITIES
        .iter()
        .filter(|other| {
            !std::ptr::eq(*other, winner)
                && !is_parent_language(other)
                && name_match_length(lower, &words, other).is_some()
        })
        .collect();
    others
        .iter()
        .flat_map(|other| other.canonical.iter().copied())
        .collect()
}

fn named_canonical(lower: &str) -> Option<(&'static Authority, &'static str)> {
    let words = split_authority_words(lower);
    let mut matched: Option<(&Authority, usize)> = None;
    for authority in AUTHORITIES {
        let length = name_match_length(lower, &words, authority);
        if let Some(length) = length
            && matched.is_none_or(|(_, best)| length > best)
        {
            matched = Some((authority, length));
        }
    }
    let (authority, _) = matched?;
    let pricing = is_pricing_query(lower);
    let preferred = authority
        .canonical
        .iter()
        .copied()
        .max_by_key(|domain| canonical_host_score(lower, domain, pricing))?;
    Some((authority, preferred))
}

fn canonical_host_score(lower: &str, domain: &str, pricing: bool) -> (usize, usize, usize) {
    let labels = domain.rsplit('.');
    let count = labels.clone().count();
    let matching = labels
        .skip(2)
        .filter(|label| {
            lower
                .split(|c: char| !c.is_alphanumeric())
                .any(|word| word == *label)
        })
        .count();
    // Pricing pages live on the main domain rather than docs./developers./platform. subdomains.
    let pricing_pref = if pricing {
        let sub = domain.split('.').next().unwrap_or("");
        usize::from(!matches!(sub, "docs" | "doc" | "developers" | "platform"))
    } else {
        0
    };
    let depth_pref = if pricing { usize::MAX - count } else { count };
    (matching, pricing_pref, depth_pref)
}

/// How authoritative a result is for this query, in 0.0 ..= 1.0.
///
/// A named site's canonical hosts score 1.0, its mirror copies score 0.0 and
/// everything else sits in the middle. This is what separates "the official
/// page" from "a tutorial that quotes it".
pub(crate) fn authority(query: &str, url: &str) -> f64 {
    authority_with(query, url, canonical_matches)
}

fn authority_with(query: &str, url: &str, matches: impl Fn(&str, &str) -> bool) -> f64 {
    let lower = query.to_lowercase();
    let host = match host_of(url) {
        Some(host) => host,
        None => return 0.5,
    };
    let is_mirror = || MIRRORS.iter().any(|domain| domain_matches(&host, domain));
    let Some((authority, preferred)) = named_canonical(&lower) else {
        return if is_mirror() { 0.2 } else { 0.5 };
    };
    if matches(&host, preferred) {
        return 1.0;
    }
    let pricing = is_pricing_query(&lower);
    if let Some(score) = authority
        .canonical
        .iter()
        .filter(|domain| matches(&host, domain))
        .map(|domain| canonical_host_score(&lower, domain, pricing))
        .max()
    {
        return if score == canonical_host_score(&lower, preferred, pricing) {
            1.0
        } else {
            0.85
        };
    }
    if specific_library_hosts(&lower, authority)
        .iter()
        .any(|domain| matches(&host, domain))
    {
        return 1.0;
    }
    if host == "developer.mozilla.org" && non_web_topic(&lower) {
        return 0.395;
    }
    if is_mirror() { 0.0 } else { 0.4 }
}

fn non_web_topic(lower: &str) -> bool {
    // Ambiguous queries such as "array map" can still target browser APIs.
    let mut non_web = false;
    for word in lower.split(|c: char| !c.is_ascii_alphanumeric()) {
        match word {
            "web" | "js" | "javascript" | "typescript" | "css" | "html" | "html5" | "dom"
            | "http" | "https" | "svg" | "browser" | "mdn" | "mozilla" | "fetch" | "wasm"
            | "webassembly" | "webgl" | "websocket" | "react" | "cors" => return false,
            "rust" | "rustlang" | "python" | "python3" | "linux" | "kernel" | "docker"
            | "kubernetes" | "postgresql" | "postgres" | "sqlite" | "numpy" | "git" | "tokio" => {
                non_web = true
            }
            _ => {}
        }
    }
    non_web && !lower.contains("ブラウザ") && !lower.contains("ウェブ")
}

/// Moves results beyond `max_per_host` per site behind the rest, dropping none.
///
/// Both groups keep rank order. `0` disables the pass; results without a host
/// and those on `exempt` (or its subdomains) are never deferred.
pub fn diversify_by_host(
    results: Vec<SearchResult>,
    max_per_host: usize,
    exempt: Option<&str>,
) -> Vec<SearchResult> {
    if max_per_host == 0 || results.len() <= max_per_host {
        return results;
    }
    let mut counts: HashMap<String, usize> = HashMap::new();
    let mut kept = Vec::with_capacity(results.len());
    let mut deferred = Vec::new();
    for result in results {
        let host = content_host(&result.url);
        if host.is_empty() || exempt.is_some_and(|site| domain_matches(&host, site)) {
            kept.push(result);
            continue;
        }
        let count = counts.entry(host).or_insert(0);
        *count += 1;
        if *count <= max_per_host {
            kept.push(result);
        } else {
            deferred.push(result);
        }
    }
    kept.append(&mut deferred);
    kept
}

/// Applies [`diversify_by_host`] unless the query asks for one specific site.
pub(crate) fn diversify_for_query(
    results: Vec<SearchResult>,
    max_per_host: usize,
    query: &str,
    understanding: &QueryUnderstanding,
) -> Vec<SearchResult> {
    if understanding.intent == SearchIntent::Navigational {
        return results;
    }
    diversify_by_host(results, max_per_host, canonical_host_for_query(query))
}

/// Sorts by score and groups same-category results the way the UI shows
/// them, in place: `results` is reordered, never reallocated or cloned.
pub(crate) fn order_results(results: &mut Vec<SearchResult>) {
    results.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    const MAX_COUNT: i32 = 8;
    const MAX_DISTANCE: usize = 20;

    // 並べ替えはまず添字だけで行う。同一カテゴリの挿入は `Vec::insert` の
    // memmove を伴い、SearchResult を直接動かすとエンジンが返す件数の2乗に
    // 比例するメモリ帯域を使う。usize の並べ替えなら同じ回数でも定数分の
    // 1/30 ほどで済み、最後に一度だけ実体を並べ替えられる。
    let mut grouped: Vec<usize> = Vec::with_capacity(results.len());
    let mut positions: HashMap<(&str, &'static str, bool), GroupState> = HashMap::new();

    for (sequence, result) in results.iter().enumerate() {
        let category = (
            result.category.as_str(),
            result.template.as_str(),
            result.thumbnail.is_some() || result.img_src.is_some(),
        );
        let group = positions.get(&category).copied();
        match group {
            Some(state)
                if state.count > 0 && grouped.len().saturating_sub(state.index) < MAX_DISTANCE =>
            {
                let index = state.index;
                grouped.insert(index, sequence);
                for state in positions.values_mut() {
                    if state.index >= index {
                        state.index += 1;
                    }
                }
                if let Some(state) = positions.get_mut(&category) {
                    state.count -= 1;
                }
            }
            _ => {
                grouped.push(sequence);
                positions.insert(
                    category,
                    GroupState {
                        index: grouped.len(),
                        count: MAX_COUNT,
                    },
                );
            }
        }
    }

    // `grouped` is a permutation of `0..results.len()`, so each entry moves once.
    let mut slots: Vec<Option<SearchResult>> =
        std::mem::take(results).into_iter().map(Some).collect();
    *results = grouped
        .into_iter()
        .map(|index| slots[index].take().expect("each result is placed once"))
        .collect();
}

#[derive(Debug, Clone, Copy)]
struct GroupState {
    index: usize,
    count: i32,
}

#[cfg(test)]
mod tests {
    use super::*;

    use super::super::ResultContainer;
    use crate::engine::EngineItem;

    fn authority_total(query: &str, url: &str, title: &str, engines: &[&str]) -> f64 {
        let result = SearchResult {
            url: url.into(),
            title: title.into(),
            engine: engines[0].into(),
            engines: engines.iter().map(|e| (*e).into()).collect(),
            positions: vec![1],
            ..SearchResult::default()
        };
        let options = RankingOptions {
            authority: 1.0,
            ..Default::default()
        };
        let (_, score, _) = score_candidate(
            &result,
            0.0,
            &query_terms(query),
            query,
            &options,
            &RankingSignals::new(query, None),
            Utc::now(),
        );
        score.total()
    }

    #[test]
    fn mdn_allow_list_demotes_cjk_queries_without_web_signal() {
        let html = "https://developer.mozilla.org/ja/docs/Web/HTML/Element/html";
        let net = "https://developer.mozilla.org/en-US/docs/Web/API/Network_Information_API";
        assert_eq!(
            mdn_off_topic_penalty("パスポート 申請 必要書類", html),
            -0.8
        );
        assert_eq!(mdn_off_topic_penalty("気象庁 台風 情報", net), -0.8);
        assert_eq!(mdn_off_topic_penalty("mdn javascript 配列", html), 0.0);
        assert_eq!(mdn_off_topic_penalty("ブラウザ 拡張 作り方", html), 0.0);
        assert_eq!(mdn_off_topic_penalty("fetch api", html), 0.0);
    }

    #[test]
    fn generic_wikipedia_is_demoted_without_pricing_intent() {
        let freebsd = "https://en.wikipedia.org/wiki/FreeBSD";
        assert_eq!(
            generic_wikipedia_penalty("flask quickstart documentation", freebsd, "FreeBSD"),
            -0.35
        );
        assert_eq!(
            generic_wikipedia_penalty("tcp ip wikipedia", freebsd, "FreeBSD"),
            0.0
        );
        assert_eq!(
            generic_wikipedia_penalty(
                "flask quickstart",
                "https://en.wikipedia.org/wiki/Flask_(web_framework)",
                "Flask (web framework)"
            ),
            0.0
        );
    }

    #[test]
    fn specific_library_beats_parent_language_and_new_authorities() {
        assert_eq!(
            authority(
                "python pytest documentation",
                "https://docs.pytest.org/en/stable/"
            ),
            1.0
        );
        assert!(authority("python pytest documentation", "https://example.com/x") < 1.0);
        for (query, url) in [
            (
                "terraform provider docs",
                "https://developer.hashicorp.com/terraform/docs",
            ),
            ("tailwindcss flex", "https://tailwindcss.com/docs/flex"),
            (
                "cve-2024 nvd",
                "https://nvd.nist.gov/vuln/detail/CVE-2024-0001",
            ),
            ("国税庁 確定申告", "https://www.nta.go.jp/taxes/"),
            ("sqlalchemy session", "https://docs.sqlalchemy.org/en/20/"),
            (
                "prometheus alerting",
                "https://prometheus.io/docs/alerting/",
            ),
        ] {
            assert_eq!(authority(query, url), 1.0, "{query}");
        }
    }

    #[test]
    fn mdn_is_demoted_only_for_non_tech_queries() {
        for (query, url) in [
            (
                "新潟市立図書館 営業時間",
                "https://developer.mozilla.org/ja/docs/Learn/Django/Tutorial/Local_library_website",
            ),
            (
                "東京 観光 公式",
                "https://developer.mozilla.org/ja/docs/Web/MathML/Tutorials/Quadratic",
            ),
            (
                "富山 路面電車 時刻表",
                "https://developer.mozilla.org/ja/docs/Web/HTML/Element/time",
            ),
        ] {
            assert_eq!(mdn_off_topic_penalty(query, url), -0.8, "{query}");
            let other = "https://example.jp/page";
            assert!(
                authority_total(query, url, "t", &["mdn"])
                    < authority_total(query, other, "t", &["bing"]),
                "{query}"
            );
        }
        let mdn = "https://developer.mozilla.org/en-US/docs/Web/API/Fetch_API";
        for query in ["mdn javascript 配列", "mdn fetch api", "配列 観光"] {
            assert_eq!(mdn_off_topic_penalty(query, mdn), 0.0, "{query}");
        }
        assert_eq!(
            mdn_off_topic_penalty("東京 観光", "https://example.jp/"),
            0.0
        );
    }

    #[test]
    fn official_site_beats_tag_archive() {
        let query = "国税庁 確定申告 公式";
        let tag = "https://jisin.jp/tag/国税庁/?hw=確定申告";
        assert_eq!(tag_archive_penalty(query, tag), -0.25);
        assert_eq!(tag_archive_penalty("tag 国税庁", tag), 0.0);
        let official = authority_total(
            query,
            "https://www.nta.go.jp/ja",
            "国税庁",
            &["official site"],
        );
        let tabloid = authority_total(query, tag, "国税庁 確定申告", &["bing"]);
        assert!(official > tabloid);
        let gov = authority_total(query, "https://www.nta.go.jp/taxes/", "確定申告", &["bing"]);
        assert!(gov > tabloid);
    }

    #[test]
    fn generic_wikipedia_loses_to_named_product_on_pricing_queries() {
        let query = "OpenAI API 料金 公式";
        let wiki = "https://ja.wikipedia.org/wiki/アプリケーションプログラミングインタフェース";
        assert_eq!(generic_wikipedia_penalty(query, wiki, "API"), -0.35);
        assert!(
            authority_total(
                query,
                "https://openai.com/api/pricing/",
                "API Pricing",
                &["bing"]
            ) > authority_total(query, wiki, "API", &["wikipedia"])
        );
        let query = "Supabase 料金 プラン";
        let kiro = "https://ja.wikipedia.org/wiki/Kiro";
        assert_eq!(generic_wikipedia_penalty(query, kiro, "Kiro"), -0.35);
        assert!(
            authority_total(query, "https://supabase.com/pricing", "Pricing", &["bing"])
                > authority_total(query, kiro, "Kiro", &["wikipedia"])
        );
        assert_eq!(
            generic_wikipedia_penalty(query, "https://en.wikipedia.org/wiki/Supabase", "Supabase"),
            0.0
        );
        assert_eq!(generic_wikipedia_penalty("Rust 入門", kiro, "Kiro"), 0.0);
    }

    #[test]
    fn reciprocal_ranks_discount_late_votes_without_counting_sources_twice() {
        assert_eq!(normalized_rrf(&[]), 0.0);
        assert_eq!(normalized_rrf(&[1, 1]), 1.0);
        assert_eq!(normalized_rrf(&[1, 62]), 0.75);
        assert_eq!(normalized_rrf(&[62, 1]), 0.75);
        assert!(normalized_rrf(&[5, 5]) > normalized_rrf(&[6, 6]));
    }

    #[test]
    fn freshness_decays_and_rejects_unknown_or_future_dates() {
        let now = "2026-05-01T00:00:00Z".parse().unwrap();
        for raw in [
            "2026-05-01",
            "2026-05-01T00:00:00",
            "2026-05-01T09:00:00+09:00",
            "Fri, 01 May 2026 00:00:00 GMT",
        ] {
            assert_eq!(freshness(Some(raw), now), 1.0, "{raw}");
        }
        assert_eq!(freshness(Some("2026-04-01"), now), 0.5);
        for raw in [
            None,
            Some("2026"),
            Some("2026-02-30"),
            Some("2026-05-01T00:00:01Z"),
        ] {
            assert_eq!(freshness(raw, now), 0.0);
        }
    }

    #[test]
    fn introductory_queries_lift_matching_guides_only() {
        let score = |query: &str, path: &str, title: &str| {
            let result = SearchResult::new(format!("https://docs.example/{path}"), title);
            let options = RankingOptions {
                relevance: 1.0,
                ..Default::default()
            };
            let (raw, score, _) = score_candidate(
                &result,
                1.0,
                &query_terms(query),
                query,
                &options,
                &RankingSignals::new(query, None),
                Utc::now(),
            );
            assert_eq!(score.total(), 1.0 + score.relevance);
            (raw, score.relevance)
        };
        for query in [
            "How to use Rust",
            "Rust intro",
            "Rust introduction",
            "Rust basics",
            "getting started with Rust",
            "Rust tutorial",
            "Rustとは",
            "Rust 入門",
            "Rustの使い方",
        ] {
            let (raw, reference) = score(query, "api", "Rust");
            assert_eq!(reference, raw);
            for path in [
                "guide",
                "tutorial",
                "concepts",
                "intro",
                "getting-started",
                "book",
            ] {
                let (raw, guide) = score(query, path, "Rust");
                assert!(guide > reference, "{query} / {path}");
                assert_eq!(guide, raw * 1.02);
            }
        }
        for title in ["Rust Guide", "Rustとは", "Rust 入門", "Rustの使い方"] {
            let (raw, guide) = score("Rust basics", "index", title);
            assert!(guide > raw);
        }
        for (query, path) in [
            ("Rust API", "guide"),
            ("Rust introspection", "book"),
            ("Rust basics", "guidebook"),
            ("Rust basics", "api?q=guide"),
        ] {
            let (raw, value) = score(query, path, "Rust");
            assert_eq!(value, raw);
        }
        assert_eq!(score("Rust basics", "guide", "Unrelated"), (0.0, 0.0));
    }

    #[test]
    fn mdn_adjustment_is_small_and_requires_a_non_web_topic() {
        let mdn = "https://developer.mozilla.org/en-US/docs/Web/API";
        let other = "https://developer.mozilla.org.example.org/api";
        for query in ["Rust ownership", "Python 入門", "Linux kernel"] {
            let difference = authority(query, other) - authority(query, mdn);
            assert!(difference > 0.0 && difference < 0.01, "{query}");
        }
        for query in [
            "array map",
            "Rust Web",
            "Rust JS",
            "Python JavaScript",
            "Rust CSS",
            "Linux HTML",
            "Python DOM",
            "Rust HTTP/2",
            "Rust SVG",
            "Linux browser",
            "Rust fetch API",
            "Rust WebAssembly",
            "Python ブラウザ",
            "Rust MDN",
        ] {
            assert!(authority(query, mdn) >= authority(query, other), "{query}");
        }
        assert_eq!(authority("MDN fetch API", mdn), 1.0);
    }

    #[test]
    fn freshness_rewards_only_matching_text() {
        let now = "2026-05-01T00:00:00Z".parse().unwrap();
        let options = RankingOptions {
            text_match: 1.0,
            ..Default::default()
        };
        let mut hit = SearchResult::new("https://a.test", "runtime");
        hit.published_date = Some("2026-05-01".into());
        let score = |query| {
            score_candidate(
                &hit,
                1.0,
                &query_terms(query),
                query,
                &options,
                &RankingSignals::default(),
                now,
            )
            .1
        };
        assert_eq!(score("runtime").freshness, 0.35);
        assert_eq!(score("other").freshness, 0.0);
    }

    #[test]
    fn recent_intent_doubles_recency_and_exact_phrases_earn_extra_credit() {
        let now = "2026-05-01T00:00:00Z".parse().unwrap();
        let options = RankingOptions {
            text_match: 1.0,
            ..Default::default()
        };
        let text = r#"latest "rust release""#;
        let understanding = QueryUnderstanding::analyze(text);
        let signals = RankingSignals::new(text, Some(&understanding));
        let score = |title: &str, signals: &RankingSignals| {
            let mut hit = SearchResult::new("https://a.test", title);
            hit.published_date = Some("2026-05-01".into());
            score_candidate(&hit, 1.0, &query_terms(text), text, &options, signals, now).1
        };
        let exact = score("rust release", &signals);
        let split = score("release of rust", &signals);
        assert!(exact.text_match > split.text_match);
        assert!(exact.freshness > 0.0);
        let ordinary = RankingSignals {
            recent: false,
            ..signals
        };
        assert_eq!(
            exact.freshness,
            2.0 * score("rust release", &ordinary).freshness
        );
    }

    #[test]
    fn stuffing_is_bounded_and_requires_repeated_whole_words() {
        let penalty = |hit: &SearchResult| {
            let title = hit.title.to_lowercase();
            let snippet = hit
                .content
                .chars()
                .take(600)
                .collect::<String>()
                .to_lowercase();
            spam_penalty(&title, &snippet, &hit.url)
        };
        let mut hit = SearchResult::new(
            "https://a.test/free-free-free-free",
            "free free free software",
        );
        assert_eq!(penalty(&hit), 0.0);
        hit.title = "Free! FREE-free free".into();
        assert_eq!(penalty(&hit), 1.0);
        hit.url = "https://free-free-free-free.test/".into();
        assert_eq!(penalty(&hit), 1.5);
        hit.title.clear();
        assert_eq!(penalty(&hit), 0.5);
        hit.content = "無料版 ".repeat(10);
        assert_eq!(penalty(&hit), 1.5);
    }

    #[test]
    fn quality_breaks_ties_across_hosts_only_when_enabled() {
        let rank = |text_match| {
            let mut container = ResultContainer::new();
            for host in ["spam", "clean", "other"] {
                let title = match host {
                    "spam" => "rust rust rust rust",
                    "clean" => "rust tutorial",
                    _ => "rust reference",
                };
                container.extend(
                    host,
                    1.0,
                    vec![EngineItem::Result(SearchResult::new(
                        format!("https://{host}.test/"),
                        title,
                    ))],
                );
            }
            container.close_with(
                |_| 1.0,
                &query_terms("rust"),
                "rust",
                &RankingOptions {
                    text_match,
                    ..Default::default()
                },
            );
            container
                .ordered()
                .iter()
                .map(|r| r.engines[0].clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(rank(0.0), ["spam", "clean", "other"]);
        assert_eq!(rank(0.1), ["clean", "other", "spam"]);
    }

    #[test]
    fn explanations_follow_merged_votes_and_stay_out_of_json() {
        let mut container = ResultContainer::new();
        let item = || EngineItem::Result(SearchResult::new("https://example.test/", "runtime"));
        container.extend("a", 1.0, vec![item(), item()]);
        let other = EngineItem::Result(SearchResult::new("https://other.test/", "other"));
        container.extend("b", 1.0, vec![other, item()]);
        let mut reports = Vec::new();
        container.close_with_explanations(
            |_| 1.0,
            &query_terms("runtime"),
            "runtime",
            &RankingOptions {
                consensus: 1.0,
                text_match: 1.0,
                ..Default::default()
            },
            |hit, score| {
                assert_eq!(hit.score, score.total());
                reports.push(score);
            },
        );
        assert_eq!(reports.len(), 2);
        let score = reports[0];
        assert_eq!(score.position, 3.0);
        assert_eq!(score.agreement, 0.5 * (1.0 + 61.0 / 62.0) / 2.0);
        assert_eq!(score.text_match, 0.7);
        let hit = &container.ordered()[0];
        assert_eq!(hit.score, score.position + score.agreement + 0.7);
        let json = serde_json::to_value(hit).unwrap();
        assert!(json.get("agreement").is_none());
        assert!(json.get("breakdown").is_none());
    }

    fn urls(results: &[SearchResult]) -> Vec<&str> {
        results.iter().map(|result| result.url.as_str()).collect()
    }

    fn pages(urls: &[&str]) -> Vec<SearchResult> {
        urls.iter()
            .map(|url| SearchResult::new(*url, "page"))
            .collect()
    }

    #[test]
    fn diversity_defers_excess_pages_in_rank_order_without_dropping_any() {
        let ranked = [
            "https://a.test/1",
            "https://www.a.test/2",
            "https://m.a.test/3",
            "https://b.test/1",
            "https://a.test/4",
            "https://c.test/1",
        ];
        assert_eq!(
            urls(&diversify_by_host(pages(&ranked), 2, None)),
            [
                "https://a.test/1",
                "https://www.a.test/2",
                "https://b.test/1",
                "https://c.test/1",
                "https://m.a.test/3",
                "https://a.test/4",
            ],
            "www and mobile hosts share one allowance"
        );
        assert_eq!(
            urls(&diversify_by_host(pages(&ranked), 1, None)),
            [
                "https://a.test/1",
                "https://b.test/1",
                "https://c.test/1",
                "https://www.a.test/2",
                "https://m.a.test/3",
                "https://a.test/4",
            ]
        );
    }

    #[test]
    fn diversity_leaves_the_order_alone_when_there_is_nothing_to_spread() {
        let single = ["https://a.test/1", "https://a.test/2", "https://a.test/3"];
        assert_eq!(urls(&diversify_by_host(pages(&single), 1, None)), single);
        let mixed = ["https://a.test/1", "https://a.test/2", "https://b.test/1"];
        assert_eq!(urls(&diversify_by_host(pages(&mixed), 0, None)), mixed);
        assert_eq!(urls(&diversify_by_host(pages(&mixed), 2, None)), mixed);
        assert!(diversify_by_host(Vec::new(), 1, None).is_empty());
        // Separate subdomains are separate sites; hostless rows are never moved.
        let hosts = [
            "https://docs.a.test/1",
            "https://blog.a.test/1",
            "keyvalue:1",
            "keyvalue:2",
        ];
        assert_eq!(urls(&diversify_by_host(pages(&hosts), 1, None)), hosts);
    }

    #[test]
    fn diversity_exempts_the_named_site_and_navigational_queries() {
        let ranked = [
            "https://docs.python.org/1",
            "https://docs.python.org/2",
            "https://blog.test/1",
            "https://blog.test/2",
            "https://other.test/1",
        ];
        let order = |query: &str| {
            let understanding = QueryUnderstanding::analyze(query);
            urls(&diversify_for_query(
                pages(&ranked),
                1,
                query,
                &understanding,
            ))
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>()
        };
        assert_eq!(
            order("python dict get"),
            [
                "https://docs.python.org/1",
                "https://docs.python.org/2",
                "https://blog.test/1",
                "https://other.test/1",
                "https://blog.test/2",
            ]
        );
        assert_eq!(order("blog.test"), ranked, "a named host is navigational");
        assert_eq!(order("dict get")[1], "https://blog.test/1");
        // Every language edition belongs to the exempt encyclopedia.
        let wiki = [
            "https://ja.wikipedia.org/1",
            "https://ja.wikipedia.org/2",
            "https://a.test/1",
        ];
        assert_eq!(
            urls(&diversify_by_host(pages(&wiki), 1, Some("wikipedia.org"))),
            wiki
        );
    }

    #[test]
    fn breakdowns_omit_passes_that_did_not_run() {
        let mut score = ScoreBreakdown {
            position: 1.0,
            relevance: 2.0,
            agreement: 0.5,
            text_match: 0.25,
            freshness: 0.0,
            spam_penalty: 0.25,
            page_factor: 0.5,
            authority: -1.0,
            language: 0.5,
            embedding: 0.0,
            site_promotion: 0.0,
        };
        assert_eq!(score.total(), 1.25);
        let json = serde_json::to_value(score).unwrap();
        assert_eq!(json.as_object().unwrap().len(), 9);
        assert_eq!(
            serde_json::from_value::<ScoreBreakdown>(json).unwrap(),
            score
        );
        score.embedding = 0.75;
        score.site_promotion = 2.0;
        assert_eq!(score.total(), 4.0);
        let json = serde_json::to_value(score).unwrap();
        assert_eq!(json["embedding"], 0.75);
        assert_eq!(json["site_promotion"], 2.0);
    }

    #[test]
    fn order_results_keeps_one_category_together() {
        // Upstream get_ordered_results: results of one category are spread with
        // at most eight neighbours between them, and nothing is dropped.
        let mut results = Vec::new();
        for index in 0..4 {
            let mut image = SearchResult::new(format!("https://img.example.com/{index}"), "img");
            image.category = "images".into();
            image.template = super::super::Template::Images;
            image.score = 1.0;
            results.push(image);
            let mut web = SearchResult::new(format!("https://web.example.com/{index}"), "web");
            web.category = "general".into();
            web.score = 10.0 - index as f64;
            results.push(web);
        }
        order_results(&mut results);
        let ordered = &results;
        // The higher scored web results keep their order at the front ...
        assert_eq!(
            ordered[..4]
                .iter()
                .map(|r| r.url.as_str())
                .collect::<Vec<_>>(),
            [
                "https://web.example.com/0",
                "https://web.example.com/1",
                "https://web.example.com/2",
                "https://web.example.com/3",
            ]
        );
        // ... and the lower scored image group follows as one block.
        assert!(
            ordered[4..]
                .iter()
                .all(|r| r.url.contains("img.example.com"))
        );
    }

    #[test]
    fn page_languages_are_read_from_urls() {
        assert_eq!(
            page_language("https://docs.python.org/ja/3/library/"),
            Some("ja")
        );
        assert_eq!(
            page_language("https://developer.mozilla.org/en-US/docs/Web"),
            Some("en")
        );
        assert_eq!(
            page_language("https://learn.microsoft.com/ja-jp/azure/"),
            Some("ja")
        );
        assert_eq!(page_language("https://ja.react.dev/learn"), Some("ja"));
        assert_eq!(
            page_language("https://www.kernel.org/doc/html/latest/translations/zh_CN/index.html"),
            Some("zh")
        );
        assert_eq!(page_language("https://docs.python.org/3/library/"), None);
        assert_eq!(page_language("https://example.org/de-facto-standard"), None);
        assert_eq!(page_language("https://id.atlassian.com/login"), None);
        assert_eq!(page_language("https://no.example.com/status"), None);
        assert_eq!(
            page_language("https://fastapi.tiangolo.com/hi/"),
            Some("hi")
        );
        assert_eq!(
            page_language("https://docs.github.com/cn/enterprise-server@3.2/actions"),
            Some("zh")
        );
        assert_eq!(page_language("https://ja.wikipedia.org/wiki/X"), None);
    }

    #[test]
    fn pages_in_the_query_language_are_preferred() {
        let ja = "https://developer.mozilla.org/ja/docs/Web/JavaScript";
        let en = "https://developer.mozilla.org/en-US/docs/Web/JavaScript";
        let fr = "https://developer.mozilla.org/fr/docs/Web/JavaScript";
        assert!(page_language_adjustment("mdn javascript 入門", ja) > 0.0);
        assert_eq!(page_language_adjustment("mdn javascript 入門", en), 0.0);
        assert!(page_language_adjustment("mdn javascript intro", ja) < 0.0);
        assert!(page_language_adjustment("mdn javascript intro", fr) < 0.0);
        assert_eq!(page_language_adjustment("mdn javascript intro", en), 0.0);
        // Korean query: /ko/ pages lift, English stays neutral, others sink
        let ko = "https://developer.mozilla.org/ko/docs/Web/JavaScript";
        assert!(page_language_adjustment("mdn javascript 입문", ko) > 0.0);
        assert_eq!(page_language_adjustment("mdn javascript 입문", en), 0.0);
        assert!(page_language_adjustment("mdn javascript 입문", ja) < 0.0);
    }

    #[test]
    fn localized_docs_share_authority_only_across_known_locales() {
        assert_eq!(authority("react hooks", "https://ko.react.dev/learn"), 1.0);
        assert_eq!(
            authority("postgresql 公式", "https://www.postgresql.jp/"),
            1.0
        );
        assert_eq!(
            canonical_host_for_query("postgresql"),
            Some("postgresql.org")
        );
        assert_eq!(authority("react hooks", "https://evil.react.dev/"), 0.4);
        assert_eq!(authority("rust", "https://users.rust-lang.org/"), 0.4);
        assert!(!canonical_matches("ko.ja.react.dev", "ja.react.dev"));
    }

    #[test]
    fn canonical_subsites_do_not_lend_authority_to_neighbours() {
        // docs.rust-lang.org is exact: the forum next door is not "the docs"
        assert_eq!(
            authority("rust traits", "https://doc.rust-lang.org/book/"),
            1.0
        );
        assert!(authority("rust traits", "https://users.rust-lang.org/t/x") < 1.0);
        // a whole-site canonical still covers its subdomains
        assert_eq!(
            authority("numpy indexing", "https://numpy.org/doc/stable/"),
            1.0
        );
        assert_eq!(
            authority("wikipedia tokyo", "https://ja.wikipedia.org/wiki/東京"),
            1.0
        );
    }

    #[test]
    fn wrong_language_wikipedia_is_penalised() {
        // English query: en/simple fine, cs/gan are noise
        assert_eq!(
            wikipedia_language_penalty("tokyo wikipedia", "https://en.wikipedia.org/wiki/Tokyo"),
            0.0
        );
        assert!(
            wikipedia_language_penalty("tokyo wikipedia", "https://cs.wikipedia.org/wiki/Tokyo")
                < 0.0
        );
        assert!(
            wikipedia_language_penalty("tokyo wikipedia", "https://gan.wikipedia.org/wiki/Tokyo")
                < 0.0
        );
        // Japanese query: ja fine, en is noise
        assert_eq!(
            wikipedia_language_penalty("富士山 wikipedia", "https://ja.wikipedia.org/wiki/富士山"),
            0.0
        );
        assert!(
            wikipedia_language_penalty(
                "富士山 wikipedia",
                "https://en.wikipedia.org/wiki/Mount_Fuji"
            ) < 0.0
        );
        // Korean query: ko fine, en and ja are noise
        assert_eq!(
            wikipedia_language_penalty("서울 wikipedia", "https://ko.wikipedia.org/wiki/서울"),
            0.0
        );
        assert!(
            wikipedia_language_penalty("서울 wikipedia", "https://en.wikipedia.org/wiki/Seoul")
                < 0.0
        );
        assert!(
            wikipedia_language_penalty("서울 wikipedia", "https://ja.wikipedia.org/wiki/ソウル")
                < 0.0
        );
        // non-wikipedia hosts are untouched
        assert_eq!(
            wikipedia_language_penalty("tokyo", "https://tokyo.rs/"),
            0.0
        );
    }

    #[test]
    fn canonical_host_for_query_finds_the_named_site() {
        assert_eq!(
            canonical_host_for_query("python dict get method"),
            Some("docs.python.org")
        );
        assert_eq!(
            canonical_host_for_query("rust traits"),
            Some("doc.rust-lang.org")
        );
        assert_eq!(
            canonical_host_for_query("docker compose reference"),
            Some("docs.docker.com")
        );
        assert_eq!(canonical_host_for_query("some random topic"), None);
    }

    #[test]
    fn named_site_exemption_follows_the_longest_authority_match() {
        let query = "docker hub";
        let hub = "https://hub.docker.com";
        let docs = "https://docs.docker.com";
        assert_eq!(canonical_host_for_query(query), Some("hub.docker.com"));
        assert_eq!(authority(query, hub), 1.0);
        assert!(authority(query, docs) < 1.0);
        let urls = [
            format!("{hub}/one"),
            format!("{hub}/two"),
            format!("{docs}/one"),
            format!("{docs}/two"),
            "https://example.org/".into(),
        ];
        let results = urls.iter().map(|url| SearchResult::new(url, url)).collect();
        let ranked = diversify_by_host(results, 1, canonical_host_for_query(query));
        assert_eq!(
            ranked.iter().map(|result| &result.url).collect::<Vec<_>>(),
            [&urls[0], &urls[1], &urls[2], &urls[4], &urls[3]]
        );
    }

    #[test]
    fn host_allowances_distinguish_ipv6_and_normalize_dns_dots() {
        let urls = [
            "https://[2001:db8::1]/a",
            "https://[2001:db8::1]:8080/b",
            "https://[2001:db8::2]/a",
            "https://example.org./a",
            "https://EXAMPLE.ORG/b",
            "https://example.net/a",
        ];
        let results = urls
            .iter()
            .map(|url| SearchResult::new(*url, *url))
            .collect();
        let ranked = diversify_by_host(results, 1, None);
        assert_eq!(
            ranked
                .iter()
                .map(|result| result.url.as_str())
                .collect::<Vec<_>>(),
            [urls[0], urls[2], urls[3], urls[5], urls[1], urls[4]]
        );
    }

    #[test]
    fn non_finite_ranking_inputs_yield_numeric_breakdown_fields() {
        let result = SearchResult::new("https://example.org/rust", "rust");
        for weight in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 1e18] {
            let options = RankingOptions {
                relevance: weight,
                authority: weight,
                consensus: weight,
                text_match: weight,
            };
            let (_, breakdown, _) = score_candidate(
                &result,
                f64::INFINITY,
                &query_terms("rust"),
                "rust",
                &options,
                &RankingSignals::default(),
                Utc::now(),
            );
            assert_eq!(breakdown.total(), 0.0);
            let json = serde_json::to_value(breakdown).unwrap();
            assert!(
                json.as_object()
                    .unwrap()
                    .values()
                    .all(|field| field.is_number())
            );
        }
    }

    #[test]
    fn alias_credit_is_capped_per_concept_and_obeys_snippet_limit() {
        let query = QueryUnderstanding::analyze("ai");
        let signals = RankingSignals::new("ai", Some(&query));
        let score = |title: &str, body: &str| {
            let title_lower = title.to_lowercase();
            let snippet_lower: String = body.chars().take(600).collect::<String>().to_lowercase();
            text_match(&title_lower, &snippet_lower, &[], &signals)
        };
        assert_eq!(score("Email", "html"), 0.0);
        assert_eq!(score("人工知能", ""), score("人工知能 인공지능", ""));
        assert_eq!(score("", "Artificial intelligence"), 0.15 * 0.3);
        assert_eq!(score("", &format!("{} AI", "x".repeat(600))), 0.0);
    }

    #[test]
    fn title_and_snippet_matches_are_counted_separately_from_the_url() {
        let terms = query_terms("async runtime tutorial");
        let signals = RankingSignals::default();
        let titled = text_match(
            "async runtime tutorial",
            "how to use the runtime",
            &terms,
            &signals,
        );
        let snippet_only = text_match(
            "Some page",
            "an async runtime tutorial for beginners",
            &terms,
            &signals,
        );
        let missing = text_match("Unrelated", "nothing here", &terms, &signals);
        assert!(titled > snippet_only, "{titled} vs {snippet_only}");
        assert!(snippet_only > missing);
        assert_eq!(missing, 0.0);
        assert_eq!(text_match("anything", "anything", &[], &signals), 0.0);
    }

    #[test]
    fn consensus_grows_with_the_number_of_sources() {
        assert_eq!(consensus(0), 0.0);
        assert_eq!(consensus(1), 0.0);
        assert_eq!(consensus(2), 0.5);
        assert!(consensus(3) > consensus(2));
        assert!(consensus(10) < 1.0, "it never reaches one");
    }

    #[test]
    fn identifiers_in_the_query_boost_the_matching_url() {
        let terms = query_terms("http semantics rfc 9110");
        let exact = relevance(
            "https://www.rfc-editor.org/rfc/rfc9110",
            "RFC 9110: HTTP Semantics",
            "",
            &terms,
        );
        let other = relevance(
            "https://www.rfc-editor.org/rfc/rfc2616",
            "RFC 2616: HTTP/1.1",
            "",
            &terms,
        );
        assert!(exact > other, "{exact} should beat {other}");
    }

    #[test]
    fn the_canonical_host_follows_the_query_wording() {
        // "docker hub" asks for the hub, "docker run reference" for the docs
        assert_eq!(
            authority("docker hub", "https://hub.docker.com/_/nginx"),
            1.0
        );
        assert!(authority("docker hub", "https://docs.docker.com/engine/") < 1.0);
        assert_eq!(
            authority("docker run reference", "https://docs.docker.com/reference/"),
            1.0
        );
        assert!(authority("docker run reference", "https://hub.docker.com/_/nginx") < 1.0);
    }

    #[test]
    fn authority_lifts_canonical_and_demotes_mirrors() {
        // naming arxiv: the canonical host wins, wikipedia loses
        assert_eq!(
            authority(
                "attention is all you need arxiv",
                "https://arxiv.org/abs/1706.03762"
            ),
            1.0
        );
        assert!(
            authority(
                "attention is all you need arxiv",
                "https://en.wikipedia.org/wiki/Attention"
            ) < 0.5
        );
        // naming docker: official docs win, a mirror is pushed to the floor
        assert_eq!(
            authority(
                "docker compose file reference",
                "https://docs.docker.com/reference/compose-file/"
            ),
            1.0
        );
        assert_eq!(
            authority(
                "docker compose file reference",
                "https://docker-docs.uclv.cu/compose/compose-file/"
            ),
            0.0
        );
        // a named site in the list is lifted to its canonical host
        assert_eq!(authority("tokio async runtime", "https://tokio.rs/"), 1.0);
        // no listed site named: everything sits in the middle
        assert_eq!(authority("some random topic", "https://example.com/"), 0.5);
        // a mirror of an unnamed site is still demoted
        assert_eq!(authority("some docs", "https://docker-docs.uclv.cu/x"), 0.2);
        // pricing/doc vendors lift official hosts while keeping bare github repo queries neutral
        assert!(authority("openai api pricing", "https://openai.com/api/pricing") > 0.8);
        assert!(authority("openai api pricing", "https://vercel.com/ai-gateway") < 0.5);
        assert!(authority("anthropic claude api pricing", "https://anthropic.com/api") > 0.8);
        assert!(authority("cloudflare workers 料金", "https://www.cloudflare.com/") > 0.8);
        assert_eq!(
            authority(
                "github actions workflow syntax",
                "https://docs.github.com/actions/reference/workflow-syntax"
            ),
            1.0
        );
        assert_eq!(
            authority("some repo github", "https://github.com/example/repo"),
            0.5
        );
    }

    fn page_score(query: &str, url: &str, title: &str) -> ScoreBreakdown {
        score_candidate(
            &SearchResult::new(url, title),
            1.0,
            &query_terms(query),
            query,
            &RankingOptions {
                authority: 8.0,
                relevance: 4.0,
                ..Default::default()
            },
            &RankingSignals::new(query, Some(&QueryUnderstanding::analyze(query))),
            Utc::now(),
        )
        .1
    }

    #[test]
    fn named_github_repository_beats_project_tutorial() {
        let query = "tokio-rs tokio GitHub";
        let repo = "https://github.com/tokio-rs/tokio";
        let root = page_score(query, repo, "tokio-rs/tokio");
        let tutorial = page_score(
            query,
            "https://tokio.rs/tokio/tutorial/hello-tokio",
            "Hello Tokio",
        );
        assert_eq!(root.authority, 4.0);
        assert!(root.total() > tutorial.total());
        for other in ["tokio-rs tokio", "tokio-rs tokio githubish"] {
            assert!(page_score(other, repo, "Tokio").authority < 0.0);
        }
        for path in [
            "tokio-rs/tokio/issues",
            "topics/tokio",
            "tokio-rs",
            "other/tokio-course",
        ] {
            assert!(
                page_score(query, &format!("https://github.com/{path}"), "Tokio").authority < 0.0
            );
        }
    }

    #[test]
    fn wikipedia_lists_lose_authority_only_for_non_list_queries() {
        let article = "https://en.wikipedia.org/wiki/Internet_protocol_suite";
        let list = "https://en.wikipedia.org/wiki/List_of_TCP_and_UDP_port_numbers";
        for query in [
            "tcp ip wikipedia",
            "tcp ip list wikipedia",
            "一覧 wikipedia",
            "목록 wikipedia",
        ] {
            let reference = page_score(query, article, "Internet protocol suite").authority;
            for (url, title) in [(list, "Ports"), (article, "List of ports")] {
                let score = page_score(query, url, title).authority;
                if query == "tcp ip wikipedia" {
                    assert!(score < reference);
                } else {
                    assert_eq!(score, reference);
                }
            }
        }
        assert_eq!(
            page_score(
                "tcp ip",
                "https://example.org/wiki/List_of_TCP",
                "List of TCP"
            )
            .authority,
            0.0
        );
    }

    #[test]
    fn documentation_page_types_follow_explicit_intent() {
        let score = |query: &str, path: &str| {
            page_score(
                query,
                &format!("https://docs.python.org/3/{path}/index.html"),
                "Python",
            )
            .authority
        };
        for (path, terms) in [
            ("faq", &["faq", "frequently asked", "よくある質問"][..]),
            (
                "c-api",
                &["c api", "c-api", "cpython", "extension", "c拡張"][..],
            ),
        ] {
            let query = "python list methods documentation";
            assert!(score(query, path) < score(query, "library"));
            for term in terms {
                let query = format!("python {term}");
                assert_eq!(score(&query, path), score(&query, "library"));
            }
        }
        for term in [
            "tutorial",
            "入門",
            "チュートリアル",
            "입문",
            "튜토리얼",
            "getting started",
        ] {
            let query = format!("python {term}");
            assert!(score(&query, "tutorial") > score(&query, "library"));
        }
        assert_eq!(score("python", "tutorial"), score("python", "library"));
    }

    #[test]
    fn resolver_results_keep_a_clean_positive_authority_lift() {
        let options = RankingOptions {
            authority: 8.0,
            ..Default::default()
        };
        let authority_of = |engines: &[&str], query: &str, url: &str| {
            let mut result = SearchResult::new(url, "page");
            result.engines = engines.iter().map(|engine| (*engine).to_string()).collect();
            score_candidate(
                &result,
                1.0,
                &query_terms(query),
                query,
                &options,
                &RankingSignals::default(),
                Utc::now(),
            )
            .1
            .authority
        };
        for (query, url) in [
            ("tokio-rs/tokio github", "https://github.com/tokio-rs/tokio"),
            ("docs.rs tokio", "https://docs.rs/tokio/latest/tokio/"),
            ("rust crate anyhow", "https://docs.rs/anyhow/latest/anyhow/"),
        ] {
            assert!(
                authority(query, url) < 0.5,
                "{query}: the raw table penalizes {url}"
            );
            assert!(
                authority_of(&["web"], query, url) < 0.0,
                "{query}: an ordinary engine keeps the penalty"
            );
            assert_eq!(
                authority_of(&["resolver"], query, url),
                4.0,
                "{query}: a resolver URL gets the full canonical lift"
            );
            assert_eq!(
                authority_of(&["resolver", "web"], query, url),
                4.0,
                "{query}: a resolver vote alone floors the merged result"
            );
        }
    }

    #[test]
    fn relevance_suppresses_zero_hits_and_mixed_script_boilerplate() {
        let ja_terms = query_terms("Cloudflare Workers 料金 プラン");
        assert_eq!(
            relevance(
                "https://example.org/deep/unrelated/page",
                "Unrelated",
                "nothing matches",
                &ja_terms
            ),
            0.0
        );
        let boilerplate = relevance(
            "https://developer.mozilla.org/ja/docs/Web/CSS/Layout_cookbook",
            "CSS レイアウト プラン",
            "料金とプランの説明",
            &ja_terms,
        );
        let targeted = relevance(
            "https://www.cloudflare.com/ja-jp/plans/developer-platform/",
            "Cloudflare Workers プラン",
            "Cloudflare Workers の料金プラン",
            &ja_terms,
        );
        assert!(boilerplate < 0.2, "got {boilerplate}");
        assert!(targeted > 0.8, "got {targeted}");
    }

    #[test]
    fn prepared_text_preserves_unicode_boundaries() {
        let url = "https://example.org/%C4%B0/%E9%89%84";
        let title = "İstanbul ΣΟΣ";
        let content = format!("{}İafter", "日".repeat(599));
        let text = PreparedText::new(url, title, &content);
        assert_eq!(
            &text.heading[..text.url_len],
            "https://example.org/i\u{307}/鉄"
        );
        assert_eq!(text.title(), title.to_lowercase());
        assert_eq!(
            text.body,
            content.chars().take(600).collect::<String>().to_lowercase()
        );
    }

    #[test]
    fn unmatched_mdn_filter_drops_noise_and_keeps_relevant_hits() {
        let is_unmatched_mdn_result = |result: &SearchResult, terms: &[String]| {
            let text = PreparedText::new(&result.url, &result.title, &result.content);
            is_unmatched_mdn_result(result, &text, terms)
        };
        let make = |engines: &[&str], url: &str, title: &str, content: &str| SearchResult {
            url: url.to_string(),
            title: title.to_string(),
            content: content.to_string(),
            engines: engines.iter().map(|s| (*s).to_string()).collect(),
            ..SearchResult::default()
        };
        let cf_terms = query_terms("Cloudflare Workers 料金 プラン");
        let mdn_noise = make(
            &["mdn"],
            "https://developer.mozilla.org/ja/docs/Web/CSS/Layout_cookbook",
            "CSS レイアウト料理帳",
            "プランと料金の例",
        );
        assert!(is_unmatched_mdn_result(&mdn_noise, &cf_terms));

        let mdn_zero = make(
            &["mdn"],
            "https://developer.mozilla.org/ja/docs/Learn/Express",
            "Express チュートリアル",
            "本番環境への展開",
        );
        assert!(is_unmatched_mdn_result(&mdn_zero, &cf_terms));

        // Multi-engine consensus and non-MDN results are never dropped.
        let consensus = make(
            &["mdn", "mwmbl"],
            "https://developer.mozilla.org/ja/docs/Web/CSS/Layout_cookbook",
            "CSS レイアウト料理帳",
            "プランと料金の例",
        );
        assert!(!is_unmatched_mdn_result(&consensus, &cf_terms));
        let other = make(
            &["wikipedia"],
            "https://ja.wikipedia.org/wiki/Docker",
            "Docker",
            "コンテナ技術",
        );
        assert!(!is_unmatched_mdn_result(&other, &cf_terms));

        // Matching ASCII terms and site-selector-only queries stay intact.
        let fetch_terms = query_terms("fetch API 使い方");
        let mdn_hit = make(
            &["mdn"],
            "https://developer.mozilla.org/ja/docs/Web/API/Fetch_API",
            "Fetch API",
            "リソースを取得する API",
        );
        assert!(!is_unmatched_mdn_result(&mdn_hit, &fetch_terms));

        let selector_only = query_terms("mdn 配列");
        let mdn_array = make(
            &["mdn"],
            "https://developer.mozilla.org/ja/docs/Web/JavaScript/Reference/Global_Objects/Array",
            "Array",
            "配列オブジェクト",
        );
        assert!(!is_unmatched_mdn_result(&mdn_array, &selector_only));
        assert!(!is_unmatched_mdn_result(&mdn_noise, &[]));
    }

    #[test]
    fn japanese_query_terms_split_at_boundaries_and_keep_short_tech_tokens() {
        let terms = query_terms("日本語 ドキュメント");
        assert!(!terms.contains(&"語ド".to_string()));
        assert!(terms.contains(&"日本".to_string()));
        assert!(terms.contains(&"ドキ".to_string()));

        let mixed = query_terms("go 配列 ai");
        assert!(mixed.contains(&"go".to_string()));
        assert!(mixed.contains(&"ai".to_string()));
        assert!(mixed.contains(&"配列".to_string()));

        assert!(!matches_term("https://github.com/org/repo", "git"));
        assert!(matches_term("https://git-scm.com/docs/git-rebase", "git"));
        assert!(!matches_term("https://google.com/", "go"));
    }

    #[test]
    fn official_filler_is_not_a_ranking_term() {
        assert_eq!(query_terms("JAXA 公式サイト"), ["jaxa"]);
        assert_eq!(query_terms("JAXA official website"), ["jaxa"]);
        assert_eq!(query_terms("JAXA公式"), ["jaxa"]);
        assert_eq!(query_terms("鉄 公式"), ["鉄"]);
        assert!(!query_terms("公式").is_empty());
        assert!(!query_terms("official site").is_empty());
        assert!(query_terms("面積の公式").contains(&"公式".to_string()));
        assert!(query_terms("非公式 wiki").contains(&"公式".to_string()));
    }

    #[test]
    fn official_homepage_outscores_third_party_official_roundup() {
        let query = "JAXA 公式サイト";
        let score = |url: &str, title: &str, engine: &str| {
            let hit = SearchResult {
                url: url.into(),
                title: title.into(),
                engines: vec![engine.into()],
                ..SearchResult::default()
            };
            let options = RankingOptions {
                relevance: 1.0,
                authority: 1.0,
                consensus: 1.0,
                text_match: 1.0,
            };
            let signals = RankingSignals::new(query, None);
            let terms = query_terms(query);
            score_candidate(&hit, 1.0, &terms, query, &options, &signals, Utc::now()).1
        };
        let official = score(
            "https://www.jaxa.jp/",
            "JAXA (official website)",
            "official site",
        );
        let roundup = score(
            "https://example.com/matome/jaxa",
            "JAXA｜公式サイトまとめ",
            "bing",
        );
        assert!(official.relevance >= roundup.relevance);
        assert!(official.total() > roundup.total());
    }

    #[test]
    fn mixed_script_and_pricing_authorities_resolve_main_domains() {
        assert_eq!(canonical_host_for_query("react公式"), Some("ja.react.dev"));
        assert_eq!(canonical_host_for_query("aws料金"), Some("aws.amazon.com"));
        assert_eq!(canonical_host_for_query("stripe 料金"), Some("stripe.com"));
        assert_eq!(canonical_host_for_query("claude 料金"), Some("claude.com"));
        assert_eq!(
            canonical_host_for_query("気象庁天気予報"),
            Some("jma.go.jp")
        );
        let pricing_rel = relevance(
            "https://example.com/pricing",
            "Pricing Plans",
            "Monthly plans",
            &query_terms("example 料金"),
        );
        let plain_rel = relevance(
            "https://example.com/about",
            "About Example",
            "Company overview",
            &query_terms("example 料金"),
        );
        assert!(pricing_rel > plain_rel);
        assert!(
            wikipedia_language_penalty("富士山", "https://en.m.wikipedia.org/wiki/Mount_Fuji")
                < 0.0
        );
    }

    #[test]
    fn id_bonus_uses_char_count_not_utf8_bytes() {
        let with_ja_num = relevance("https://example.com/第3", "案内", "説明", &["第3".into()]);
        let with_ja_word = relevance("https://example.com/第章", "案内", "説明", &["第章".into()]);
        assert_eq!(with_ja_num, with_ja_word);
        let rfc = relevance("https://example.com/rfc9110", "x", "x", &["rfc9110".into()]);
        let no_rfc = relevance("https://example.com/other", "x", "x", &["rfc9110".into()]);
        assert!(rfc > no_rfc + 0.2);
    }

    #[test]
    fn single_cjk_query_and_simplified_chinese_wikipedia_are_scored() {
        assert_eq!(query_terms("鉄"), vec!["鉄".to_string()]);
        assert!(
            relevance(
                "https://ja.wikipedia.org/wiki/鉄",
                "鉄 - Wikipedia",
                "鉄は元素",
                &query_terms("鉄"),
            ) > 0.0
        );
        assert_eq!(
            wikipedia_language_penalty("什么是向量检索", "https://zh.wikipedia.org/wiki/向量"),
            0.0
        );
        assert!(
            wikipedia_language_penalty("什么是向量检索", "https://en.wikipedia.org/wiki/Vector")
                < 0.0
        );
    }

    #[test]
    fn glossary_stubs_sink_on_reference_queries_and_stay_neutral_for_definitions() {
        let reference =
            "https://developer.mozilla.org/ja/docs/Web/JavaScript/Reference/Global_Objects/Promise";
        let glossary = "https://developer.mozilla.org/ja/docs/Glossary/Promise";
        let options = RankingOptions {
            authority: 8.0,
            ..Default::default()
        };
        let authority_of = |query: &str, url: &str| {
            let result = SearchResult::new(url, "page");
            score_candidate(
                &result,
                1.0,
                &query_terms(query),
                query,
                &options,
                &RankingSignals::new(query, None),
                Utc::now(),
            )
            .1
            .authority
        };
        for query in [
            "javascript promise 使い方",
            "mdn javascript array",
            "python typing 使い方",
        ] {
            assert!(
                authority_of(query, glossary) < authority_of(query, reference),
                "{query}"
            );
        }
        // Definition-seeking queries keep the stub neutral.
        for query in [
            "what is a promise",
            "promise とは",
            "promise 用語",
            "promise 정의",
            "mdn glossary promise",
        ] {
            assert_eq!(
                authority_of(query, glossary),
                authority_of(query, reference),
                "{query}"
            );
        }
        assert_eq!(
            glossary_stub_penalty("python typing 使い方", glossary),
            -0.08
        );
        assert_eq!(
            glossary_stub_penalty("python typing 使い方", reference),
            0.0
        );
        assert_eq!(
            glossary_stub_penalty(
                "python typing 使い方",
                "https://developer.mozilla.org/ja/docs/Glossary/Python"
            ),
            -0.08
        );
        assert_eq!(
            glossary_stub_penalty(
                "python glossary typing",
                "https://example.org/glossary-museum"
            ),
            0.0
        );
        // The real reference still outranks the stub across hosts.
        assert!(
            authority_of(
                "python typing 使い方",
                "https://docs.python.org/ja/3/library/typing.html"
            ) > authority_of(
                "python typing 使い方",
                "https://developer.mozilla.org/ja/docs/Glossary/Python"
            )
        );
    }

    #[test]
    fn localized_docs_beat_their_english_twins_on_cjk_queries() {
        let options = RankingOptions {
            relevance: 4.0,
            authority: 8.0,
            ..Default::default()
        };
        let scored = |query: &str, url: &str, title: &str| {
            let result = SearchResult::new(url, title);
            score_candidate(
                &result,
                1.0,
                &query_terms(query),
                query,
                &options,
                &RankingSignals::new(query, None),
                Utc::now(),
            )
            .1
        };
        // Identical twins: only the locale marker differs, so the language
        // lift alone decides.
        for (query, ja_url, en_url) in [
            (
                "react hooks 一覧 公式",
                "https://ja.react.dev/reference/react/hooks",
                "https://react.dev/reference/react/hooks",
            ),
            (
                "fastapi チュートリアル 日本語",
                "https://fastapi.tiangolo.com/ja/tutorial/",
                "https://fastapi.tiangolo.com/learn/",
            ),
            (
                "javascript promise 입문",
                "https://developer.mozilla.org/ko/docs/Web/JavaScript/Reference/Global_Objects/Promise",
                "https://developer.mozilla.org/en-US/docs/Web/JavaScript/Reference/Global_Objects/Promise",
            ),
        ] {
            let title = "FastAPI チュートリアル";
            let ja = scored(query, ja_url, title);
            let en = scored(query, en_url, title);
            assert!(
                ja.total() > en.total(),
                "{query}: {} vs {}",
                ja.total(),
                en.total()
            );
        }
        // An English query keeps the English page first.
        let ja = scored(
            "fastapi tutorial",
            "https://fastapi.tiangolo.com/ja/tutorial/",
            "FastAPI チュートリアル",
        );
        let en = scored(
            "fastapi tutorial",
            "https://fastapi.tiangolo.com/learn/",
            "FastAPI チュートリアル",
        );
        assert!(en.total() > ja.total());
        // The lift keeps half its value even when the page matches no term.
        let zero_rel = scored(
            "fastapi チュートリアル",
            "https://fastapi.tiangolo.com/ja/unrelated",
            "無関係",
        );
        assert_eq!(zero_rel.language, 4.0 * 0.45 * 0.5);
        assert_eq!(
            page_language_adjustment("react hooks 一覧", "https://ja.react.dev/learn"),
            0.45
        );
        assert_eq!(
            page_language_adjustment("fastapi チュートリアル", "https://fastapi.tiangolo.com/ja/"),
            0.45
        );
        assert_eq!(
            page_language_adjustment(
                "react hooks 입문",
                "https://developer.mozilla.org/ko/docs/Web"
            ),
            0.45
        );
        assert_eq!(
            page_language_adjustment(
                "react hooks 一覧",
                "https://developer.mozilla.org/ja/docs/Web"
            ),
            0.45
        );
    }
}
