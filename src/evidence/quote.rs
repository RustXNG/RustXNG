//! Quote span identification and quote-to-source verification.
//!
//! All offsets are char offsets into the original source text (see
//! [`crate::evidence`] for the convention).

use std::collections::{BTreeSet, HashMap};
use std::sync::OnceLock;

use regex::Regex;
use rmcp::schemars::{self, JsonSchema};
use serde::{Deserialize, Serialize};

use crate::evidence::{
    EvidenceParagraph, MAX_DOCUMENT_CHARS, Sentence, SourceDocument, SourceTimestamps, char_prefix,
    content_terms, evidence_terms, push_cjk_bigrams, split_sentences,
};

/// Query chars turned into search terms.
const MAX_QUERY_CHARS: usize = 512;
/// Citations checked per report.
const MAX_CITATIONS: usize = 2_000;
/// Sentence length kept per citation, as each check carries its own copy.
const MAX_CITED_CHARS: usize = 2_000;

/// One located quote: the highest-relevance sentence of a top paragraph,
/// with its exact char span in the original source text.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, JsonSchema)]
pub struct LocatedQuote {
    pub quote_id: String,
    pub source_id: String,
    pub source_url: String,
    pub paragraph_id: String,
    pub quote: String,
    pub char_start: usize,
    pub char_end: usize,
    pub score: f64,
    pub matched_terms: Vec<String>,
    pub verified: bool,
    pub timestamps: SourceTimestamps,
}

/// How well a quote matches its source text.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum VerificationStatus {
    ExactMatch,
    NormalizedMatch,
    PartialMatch,
    Mismatch,
}

/// Result of [`verify_quote`]. Spans are char offsets into `source_text`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, JsonSchema)]
pub struct QuoteVerification {
    pub status: VerificationStatus,
    pub matched_char_start: Option<usize>,
    pub matched_char_end: Option<usize>,
    pub similarity: f64,
}

/// One `[n]` citation found in a synthesized report, checked against sources.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, JsonSchema)]
pub struct CitationCheck {
    /// The citation as written, e.g. `[1]`.
    pub citation: String,
    /// The 1-based source index the citation refers to.
    pub source_index: usize,
    /// The sentence containing the citation.
    pub sentence: String,
    /// Whether the cited index exists in the provided sources.
    pub in_range: bool,
    /// Whether the cited source text contains supporting terms of the claim.
    pub supported: bool,
    pub matched_terms: Vec<String>,
}

/// Locates up to `max_quotes` quotes: the best-scoring sentence of each
/// top-relevance paragraph. Scores are the share of distinct query terms
/// (whitespace tokens plus CJK/Hangul bigrams, case-insensitive) contained in
/// the sentence; ties break by paragraph order, then span start.
pub fn locate_quotes(
    query: &str,
    paragraphs: &[EvidenceParagraph],
    timestamps_by_source: &HashMap<String, SourceTimestamps>,
    max_quotes: usize,
) -> Vec<LocatedQuote> {
    locate_quotes_with_sources(query, paragraphs, timestamps_by_source, None, max_quotes)
}

/// Locates up to `max_quotes` quotes and verifies spans against source text.
pub fn locate_quotes_in_sources(
    query: &str,
    paragraphs: &[EvidenceParagraph],
    timestamps_by_source: &HashMap<String, SourceTimestamps>,
    sources_by_id: &HashMap<&str, &str>,
    max_quotes: usize,
) -> Vec<LocatedQuote> {
    locate_quotes_with_sources(
        query,
        paragraphs,
        timestamps_by_source,
        Some(sources_by_id),
        max_quotes,
    )
}

fn locate_quotes_with_sources(
    query: &str,
    paragraphs: &[EvidenceParagraph],
    timestamps_by_source: &HashMap<String, SourceTimestamps>,
    sources_by_id: Option<&HashMap<&str, &str>>,
    max_quotes: usize,
) -> Vec<LocatedQuote> {
    let terms = query_terms(query);
    if terms.is_empty() || max_quotes == 0 {
        return Vec::new();
    }
    let concept_groups = cross_lingual_concept_groups(query, &terms);
    let ascii_needles = ascii_prefilter_needles(&terms, &concept_groups);
    // Best sentence of each paragraph: (score, paragraph index, sentence, terms).
    let mut candidates = Vec::new();
    for (paragraph_index, paragraph) in paragraphs.iter().enumerate() {
        let mut best: Option<(f64, Sentence<'_>, Vec<String>)> = None;
        for sentence in split_sentences(&paragraph.text) {
            // No needles means no ASCII term or alias, so ASCII text cannot match.
            if let Some(needles) = &ascii_needles
                && sentence.text.is_ascii()
                && (needles.is_empty()
                    || !crate::content::ascii_span_has_any_needle(
                        sentence.text.as_bytes(),
                        needles,
                    ))
            {
                continue;
            }
            let lower = sentence.text.to_lowercase();
            let mut matched: Vec<String> = terms
                .iter()
                .filter(|term| crate::results::rank::matches_term(&lower, term.as_str()))
                .cloned()
                .collect();
            let direct_hits = matched.len();
            // Count at most one alias per concept group so synonym lists
            // (e.g. `array`/`arrays`) never inflate a single match.
            let mut concept_hits = 0usize;
            for group in &concept_groups {
                if let Some(&alias) = group
                    .iter()
                    .find(|alias| crate::results::rank::matches_term(&lower, alias))
                {
                    concept_hits += 1;
                    matched.push(alias.to_string());
                }
            }
            if direct_hits == 0 && concept_hits == 0 {
                continue;
            }
            // Direct query terms outrank cross-lingual alias matches.
            let score =
                ((direct_hits as f64 + 0.75 * concept_hits as f64) / terms.len() as f64).min(1.0);
            if best.as_ref().is_none_or(|(top, ..)| score > *top) {
                best = Some((score, sentence, matched));
            }
        }
        if let Some((score, sentence, matched)) = best {
            candidates.push((score, paragraph_index, sentence, matched));
        }
    }
    candidates.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));

    let mut quotes = Vec::new();
    for (score, paragraph_index, sentence, matched) in candidates.into_iter().take(max_quotes) {
        let paragraph = &paragraphs[paragraph_index];
        let char_start = paragraph.char_start + sentence.char_start;
        let char_end = paragraph.char_start + sentence.char_end;
        let verified = match sources_by_id {
            Some(sources) => sources
                .get(paragraph.source_id.as_str())
                .is_some_and(|text| verify_quote_span(sentence.text, text, char_start, char_end)),
            None => {
                // Without the full document, require consistent paragraph offsets.
                let para_len = paragraph.text.chars().count();
                paragraph.char_end.checked_sub(paragraph.char_start) == Some(para_len)
                    && verify_quote_span(
                        sentence.text,
                        &paragraph.text,
                        sentence.char_start,
                        sentence.char_end,
                    )
            }
        };
        quotes.push(LocatedQuote {
            quote_id: format!("{}:q0", paragraph.paragraph_id),
            source_id: paragraph.source_id.clone(),
            source_url: paragraph.source_url.clone(),
            paragraph_id: paragraph.paragraph_id.clone(),
            quote: sentence.text.to_string(),
            char_start,
            char_end,
            score,
            matched_terms: matched,
            verified,
            timestamps: timestamps_by_source
                .get(&paragraph.source_id)
                .cloned()
                .unwrap_or_default(),
        });
    }
    quotes
}

/// Derives needles every ASCII sentence must hit to match; `None` disables.
///
/// Non-ASCII terms are ignored as they never occur in ASCII text. Phrases and
/// sets past the 32-bit hit mask take the unfiltered path.
fn ascii_prefilter_needles<'a>(
    terms: &'a [String],
    concept_groups: &[Vec<&'static str>],
) -> Option<Vec<&'a [u8]>> {
    let candidates = terms
        .iter()
        .map(String::as_str)
        .chain(concept_groups.iter().flatten().copied())
        .filter(|term| term.is_ascii());
    let mut needles: Vec<&[u8]> = Vec::new();
    for term in candidates {
        if term.bytes().any(|b| b.is_ascii_whitespace()) {
            return None;
        }
        let (root, spelled) = crate::results::rank::term_prefilter_needles(term);
        for needle in std::iter::once(root).chain(spelled) {
            if !needle.is_empty() && !needles.contains(&needle.as_bytes()) {
                needles.push(needle.as_bytes());
            }
        }
    }
    (needles.len() <= 32).then_some(needles)
}

/// Checks whether `quote` matches `source_text` at char offsets `[char_start, char_end)`.
pub fn verify_quote_span(
    quote: &str,
    source_text: &str,
    char_start: usize,
    char_end: usize,
) -> bool {
    if quote.chars().all(is_blank) || char_start >= char_end {
        return false;
    }
    let Some(span) = char_slice(source_text, char_start, char_end) else {
        return false;
    };
    if span == quote {
        return true;
    }
    let norm_span = collapse_whitespace(span);
    let norm_quote = collapse_whitespace(quote);
    !norm_quote.is_empty() && norm_span == norm_quote
}

fn char_slice(text: &str, start: usize, end: usize) -> Option<&str> {
    if start > end {
        return None;
    }
    let mut chars = text.char_indices();
    let start_byte = match start {
        0 => 0,
        n => chars.nth(n - 1).map(|(idx, ch)| idx + ch.len_utf8())?,
    };
    let len = end - start;
    if len == 0 {
        return Some(&text[start_byte..start_byte]);
    }
    let end_byte = match text[start_byte..].char_indices().nth(len) {
        Some((rel, _)) => start_byte + rel,
        None => {
            if text[start_byte..].chars().count() == len {
                text.len()
            } else {
                return None;
            }
        }
    };
    Some(&text[start_byte..end_byte])
}

fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Verifies a quote against its source text.
///
/// - `ExactMatch` (similarity 1.0): the quote is a literal substring.
/// - `NormalizedMatch` (>= 0.95): matches after lowercasing and dropping
///   whitespace/punctuation; the span is mapped back to the source.
/// - `PartialMatch`: at least half of the quote's tokens occur in the source.
/// - `Mismatch`: anything else, including a quote with no visible text.
pub fn verify_quote(quote: &str, source_text: &str) -> QuoteVerification {
    if quote.chars().all(is_blank) {
        return QuoteVerification {
            status: VerificationStatus::Mismatch,
            matched_char_start: None,
            matched_char_end: None,
            similarity: 0.0,
        };
    }
    if let Some(byte_index) = source_text.find(quote) {
        let start = source_text[..byte_index].chars().count();
        let end = start + quote.chars().count();
        return QuoteVerification {
            status: VerificationStatus::ExactMatch,
            matched_char_start: Some(start),
            matched_char_end: Some(end),
            similarity: 1.0,
        };
    }
    // Normalized match with a mapping from normalized to original char index.
    let (norm_source, map) = normalize_chars(source_text);
    let (norm_quote, _) = normalize_chars(quote);
    if !norm_quote.is_empty() {
        if let Some(byte_index) = norm_source.find(norm_quote.as_str()) {
            let norm_start = norm_source[..byte_index].chars().count();
            let norm_len = norm_quote.chars().count();
            let start = map[norm_start];
            let end = map[norm_start + norm_len - 1] + 1;
            // Score by the share of the normalized source the match covers;
            // stays in [0.95, 0.99] so NormalizedMatch never reaches 1.0.
            let source_len = norm_source.chars().count();
            let similarity = 0.95 + 0.04 * (norm_len as f64 / source_len as f64);
            return QuoteVerification {
                status: VerificationStatus::NormalizedMatch,
                matched_char_start: Some(start),
                matched_char_end: Some(end),
                similarity,
            };
        }
    }
    // Token overlap fallback.
    let source_tokens = token_set(source_text);
    let quote_tokens = token_set(quote);
    if quote_tokens.is_empty() {
        return QuoteVerification {
            status: VerificationStatus::Mismatch,
            matched_char_start: None,
            matched_char_end: None,
            similarity: 0.0,
        };
    }
    let overlap = quote_tokens.intersection(&source_tokens).count();
    let ratio = overlap as f64 / quote_tokens.len() as f64;
    if ratio >= 0.5 {
        QuoteVerification {
            status: VerificationStatus::PartialMatch,
            matched_char_start: None,
            matched_char_end: None,
            similarity: ratio * 0.9,
        }
    } else {
        QuoteVerification {
            status: VerificationStatus::Mismatch,
            matched_char_start: None,
            matched_char_end: None,
            similarity: ratio * 0.5,
        }
    }
}

/// Whitespace, control and invisible formatting chars, which quote nothing.
fn is_blank(c: char) -> bool {
    c.is_whitespace()
        || c.is_control()
        || matches!(c, '\u{ad}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}' | '\u{fe00}'..='\u{fe0f}' | '\u{feff}')
}

/// Checks the `[n]` citations in a synthesized report against `sources`
/// (1-based). A citation is `supported` when the cited document exists and
/// contains at least half of the claim sentence's content terms (or any
/// term for very short claims). Only the first 2,000 citations are checked.
pub fn verify_inline_citations(
    report_text: &str,
    sources: &[SourceDocument],
) -> Vec<CitationCheck> {
    let mut checks = Vec::new();
    let mut lowered: HashMap<usize, String> = HashMap::new();
    for sentence in split_sentences(report_text) {
        let claim = char_prefix(sentence.text, MAX_CITED_CHARS);
        let mut terms: Option<BTreeSet<String>> = None;
        // Repeated citations in one sentence reuse the same source scan:
        // (direct matches, distinct concept alias matches, total concept groups in claim).
        let mut matches_by_source: HashMap<usize, (Vec<String>, Vec<String>, usize)> =
            HashMap::new();
        for capture in citation_regex().captures_iter(sentence.text) {
            if checks.len() >= MAX_CITATIONS {
                return checks;
            }
            let index: usize = capture[1].parse().unwrap_or(0);
            let source = index.checked_sub(1).and_then(|i| sources.get(i));
            let mut matched_terms = Vec::new();
            let mut supported = false;
            if let Some(source) = source {
                let terms = terms.get_or_insert_with(|| content_terms(claim));
                let (direct_matched, concept_matched, total_concepts) = matches_by_source
                    .entry(index)
                    .or_insert_with(|| {
                        let text = lowered.entry(index).or_insert_with(|| {
                            char_prefix(&source.text, MAX_DOCUMENT_CHARS).to_lowercase()
                        });
                        let direct: Vec<String> = terms
                            .iter()
                            .filter(|term| crate::results::rank::matches_term(text, term.as_str()))
                            .cloned()
                            .collect();
                        if claim.is_ascii() {
                            return (direct, Vec::new(), 0);
                        }
                        let existing: Vec<String> = terms.iter().cloned().collect();
                        let groups = cross_lingual_concept_groups(claim, &existing);
                        let total = groups.len();
                        let matched: Vec<String> = groups
                            .into_iter()
                            .filter_map(|group| {
                                group
                                    .into_iter()
                                    .find(|alias| crate::results::rank::matches_term(text, alias))
                                    .map(str::to_string)
                            })
                            .collect();
                        (direct, matched, total)
                    })
                    .clone();
                let direct_ratio = direct_matched.len() as f64 / terms.len().max(1) as f64;
                let direct_supported =
                    !direct_matched.is_empty() && (terms.len() <= 2 || direct_ratio >= 0.5);
                if direct_supported || concept_matched.is_empty() {
                    matched_terms = direct_matched;
                    supported = direct_supported;
                } else {
                    // CJK claim citing an English primary source: require
                    // distinct concept coverage plus ASCII anchor agreement.
                    let ascii_claim_terms: Vec<&String> =
                        terms.iter().filter(|t| t.is_ascii()).collect();
                    let ascii_hits = ascii_claim_terms
                        .iter()
                        .filter(|t| direct_matched.iter().any(|m| m == **t))
                        .count();
                    let ascii_ok = ascii_claim_terms.is_empty()
                        || (ascii_hits > 0 && ascii_hits * 2 >= ascii_claim_terms.len());
                    let distinct_signals = ascii_hits + concept_matched.len();
                    let concept_coverage_ok =
                        total_concepts <= 1 || concept_matched.len() * 2 >= total_concepts;
                    let mut combined = direct_matched;
                    for alias in concept_matched {
                        if !combined.iter().any(|t| t == &alias) {
                            combined.push(alias);
                        }
                    }
                    supported = ascii_ok && distinct_signals >= 2 && concept_coverage_ok;
                    matched_terms = combined;
                }
            }
            checks.push(CitationCheck {
                citation: capture[0].to_string(),
                source_index: index,
                sentence: claim.to_string(),
                in_range: source.is_some(),
                supported,
                matched_terms,
            });
        }
    }
    checks
}

fn citation_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    // 1-6 digits: bounded quantifier (no backtracking blowup) and 999_999
    // always parses into usize, so no overflow.
    RE.get_or_init(|| Regex::new(r"\[(\d{1,6})\]").expect("static regex"))
}

/// Collects language names, non-stop words and CJK/Hangul bigrams.
fn query_terms(query: &str) -> Vec<String> {
    let lower = char_prefix(query, MAX_QUERY_CHARS).to_lowercase();
    evidence_terms(&lower, |plain, terms| {
        for word in plain.split(|c: char| !c.is_alphanumeric()) {
            if word.chars().count() >= 2 && QUERY_STOP_WORDS.binary_search(&word).is_err() {
                terms.insert(word.to_string());
            }
        }
    })
    .into_iter()
    .collect()
}

/// English alias groups for each CJK/Hangul concept present in `query`.
/// Empty for pure-ASCII queries so monolingual scoring stays unchanged.
fn cross_lingual_concept_groups(query: &str, existing: &[String]) -> Vec<Vec<&'static str>> {
    const MAX_GROUPS: usize = 16;
    if query.is_ascii() {
        return Vec::new();
    }
    let lower = char_prefix(query, MAX_QUERY_CHARS).to_lowercase();
    let mut groups = Vec::new();
    for group in crate::query::CONCEPTS
        .iter()
        .chain(crate::query::TECH_CONCEPTS.iter())
    {
        if !group
            .iter()
            .any(|term| !term.is_ascii() && lower.contains(term))
        {
            continue;
        }
        // Skip the whole concept group if the query/claim already spells one
        // of its English aliases so direct and inflected forms never double-count.
        if group.iter().any(|&alias| {
            alias.is_ascii()
                && alias.len() >= 2
                && existing.iter().any(|term| {
                    crate::results::rank::matches_term(term, alias)
                        || crate::results::rank::matches_term(alias, term)
                })
        }) {
            continue;
        }
        let aliases: Vec<&'static str> = group
            .iter()
            .copied()
            .filter(|alias| alias.is_ascii() && alias.len() >= 2)
            .collect();
        if !aliases.is_empty() {
            groups.push(aliases);
            if groups.len() >= MAX_GROUPS {
                break;
            }
        }
    }
    groups
}

/// Lowercases and keeps only alphanumeric chars, returning the normalized
/// string plus a map from each normalized char index to the original one.
fn normalize_chars(text: &str) -> (String, Vec<usize>) {
    let mut normalized = String::new();
    let mut map = Vec::new();
    for (index, c) in text.chars().enumerate() {
        if c.is_alphanumeric() {
            for lower in c.to_lowercase() {
                normalized.push(lower);
                map.push(index);
            }
        }
    }
    (normalized, map)
}

/// Tokens used by the partial-match check: ASCII words plus CJK/Hangul
/// bigrams of the normalized text.
fn token_set(text: &str) -> BTreeSet<String> {
    let lower = text.to_lowercase();
    let mut tokens: BTreeSet<String> = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_string)
        .collect();
    push_cjk_bigrams(&lower, &mut tokens);
    tokens
}

/// Sorted stop-word list for [`query_terms`] (keep sorted for binary_search).
const QUERY_STOP_WORDS: &[&str] = &[
    "a", "am", "an", "and", "are", "as", "at", "be", "been", "but", "by", "can", "did", "do",
    "does", "for", "from", "had", "has", "have", "he", "her", "him", "his", "i", "if", "in",
    "into", "is", "it", "its", "me", "my", "no", "not", "of", "on", "or", "our", "she", "so",
    "that", "the", "their", "them", "they", "this", "to", "up", "us", "was", "we", "were", "what",
    "when", "which", "who", "why", "will", "with", "you", "your",
];

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(id: &str, url: &str, text: &str) -> SourceDocument {
        SourceDocument {
            id: id.to_string(),
            url: url.to_string(),
            canonical_url: None,
            title: format!("title of {id}"),
            text: text.to_string(),
            timestamps: SourceTimestamps::default(),
            merged_sources: Vec::new(),
        }
    }

    #[test]
    fn citation_regex_accepts_up_to_six_digit_indices() {
        let sources = vec![
            doc("s1", "https://a.example.com/", "Alpha claim verified here."),
            doc(
                "s2",
                "https://b.example.com/",
                "Cooking pasta takes 10 minutes.",
            ),
        ];
        let report =
            "Alpha claim [1]. Big index [1000]. Max [123456]. Too long [1234567]. Small [42].";
        let checks = verify_inline_citations(report, &sources);
        let citations: Vec<&str> = checks.iter().map(|c| c.citation.as_str()).collect();
        // The 7-digit [1234567] is not a citation at all.
        assert_eq!(citations, ["[1]", "[1000]", "[123456]", "[42]"]);
        assert_eq!(checks[0].source_index, 1);
        assert!(checks[0].in_range);
        assert_eq!(checks[1].source_index, 1000);
        assert!(!checks[1].in_range);
        assert_eq!(checks[2].source_index, 123_456);
        assert!(!checks[2].in_range);
        assert_eq!(checks[3].source_index, 42);
        assert!(!checks[3].in_range);
    }

    #[test]
    fn normalized_match_similarity_grows_with_match_length_ratio() {
        let source = "The Latency is 12 ms, measured in 2024.";
        let short = verify_quote("12 MS", source);
        let mid = verify_quote("Latency IS 12 ms", source);
        let full = verify_quote("THE latency is 12 ms, measured in 2024", source);
        for v in [&short, &mid, &full] {
            assert_eq!(v.status, VerificationStatus::NormalizedMatch, "{v:?}");
            assert!(
                v.similarity >= 0.95 && v.similarity < 1.0,
                "similarity {} out of bounds",
                v.similarity
            );
        }
        assert!(short.similarity < mid.similarity);
        assert!(mid.similarity < full.similarity);
        // The full-source quote covers the whole normalized source.
        assert!((full.similarity - 0.99).abs() < 1e-12);
        // Spans still map back to the original text.
        let (s, e) = (
            full.matched_char_start.unwrap(),
            full.matched_char_end.unwrap(),
        );
        // The mapped span covers the alphanumeric chars; the trailing '.' is
        // not part of the normalized match.
        assert_eq!(
            source.chars().skip(s).take(e - s).collect::<String>(),
            "The Latency is 12 ms, measured in 2024"
        );
    }

    #[test]
    fn similarity_stays_within_bounds_across_statuses() {
        let source = "The Latency is 12 ms, measured in 2024.";
        let exact = verify_quote("Latency is 12 ms", source);
        assert_eq!(exact.status, VerificationStatus::ExactMatch);
        assert_eq!(exact.similarity, 1.0);

        let partial = verify_quote("latency measured today", source);
        assert_eq!(partial.status, VerificationStatus::PartialMatch);
        assert!(partial.similarity > 0.0 && partial.similarity <= 0.9);

        let mismatch = verify_quote("completely unrelated words here", source);
        assert_eq!(mismatch.status, VerificationStatus::Mismatch);
        assert!(mismatch.similarity >= 0.0 && mismatch.similarity < 0.5);

        let blank = verify_quote("   \u{200b}", source);
        assert_eq!(blank.status, VerificationStatus::Mismatch);
        assert_eq!(blank.similarity, 0.0);
    }

    #[test]
    fn locate_quotes_verifies_against_actual_source_offsets() {
        let source = doc("s1", "https://example.com/", "First line.\n\nRust is fast.");
        let mut paragraphs = crate::evidence::extract_paragraphs(&source);
        let timestamps = HashMap::from([("s1".to_string(), source.timestamps.clone())]);
        let sources_by_id = HashMap::from([("s1", source.text.as_str())]);

        let valid = locate_quotes_in_sources("rust", &paragraphs, &timestamps, &sources_by_id, 2);
        assert_eq!(valid.len(), 1);
        assert!(valid[0].verified);

        // Shifting offsets or tampering with paragraph text must fail verification.
        paragraphs[1].char_start += 1;
        paragraphs[1].char_end += 1;
        let shifted = locate_quotes_in_sources("rust", &paragraphs, &timestamps, &sources_by_id, 2);
        assert_eq!(shifted.len(), 1);
        assert!(!shifted[0].verified);

        // Without source map, inconsistent paragraph length must also fail.
        paragraphs[1].char_end += 3;
        let mismatched = locate_quotes("rust", &paragraphs, &timestamps, 2);
        assert_eq!(mismatched.len(), 1);
        assert!(!mismatched[0].verified);

        // Missing source document in map must never report verified = true.
        let empty_sources: HashMap<&str, &str> = HashMap::new();
        let missing = locate_quotes_in_sources("rust", &paragraphs, &timestamps, &empty_sources, 2);
        assert!(!missing[0].verified);

        assert!(verify_quote_span("Rust is fast.", "Rust  is\nfast.", 0, 14));
        assert!(!verify_quote_span(
            "Rust is fast.",
            "Different text.",
            0,
            13
        ));
        assert!(!verify_quote_span("Rust", "Rust", 0, 10));
    }

    #[test]
    fn locate_quotes_uses_word_boundaries_for_latin_terms() {
        let source = doc(
            "s1",
            "https://example.com/",
            "Google and trust are unrelated words.\n\nGo and Rust compile cleanly.",
        );
        let paragraphs = crate::evidence::extract_paragraphs(&source);
        let timestamps = HashMap::from([("s1".to_string(), source.timestamps.clone())]);
        let sources_by_id = HashMap::from([("s1", source.text.as_str())]);

        let quotes =
            locate_quotes_in_sources("go rust", &paragraphs, &timestamps, &sources_by_id, 5);
        assert_eq!(quotes.len(), 1);
        assert_eq!(quotes[0].quote, "Go and Rust compile cleanly.");
    }

    #[test]
    fn cjk_bigrams_do_not_cross_whitespace_or_punctuation() {
        assert!(!query_terms("猫 犬").iter().any(|t| t == "猫犬"));
        assert!(!query_terms("猫、犬").iter().any(|t| t == "猫犬"));
        assert!(query_terms("東京大学").iter().any(|t| t == "東京"));
        assert!(!token_set("猫 犬").contains("猫犬"));
        assert!(!token_set("猫と犬").contains("猫犬"));
        assert!(token_set("猫と犬").contains("猫と"));
    }

    #[test]
    fn locate_quotes_matches_plurals_and_accented_words() {
        let source = doc(
            "s1",
            "https://example.com/",
            "Rust lifetimes keep references valid.\n\nA café über alles guide.",
        );
        let paragraphs = crate::evidence::extract_paragraphs(&source);
        let timestamps = HashMap::from([("s1".to_string(), source.timestamps.clone())]);
        let sources_by_id = HashMap::from([("s1", source.text.as_str())]);

        let plural =
            locate_quotes_in_sources("lifetime", &paragraphs, &timestamps, &sources_by_id, 2);
        assert_eq!(plural.len(), 1);
        assert_eq!(plural[0].quote, "Rust lifetimes keep references valid.");

        let accented =
            locate_quotes_in_sources("café über", &paragraphs, &timestamps, &sources_by_id, 2);
        assert_eq!(accented.len(), 1);
        assert_eq!(accented[0].quote, "A café über alles guide.");
    }

    #[test]
    fn verify_inline_citations_uses_word_boundaries_and_inflections() {
        let sources = vec![
            doc(
                "s1",
                "https://example.com/blog",
                "Blogging about Google search rankings.",
            ),
            doc(
                "s2",
                "https://example.com/rust",
                "Rust lifetimes prevent dangling references.",
            ),
        ];
        // "log" must not match inside "blogging"; "lifetime" must match "lifetimes".
        let report = "Log entries record Go events [1]. Rust lifetime safety [2].";
        let checks = verify_inline_citations(report, &sources);
        assert_eq!(checks.len(), 2);
        assert!(
            !checks[0].matched_terms.iter().any(|t| t == "log"),
            "unexpected substring match: {:?}",
            checks[0]
        );
        assert!(!checks[0].supported, "unexpected match: {:?}", checks[0]);
        assert!(checks[1].matched_terms.iter().any(|t| t == "lifetime"));
        assert!(checks[1].supported);
    }

    #[test]
    fn locate_quotes_grounds_japanese_queries_against_english_sources() {
        let source = doc(
            "s1",
            "https://doc.rust-lang.org/book/ch04-01-what-is-ownership.html",
            "Unrelated navigation text.\n\nOwnership ensures memory safety without a garbage collector.",
        );
        let paragraphs = crate::evidence::extract_paragraphs(&source);
        let timestamps = HashMap::from([("s1".to_string(), source.timestamps.clone())]);
        let sources_by_id = HashMap::from([("s1", source.text.as_str())]);

        let quotes = locate_quotes_in_sources(
            "所有権とメモリ安全",
            &paragraphs,
            &timestamps,
            &sources_by_id,
            2,
        );
        assert_eq!(quotes.len(), 1, "{quotes:?}");
        assert!(quotes[0].verified);
        assert_eq!(
            quotes[0].quote,
            "Ownership ensures memory safety without a garbage collector."
        );
        assert!(quotes[0].matched_terms.iter().any(|t| t == "ownership"));
    }

    #[test]
    fn verify_inline_citations_supports_japanese_claims_citing_english_sources() {
        let sources = vec![
            doc(
                "s1",
                "https://doc.rust-lang.org/book/",
                "Rust guarantees memory safety through ownership and borrowing.",
            ),
            doc(
                "s2",
                "https://cooking.example/",
                "Boil salted water and cook spaghetti for eight minutes.",
            ),
            doc(
                "s3",
                "https://realestate.example/",
                "Property ownership rules for residential buildings.",
            ),
            doc(
                "s4",
                "https://db.example/",
                "PostgreSQL database and databases administration manual.",
            ),
            doc("s5", "https://minimal.example/", "Database."),
        ];
        let report = "Rustは所有権によりメモリ安全を実現します [1]。\
                      Rustの所有権はパスタ料理です [2]。\
                      所有権はメモリ安全を保証します [3]。\
                      Rustのデータベース設計です [4]。\
                      Rust database（データベース）は暗号化されています [5]。";
        let checks = verify_inline_citations(report, &sources);
        assert_eq!(checks.len(), 5, "{checks:?}");
        assert!(
            checks[0].supported,
            "expected cross-lingual support: {:?}",
            checks[0]
        );
        assert!(checks[0].matched_terms.iter().any(|t| t == "ownership"));
        assert!(
            !checks[1].supported,
            "unrelated source must stay unsupported: {:?}",
            checks[1]
        );
        assert!(
            !checks[2].supported,
            "single stray alias must not verify a multi-concept Japanese claim: {:?}",
            checks[2]
        );
        assert!(
            !checks[3].supported,
            "missing ASCII anchor (Rust) must stay unsupported despite database/databases: {:?}",
            checks[3]
        );
        assert!(
            !checks[4].supported,
            "direct database + alias databases must not double-count against Database.: {:?}",
            checks[4]
        );
    }

    #[test]
    fn locate_quotes_counts_at_most_one_alias_per_concept_group() {
        let source = doc(
            "s1",
            "https://example.com/",
            "Working with array types.\n\n配列の解説です。",
        );
        let paragraphs = crate::evidence::extract_paragraphs(&source);
        let timestamps = HashMap::from([("s1".to_string(), source.timestamps.clone())]);
        let sources_by_id = HashMap::from([("s1", source.text.as_str())]);

        let quotes = locate_quotes_in_sources("配列", &paragraphs, &timestamps, &sources_by_id, 2);
        assert_eq!(quotes.len(), 2, "{quotes:?}");
        // Direct Japanese match must strictly outrank the English alias match.
        assert_eq!(quotes[0].quote, "配列の解説です。");
        assert!(quotes[0].score > quotes[1].score, "{quotes:?}");
    }

    fn quote_texts(query: &str, text: &str) -> Vec<String> {
        let source = doc("s1", "https://example.com/", text);
        let paragraphs = crate::evidence::extract_paragraphs(&source);
        locate_quotes(query, &paragraphs, &HashMap::new(), 5)
            .into_iter()
            .map(|quote| quote.quote)
            .collect()
    }

    fn needles_for(query: &str) -> Option<Vec<Vec<u8>>> {
        let terms = query_terms(query);
        let groups = cross_lingual_concept_groups(query, &terms);
        ascii_prefilter_needles(&terms, &groups)
            .map(|needles| needles.into_iter().map(<[u8]>::to_vec).collect())
    }

    #[test]
    fn prefilter_keeps_inflections_and_alternate_spellings() {
        assert_eq!(
            quote_texts("queries", "Cooking pasta.\n\nThe QUERY planner runs."),
            ["The QUERY planner runs."]
        );

        let terms = query_terms("C++");
        let needles = ascii_prefilter_needles(&terms, &[]).expect("prefilter");
        for sentence in ["Modern CPP templates.", "Modern C++ templates."] {
            assert!(crate::content::ascii_span_has_any_needle(
                sentence.as_bytes(),
                &needles
            ));
            assert!(crate::results::rank::matches_term(
                &sentence.to_lowercase(),
                "c++"
            ));
        }
    }

    #[test]
    fn symbol_languages_require_ascii_boundaries() {
        assert_eq!(query_terms("(C++) C# F# .NET"), [".net", "c#", "c++", "f#"]);
        assert_eq!(query_terms("C++の"), ["c++"]);
        assert_eq!(query_terms(".NET net"), [".net", "net"]);
        let terms = query_terms("a.net example.net abc++ C#5 F#x .NETwork");
        for symbol in [".net", "c++", "c#", "f#"] {
            assert!(!terms.iter().any(|term| term == symbol), "{terms:?}");
        }
    }

    #[test]
    fn locate_quotes_matches_symbol_languages_and_spelled_out_aliases() {
        for (query, symbol, alias, literal, spelled) in [
            (
                "C++ smart pointers",
                "c++",
                "cpp",
                "C++ unique_ptr manages memory.",
                "Modern cpp smart pointers prevent leaks.",
            ),
            (
                ".NET async",
                ".net",
                "dotnet",
                ".NET supports async streams.",
                "dotnet async streams work cleanly.",
            ),
        ] {
            assert_eq!(
                needles_for(symbol),
                Some(vec![symbol.as_bytes().to_vec(), alias.as_bytes().to_vec()])
            );
            let text = format!("{literal}\n\n{spelled}");
            let source = doc("s1", "https://example.com/", &text);
            let paragraphs = crate::evidence::extract_paragraphs(&source);
            let quotes = locate_quotes(query, &paragraphs, &HashMap::new(), 2);
            assert_eq!(quotes.len(), 2, "{quotes:?}");
            for expected in [literal, spelled] {
                assert!(
                    quotes.iter().any(|quote| {
                        quote.verified
                            && quote.quote == expected
                            && quote.matched_terms.iter().any(|term| term == symbol)
                    }),
                    "{quotes:?}"
                );
            }
        }
        assert!(quote_texts(".NET", "Visit example.net today.").is_empty());
    }

    #[test]
    fn citations_match_symbol_aliases_but_reject_domain_suffixes() {
        let sources = [
            doc("s1", "https://a.example/", "cpp uses RAII for cleanup."),
            doc("s2", "https://b.example/", "Visit example.net."),
        ];
        let checks = verify_inline_citations("C++ uses RAII for cleanup [1]. .NET [2].", &sources);
        assert_eq!(checks.len(), 2);
        assert!(checks[0].supported);
        assert!(checks[0].matched_terms.iter().any(|term| term == "c++"));
        assert_eq!(checks[1].sentence, ".NET [2].");
        assert!(!checks[1].supported);
        assert!(checks[1].matched_terms.is_empty());
    }

    #[test]
    fn prefilter_keeps_cross_lingual_aliases() {
        assert_eq!(needles_for("所有権"), Some(vec![b"ownership".to_vec()]));
        assert_eq!(
            quote_texts(
                "所有権",
                "Boil salted water. Ownership guarantees memory safety. Then serve."
            ),
            ["Ownership guarantees memory safety."]
        );
    }

    #[test]
    fn prefilter_without_ascii_needles_only_skips_ascii_sentences() {
        assert_eq!(needles_for("東京の天気"), Some(Vec::new()));
        assert_eq!(
            quote_texts(
                "東京の天気",
                "Unrelated English text.\n\n東京の天気は晴れです。"
            ),
            ["東京の天気は晴れです。"]
        );
        assert!(quote_texts("東京の天気", "Unrelated English text. More of it.").is_empty());
    }

    #[test]
    fn prefilter_is_bypassed_for_phrases_and_oversized_term_sets() {
        assert_eq!(needles_for("リバースプロキシ"), None);
        assert_eq!(
            quote_texts(
                "リバースプロキシ",
                "Boil salted water. Nginx works as a reverse proxy."
            ),
            ["Nginx works as a reverse proxy."]
        );

        let many: Vec<String> = (0..33).map(|i| format!("term{i}")).collect();
        assert!(ascii_prefilter_needles(&many[..32], &[]).is_some());
        assert!(ascii_prefilter_needles(&many, &[]).is_none());
    }
}
