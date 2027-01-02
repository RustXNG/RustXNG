//! Ranking and policy for merged results: query-term relevance, source
//! authority, page-language preference and de-duplication grouping.
//!
//! Everything here is a pure function over a result (or a slice of results):
//! no I/O, configuration lookup or container state. The caller supplies one
//! reference time for the entire batch.

use std::cell::OnceCell;
use std::collections::HashMap;

use super::{RankingOptions, SearchResult, content_host, domain_matches, host_of_cow};
use crate::localindex::tokenizer::fold_width;
use crate::query::{
    CJK_STOP_TERMS, Freshness, JA_ENDINGS, JA_PARTICLES, KO_PARTICLES, QueryUnderstanding,
    RankingHints, SearchIntent, asks_for_formula, contains_concept, is_cjk, is_stopword,
    mentions_official_ja, mentions_plan_ja, query_language, singular,
};
use chrono::{DateTime, NaiveDate, NaiveDateTime, Utc};
use rmcp::schemars::{self, JsonSchema};
use serde::{Deserialize, Serialize};

/// Returns lowercase Latin words, versions and names such as "c++", plus CJK
/// bigrams from segments cut at particles, punctuation and script boundaries.
pub fn query_terms(text: &str) -> Vec<String> {
    let lower = fold_width(text).to_lowercase();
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
    if asks_for_formula(lower) {
        return lower.to_owned();
    }
    let mut kept = String::with_capacity(lower.len());
    let mut after_official = false;
    let mut rest = lower;
    // Separators stay in place because "c++" and "3.12" depend on them.
    while let Some(start) = rest.find(char::is_alphanumeric) {
        kept.push_str(&rest[..start]);
        let word = &rest[start..];
        let end = word
            .find(|c: char| !c.is_alphanumeric())
            .unwrap_or(word.len());
        let (word, tail) = word.split_at(end);
        rest = tail;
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
        kept.push_str(match stem {
            Some(stem) if !stem.ends_with('非') => stem.strip_suffix('の').unwrap_or(stem),
            _ if word == "official" => "",
            _ => word,
        });
    }
    kept.push_str(rest);
    kept
}

fn is_latin(c: char) -> bool {
    c.is_alphanumeric() && !is_cjk(c)
}

fn terms_of(lower: &str) -> Vec<String> {
    let chars: Vec<char> = lower.chars().collect();
    let latin_at = |index: usize| chars.get(index).copied().is_some_and(is_latin);
    let digit_at = |index: usize| chars.get(index).is_some_and(char::is_ascii_digit);
    let mut terms: Vec<String> = Vec::new();
    let mut index = 0;
    while index < chars.len() {
        let start = index;
        if !chars[index].is_alphanumeric() {
            index += 1;
            continue;
        }
        if is_cjk(chars[index]) {
            while chars
                .get(index)
                .is_some_and(|&c| c.is_alphanumeric() && is_cjk(c))
            {
                index += 1;
            }
            let counter = start > 0 && chars[start - 1].is_ascii_digit();
            for segment in cjk_segments(&chars[start..index]) {
                push_cjk_terms(&segment, counter, &mut terms);
            }
            continue;
        }
        while latin_at(index) {
            index += 1;
        }
        let mut word: String = chars[start..index].iter().collect();
        if digit_at(index - 1) && chars.get(index) == Some(&'.') && digit_at(index + 1) {
            let digits = word.trim_end_matches(|c: char| c.is_ascii_digit()).len();
            let mut version = word.split_off(digits);
            while chars.get(index) == Some(&'.') && digit_at(index + 1) {
                version.push('.');
                index += 1;
                while digit_at(index) {
                    version.push(chars[index]);
                    index += 1;
                }
            }
            terms.push(version);
        } else if chars.get(index) == Some(&'+')
            && chars.get(index + 1) == Some(&'+')
            && !latin_at(index + 2)
        {
            word.push_str("++");
            index += 2;
        } else if chars.get(index) == Some(&'#') && word.len() <= 2 && !latin_at(index + 1) {
            word.push('#');
            index += 1;
        } else if word == "net" && start > 0 && chars[start - 1] == '.' {
            // "example.net" is a host, "asp.net" and ".net" are the platform.
            let host = &chars[..start - 1];
            if !host.last().copied().is_some_and(is_latin) || host.ends_with(&['a', 's', 'p']) {
                word.insert(0, '.');
            }
        }
        let separate = |c: Option<&char>| c.is_none_or(|&c| c.is_whitespace() || is_cjk(c));
        let kept = word.chars().count() >= 3
            || word.ends_with(['+', '#'])
            || (word.len() == 2 && !is_stopword(&word))
            || (matches!(word.as_str(), "c" | "r")
                && separate(chars[..start].last())
                && separate(chars.get(index)));
        if kept {
            terms.push(word);
        }
    }
    terms.sort();
    terms.dedup();
    // Preserve lone CJK queries (e.g. "鉄", "雪") so they do not score zero relevance.
    if terms.is_empty() {
        terms.extend(
            lower
                .chars()
                .find(|c| !c.is_ascii() && c.is_alphanumeric())
                .map(String::from),
        );
    }
    terms
}

/// Where a CJK run changes script, which is where its words end.
#[derive(Clone, Copy, PartialEq)]
enum Kana {
    Hiragana,
    Hangul,
    Other,
}

fn kana_of(c: char) -> Kana {
    match c as u32 {
        0x3041..=0x309f => Kana::Hiragana,
        0x1100..=0x11ff | 0x3130..=0x318f | 0xac00..=0xd7af => Kana::Hangul,
        _ => Kana::Other,
    }
}

/// Cuts particles, inflected endings and question words from a CJK run.
fn cjk_segments(run: &[char]) -> Vec<String> {
    fn end(piece: &mut String, segments: &mut Vec<String>) {
        let word = std::mem::take(piece);
        if !word.is_empty() && !CJK_STOP_TERMS.contains(&word.as_str()) {
            segments.push(word);
        }
    }
    let mut segments = Vec::new();
    let mut piece = String::new();
    // A prolonged sound mark after hiragana belongs to it, as in "らーめん".
    let same = |a: &char, b: &char| {
        kana_of(*a) == kana_of(*b)
            || (*b == 'ー' && kana_of(*a) == Kana::Hiragana)
            || (*a == 'ー' && kana_of(*b) == Kana::Hiragana)
    };
    for part in run.chunk_by(same) {
        let text: String = part.iter().collect();
        match kana_of(part[0]) {
            Kana::Hangul => {
                if KO_PARTICLES.contains(&text.as_str()) || CJK_STOP_TERMS.contains(&text.as_str())
                {
                    end(&mut piece, &mut segments);
                    continue;
                }
                // One remaining syllable is more likely part of the word.
                let stem = KO_PARTICLES
                    .iter()
                    .filter_map(|particle| text.strip_suffix(particle))
                    .find(|stem| stem.chars().count() >= 2);
                piece.push_str(stem.unwrap_or(&text));
                end(&mut piece, &mut segments);
            }
            Kana::Hiragana => {
                let mut stem = text.as_str();
                let mut cut = false;
                while !stem.is_empty() {
                    let shorter = if JA_PARTICLES.contains(&stem) {
                        Some("")
                    } else if piece.is_empty() {
                        None
                    } else {
                        JA_ENDINGS
                            .iter()
                            .find_map(|ending| stem.strip_suffix(ending))
                    };
                    let Some(shorter) = shorter else { break };
                    stem = shorter;
                    cut = true;
                }
                piece.push_str(stem);
                if cut {
                    end(&mut piece, &mut segments);
                }
            }
            Kana::Other => piece.push_str(&text),
        }
    }
    end(&mut piece, &mut segments);
    segments
}

fn push_cjk_terms(segment: &str, counter: bool, terms: &mut Vec<String>) {
    let mut chars: Vec<char> = segment.chars().collect();
    // "サーバー" and "サーバ" are one word, and the shorter spelling matches both.
    let katakana = chars
        .iter()
        .rev()
        .take_while(|c| matches!(c, '\u{30a1}'..='\u{30fa}' | 'ー'))
        .count();
    if katakana >= 4 && chars.last() == Some(&'ー') {
        chars.pop();
    }
    if let [only] = chars[..] {
        // A lone kana or a counter such as "年" in "2026年" carries no topic.
        if !counter && matches!(only, '\u{3400}'..='\u{9fff}' | '\u{20000}'..='\u{323af}') {
            terms.push(only.into());
        }
        return;
    }
    terms.extend(chars.windows(2).map(|pair| pair.iter().collect::<String>()));
    if chars.len() >= 3 {
        terms.push(chars.iter().collect());
    }
}

/// Splits a term into its root and the regular endings one word may have.
fn inflections(term: &str) -> (&str, &'static [&'static str]) {
    if term.len() < 3 || !term.bytes().all(|b| b.is_ascii_lowercase()) {
        return (term, &[""]);
    }
    if let Some(one) = singular(term) {
        return match term.strip_suffix("ies") {
            Some(root) if one.ends_with('y') => (root, &["ies", "y"]),
            _ => (&term[..one.len()], &["", "s", "es"]),
        };
    }
    let mut last = term.bytes().rev();
    match (last.next(), last.next()) {
        (Some(b'y'), Some(before)) if !b"aeiou".contains(&before) => {
            (&term[..term.len() - 1], &["y", "ies"])
        }
        (Some(b's' | b'x'), _) | (Some(b'h'), Some(b'c' | b's')) => (term, &["", "es"]),
        _ => (term, &["", "s"]),
    }
}

/// First ASCII case-insensitive occurrence of an ASCII-lowercase `needle`.
///
/// Every caller scans text that was already lowercased by `PreparedText`, so
/// the fold never changes which positions match; it only lets the SIMD kernel
/// replace the byte-by-byte scan.
pub(super) fn find_ci(hay: &[u8], needle: &[u8]) -> Option<usize> {
    #[cfg(feature = "native-kernels")]
    {
        crate::native_kernels::memmem_ci(hay, needle)
    }
    #[cfg(not(feature = "native-kernels"))]
    {
        if needle.is_empty() {
            return Some(0);
        }
        if hay.len() < needle.len() {
            return None;
        }
        let first = needle[0];
        'scan: for start in 0..=hay.len() - needle.len() {
            if hay[start].to_ascii_lowercase() != first {
                continue;
            }
            for (offset, &expected) in needle.iter().enumerate() {
                if hay[start + offset].to_ascii_lowercase() != expected {
                    continue 'scan;
                }
            }
            return Some(start);
        }
        None
    }
}

/// Whether `text` contains `needle`, ASCII case-insensitively for ASCII needles.
fn contains_ci(text: &str, needle: &str) -> bool {
    if needle.is_ascii() {
        let owned;
        let needle = if needle.bytes().all(|b| b.is_ascii_lowercase()) {
            needle.as_bytes()
        } else {
            owned = needle.as_bytes().to_ascii_lowercase();
            owned.as_slice()
        };
        return find_ci(text.as_bytes(), needle).is_some();
    }
    text.contains(needle)
}

/// Finds up to `limit` byte ranges where `root` plus an ending is a word.
///
/// A change between letters and digits is a boundary too, so "python" is in
/// "python3" and "9110" in "rfc9110", but "3.12" is not in "13.12".
fn word_ranges(text: &str, root: &str, endings: &[&str], limit: usize) -> Vec<(usize, usize)> {
    let first = root.chars().next();
    let last = root.chars().next_back();
    let short = root.len() < 3 && root.chars().all(is_latin);
    let mut ranges = Vec::new();
    if root.is_empty() || !root.is_ascii() {
        // Empty or non-ASCII roots keep the exact standard-library scan.
        for (start, _) in text.match_indices(root) {
            if push_word_range(text, root, endings, start, first, last, short, &mut ranges)
                && ranges.len() == limit
            {
                break;
            }
        }
        return ranges;
    }
    let needle = root.as_bytes();
    let owned;
    let needle = if needle.iter().all(|b| b.is_ascii_lowercase()) {
        needle
    } else {
        owned = needle.to_ascii_lowercase();
        owned.as_slice()
    };
    let bytes = text.as_bytes();
    let mut from = 0;
    while ranges.len() < limit {
        let Some(found) = find_ci(&bytes[from..], needle) else {
            break;
        };
        let start = from + found;
        if push_word_range(text, root, endings, start, first, last, short, &mut ranges)
            && ranges.len() == limit
        {
            break;
        }
        // Advance past the match, like the non-overlapping standard scan.
        from = start + needle.len();
    }
    ranges
}

/// Checks one candidate position; returns whether a range was recorded.
// Precomputed root traits stay separate arguments on this hot path.
#[allow(clippy::too_many_arguments)]
fn push_word_range(
    text: &str,
    root: &str,
    endings: &[&str],
    start: usize,
    first: Option<char>,
    last: Option<char>,
    short: bool,
    ranges: &mut Vec<(usize, usize)>,
) -> bool {
    let digit = |c: Option<char>| c.is_some_and(|c| c.is_ascii_digit());
    let mut before = text[..start].chars().rev();
    let previous = before.next();
    let starts_word = match previous {
        Some(c) if is_latin(c) && first.is_some_and(is_latin) => {
            digit(previous) != digit(first) && (!short || digit(first))
        }
        Some('.') => !(digit(first) && digit(before.next())),
        Some('&' | '\'') => root.len() > 1,
        _ => true,
    };
    if !starts_word {
        return false;
    }
    let end = endings.iter().find_map(|ending| {
        let tail = text[start + root.len()..].strip_prefix(ending)?;
        let next = tail.chars().next();
        let ends_word = match next {
            Some(c) if is_latin(c) => !short && ending.is_empty() && digit(next) != digit(last),
            Some('+' | '#' | '&' | '\'') => root.len() > 1,
            _ => true,
        };
        ends_word.then_some(start + root.len() + ending.len())
    });
    match end {
        Some(end) => {
            ranges.push((start, end));
            true
        }
        None => false,
    }
}

/// Plain-word alias a symbol term also matches, e.g. `c++` -> `cpp`.
fn spelled_out_alias(term: &str) -> Option<&'static str> {
    match term {
        ".net" => Some("dotnet"),
        "c++" => Some("cpp"),
        "c#" => Some("csharp"),
        "f#" => Some("fsharp"),
        _ => None,
    }
}

/// Finds up to `limit` byte ranges of a query term in lowercase text.
fn term_ranges(text: &str, term: &str, limit: usize) -> Vec<(usize, usize)> {
    if term.chars().any(is_cjk) {
        return text
            .match_indices(term)
            .take(limit)
            .map(|(start, _)| (start, start + term.len()))
            .collect();
    }
    let (root, endings) = inflections(term);
    let mut ranges = if term == ".net" {
        // The dot starts the word here, so "example.net" has to be told apart.
        let mut ranges = word_ranges(text, root, endings, usize::MAX);
        ranges.retain(|&(start, _)| {
            let before = &text[..start];
            before.ends_with("asp") || !before.chars().next_back().is_some_and(is_latin)
        });
        ranges.truncate(limit);
        ranges
    } else {
        word_ranges(text, root, endings, limit)
    };
    let Some(spelled_out) = spelled_out_alias(term) else {
        return ranges;
    };
    if ranges.is_empty() {
        ranges = word_ranges(text, spelled_out, &[""], limit);
    }
    ranges
}

pub(crate) fn matches_term(text: &str, term: &str) -> bool {
    term_match_offset(text, term).is_some()
}

pub(crate) fn term_match_offset(text: &str, term: &str) -> Option<usize> {
    term_ranges(text, term, 1).first().map(|&(start, _)| start)
}

/// Conservative ASCII-lowercase substring needles that [`matches_term`] must
/// hit on an ASCII span (the inflection root plus any spelled-out alias).
pub(crate) fn term_prefilter_needles(term: &str) -> (&str, Option<&'static str>) {
    let (root, _) = inflections(term);
    (root, spelled_out_alias(term))
}

/// Well-known suffixes glued onto project names in official host labels.
const HOST_SUFFIXES: &[&str] = &[
    "project",
    "lang",
    "engine",
    "framework",
    "toolkit",
    "shell",
    "pkg",
    "js",
    "rb",
    "py",
    "css",
    "os",
    "ql",
];

/// Matches project names glued to a host label (e.g. `django` in `docs.djangoproject.com`).
fn matches_host_alias(host: &str, term: &str) -> bool {
    if term.len() < 3 || !is_latin_name(term) {
        return false;
    }
    let mut labels = host.split('.').peekable();
    while let Some(label) = labels.next() {
        // Skip the TLD when a host has more than one label.
        if labels.peek().is_none() && host.contains('.') {
            break;
        }
        if label
            .strip_prefix(term)
            .is_some_and(|rest| HOST_SUFFIXES.contains(&rest))
            || label.strip_prefix("get").is_some_and(|rest| rest == term)
        {
            return true;
        }
    }
    false
}

/// Matches `term` when joined with another query term as a whole word (e.g. `createindex`).
fn matches_joined_pair(text: &str, term: &str, terms: &[String]) -> bool {
    if term.len() < 2 || !is_latin_name(term) || !contains_ci(text, term) {
        return false;
    }
    terms.iter().any(|other| {
        other.as_str() != term
            && other.len() >= 2
            && term.len() + other.len() >= 6
            && is_latin_name(other)
            && text.contains(other.as_str())
            && (matches_term(text, &format!("{term}{other}"))
                || matches_term(text, &format!("{other}{term}")))
    })
}

/// How tightly the matched terms stand together, in 0.0 ..= 1.0.
///
/// The shortest span holding every matched term is compared with the length
/// of the terms side by side, then scaled by the weight of the matched terms.
fn proximity(text: &str, terms: &[String], signals: &RankingSignals) -> f64 {
    const MAX_OCCURRENCES: usize = 16;
    let mut hits: Vec<(usize, usize, usize)> = Vec::new();
    let (mut matched, mut side_by_side) = (0, 0);
    let (mut found, mut total) = (0.0, 0.0);
    for (index, term) in terms.iter().enumerate() {
        let weight = signals.weight(index);
        total += weight;
        let ranges = term_ranges(text, term, MAX_OCCURRENCES);
        if !ranges.is_empty() {
            matched += 1;
            side_by_side += term.len() + 1;
            found += weight;
            hits.extend(ranges.into_iter().map(|(start, end)| (start, end, index)));
        }
    }
    if matched < 2 {
        return 0.0;
    }
    hits.sort_unstable();
    let mut counts = vec![0_usize; terms.len()];
    let (mut covered, mut left) = (0, 0);
    let mut span = usize::MAX;
    for right in 0..hits.len() {
        counts[hits[right].2] += 1;
        covered += usize::from(counts[hits[right].2] == 1);
        while covered == matched {
            let end = hits[left..=right].iter().map(|hit| hit.1).max();
            span = span.min(end.unwrap_or_default() - hits[left].0);
            counts[hits[left].2] -= 1;
            covered -= usize::from(counts[hits[left].2] == 0);
            left += 1;
        }
    }
    let tightness = ((side_by_side - 1) as f64 / span.max(1) as f64).min(1.0);
    tightness * found / total
}

fn is_pricing_query(lower: &str) -> bool {
    const PRICING_JA: &[&str] = &["料金", "価格", "値段", "費用"];
    const PRICING_EN: &[&str] = &["pricing", "price", "prices", "cost", "costs", "billing"];
    PRICING_JA.iter().any(|word| lower.contains(word))
        || mentions_plan_ja(lower)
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

/// The heading and body a result is scored against, lowercased once per batch.
pub(super) struct PreparedText {
    heading: String,
    url_len: usize,
    body: String,
}

/// First 600 characters of `content`, width-folded and lowercased once.
pub(super) fn lower_snippet(content: &str) -> String {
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
    fold_width(snippet).to_lowercase()
}

impl PreparedText {
    fn new(url: &str, title: &str, content: &str) -> Self {
        Self::with_body(url, title, lower_snippet(content))
    }

    /// Builds from a body [`lower_snippet`] already prepared, so a batch can
    /// reuse the snippet `choose_snippet` folded while picking the winner.
    pub(super) fn with_body(url: &str, title: &str, body: String) -> Self {
        let mut heading =
            fold_width(&percent_encoding::percent_decode_str(url).decode_utf8_lossy())
                .to_lowercase();
        let url_len = heading.len();
        heading.reserve(1 + title.len());
        heading.push(' ');
        heading.push_str(&fold_width(title).to_lowercase());
        Self {
            heading,
            url_len,
            body,
        }
    }

    fn proximity(&self, terms: &[String], signals: &RankingSignals) -> (f64, f64) {
        if !signals.analyzed || terms.len() < 2 {
            return (0.0, 0.0);
        }
        let title = proximity(self.title(), terms, signals);
        let body = proximity(&self.body, terms, signals);
        (title.max(body), 0.7 * title + 0.3 * body)
    }

    fn title(&self) -> &str {
        &self.heading[self.url_len + 1..]
    }
}

fn relevance(url: &str, title: &str, content: &str, terms: &[String]) -> f64 {
    if terms.is_empty() {
        return 0.0;
    }
    let text = PreparedText::new(url, title, content);
    prepared_relevance(url, &text, terms, false, &RankingSignals::default(), 0.0)
}

fn prepared_relevance(
    url: &str,
    text: &PreparedText,
    terms: &[String],
    official_site: bool,
    signals: &RankingSignals,
    tightness: f64,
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
    let host = host_of_cow(url);
    let hit_heading = |term: &str| {
        matches_term(heading, term)
            || host.as_deref().is_some_and(|h| matches_host_alias(h, term))
            || matches_joined_pair(heading, term, terms)
    };
    let hit_body = |term: &str| matches_term(body, term) || matches_joined_pair(body, term, terms);
    let total_weight: f64 = (0..terms.len()).map(|index| signals.weight(index)).sum();
    let coverage = |matcher: &dyn Fn(&str) -> bool| {
        let matched = terms.iter().enumerate().filter(|(_, term)| matcher(term));
        matched.map(|(index, _)| signals.weight(index)).sum::<f64>() / total_weight
    };
    let raw_heading_coverage = coverage(&hit_heading);
    // The snippet is what the agent actually reads. A page whose text talks
    // about the query is a better answer than a page that only mentions it in
    // the URL, so blend the body coverage in at a lower weight.
    let body_coverage = coverage(&hit_body);
    // When an engine falls back to a bare URL as the page title, recover coverage from the snippet.
    let heading_coverage =
        if signals.analyzed && !body.is_empty() && is_bare_url_title(url, text.title()) {
            raw_heading_coverage.max(0.95 * body_coverage)
        } else {
            raw_heading_coverage
        };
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
    // An official site is normally a homepage, so depth must not count against
    // it. A page matching no query term earns no depth credit.
    let deep = if path_depth == 0 {
        official_site && heading_coverage > 0.0
    } else {
        heading_coverage > 0.0 || body_coverage > 0.0
    };
    // An identifier in the query (rfc 9110, oauth 6749, python 3.12) is the most
    // discriminating token there is: when the URL carries it, the page really is
    // the one being asked for.
    let id_bonus = if terms
        .iter()
        .filter(|term| term.chars().any(|c| c.is_ascii_digit()) && term.chars().count() >= 3)
        .any(|term| matches_term(decoded_url, term))
    {
        0.25
    } else {
        0.0
    };
    // Several terms can match in part, so leave room below the cap to tell good
    // matches apart. Unanalyzed ranking keeps the weights of its replay.
    let (body_weight, depth_weight, focus_bonus) = if signals.analyzed && terms.len() > 1 {
        let title = text.title();
        let precision = title_precision(title, terms);
        (0.25, 0.2, 0.1 * tightness + 0.1 * precision)
    } else {
        (0.30, 0.35, 0.0)
    };
    let raw = (0.62 * heading_coverage
        + body_weight * body_coverage
        + if deep { depth_weight } else { 0.0 }
        + id_bonus
        + pricing_bonus
        + focus_bonus)
        .min(1.0);
    // In mixed-script queries (e.g. CJK boilerplate + Latin product name), a page
    // matching zero Latin terms is almost always a generic stop-word hit.
    let mixed_script_miss = terms.iter().any(|t| !t.is_ascii())
        && terms.iter().any(|t| is_latin_name(t))
        && terms
            .iter()
            .filter(|t| is_latin_name(t))
            .all(|t| !hit_heading(t) && !hit_body(t));
    if mixed_script_miss { raw * 0.15 } else { raw }
}

/// Share of a title the query terms make up, in 0.0 ..= 1.0.
///
/// This is the length normalization of BM25F: "Alan Turing" answers its own
/// name better than "Alan Turing Memorial" does.
fn title_precision(title: &str, terms: &[String]) -> f64 {
    let mut ranges: Vec<(usize, usize)> = terms
        .iter()
        .flat_map(|term| term_ranges(title, term, usize::MAX))
        .collect();
    ranges.sort_unstable();
    let mut covered = 0;
    let mut reached = 0;
    for (start, end) in ranges {
        let start = start.max(reached);
        if end > start {
            covered += letters(&title[start..end]);
            reached = end;
        }
    }
    covered as f64 / letters(title).max(1) as f64
}

fn letters(text: &str) -> usize {
    text.chars().filter(|c| c.is_alphanumeric()).count()
}

/// Whether a term is a Latin word, unlike the number in "2026年 予算".
fn is_latin_name(term: &str) -> bool {
    term.is_ascii() && term.bytes().any(|b| b.is_ascii_alphabetic())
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
    let require_ascii = content_terms.clone().any(|t| is_latin_name(t));
    let mut required = content_terms
        .filter(|t| !require_ascii || is_latin_name(t))
        .peekable();
    required.peek().is_some()
        && !required.any(|term| contains_ci(&text.heading, term) || contains_ci(&text.body, term))
}

/// Prepared once per result set. Explicit years do not imply a preference
/// for pages published near today's date.
#[derive(Default)]
pub(super) struct RankingSignals<'a> {
    query: &'a str,
    /// Query lowercased once: per-result penalties used to redo it per result.
    lower: String,
    authority: OnceCell<AuthorityQuery>,
    recent: bool,
    introductory: bool,
    focus: Vec<&'a str>,
    hints: RankingHints,
    page_intent: Option<PageIntent>,
    /// Term rarity and proximity only apply to analyzed queries.
    analyzed: bool,
    /// Rarity per query term; empty means every term counts the same.
    weights: Vec<f64>,
}

impl<'a> RankingSignals<'a> {
    pub(super) fn new(text: &'a str, understanding: Option<&'a QueryUnderstanding>) -> Self {
        let lower = text.to_lowercase();
        let introductory = introductory_query(&lower);
        let Some(query) = understanding else {
            return Self {
                query: text,
                lower,
                introductory,
                ..Self::default()
            };
        };
        let mut focus = query.important_terms(0.7);
        focus.extend(query.entities.iter().map(String::as_str));
        focus.sort_unstable();
        focus.dedup();
        let page_intent = Some(PageIntent::new(&lower));
        Self {
            query: text,
            lower,
            authority: OnceCell::new(),
            recent: query.freshness == Freshness::Recent,
            introductory,
            focus,
            hints: query.ranking_hints(),
            page_intent,
            analyzed: true,
            weights: Vec::new(),
        }
    }

    fn weight(&self, index: usize) -> f64 {
        self.weights.get(index).copied().unwrap_or(1.0)
    }

    /// Weights each term by its BM25 inverse document frequency in the pool.
    ///
    /// The pool is the batch's prepared texts: building them again here would
    /// redo the fold and lowercase of every result.
    pub(super) fn weigh_terms<'r>(
        &mut self,
        terms: &[String],
        pool: impl Iterator<Item = &'r PreparedText>,
    ) {
        // Fewer pages than this say nothing about how rare a term is.
        const MIN_POOL: usize = 5;
        // Common terms keep this share so that no page scores on one rare word.
        const FLOOR: f64 = 0.5;
        if !self.analyzed || terms.len() < 2 {
            return;
        }
        let mut frequency = vec![0_usize; terms.len()];
        let mut pages = 0;
        for text in pool {
            pages += 1;
            for (count, term) in frequency.iter_mut().zip(terms) {
                *count += usize::from(
                    matches_term(&text.heading, term) || matches_term(&text.body, term),
                );
            }
        }
        if pages < MIN_POOL {
            return;
        }
        let idf = |count: usize| {
            let count = count.clamp(1, pages) as f64;
            (1.0 + (pages as f64 - count + 0.5) / (count + 0.5)).ln()
        };
        let rarest = idf(1);
        self.weights = frequency
            .into_iter()
            .map(|count| FLOOR + (1.0 - FLOOR) * (idf(count) / rarest).clamp(0.0, 1.0))
            .collect();
    }
}

/// Title and snippet coverage plus at most 0.2 for focus terms and 0.15 each
/// for equivalent concepts and balanced coverage of subquestions.
fn text_match(title: &str, snippet: &str, terms: &[String], signals: &RankingSignals) -> f64 {
    let coverage = |term: &str| {
        let heading = if matches_term(title, term) || matches_joined_pair(title, term, terms) {
            0.7
        } else {
            0.0
        };
        let body = if matches_term(snippet, term) || matches_joined_pair(snippet, term, terms) {
            0.3
        } else {
            0.0
        };
        heading + body
    };
    let total: f64 = (0..terms.len()).map(|index| signals.weight(index)).sum();
    let base = terms
        .iter()
        .enumerate()
        .map(|(index, term)| signals.weight(index) * coverage(term))
        .sum::<f64>()
        / if terms.is_empty() { 1.0 } else { total };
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

/// Fuses each engine's weighted reciprocal position into one score.
///
/// A second engine doubles the sum and further ones add at most as much again,
/// so agreement helps without growing with the square of the engine count.
pub(super) fn fused_position(votes: &[f64]) -> f64 {
    // A misconfigured weight must not cancel the votes of the other engines.
    let valid = votes.iter().filter(|vote| vote.is_finite() && **vote > 0.0);
    valid.clone().sum::<f64>() * (1.0 + 2.0 * consensus(valid.count()))
}

/// Adapters that answer from one corpus count once: the three Wikipedia modes
/// query the same MediaWiki index, so they are one source, not three.
pub(super) fn consensus_family(engine: &str) -> &str {
    if engine == "cited link" {
        return "keenable";
    }
    if engine == "wikipedia" || engine.starts_with("wikipedia ") {
        "wikipedia"
    } else {
        engine
    }
}

/// Distinct consensus families and one rank per family, keeping the best rank
/// inside a correlated family so repeated adapters cannot inflate the vote.
fn correlated_votes(engines: &[String], positions: &[u32]) -> (usize, Vec<u32>) {
    let mut families: Vec<&str> = Vec::with_capacity(engines.len());
    let mut ranks: Vec<u32> = Vec::with_capacity(positions.len());
    for (index, engine) in engines.iter().enumerate() {
        let Some(&rank) = positions.get(index) else {
            continue;
        };
        let rank = rank.max(1);
        let family = consensus_family(engine);
        match families.iter().position(|known| *known == family) {
            Some(found) => ranks[found] = ranks[found].min(rank),
            None => {
                families.push(family);
                ranks.push(rank);
            }
        }
    }
    // A position without an engine name is independent of every family.
    let extra = positions.len().saturating_sub(engines.len());
    ranks.extend(
        positions
            .iter()
            .skip(engines.len())
            .map(|rank| (*rank).max(1)),
    );
    (families.len() + extra, ranks)
}

/// RRF with k=60, normalized by the maximum sum for this many sources.
/// The consensus term already rewards more votes, so only discount late hits.
fn normalized_rrf(positions: &[u32]) -> f64 {
    const MAX_VOTES: usize = 64;
    if positions.is_empty() {
        return 0.0;
    }
    // Mults of 1.0 keep the kernel bit-identical to the scalar 61/(60 + p).
    if positions.len() <= MAX_VOTES && positions.iter().all(|&p| p >= 1) {
        static WEIGHTS: [f64; MAX_VOTES] = [61.0; MAX_VOTES];
        static MULTS: [f64; MAX_VOTES] = [1.0; MAX_VOTES];
        let mut votes = [0.0; MAX_VOTES];
        rrf_score_batch(positions, &WEIGHTS, &MULTS, 60.0, &mut votes);
        return votes[..positions.len()].iter().sum::<f64>() / positions.len() as f64;
    }
    positions
        .iter()
        .map(|&p| 61.0 / (60.0 + f64::from(p.max(1))))
        .sum::<f64>()
        / positions.len() as f64
}

/// The native RRF batch kernel, with a scalar fallback computing the same
/// `(weight / (k + rank)) * mult` terms in the same order.
fn rrf_score_batch(ranks: &[u32], weights: &[f64], mults: &[f64], k: f64, out: &mut [f64]) {
    let n = ranks
        .len()
        .min(weights.len())
        .min(mults.len())
        .min(out.len());
    #[cfg(feature = "native-kernels")]
    crate::native_kernels::rrf_score_batch_f64(&ranks[..n], &weights[..n], &mults[..n], k, out);
    #[cfg(not(feature = "native-kernels"))]
    for i in 0..n {
        out[i] = (weights[i] / (k + f64::from(ranks[i]))) * mults[i];
    }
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
    let domain = host_of_cow(url).is_some_and(|host| {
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

#[cfg(test)]
pub(super) fn score_candidate(
    result: &SearchResult,
    position: f64,
    terms: &[String],
    options: &RankingOptions,
    signals: &RankingSignals,
    now: DateTime<Utc>,
) -> (f64, ScoreBreakdown, bool) {
    let text_weight = if (0.0..=1000.0).contains(&options.text_match) {
        options.text_match
    } else {
        0.0
    };
    let text = (!terms.is_empty() || text_weight > 0.0)
        .then(|| PreparedText::new(&result.url, &result.title, &result.content));
    score_candidate_with(
        result,
        text.as_ref(),
        position,
        terms,
        options,
        signals,
        now,
    )
}

/// [score_candidate] over text the caller prepared once for the whole batch.
pub(super) fn score_candidate_with(
    result: &SearchResult,
    text: Option<&PreparedText>,
    position: f64,
    terms: &[String],
    options: &RankingOptions,
    signals: &RankingSignals,
    now: DateTime<Utc>,
) -> (f64, ScoreBreakdown, bool) {
    let query = signals.query;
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
    let (tightness, phrase) = text
        .as_ref()
        .map_or((0.0, 0.0), |text| text.proximity(terms, signals));
    let rel = text.map_or(0.0, |text| {
        let official = result.engines.iter().any(|e| e == "official site");
        prepared_relevance(&result.url, text, terms, official, signals, tightness)
    });
    // Scale existing coverage so a guide with no matches earns nothing.
    let guide_factor = if signals.introductory && text.is_some_and(guide_page) {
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
        let (families, ranks) = correlated_votes(&result.engines, &result.positions);
        score.agreement = consensus_weight * consensus(families) * normalized_rrf(&ranks);
    }
    if text_weight > 0.0
        && let Some(text) = text
    {
        score.text_match =
            text_weight * (text_match(text.title(), &text.body, terms, signals) + 0.15 * phrase);
        let recency_weight = if signals.recent { 1.0 } else { 0.5 };
        score.freshness =
            recency_weight * score.text_match * freshness(result.published_date.as_deref(), now);
        score.spam_penalty = text_weight * spam_penalty(text.title(), &text.body, &result.url);
    }
    if authority_weight > 0.0 {
        let authority = signals.authority.get_or_init(|| {
            let mut authority = AuthorityQuery::new(query);
            // Replay treated Cargo as neutral even though it shares Rust's documentation host.
            if !signals.analyzed
                && authority
                    .named
                    .is_some_and(|(site, _)| site.names.contains(&"cargo.toml"))
            {
                authority.named = None;
            }
            authority
        });
        let (mut raw, canonical_base) = if let Some(intent) = &signals.page_intent {
            intent.adjust_authority(
                result,
                terms,
                authority,
                authority.score(&result.url, canonical_matches),
            )
        } else {
            // Unanalyzed ranking preserves the original host set for offline replay.
            let raw = authority.score(&result.url, |host, domain| {
                domain != "postgresql.jp" && exact_site_matches(host, domain)
            });
            (raw, raw >= 0.9)
        };
        // Apply the page-type demotion before the resolver floor: a resolver
        // URL is the page the query named, so it keeps the full canonical lift.
        raw += glossary_stub_penalty(&signals.lower, &result.url);
        raw += rustdoc_source_penalty(&signals.lower, &result.url);
        raw += mdn_off_topic_penalty(&signals.lower, &result.url)
            + tag_archive_penalty(&signals.lower, &result.url)
            + generic_wikipedia_penalty(&signals.lower, &result.url, &result.title)
            + live_utility_authority_adjustment(&authority.lower, &result.url);
        if signals.analyzed {
            raw += unrequested_raw_document_penalty(&signals.lower, &result.url)
                + public_institution_adjustment(
                    &signals.lower,
                    &result.url,
                    authority.named.is_some(),
                );
        }
        if let Some(floor) = official_authority_floor(authority, result, rel) {
            raw = raw.max(floor);
        }
        if signals.analyzed
            && (canonical_base || raw >= 0.9)
            && let Some((site, _)) = authority.named
            && let Some(text) = text
            && language_subject_mismatch(site, &result.url, text, terms, &signals.lower)
        {
            raw = raw.min(0.32);
        }
        if result.engines.iter().any(|engine| engine == "resolver") {
            raw = raw.max(1.0);
        }
        score.authority = authority_weight * (raw - 0.5);
    }
    let mut adjustment = if signals.analyzed {
        page_language_adjustment(query, &result.url)
    } else {
        // Unanalyzed replay uses only explicit URL markers and its original weights.
        match url_language(&result.url, false) {
            None | Some("en") => 0.0,
            Some(language) if language == query_language(query) => 0.45,
            Some(_) => -0.45,
        }
    };
    // Prevent unofficial .jp/.kr third-party blogs from outranking a named site's own docs.
    if signals.analyzed
        && adjustment > 0.25
        && url_language(&result.url, false).is_none()
        && let Some(authority) = signals.authority.get()
        && authority.named.is_some()
        && score.authority < 0.0
    {
        adjustment = 0.22;
    }
    // A locale prefix alone must not lift a bare homepage or marketing page
    // past the named site's deep documentation on a specific-topic query.
    if signals.analyzed
        && adjustment > 0.0
        && let Some(authority) = signals.authority.get()
        && let Some((named, _)) = authority.named
        && !signals
            .page_intent
            .as_ref()
            .is_some_and(|intent| authority.official && intent.homepage)
        && has_topic_terms(terms, named)
    {
        let path = result
            .url
            .split(['?', '#'])
            .next()
            .unwrap_or_default()
            .split_once("://")
            .and_then(|(_, rest)| rest.find('/').map(|start| &rest[start..]))
            .unwrap_or("");
        let decoded = percent_encoding::percent_decode_str(path).decode_utf8_lossy();
        let normalized = super::lower_cow(&decoded);
        let marketing = normalized.split('/').any(|segment| {
            matches!(
                segment,
                "get-started" | "blog" | "posts" | "news" | "pricing" | "resources"
            )
        });
        if effective_path_depth(&normalized) == 0 || marketing {
            adjustment = 0.0;
        }
    }
    // Long Japanese technical prose sentences want the best-matching doc page,
    // not an unrelated /ja/ page lifted past consensus by locale alone.
    if signals.analyzed
        && adjustment > 0.0
        && !query.contains("日本語")
        && signals
            .authority
            .get()
            .is_some_and(|authority| authority.named.is_some())
        && query.chars().filter(|&c| is_cjk(c)).count() >= 15
        && query
            .chars()
            .filter(|&c| ('\u{3040}'..='\u{309f}').contains(&c))
            .count()
            >= 4
    {
        adjustment = 0.0;
    }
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

/// Checks whether `host` is a bare developer canonical host in `AUTHORITIES`.
pub(crate) fn is_known_bare_canonical_host(host: &str) -> bool {
    let bare_dev_tld = host.ends_with(".io")
        || host.ends_with(".dev")
        || host.ends_with(".rs")
        || host.ends_with(".sh")
        || host.ends_with(".land");
    bare_dev_tld
        && AUTHORITIES.iter().any(|site| {
            site.canonical
                .iter()
                .any(|domain| !domain.starts_with("www.") && domain.eq_ignore_ascii_case(host))
        })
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
        names: &["golang", "go言語", "go 言語"],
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
        names: &["prometheus", "promql"],
        canonical: &["prometheus.io"],
    },
    Authority {
        names: &["elasticsearch"],
        canonical: &["elastic.co"],
    },
    Authority {
        names: &["caddy"],
        canonical: &["caddyserver.com"],
    },
    Authority {
        names: &["nats", "jetstream"],
        canonical: &["docs.nats.io", "nats.io"],
    },
    Authority {
        names: &["clickhouse"],
        canonical: &["clickhouse.com"],
    },
    Authority {
        names: &["curl"],
        canonical: &["curl.se", "everything.curl.dev"],
    },
    Authority {
        names: &["openssl"],
        canonical: &["docs.openssl.org", "openssl.org"],
    },
    Authority {
        names: &["w3c", "webgpu"],
        canonical: &["w3.org"],
    },
    Authority {
        names: &["unicode"],
        canonical: &["unicode.org"],
    },
    Authority {
        names: &["celery"],
        canonical: &["docs.celeryq.dev", "celeryq.dev"],
    },
    Authority {
        names: &["mariadb"],
        canonical: &["mariadb.com"],
    },
    Authority {
        names: &["systemd"],
        canonical: &["freedesktop.org", "systemd.io"],
    },
    Authority {
        names: &["blender"],
        canonical: &["blender.org"],
    },
    Authority {
        names: &["debian"],
        canonical: &["debian.org"],
    },
    Authority {
        names: &["cargo.toml", "cargo book"],
        canonical: &["doc.rust-lang.org", "cargo-book.rust-lang.jp"],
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
        names: &["消費者庁"],
        canonical: &["recall.caa.go.jp", "caa.go.jp"],
    },
    Authority {
        names: &["厚生労働省"],
        canonical: &["mhlw.go.jp", "id-info.jihs.go.jp"],
    },
    Authority {
        names: &["総務省統計局", "総務省"],
        canonical: &["stat.go.jp", "soumu.go.jp"],
    },
    Authority {
        names: &["外務省"],
        canonical: &["anzen.mofa.go.jp", "mofa.go.jp"],
    },
    Authority {
        names: &["日本年金機構"],
        canonical: &["nenkin.go.jp"],
    },
    Authority {
        names: &["デジタル庁"],
        canonical: &["digital.go.jp"],
    },
    Authority {
        names: &["金融庁"],
        canonical: &["fsa.go.jp"],
    },
    Authority {
        names: &["文部科学省"],
        canonical: &["mext.go.jp"],
    },
    Authority {
        names: &["経済産業省"],
        canonical: &["meti.go.jp"],
    },
    Authority {
        names: &["国土交通省"],
        canonical: &["mlit.go.jp"],
    },
    Authority {
        names: &["環境省"],
        canonical: &["env.go.jp"],
    },
    Authority {
        names: &["農林水産省"],
        canonical: &["maff.go.jp"],
    },
    Authority {
        names: &["法務省"],
        canonical: &["moj.go.jp"],
    },
    Authority {
        names: &["財務省"],
        canonical: &["mof.go.jp"],
    },
    Authority {
        names: &["防衛省"],
        canonical: &["mod.go.jp"],
    },
    Authority {
        names: &["日本銀行"],
        canonical: &["boj.or.jp"],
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
        canonical: &["developers.cloudflare.com", "cloudflare.com"],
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
        canonical: &["docs.stripe.com", "stripe.com"],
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
        names: &["duckdb"],
        canonical: &["duckdb.org"],
    },
    Authority {
        names: &["polars"],
        canonical: &["docs.pola.rs", "pola.rs"],
    },
    Authority {
        names: &["bun"],
        canonical: &["bun.sh", "bun.com"],
    },
    Authority {
        names: &["astro"],
        canonical: &["docs.astro.build", "astro.build"],
    },
    Authority {
        names: &["owasp"],
        canonical: &["owasp.org"],
    },
    Authority {
        names: &["vue", "vuejs"],
        canonical: &["vuejs.org", "ja.vuejs.org"],
    },
    Authority {
        names: &["svelte"],
        canonical: &["svelte.dev"],
    },
    Authority {
        names: &["pandas"],
        canonical: &["pandas.pydata.org"],
    },
    Authority {
        names: &["scikit-learn", "sklearn"],
        canonical: &["scikit-learn.org"],
    },
    Authority {
        names: &["scipy"],
        canonical: &["docs.scipy.org", "scipy.org"],
    },
    Authority {
        names: &["matplotlib"],
        canonical: &["matplotlib.org"],
    },
    Authority {
        names: &["ansible"],
        canonical: &["docs.ansible.com", "ansible.com"],
    },
    Authority {
        names: &["cmake"],
        canonical: &["cmake.org"],
    },
    Authority {
        names: &["zig"],
        canonical: &["ziglang.org"],
    },
    Authority {
        names: &["playwright"],
        canonical: &["playwright.dev"],
    },
    Authority {
        names: &["helm"],
        canonical: &["helm.sh"],
    },
    Authority {
        names: &["php"],
        canonical: &["php.net"],
    },
    Authority {
        names: &["laravel"],
        canonical: &["laravel.com"],
    },
    Authority {
        names: &["ruby"],
        canonical: &["docs.ruby-lang.org", "ruby-lang.org"],
    },
    Authority {
        names: &["ipa"],
        canonical: &["ipa.go.jp"],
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
        canonical: &["laws.e-gov.go.jp", "elaws.e-gov.go.jp", "e-gov.go.jp"],
    },
];

/// Names that are also everyday words, with words that show the site is meant.
const NAMES_NEEDING_CONTEXT: &[(&str, &[&str])] = &[
    (
        "claude",
        &[
            "agent",
            "agents",
            "ai",
            "anthropic",
            "api",
            "app",
            "artifacts",
            "chat",
            "chatbot",
            "chatgpt",
            "cli",
            "code",
            "context",
            "desktop",
            "docs",
            "documentation",
            "download",
            "extension",
            "gemini",
            "gpt",
            "haiku",
            "limit",
            "limits",
            "llm",
            "login",
            "max",
            "mcp",
            "model",
            "models",
            "openai",
            "opus",
            "plan",
            "plans",
            "price",
            "pricing",
            "pro",
            "prompt",
            "prompts",
            "sdk",
            "skills",
            "sonnet",
            "subscription",
            "token",
            "tokens",
            "usage",
            "vs",
            "vscode",
            "ログイン",
            "使い方",
            "公式",
            "料金",
            "価格",
            "プラン",
            "モデル",
            "プロンプト",
            "始め方",
            "요금",
            "가격",
            "사용법",
        ],
    ),
    (
        "法令",
        &[
            "e-gov",
            "データ",
            "全文",
            "政令",
            "改正",
            "施行",
            "条文",
            "検索",
            "法律",
            "省令",
        ],
    ),
];

/// Words that show a site name is used in another sense.
const OTHER_SENSES: &[(&str, &[&str])] = &[
    (
        "astro",
        &[
            "astrology",
            "astronomy",
            "horoscope",
            "zodiac",
            "baseball",
            "astros",
        ],
    ),
    ("azure", &["color", "colour", "sky", "dragon", "lane"]),
    (
        "bun",
        &[
            "hair", "bread", "burger", "bakery", "recipe", "bao", "cinnamon",
        ],
    ),
    ("crates", &["beer", "dog", "shipping", "wooden"]),
    ("django", &["film", "reinhardt", "unchained"]),
    (
        "flask",
        &[
            "conical",
            "erlenmeyer",
            "hip",
            "thermos",
            "vacuum",
            "volumetric",
        ],
    ),
    ("ipa", &["beer", "ale", "brewery", "hops", "phonetic"]),
    (
        "kernel",
        &[
            "corn",
            "density",
            "matrix",
            "popcorn",
            "smoothing",
            "svm",
            "wheat",
        ],
    ),
    ("pandas", &["giant", "zoo", "bear", "bamboo", "wildlife"]),
    (
        "prometheus",
        &["film", "greek", "movie", "myth", "mythology", "titan"],
    ),
    (
        "python",
        &["burmese", "monty", "regius", "reticulated", "snake"],
    ),
    ("react", &["chemical", "chemicals", "emotionally"]),
    (
        "ruby",
        &["gemstone", "ring", "jewelry", "necklace", "mineral"],
    ),
    (
        "rust",
        &[
            "belt",
            "corrosion",
            "removal",
            "remover",
            "stain",
            "stains",
            "steel",
        ],
    ),
    ("sentry", &["gun", "turret"]),
    (
        "stripe",
        &["fabric", "pattern", "shirt", "wallpaper", "zebra"],
    ),
    ("tailwind", &["aviation", "flight", "wind"]),
    ("tokio", &["hotel", "marine"]),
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
    "meaning of",
    "意味",
    "用語",
    "定義",
    "とは",
    "용어",
    "정의",
];

const TUTORIAL_SITES: &[&str] = &[
    "geeksforgeeks.org",
    "w3schools.com",
    "tutorialspoint.com",
    "javatpoint.com",
    "programiz.com",
    "scaler.com",
    "educative.io",
    "bobbyhadz.com",
];

fn unsolicited_tutorial(lower: &str, host: &str, path: &str) -> bool {
    let site = TUTORIAL_SITES
        .iter()
        .copied()
        .find(|domain| domain_matches(host, domain));
    if site.is_none() && !path.contains("/news-blog/") && !path.contains("/wordpress/") {
        return false;
    }
    let name = site.and_then(|domain| domain.split_once('.').map(|(name, _)| name));
    let domain = site.unwrap_or_else(|| host.strip_prefix("www.").unwrap_or(host));
    !lower
        .split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '.' | '-'))
        .map(|word| word.trim_matches('.'))
        .any(|word| Some(word) == name || domain_matches(word, domain))
}

fn unrequested_repository_file(lower: &str, filename: &str) -> bool {
    let stem = match filename.rsplit_once('.') {
        Some((stem, "md" | "txt" | "rst")) => stem,
        _ => filename,
    };
    let aliases: &[&str] = match stem {
        "license" | "copying" => &["license", "licence", "licensing", "ライセンス", "라이선스"],
        "notice" => &["通知", "고지"],
        "code_of_conduct" => &["code of conduct", "行動規範", "행동 강령"],
        "contributing" => &["contribute", "コントリビュート", "기여"],
        "security" => &["セキュリティ", "보안"],
        "authors" => &["author", "著者", "저자"],
        "patents" => &["patent", "特許", "특허"],
        "cargo.lock" | "package-lock.json" | "yarn.lock" | "pnpm-lock.yaml" | "poetry.lock"
        | "gemfile.lock" => &["lock", "lockfile", "ロックファイル", "잠금 파일"],
        _ => return false,
    };
    !contains_concept(lower, stem) && !aliases.iter().any(|alias| contains_concept(lower, alias))
}

fn release_version(token: &str) -> Option<&str> {
    let version = token.strip_prefix('v').unwrap_or(token);
    (version.contains('.')
        && version
            .split('.')
            .all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())))
    .then_some(version)
}

struct PageIntent {
    homepage: bool,
    docs: bool,
    repository: bool,
    issue: bool,
    discussion: bool,
    paper: bool,
    list: bool,
    faq: bool,
    c_api: bool,
    tutorial: bool,
    release_notes: bool,
    specification: bool,
    pep: bool,
    download: bool,
    wiki: bool,
}

impl PageIntent {
    fn new(lower: &str) -> Self {
        let asks = |terms: &[&str]| terms.iter().any(|term| contains_concept(lower, term));
        let docs = asks_for_docs(lower);
        let download = asks(&["download", "ダウンロード"]);
        // Superlatives and counting phrases also arrive hyphenated or before a
        // number, where word-boundary matching cannot fire.
        let plain: String = lower
            .chars()
            .map(|c| if c.is_alphanumeric() { c } else { ' ' })
            .collect();
        // `plain` spreads "top-10" into "top 10", so its terms must still match
        // whole tokens: "almost" never satisfies "most ".
        let plain_ranked = |term: &str| {
            let term = term.trim_end();
            !term.is_empty()
                && plain.match_indices(term).any(|(start, _)| {
                    plain[..start]
                        .chars()
                        .next_back()
                        .is_none_or(|c| !c.is_alphanumeric())
                        && plain[start + term.len()..]
                            .chars()
                            .next()
                            .is_none_or(|c| !c.is_alphanumeric())
                })
        };
        let ranked = |terms: &[&str]| {
            terms.iter().any(|term| {
                contains_concept(lower, term)
                    || if term.is_ascii() {
                        plain_ranked(term)
                    } else {
                        plain.contains(term)
                    }
            })
        };
        Self {
            homepage: explicit_site_query(lower)
                && !docs
                && !download
                && !asks(&[
                    "pricing",
                    "price",
                    "fee",
                    "login",
                    "料金",
                    "価格",
                    "アクセス",
                    "入試",
                    "採用",
                    "地図",
                    "営業時間",
                    "時刻表",
                ]),
            docs,
            download,
            release_notes: asks(&[
                "release notes",
                "what is new",
                "whatsnew",
                "changelog",
                "新機能",
                "リリースノート",
            ]),
            specification: asks(&["specification", "spec", "w3c", "仕様", "規格"]),
            pep: asks(&["pep"]),
            wiki: asks(&["wiki", "wikipedia"]),
            // A ranking or counting question wants the ranked page itself.
            list: ranked(&[
                "list",
                "一覧",
                "목록",
                "how many",
                "top ",
                "most-",
                "most ",
                "highest-",
                "highest ",
                "largest ",
                "longest ",
                "oldest ",
                "all-time",
                "all time",
                "record",
                "ranking",
                "rankings",
                "leaderboard",
                "ランキング",
                "歴代",
                "何人",
                "何件",
                "いくつ",
                "최다",
                "역대",
                "순위",
            ]),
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
            repository: asks(&["github", "repo", "repository", "リポジトリ"]),
            issue: asks(&[
                "issue",
                "issues",
                "bug",
                "bugs",
                "error",
                "errors",
                "バグ",
                "エラー",
            ]),
            discussion: asks(&[
                "forum",
                "discussion",
                "discussions",
                "thread",
                "mailing list",
                "archive",
                "event",
                "events",
                "掲示板",
                "スレッド",
                "議論",
                "フォーラム",
                "アーカイブ",
            ]),
            paper: asks(&["arxiv", "paper", "論文"]),
        }
    }

    fn adjust_authority(
        &self,
        result: &SearchResult,
        terms: &[String],
        query: &AuthorityQuery,
        mut raw: f64,
    ) -> (f64, bool) {
        let url = &result.url;
        let path = url
            .split(['?', '#'])
            .next()
            .unwrap_or_default()
            .split_once("://")
            .and_then(|(_, rest)| rest.find('/').map(|start| &rest[start..]))
            .unwrap_or("");
        let host = host_of_cow(url).unwrap_or_default();
        // Recorded before the page-type demotions below, so an edition or stub
        // page cannot dodge the subject guard its stable sibling faces.
        let canonical_base = raw >= 0.9;
        let decoded = percent_encoding::percent_decode_str(path).decode_utf8_lossy();
        let normalized = super::lower_cow(&decoded);
        let mut segments = normalized.trim_matches('/').split('/');
        let filename = segments.clone().next_back().unwrap_or_default();
        if matches!(host.as_ref(), "github.com" | "www.github.com")
            && matches!(segments.clone().nth(2), Some("blob" | "tree" | "raw"))
            && unrequested_repository_file(&query.lower, filename)
        {
            raw -= 0.25;
        }
        // Raw GitHub file mirrors should not outrank rendered documentation sites.
        if host == "raw.githubusercontent.com" && !ascii_words(&query.lower).any(|w| w == "raw") {
            raw -= 0.28;
        }
        // Explicit code-hosting queries (github/gitlab/codeberg) prioritize repo pages
        // without penalizing docs queries, GitHub's own subdomains, or OS package repos.
        let asks_code_host = [
            "github",
            "gitlab",
            "codeberg",
            "source code",
            "ソースコード",
        ]
        .iter()
        .any(|cue| query.lower.contains(cue));
        let asks_os_repo = [
            "apt", "yum", "dnf", "rpm", "ppa", "pacman", "homebrew", "debian", "ubuntu",
        ]
        .iter()
        .any(|cue| ascii_words(&query.lower).any(|w| w == *cue));
        if self.repository
            && asks_code_host
            && !self.docs
            && !asks_os_repo
            && normalized.len() > 1
            && !domain_matches(&host, "github.com")
            && !domain_matches(&host, "gitlab.com")
            && !domain_matches(&host, "codeberg.org")
            && raw > 0.25
        {
            raw = 0.25;
        }
        let asks_npm = ascii_words(&query.lower).any(|w| w == "npm");
        if asks_npm {
            if matches!(host.as_ref(), "npmjs.com" | "www.npmjs.com")
                && let Some(pkg) = normalized
                    .strip_prefix("/package/")
                    .map(|s| s.trim_end_matches('/'))
                && !pkg.is_empty()
                && (contains_concept(&query.lower, pkg)
                    || pkg
                        .rsplit_once('/')
                        .is_some_and(|(_, name)| contains_concept(&query.lower, name)))
            {
                return (1.0, true);
            }
            if !self.docs && !matches!(host.as_ref(), "npmjs.com" | "www.npmjs.com") && raw > 0.55 {
                raw = 0.55;
            }
        }
        if ((ascii_words(&query.lower).any(|w| w == "crate")
            && !self.docs
            && !query.lower.contains("pub(crate)"))
            || query.lower.contains("crates.io"))
            && host == "crates.io"
            && let Some(krate) = normalized
                .strip_prefix("/crates/")
                .and_then(|s| s.split('/').next())
            && !krate.is_empty()
            && contains_concept(&query.lower, krate)
        {
            return (1.0, true);
        }
        if self.repository
            && host == "github.com"
            && let (Some(owner), Some(repo)) = (segments.next(), segments.next())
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
        {
            let owner_match = contains_concept(&query.lower, owner);
            let repo_match = contains_concept(&query.lower, repo);
            let is_mirror_owner = owner.contains("mirror") || owner.contains("unofficial");
            match segments.next() {
                None if (owner_match || repo_match) && !is_mirror_owner => return (1.0, true),
                Some("issues" | "discussions" | "blob")
                    if !self.issue && !(owner_match && repo_match) =>
                {
                    raw -= 0.10;
                }
                _ => {}
            }
        }
        if self.paper
            && host == "arxiv.org"
            && normalized.starts_with("/abs/")
            && super::arxiv_paper(&normalized).is_some_and(is_paper_id)
        {
            return (1.0, true);
        }
        if host == "arxiv.org"
            && raw >= 0.9
            && normalized.starts_with("/pdf/")
            && !["pdf", "download", "ダウンロード"]
                .iter()
                .any(|cue| query.lower.contains(cue))
        {
            raw -= 0.18;
        }
        if url.starts_with("http://") && normalized.contains("/docs/stable/") {
            raw -= 0.24;
        }

        if query.named.is_some()
            && raw < 0.5
            && unsolicited_tutorial(&query.lower, &host, &normalized)
        {
            raw -= 0.12;
        }
        if self.release_notes {
            if ["/whatsnew", "/release-notes", "/releases", "/changelog"]
                .iter()
                .any(|marker| normalized.contains(marker))
            {
                raw = (raw + 0.08).min(1.0);
                // A version in the docs prefix can differ from the release being described.
                let stem = match filename.rsplit_once('.') {
                    Some((stem, "html" | "htm" | "md")) => stem,
                    _ => filename,
                };
                if raw >= 0.9
                    && let Some(page) = release_version(stem)
                {
                    let mut requested = query.lower.split_whitespace().filter_map(|word| {
                        release_version(word.trim_matches(|c: char| c.is_ascii_punctuation()))
                    });
                    if let Some(first) = requested.next()
                        && first != page
                        && !requested.any(|version| version == page)
                    {
                        raw -= 0.16;
                    }
                }
            } else if (normalized.contains("/deprecations/")
                && !["deprecat", "廃止", "非推奨"]
                    .iter()
                    .any(|cue| query.lower.contains(cue)))
                || normalized.ends_with("/contents.html")
            {
                raw -= 0.14;
            } else if (normalized.contains("/peps/") && !self.pep)
                || (normalized.contains("/downloads/") && !self.download)
            {
                raw -= 0.08;
            }
        }
        if self.specification && (normalized.contains("/tr/") || normalized.contains("/spec")) {
            raw = (raw + 0.06).min(1.0);
        }
        if (normalized.contains("/appendix-") || normalized.contains("/appendix/"))
            && !["appendix", "付録"]
                .iter()
                .any(|cue| query.lower.contains(cue))
        {
            raw -= if ["edition", "エディション"]
                .iter()
                .any(|cue| query.lower.contains(cue))
            {
                0.20
            } else {
                0.10
            };
        }
        if !query.lower.is_ascii()
            && self.docs
            && !self.tutorial
            && normalized.contains("/howto/")
            && !query.lower.contains("howto")
        {
            raw -= 0.08;
        }
        if self.docs
            && host == "docs.rs"
            && let Some((site, _)) = query.named
            && site
                .canonical
                .first()
                .is_some_and(|first| *first != "docs.rs")
            && !["docs.rs", "rustdoc", "trait", "struct"]
                .iter()
                .any(|cue| query.lower.contains(cue))
        {
            raw -= 0.06;
        }
        if host == "laws.e-gov.go.jp" && normalized.starts_with("/document") {
            raw -= 0.08;
        }
        // A synthetic answer wrapper repeats a source instead of being one.
        let synthetic = host == "cards.keenable.ai"
            || (domain_matches(&host, "facebook.com") && normalized.starts_with("/fb-answers/"));
        if synthetic && !query.lower.contains("keenable") && !query.lower.contains("facebook") {
            raw -= 0.25;
        }
        if host == "doc.rust-lang.org" {
            // Stable docs answer by default; a prerelease edition has to be asked for.
            if (normalized.starts_with("/beta/") || normalized.starts_with("/nightly/"))
                && !query.lower.contains("beta")
                && !query.lower.contains("nightly")
            {
                raw -= 0.14;
            }
            // `core` is the no_std subset, which only answers a query naming it.
            if normalized.starts_with("/core/")
                && !query.lower.contains("core")
                && !query.lower.contains("no_std")
            {
                raw -= 0.06;
            }
            if normalized.starts_with("/std/")
                && ascii_words(&query.lower).any(|w| w == "cargo")
                && !["std", "macro", "fn"]
                    .iter()
                    .any(|cue| query.lower.contains(cue))
            {
                raw -= 0.22;
            }
        }
        // Page-role alignment and web hygiene: demote mismatched roles and crawler artifacts.
        if normalized
            .split('/')
            .any(|s| s.len() > 1 && s.starts_with('_'))
            && !query.lower.contains('_')
        {
            raw -= 0.16;
        }
        if matches!(filename, "llms.txt" | "llms-small.txt" | "llms-full.txt")
            && !query.lower.contains("llms")
        {
            raw -= 0.25;
        }
        if normalized
            .trim_matches('/')
            .split('/')
            .collect::<Vec<_>>()
            .windows(2)
            .any(|w| {
                w[0] == w[1]
                    && matches!(
                        w[0],
                        "reference" | "docs" | "doc" | "api" | "guide" | "manual" | "library"
                    )
            })
        {
            raw -= 0.20;
        }
        if (normalized.contains("/master/") || normalized.contains("/docs/main/"))
            && (host == "hexdocs.pm" || host.starts_with("docs.") || host.starts_with("doc."))
            && !["master", "main", "nightly"]
                .iter()
                .any(|cue| ascii_words(&query.lower).any(|w| w == *cue))
        {
            raw -= 0.16;
        }
        if normalized.contains("/cppdocs/")
            && !["c++", "cpp", "libtorch"]
                .iter()
                .any(|cue| query.lower.contains(cue))
        {
            raw -= 0.20;
        }
        if self.docs && !self.tutorial && normalized.contains("/tutorials/") {
            raw -= 0.16;
        }
        if normalized.ends_with("/faq")
            && !["faq", "frequently asked", "よくある質問", "質問"]
                .iter()
                .any(|cue| query.lower.contains(cue))
        {
            raw -= 0.28;
        }
        if normalized.contains("/c-api/")
            && !["c-api", "c api", "capi", "cpython", "extension", "c拡張"]
                .iter()
                .any(|cue| query.lower.contains(cue))
        {
            raw -= 0.18;
        }
        if normalized.contains("/reference/kubernetes-api/")
            && ![
                "api", "v1", "v1beta1", "schema", "crd", "yaml", "spec", "field",
            ]
            .iter()
            .any(|cue| ascii_words(&query.lower).any(|w| w == *cue))
        {
            raw -= 0.48;
        }
        if host == "docs.docker.com"
            && normalized.starts_with("/ai/")
            && ![
                "ai", "agent", "agents", "model", "models", "mcp", "llm", "sandbox", "gordon",
            ]
            .iter()
            .any(|cue| ascii_words(&query.lower).any(|w| w == *cue))
        {
            raw -= 0.28;
        }
        if domain_matches(&host, "laravel.com")
            && [
                "/php/docs/",
                "/go/docs/",
                "/rust/docs/",
                "/cloud/docs/",
                "/forge/docs/",
                "/inertia/docs/",
            ]
            .iter()
            .any(|p| normalized.starts_with(p))
            && !["php", "go", "rust", "cloud", "forge", "inertia"]
                .iter()
                .any(|cue| ascii_words(&query.lower).any(|w| w == *cue))
        {
            raw -= 0.28;
        }
        if domain_matches(&host, "wikipedia.org")
            && (normalized.is_empty() || normalized == "/")
            && query.lower.split_whitespace().any(|w| {
                let is_brand = [
                    "wikipedia",
                    "wiki",
                    "ウィキペディア",
                    "위키백과",
                    "维基百科",
                ]
                .iter()
                .any(|b| w.contains(b));
                let is_nav = matches!(
                    w,
                    "official"
                        | "site"
                        | "homepage"
                        | "home"
                        | "main"
                        | "page"
                        | "portal"
                        | "english"
                        | "japanese"
                        | "korean"
                        | "公式"
                        | "公式サイト"
                        | "トップ"
                        | "ホーム"
                        | "日本語"
                        | "日本語版"
                        | "英語版"
                        | "공식"
                        | "홈페이지"
                        | "한국어"
                );
                !is_brand && !is_nav
            })
        {
            raw -= 0.45;
        }
        if host == "docs.rs"
            && !self.docs
            && ascii_words(&query.lower).any(|w| w == "crate")
            && !query.lower.contains("docs.rs")
            && !query.lower.contains("pub(crate)")
        {
            raw -= 0.22;
        }
        if normalized.contains("/modules/generated/")
            || normalized.contains("/reference/generated/")
        {
            let stem = filename
                .strip_suffix(".html")
                .unwrap_or(filename)
                .rsplit('.')
                .next()
                .unwrap_or_default();
            let stem_compact: String = stem.chars().filter(|c| c.is_alphanumeric()).collect();
            let query_compact: String = query
                .lower
                .chars()
                .filter(|c| c.is_alphanumeric())
                .collect();
            if !stem_compact.is_empty() {
                if !query_compact.contains(&stem_compact) {
                    if normalized.contains("/modules/generated/") {
                        raw -= 0.18;
                    }
                } else if !self.tutorial && normalized.contains("/reference/generated/") {
                    raw = (raw + 0.14).min(1.0);
                }
            }
        }
        if normalized.contains("/cdktf/")
            && !["cdktf", "cdk"].iter().any(|cue| query.lower.contains(cue))
        {
            raw -= 0.18;
        }
        if normalized.contains("/user_guide/") && query.lower.contains("playbook") {
            raw -= 0.18;
        }
        if query.lower.contains("how to") || query.lower.contains("how-to") {
            if normalized.contains("/reference/")
                && !ascii_words(&query.lower).any(|w| w == "reference")
            {
                raw -= 0.18;
            }
            if normalized.contains("/how-to/") || normalized.contains("/howto/") {
                raw = (raw + 0.18).min(1.0);
            }
        }
        if ["concept", "concepts", "概念", "개념"]
            .iter()
            .any(|cue| query.lower.contains(cue))
            && (normalized.contains("/tutorials/") || normalized.contains("/tutorial/"))
            && !self.tutorial
        {
            raw -= 0.18;
        }
        if ["module", "モジュール", "library", "ライブラリ"]
            .iter()
            .any(|cue| query.lower.contains(cue))
            && (normalized.contains("/howto/") || normalized.contains("/tutorial/"))
            && !self.tutorial
            && !query.lower.contains("howto")
        {
            raw -= 0.20;
        }
        if host == "developer.mozilla.org" {
            if ascii_words(&query.lower).any(|w| w == "api")
                && normalized.contains("/web/api/window/")
                && !ascii_words(&query.lower).any(|w| w == "window")
            {
                raw -= 0.18;
            }
            if ascii_words(&query.lower).any(|w| w == "guide")
                && !ascii_words(&query.lower).any(|w| w == "reference")
                && !normalized.contains("/guide")
                && !normalized.contains("/learn")
            {
                raw -= 0.14;
            }
            if normalized.contains("/css/guides/box_alignment/in_")
                && !query.lower.contains("alignment")
            {
                raw -= 0.14;
            }
            if ascii_words(&query.lower).any(|w| w == "css")
                && normalized.contains("/docs/web/api/")
                && !["javascript", "js", "dom", "api"]
                    .iter()
                    .any(|cue| ascii_words(&query.lower).any(|w| w == *cue))
            {
                raw -= 0.16;
            }
            if query.named.is_none()
                && !query.official
                && ascii_words(&query.lower)
                    .any(|w| matches!(w, "css" | "html" | "javascript" | "ecmascript" | "svg"))
            {
                raw = (raw + 0.25).min(0.85);
            }
        }
        // Demote marketing resource pages when a named project has a dedicated docs host.
        if normalized.split('/').any(|s| s == "resources")
            && host.starts_with("www.")
            && !query.lower.contains("resource")
            && let Some((site, _)) = query.named
            && site
                .canonical
                .first()
                .is_some_and(|first| first.starts_with("docs."))
        {
            raw -= 0.22;
        }
        if query.official {
            if is_unrequested_official_subpage(&query.lower, &normalized) {
                raw = raw.min(0.15);
            }
            if host.starts_with("docs.")
                && !self.docs
                && let Some((site, _)) = query.named
                && site.canonical.first().is_some_and(|first| {
                    !first.starts_with("docs.") && !domain_matches(&host, first)
                })
            {
                raw -= 0.35;
            }
        }
        if (self.download || query.official)
            && [".club", ".xyz", ".top", ".site", ".online", ".buzz"]
                .iter()
                .any(|tld| host.ends_with(tld))
        {
            raw -= 0.28;
        }
        if is_unrequested_etax_host(&query.lower, &host) {
            raw = raw.min(0.15);
        }
        // Prefer a named project's own domain (e.g. serde.rs) over docs.rs unless docs are asked.
        if host == "docs.rs"
            && !self.docs
            && !query.lower.contains("docs.rs")
            && let Some((site, _)) = query.named
            && site
                .canonical
                .first()
                .is_some_and(|first| *first != "docs.rs" && *first != "crates.io")
        {
            raw -= 0.22;
        }
        if host == "docs.docker.com"
            && normalized.starts_with("/docker-hub/")
            && query.lower.contains("docker hub")
            && !query.official
        {
            raw = raw.max(0.95);
        }
        // Archived numeric doc versions yield to `/current/`, `/stable/`, or `/3/` unless requested.
        if let Some(ver) = archived_doc_version(&host, &normalized) {
            let pg_digits_match = ver
                .strip_prefix("pg")
                .and_then(|s| s.strip_suffix("doc"))
                .is_some_and(|digits| {
                    query.lower.split_whitespace().any(|tok| {
                        let clean: String = tok
                            .trim_matches(|c: char| !c.is_ascii_alphanumeric())
                            .chars()
                            .filter(|&c| c != '.')
                            .collect();
                        clean == digits
                    })
                });
            if !query_mentions_version(&query.lower, ver)
                && !pg_digits_match
                && !(ver == "devdocs" && query_mentions_devdocs(&query.lower))
            {
                raw -= 0.16;
            }
        }

        let noisy = normalized.split('/').any(|segment| {
            matches!(
                segment,
                "events"
                    | "message-id"
                    | "mailing-list"
                    | "lists"
                    | "archive"
                    | "forum"
                    | "thread"
                    | "discussions"
            )
        });
        let editorial = normalized.split('/').any(|s| matches!(s, "blog" | "news"))
            || (normalized.split('/').any(|s| s == "posts")
                && !normalized.contains("/reference/")
                && !normalized.contains("/api/"));
        if self.docs
            && editorial
            && ![
                "blog",
                "ブログ",
                "블로그",
                "news",
                "ニュース",
                "뉴스",
                "記事",
                "post",
                "posts",
            ]
            .iter()
            .any(|cue| query.lower.contains(cue))
        {
            raw -= 0.45;
        }
        if (self.specification || query.official) && raw < 0.7 {
            if editorial || normalized.contains("/article/") {
                raw -= 0.12;
            } else if host.ends_with(".github.io") {
                raw -= 0.06;
            }
        }
        // Demote support-desk articles and kids' portals unless explicitly requested.
        if host.starts_with("help.")
            && normalized.contains("/articles/")
            && !["help", "support", "ヘルプ", "サポート"]
                .iter()
                .any(|cue| query.lower.contains(cue))
        {
            raw -= 0.14;
        }
        if (host.starts_with("kids.") || host.starts_with("spaceplace."))
            && !["kids", "children", "子ども", "子供", "キッズ"]
                .iter()
                .any(|cue| query.lower.contains(cue))
        {
            raw -= 0.16;
        }
        let mut project_boosted = false;
        // A bare project root under a docs intent is already demoted here.
        let mut project_demoted = false;
        if noisy {
            if !self.discussion {
                raw -= 0.12;
            }
        } else if query.named.is_none() && host != "github.com" && !editorial {
            let docs = host.starts_with("docs.")
                || host.starts_with("doc.")
                || normalized.split('/').any(|s| {
                    matches!(s, "docs" | "doc" | "api" | "reference" | "manual" | "guide")
                });
            if docs && path_aligned(&normalized, terms) {
                raw += 0.03;
            }
            if let Some(term) = project_domain_term(&host, terms)
                && !unsolicited_tutorial(&query.lower, &host, &normalized)
                && !MIRRORS.iter().any(|domain| domain_matches(&host, domain))
            {
                if docs
                    || normalized
                        .split('/')
                        .any(|s| matches!(s, "documentation" | "wiki"))
                    || filename.strip_suffix(".html") == Some(term)
                {
                    let boost = if self.docs || query.official {
                        0.22
                    } else {
                        0.16
                    };
                    raw = (raw + boost).min(0.95);
                    project_boosted = true;
                } else if effective_path_depth(&normalized) == 0
                    && (self.docs || terms.len() >= 3)
                    && !(query.official && self.homepage)
                {
                    raw -= 0.08;
                    project_demoted = true;
                }
            }
        }

        const MAN_PAGE_HOSTS: &[&str] = &[
            "man7.org",
            "man.openbsd.org",
            "man.freebsd.org",
            "man.archlinux.org",
            "pubs.opengroup.org",
        ];
        // An OS name in the query still wants the man page, not only that OS's own site.
        let os_authority = query.named.is_some_and(|(site, _)| is_os_authority(site));
        if !noisy
            && !editorial
            && !project_boosted
            && (query.named.is_none() || os_authority)
            && MAN_PAGE_HOSTS
                .iter()
                .any(|domain| domain_matches(&host, domain))
            && man_page_aligned(filename, terms)
        {
            let boost = if self.docs || query.official {
                0.20
            } else {
                0.16
            };
            let base = if os_authority { raw.max(0.5) } else { raw };
            // Never lower a page a specific library already claims as canonical.
            raw = (base + boost).min(0.95).max(raw);
        }

        if domain_matches(&host, "wikipedia.org") {
            if host == "simple.wikipedia.org" && !ascii_words(&query.lower).any(|w| w == "simple") {
                raw -= 0.25;
            }
            if self.specification && !self.wiki {
                raw -= 0.10;
            }
            if query.official && explicit_site_query(&query.lower) {
                raw -= 0.12;
            }
            if (path.starts_with("/wiki/List_of_") || result.title.starts_with("List of "))
                && !self.list
            {
                raw -= 0.1;
            }
            // The article named by the query outranks longer titles that merely
            // share its prefix, as in Alan_Turing_Year.
            if let Some(slug) = wikipedia_slug(&normalized)
                && let Some(subject) = wikipedia_subject(&query.lower)
            {
                if slug == subject {
                    raw = (raw + 0.18).min(1.0);
                } else if slug.contains(' ')
                    && subject.starts_with(&slug)
                    && subject.as_bytes().get(slug.len()) == Some(&b' ')
                {
                    raw = (raw + 0.14).min(1.0);
                } else if self.wiki && raw >= 0.9 {
                    raw -= 0.12;
                }
            }
            // Demote unrequested all-caps acronym redirect pages (e.g. /wiki/JWST).
            if let Some(raw_slug) = path.strip_prefix("/wiki/") {
                let raw_slug = raw_slug.split(['?', '#']).next().unwrap_or(raw_slug);
                if (2..=6).contains(&raw_slug.len())
                    && raw_slug.bytes().all(|b| b.is_ascii_uppercase())
                    && !ascii_words(&query.lower).any(|w| w == raw_slug.to_ascii_lowercase())
                {
                    raw -= 0.18;
                }
            }
            // A factual question is answered by an article, not by a blog that
            // repeats one engine's snippet or a listing that sells something.
            if query.named.is_none()
                && !query.official
                && !self.specification
                && is_factual_question(&query.lower)
                && !commercial_intent(&query.lower)
            {
                let title = super::lower_cow(&result.title);
                if wikipedia_matched_terms(&query.lower, &[normalized.as_ref(), title.as_ref()])
                    >= 2
                {
                    // A counting question wants the list it names, up to certainty.
                    let boosted = if self.list
                        && (path.starts_with("/wiki/List_of_")
                            || result.title.starts_with("List of "))
                    {
                        (raw + 0.24).min(1.0)
                    } else {
                        (raw + 0.16).min(0.95)
                    };
                    raw = boosted.max(raw);
                }
            } else if query.named.is_none()
                && !query.official
                && !self.docs
                && !self.specification
                && !self.repository
                && !self.download
                && !commercial_intent(&query.lower)
                && host != "simple.wikipedia.org"
                && let Some(slug) = wikipedia_slug(&normalized)
                && !slug.is_empty()
                && (query.lower.contains(&slug)
                    || wikipedia_matched_terms(&query.lower, &[slug.as_str()]) >= 2)
            {
                raw = (raw + 0.10).min(0.78).max(raw);
            }
        } else if query.official && self.homepage {
            let depth = effective_path_depth(&normalized);
            // Keep the stronger penalty for a department with its own www site.
            if (depth > 0 || host.starts_with("www.")) && is_sub_site_host(&host) {
                raw -= 0.08;
            } else {
                match depth {
                    0 if !is_primary_site_host(&host) => raw -= 0.06,
                    0 if raw >= 0.5 => raw = (raw + 0.10).min(1.0),
                    0 | 1 => {}
                    _ => raw -= 0.10,
                }
            }
        } else if let Some((authority, _)) = query.named
            && !(query.official && self.homepage)
            && !self.repository
            && !self.paper
            && host != "github.com"
            && raw >= 0.9
            && effective_path_depth(&normalized) == 0
            && has_topic_terms(terms, authority)
        {
            raw -= 0.12;
        }
        // An English documentation query that names no site wants the docs
        // pages over the bare marketing root. A named site, a man page or a
        // project host already decides this above, so they keep their score.
        //
        // The same request in Japanese or Korean names the project, so the
        // project's own canonical host is enough to read it as documentation.
        let localized_docs = !query.lower.is_ascii()
            && query.named.is_some()
            && !self.homepage
            && !query.official
            && !["料金", "価格", "pricing", "plans"]
                .iter()
                .any(|cue| query.lower.contains(cue));
        if self.docs
            && !self.homepage
            && (query.named.is_none() || localized_docs)
            && !project_demoted
            && !noisy
            && !editorial
            && (query.lower.is_ascii() || localized_docs)
            && !MAN_PAGE_HOSTS
                .iter()
                .any(|domain| domain_matches(&host, domain))
        {
            let on_docs_path = host.starts_with("docs.")
                || host.starts_with("doc.")
                || normalized
                    .split('/')
                    .any(|s| matches!(s, "docs" | "doc" | "reference" | "manual" | "guide"));
            if on_docs_path {
                if raw >= 0.5 {
                    raw = (raw + 0.08).min(1.0);
                }
            } else if (effective_path_depth(&normalized) == 0 || is_locale_root(&normalized))
                && !domain_matches(&host, "wikipedia.org")
            {
                raw -= 0.14;
            }
        }
        if path.contains("/faq/") && !self.faq {
            raw -= 0.08;
        }
        if path.contains("/c-api/") && !self.c_api {
            raw -= 0.18;
        }
        if self.docs
            && normalized.contains("/library/")
            && host != "docs.python.org"
            && !normalized.contains("/docs/")
            && !query.lower.contains("library")
            && !query.lower.contains("ライブラリ")
        {
            // Documentation intent wants the site's own docs, not /library/ articles.
            raw -= 0.08;
        }
        if path.contains("/tutorial/") && self.tutorial {
            raw += 0.06;
        }
        (raw, canonical_base)
    }
}

fn primary_site_labels(host: &str) -> usize {
    const TWO_PART_SUFFIXES: &[&str] = &[
        "ac.jp", "co.jp", "go.jp", "or.jp", "ne.jp", "ed.jp", "lg.jp", "gr.jp", "ac.uk", "co.uk",
        "gov.uk", "org.uk", "ac.kr", "co.kr", "go.kr", "or.kr", "com.cn", "edu.cn", "gov.cn",
        "com.au", "edu.au", "gov.au",
    ];
    2 + usize::from(TWO_PART_SUFFIXES.iter().any(|s| domain_matches(host, s)))
}

fn project_domain_term<'a>(host: &'a str, terms: &'a [String]) -> Option<&'a str> {
    let host = host.trim_end_matches('.');
    let mut labels = host.rsplit('.');
    let suffix = labels.next()?;
    let stem = if suffix.len() == 2 && primary_site_labels(host) == 3 {
        labels.nth(1)?
    } else {
        labels.next()?
    };
    if labels.any(|s| matches!(s, "blog" | "news" | "forum" | "posts")) {
        return None;
    }
    if let Some(matched) = terms.iter().map(String::as_str).find(|&term| {
        term.len() >= 2
            && term.is_ascii()
            && ((term.len() >= 3 && stem == term) || stem.strip_suffix("lang") == Some(term))
    }) {
        return Some(matched);
    }
    // Match concatenated multi-word project domains (e.g. modelcontextprotocol.io).
    if stem.len() >= 8 && stem.bytes().all(|b| b.is_ascii_alphanumeric()) {
        let ascii: Vec<&str> = terms
            .iter()
            .map(String::as_str)
            .filter(|t| t.len() >= 3 && t.bytes().all(|b| b.is_ascii_alphanumeric()))
            .collect();
        let mut rest = stem;
        let mut pieces = 0usize;
        while !rest.is_empty() && pieces < 4 {
            let Some(&next) = ascii.iter().find(|&&t| rest.starts_with(t)) else {
                break;
            };
            rest = &rest[next.len()..];
            pieces += 1;
        }
        if rest.is_empty() && pieces >= 2 {
            return Some(stem);
        }
    }
    None
}

fn is_primary_site_host(host: &str) -> bool {
    let host = host.trim_end_matches('.');
    let host = host.strip_prefix("www.").unwrap_or(host);
    host.split('.').count() == primary_site_labels(host)
}

fn is_sub_site_host(host: &str) -> bool {
    let host = host.trim_end_matches('.');
    let host = host.strip_prefix("www.").unwrap_or(host);
    // A department like cs.stanford.edu is not a Czech edition.
    let host = match host.split_once('.') {
        Some((label, _)) if !AMBIGUOUS_LANGUAGES.contains(&label) => without_locale(host),
        _ => host,
    };
    host.split('.').count() > primary_site_labels(host)
}

/// A question about a fact, which a Wikipedia article answers better than one
/// engine's SEO page does.
pub(crate) fn is_factual_question(lower: &str) -> bool {
    const OPENERS: &[&str] = &[
        "who ",
        "how many ",
        "what is ",
        "what are ",
        "which ",
        "when was ",
        "when did ",
        "where is ",
    ];
    lower.split_whitespace().count() >= 4
        && (lower.ends_with('?')
            || lower.ends_with('？')
            || OPENERS.iter().any(|opener| lower.starts_with(opener)))
}

/// Checks whether a Wikipedia URL's article slug equals the query's subject.
pub(crate) fn is_exact_wikipedia_subject_url(query: &str, url: &str) -> bool {
    let lower_query = fold_width(query).to_lowercase();
    let Some(subject) = wikipedia_subject(&lower_query) else {
        return false;
    };
    let Ok(parsed) = url::Url::parse(url) else {
        return false;
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let lower_host = host.to_ascii_lowercase();
    if lower_host != "wikipedia.org" && !lower_host.ends_with(".wikipedia.org") {
        return false;
    }
    let decoded = percent_encoding::percent_decode_str(parsed.path()).decode_utf8_lossy();
    let normalized = super::lower_cow(&decoded);
    wikipedia_slug(&normalized).is_some_and(|slug| slug == subject)
}

/// The Wikipedia article name in a path, as lowercase words.
fn wikipedia_slug(normalized_path: &str) -> Option<String> {
    let slug = normalized_path.strip_prefix("/wiki/")?;
    let slug = slug
        .split(['?', '#'])
        .next()
        .unwrap_or(slug)
        .replace('_', " ");
    let slug = slug.trim();
    (!slug.is_empty()).then(|| slug.to_string())
}

/// The query without its site-name cues, as lowercase words.
fn wikipedia_subject(lower: &str) -> Option<String> {
    let mut subject = lower.to_string();
    for cue in ["ウィキペディア", "위키백과", "wikipedia", "wiki"] {
        subject = subject.replace(cue, " ");
    }
    let subject = subject
        .split_whitespace()
        .map(|word| word.trim_matches(|c: char| !c.is_alphanumeric()))
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    (!subject.is_empty()).then_some(subject)
}

/// Subject terms of the query that any of `haystacks` mentions, counted once
/// each so a repeated word cannot stand in for two topics.
fn wikipedia_matched_terms(lower: &str, haystacks: &[&str]) -> usize {
    const STOPWORDS: &[&str] = &[
        "who", "what", "how", "many", "the", "are", "was", "did", "for", "and", "with", "from",
        "have", "has", "that", "this", "which", "when", "where",
    ];
    let subject = wikipedia_subject(lower).unwrap_or_default();
    let mut matched: Vec<&str> = Vec::new();
    for word in subject.split_whitespace() {
        if (word.chars().count() >= 3 || word.chars().any(is_cjk))
            && !STOPWORDS.contains(&word)
            && haystacks.iter().any(|text| text.contains(word))
            && !matched.contains(&word)
        {
            matched.push(word);
        }
    }
    matched.len()
}

/// Transactional cues: a purchase, price or local-service question wants a shop
/// or a listing page, never an encyclopedia article.
const COMMERCIAL_CUES: &[&str] = &[
    "buy",
    "price",
    "prices",
    "pricing",
    "cheap",
    "cost",
    "costs",
    "near me",
    "coupon",
    "coupons",
    "discount",
    "discounts",
    "料金",
    "価格",
    "購入",
    "安い",
    "가격",
    "요금",
    "구매",
    "저렴",
    "할인",
];

fn commercial_intent(lower: &str) -> bool {
    COMMERCIAL_CUES
        .iter()
        .any(|cue| contains_concept(lower, cue))
}

fn effective_path_depth(normalized_path: &str) -> usize {
    const LOCALES: &[&str] = &[
        "ja", "jp", "en", "ko", "zh", "en-us", "ja-jp", "ko-kr", "zh-cn", "zh-tw", "de", "fr", "es",
    ];
    let mut segments = normalized_path
        .split('/')
        .filter(|s| !s.is_empty())
        .peekable();
    segments.next_if(|s| LOCALES.contains(s));
    let Some(last) = segments.next_back() else {
        return 0;
    };
    segments.count() + usize::from(!matches!(last, "index.html" | "index.htm"))
}

/// Whether the path is only a locale folder, as in `/ja-jp/` of a marketing site.
fn is_locale_root(normalized_path: &str) -> bool {
    const LOCALE_ROOTS: &[&str] = &[
        "ja", "ja-jp", "jp", "en", "en-us", "en-gb", "ko", "ko-kr", "zh", "zh-cn", "zh-tw",
    ];
    LOCALE_ROOTS.contains(&normalized_path.trim_matches('/'))
}

/// CJK characters in `text`, used to detect long technical prose.
fn cjk_char_count(text: &str) -> usize {
    text.chars().filter(|c| is_cjk(*c)).count()
}

fn has_topic_terms(terms: &[String], authority: &Authority) -> bool {
    // A CJK documentation word also contributes its overlapping bigrams.
    const DOC_WORDS: &[&str] = &[
        "reference",
        "ドキュメント",
        "リファレンス",
        "マニュアル",
        "ガイド",
        "入門",
        "チュートリアル",
        "日本語",
        "문서",
        "가이드",
        "레퍼런스",
        "튜토리얼",
        "한국어",
    ];
    terms
        .iter()
        .map(String::as_str)
        .filter(|term| {
            !is_stopword(term)
                && !GENERIC_SUBJECT_FILLER.contains(term)
                && !DOC_WORDS
                    .iter()
                    .chain(authority.names)
                    .any(|name| contains_concept(name, term))
        })
        .nth(1)
        .is_some()
}

/// Checks for an OS umbrella site whose queries also legitimately target man pages.
fn is_os_authority(site: &Authority) -> bool {
    const OS_HOSTS: &[&str] = &[
        "kernel.org",
        "docs.kernel.org",
        "debian.org",
        "ubuntu.com",
        "archlinux.org",
        "fedoraproject.org",
        "freebsd.org",
        "openbsd.org",
    ];
    site.canonical.iter().any(|host| OS_HOSTS.contains(host))
}

/// Checks for a language or OS umbrella site that hosts many unrelated topics.
fn is_ecosystem_authority(site: &Authority) -> bool {
    const LANGUAGE_HOSTS: &[&str] = &[
        "python.org",
        "docs.python.org",
        "rust-lang.org",
        "doc.rust-lang.org",
        "go.dev",
        "pkg.go.dev",
        "typescriptlang.org",
        "developer.mozilla.org",
        "ruby-lang.org",
        "php.net",
        "docs.oracle.com",
        "learn.microsoft.com",
        "cppreference.com",
    ];
    is_os_authority(site)
        || site
            .canonical
            .iter()
            .any(|host| LANGUAGE_HOSTS.contains(host))
}

fn language_subject_mismatch(
    site: &Authority,
    url: &str,
    text: &PreparedText,
    terms: &[String],
    query_lower: &str,
) -> bool {
    const INTENT: &[&str] = &[
        "using",
        "reference",
        "install",
        "installation",
        "example",
        "examples",
        "error",
        "errors",
        "fix",
        "vs",
        "latest",
        "release",
        "notes",
        "version",
        "language",
        "programming",
        "list",
        "methods",
        "github",
        "paper",
        "faq",
        "frequently",
        "asked",
        "c-api",
        "cpython",
        "extension",
        "extensions",
        "getting",
        "started",
        "library",
        "stdlib",
        "syntax",
        "spec",
        "specification",
        "changelog",
        "whatsnew",
        "download",
        "downloads",
        "pep",
        "peps",
        "handbook",
        "book",
        "tour",
        "instruction",
        "instructions",
        "setup",
        "configure",
        "configuration",
        "config",
        "usage",
        "overview",
        "basics",
        "cheatsheet",
        "command",
        "commands",
        "option",
        "options",
        "flag",
        "flags",
        "troubleshooting",
        "migration",
        "upgrade",
        "update",
    ];
    // A named library can receive the same score as its parent language.
    if !is_ecosystem_authority(site)
        || !host_of_cow(url).is_some_and(|host| {
            site.canonical
                .iter()
                .any(|domain| canonical_matches(&host, domain))
        })
    {
        return false;
    }
    let mut has_subject = false;
    for term in terms.iter().map(String::as_str) {
        if term.len() < 2
            || !is_latin_name(term)
            || !contains_ci(query_lower, term)
            || site.names.contains(&term)
            || is_stopword(term)
            || GENERIC_SUBJECT_FILLER.contains(&term)
            || INTENT.contains(&term)
            || term
                .strip_prefix('v')
                .is_some_and(|v| v.bytes().all(|b| b.is_ascii_digit() || b == b'.'))
        {
            continue;
        }
        if matches_term(&text.heading, term) || matches_term(&text.body, term) {
            return false;
        }
        has_subject = true;
    }
    has_subject
}

fn is_paper_id(id: &str) -> bool {
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    if let Some((archive, number)) = id.split_once('/') {
        return !archive.is_empty()
            && archive
                .bytes()
                .all(|b| b.is_ascii_alphabetic() || b == b'-')
            && number.len() == 7
            && digits(number);
    }
    id.split_once('.').is_some_and(|(date, number)| {
        date.len() == 4 && digits(date) && (4..=5).contains(&number.len()) && digits(number)
    })
}

fn man_page_aligned(filename: &str, terms: &[String]) -> bool {
    // Match only the man-page command stem so `/linux/man-pages/` scaffolding never fires.
    let stem = filename
        .strip_suffix(".html")
        .or_else(|| filename.strip_suffix(".htm"))
        .unwrap_or(filename);
    // Strip an optional 2-letter locale suffix (e.g. `rsync.1.en.html`) before the section.
    let stem = match stem.rsplit_once('.') {
        Some((base, lang)) if lang.len() == 2 && lang.bytes().all(|b| b.is_ascii_alphabetic()) => {
            base
        }
        _ => stem,
    };
    let stem = match stem.rsplit_once('.') {
        Some((base, section))
            if !base.is_empty() && section.as_bytes().first().is_some_and(u8::is_ascii_digit) =>
        {
            base
        }
        _ => stem,
    };
    if stem.len() < 2 || stem == "index" || is_stopword(stem) {
        return false;
    }
    if terms.iter().any(|term| term == stem) {
        return true;
    }
    // `query_terms` splits snake/kebab names (`ssh_config` -> `ssh`, `config`).
    let mut parts = stem.split(['_', '-']).filter(|p| !p.is_empty());
    let Some(first) = parts.next() else {
        return false;
    };
    let mut count = 1usize;
    let mut all_match = terms.iter().any(|term| term == first);
    for part in parts {
        count += 1;
        all_match &= terms.iter().any(|term| term == part);
    }
    count >= 2 && all_match
}

fn path_aligned(path: &str, terms: &[String]) -> bool {
    let mut hits = terms.iter().filter(|term| {
        term.chars().nth(2).is_some() && !is_stopword(term) && matches_term(path, term)
    });
    hits.next()
        .is_some_and(|first| hits.any(|other| other != first))
}

/// Demotion for glossary stub pages (`/glossary/` in the path): they are short
/// definitions, not the reference or API material a documentation query wants.
/// Definition-seeking queries (per [`DEFINITION_MARKERS`]) pay nothing.
fn glossary_stub_penalty(lower: &str, url: &str) -> f64 {
    let path = url.split_once("://").map_or(url, |(_, rest)| {
        rest.split(['?', '#']).next().unwrap_or(rest)
    });
    if !contains_ci(path, "/glossary/") {
        return 0.0;
    }
    if DEFINITION_MARKERS
        .iter()
        .any(|marker| lower.contains(marker))
    {
        return 0.0;
    }
    -0.16
}

/// Rustdoc `/src/` viewer pages are raw source listings, not the API reference
/// a documentation query wants; source-seeking queries pay nothing.
fn rustdoc_source_penalty(lower: &str, url: &str) -> f64 {
    if !matches!(
        host_of_cow(url).as_deref(),
        Some("doc.rust-lang.org" | "docs.rs")
    ) {
        return 0.0;
    }
    let path = url.split_once("://").map_or(url, |(_, rest)| {
        rest.split(['?', '#']).next().unwrap_or(rest)
    });
    if !contains_ci(path, "/src/") {
        return 0.0;
    }
    if ["source", "ソース", "実装"]
        .iter()
        .any(|marker| lower.contains(marker))
    {
        return 0.0;
    }
    -0.18
}

/// ASCII alphanumeric words of a lowercase query.
fn ascii_words(lower: &str) -> impl Iterator<Item = &str> {
    lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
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
    "台風",
    "気象庁",
    "地震",
    "申請",
    "必要書類",
    "パスポート",
    "運転免許",
    "年金",
    "保険",
    "市役所",
    "区役所",
    "県庁",
    "病院",
    "レシピ",
    "映画",
    "歌詞",
    "神社",
    "新幹線",
    "路面電車",
    "날씨",
    "여행",
    "여권",
    "병원",
    "맛집",
    "관광",
    "도서관",
    "요금",
    "영업시간",
];

/// MDN matches on incidental words (公式, library, time) of regional or
/// pricing queries; demote it when the query names such a topic and shows no
/// web-dev signal. An unknown word such as "querySelector" is not evidence.
fn mdn_off_topic_penalty(lower: &str, url: &str) -> f64 {
    if host_of_cow(url).as_deref() != Some("developer.mozilla.org") {
        return 0.0;
    }
    let tech = ascii_words(lower).any(|word| WEB_DEV_WORDS.contains(&word))
        || WEB_DEV_CJK.iter().any(|word| lower.contains(word));
    if tech {
        return 0.0;
    }
    let non_tech = NON_TECH_WORDS.iter().any(|word| lower.contains(word));
    if non_tech { -0.8 } else { 0.0 }
}

/// Demotes `/tag/`, `/tags/` and `/category/` archive pages unless asked for.
fn tag_archive_penalty(lower: &str, url: &str) -> f64 {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let path = rest.split(['?', '#']).next().unwrap_or(rest);
    let path = path.find('/').map_or("", |at| &path[at..]);
    if !["/tag/", "/tags/", "/category/"]
        .iter()
        .any(|segment| contains_ci(path, segment))
    {
        return 0.0;
    }
    if ascii_words(lower).any(|word| matches!(word, "tag" | "tags" | "category"))
        || lower.contains("タグ")
        || lower.contains("カテゴリ")
    {
        return 0.0;
    }
    -0.25
}

fn asks_for_docs(lower: &str) -> bool {
    const CJK: &[&str] = &[
        "ドキュメント",
        "リファレンス",
        "マニュアル",
        "使い方",
        "チュートリアル",
        "入門",
        "문서",
        "레퍼런스",
        "튜토리얼",
    ];
    const WORDS: &[&str] = &[
        "doc",
        "docs",
        "documentation",
        "reference",
        "manual",
        "tutorial",
        "guide",
        "api",
    ];
    CJK.iter().any(|word| lower.contains(word))
        || ascii_words(lower).any(|word| WORDS.contains(&word))
}

fn explicit_site_query(lower: &str) -> bool {
    mentions_official_ja(lower)
        || ascii_words(lower).any(|word| matches!(word, "official" | "website" | "homepage"))
}

fn official_intent(lower: &str) -> bool {
    const TOPICS: &[&str] = &[
        "料金",
        "価格",
        "手数料",
        "確定申告",
        "営業時間",
        "時刻表",
        "入園料",
        "運賃",
    ];
    let has_word = |list: &[&str]| ascii_words(lower).any(|word| list.contains(&word));
    (TOPICS.iter().any(|word| lower.contains(word))
        || explicit_site_query(lower)
        || mentions_plan_ja(lower)
        || has_word(&["pricing", "price", "prices", "fees"]))
        && !has_word(&["github", "arxiv", "wikipedia"])
}

fn is_bare_url_title(url: &str, lower_title: &str) -> bool {
    let trimmed = lower_title.trim();
    if trimmed.is_empty() || trimmed.contains(char::is_whitespace) || !trimmed.contains('/') {
        return false;
    }
    let Some(host) = host_of_cow(url) else {
        return false;
    };
    let bare = host.strip_prefix("www.").unwrap_or(&host);
    let no_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(trimmed);
    no_scheme.starts_with(&format!("{bare}/")) || no_scheme.starts_with(&format!("{host}/"))
}

/// Demotes unrequested raw PDF and repository bitstream download URLs.
fn unrequested_raw_document_penalty(lower: &str, url: &str) -> f64 {
    if [
        "pdf",
        "paper",
        "論文",
        "arxiv",
        "filetype",
        "download",
        "ダウンロード",
        "スライド",
        "slide",
    ]
    .iter()
    .any(|cue| lower.contains(cue))
    {
        return 0.0;
    }
    let path = url
        .split(['?', '#'])
        .next()
        .unwrap_or(url)
        .split_once("://")
        .and_then(|(_, rest)| rest.find('/').map(|at| &rest[at..]))
        .unwrap_or("");
    let lower_path = super::lower_cow(path);
    if lower_path.contains("/bitstreams/") && lower_path.ends_with("/content") {
        return -0.18;
    }
    if lower_path.ends_with(".pdf") {
        return if lower_path.contains("/wp-content/uploads/") {
            -0.18
        } else {
            -0.14
        };
    }
    0.0
}

fn mentions_local_municipality(lower: &str) -> bool {
    const CUES: &[&str] = &[
        "都",
        "道",
        "府",
        "県",
        "市",
        "区",
        "町",
        "村",
        "tokyo",
        "osaka",
        "kyoto",
        "prefecture",
        "city",
    ];
    CUES.iter().any(|cue| lower.contains(cue))
}

fn has_public_institution_intent(lower: &str) -> bool {
    const CJK_CUES: &[&str] = &[
        "省",
        "庁",
        "局",
        "機構",
        "委員会",
        "センター",
        "公式",
        "ホームページ",
        "サイト",
        "調査",
        "統計",
        "推計",
        "リコール",
        "安全",
        "年金",
        "確定申告",
        "控除",
        "感染症",
        "法律",
        "法令",
        "기관",
        "정부",
        "공식",
        "통계",
    ];
    const ASCII_CUES: &[&str] = &[
        "agency",
        "ministry",
        "department",
        "bureau",
        "service",
        "center",
        "centre",
        "national",
        "official",
        "guidelines",
        "guideline",
        "government",
        "gov",
        "who",
        "noaa",
        "usgs",
        "cdc",
        "nih",
        "fda",
        "nps",
        "epa",
        "nasa",
        "health",
        "hurricane",
        "earthquake",
        "earthquakes",
        "census",
        "statistics",
        "pension",
        "tax",
        "recall",
        "safety",
        "park",
    ];
    CJK_CUES.iter().any(|cue| lower.contains(cue))
        || ascii_words(lower).any(|word| ASCII_CUES.contains(&word))
}

/// Prefers HTTPS central public-agency HTML over third-party blogs, plain HTTP, or regional mirrors.
fn public_institution_adjustment(lower: &str, url: &str, named: bool) -> f64 {
    if named {
        return 0.0;
    }
    let Some(host) = host_of_cow(url) else {
        return 0.0;
    };
    let path = url
        .split(['?', '#'])
        .next()
        .unwrap_or(url)
        .split_once("://")
        .and_then(|(_, rest)| rest.find('/').map(|at| &rest[at..]))
        .unwrap_or("");
    let lower_path = super::lower_cow(path);
    let is_municipal = host.ends_with(".lg.jp")
        || (host.ends_with(".jp") && (host.starts_with("pref.") || host.starts_with("city.")));
    if is_municipal && !mentions_local_municipality(lower) {
        return -0.16;
    }
    let is_central_public = [
        ".go.jp", ".gov", ".int", ".gov.uk", ".go.kr", ".gc.ca", ".gov.au",
    ]
    .iter()
    .any(|suffix| host.ends_with(suffix));
    if !is_central_public {
        return 0.0;
    }
    if url.starts_with("http://") {
        return -0.12;
    }
    if !has_public_institution_intent(lower)
        || lower_path.ends_with(".pdf")
        || lower_path.contains("/bitstreams/")
        || lower_path.contains("/wp-content/")
        || lower_path.contains("/handle/")
        || lower_path.split('/').any(|seg| {
            matches!(
                seg,
                "blog" | "news" | "news-media" | "press-release" | "wnew" | "articles" | "about-us"
            )
        })
    {
        return 0.0;
    }
    if lower_path.split('/').any(|seg| seg == "article") {
        return -0.06;
    }
    let bare = host.strip_prefix("www.").unwrap_or(&host);
    let primary_or_central = is_primary_site_host(&host) || bare.split('.').count() <= 4;
    if primary_or_central { 0.20 } else { 0.14 }
}

/// True for unrequested news/about/history subpages on an official-site query.
fn is_unrequested_official_subpage(lower_query: &str, lower_path: &str) -> bool {
    lower_path
        .split('/')
        .any(|s| matches!(s, "articles" | "news-media" | "about-us" | "history"))
        && !["article", "news", "about", "history", "歴史"]
            .iter()
            .any(|cue| lower_query.contains(cue))
}

/// True for the e-Tax portal host unless the query explicitly asks for e-Tax.
fn is_unrequested_etax_host(lower_query: &str, host: &str) -> bool {
    host == "e-tax.nta.go.jp"
        && !["e-tax", "etax", "電子申告"]
            .iter()
            .any(|cue| lower_query.contains(cue))
}

/// Raw authority floor for official-site and public-agency hits on
/// official, pricing or facility queries.
fn official_authority_floor(
    query: &AuthorityQuery,
    result: &SearchResult,
    rel: f64,
) -> Option<f64> {
    if !query.official {
        return None;
    }
    let path = result.url.split(['?', '#']).next().unwrap_or(&result.url);
    let lower_path = super::lower_cow(path);
    if is_unrequested_official_subpage(&query.lower, &lower_path)
        || host_of_cow(&result.url)
            .is_some_and(|host| is_unrequested_etax_host(&query.lower, &host))
    {
        return None;
    }
    let official = result
        .engines
        .iter()
        .any(|engine| engine == "official site");
    if official {
        return Some(0.96);
    }
    if lower_path.ends_with(".pdf") || lower_path.contains("/bitstreams/") {
        return None;
    }
    let public = rel > 0.0
        && host_of_cow(&result.url).is_some_and(|host| {
            let allow_lg = mentions_local_municipality(&query.lower);
            [".go.jp", ".gov", ".int"]
                .iter()
                .any(|suffix| host.ends_with(suffix))
                || (allow_lg && host.ends_with(".lg.jp"))
        });
    // Replay uses stricter host matching for scores, but not for this floor.
    (public
        && (rel > 0.25
            || (query.named.is_some() && query.score(&result.url, canonical_matches) >= 1.0)))
        .then_some(0.95)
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

/// Definition or overview requests that a Wikipedia article may genuinely serve.
const OVERVIEW_CUES: &[&str] = &[
    "とは", "意味", "概要", "歴史", "定義", "what is", "정의", "역사", "개요", "의미", "무엇",
];

/// Strips encyclopedia suffixes and parentheticals from a Wikipedia subject.
fn wikipedia_bare_subject(text: &str) -> String {
    let lower = text.trim().trim_end_matches('/').to_lowercase();
    let base = lower
        .strip_suffix(" - wikipedia")
        .or_else(|| lower.strip_suffix(" - ウィキペディア"))
        .or_else(|| lower.strip_suffix(" - 위키백과"))
        .unwrap_or(&lower);
    let stripped = match base.strip_suffix(')').and_then(|_| base.find(" (")) {
        Some(open) => base[..open].trim(),
        None => match base
            .strip_suffix("%29")
            .and_then(|_| base.find(" %28").or_else(|| base.find("%20%28")))
        {
            Some(open) => base[..open].trim(),
            None => base.trim(),
        },
    };
    stripped.to_string()
}

/// True when a Wikipedia page is a broad overview of the named authority itself.
fn named_wikipedia_overview(url: &str, title: &str, authority: &Authority) -> bool {
    let is_overview = |text: &str| {
        let base = wikipedia_bare_subject(text);
        authority
            .names
            .iter()
            .any(|name| base == *name || base == name.replace('_', " "))
    };
    let slug = url::Url::parse(url)
        .ok()
        .and_then(|parsed| wikipedia_slug(&parsed.path().to_ascii_lowercase()));
    slug.as_deref().is_some_and(is_overview) || is_overview(title)
}

/// Demotes Wikipedia articles that mention none of the Latin subject words of
/// the query (generic topic hits, not the named product).
fn generic_wikipedia_penalty(lower: &str, url: &str, title: &str) -> f64 {
    if !host_of_cow(url).is_some_and(|host| host.ends_with(".wikipedia.org")) {
        return 0.0;
    }
    if lower.contains("wikipedia")
        || lower.contains("ウィキペディア")
        || lower.contains("위키백과")
        || ascii_words(lower).any(|word| word == "wiki")
    {
        return 0.0;
    }
    let intent = ["料金", "価格", "手数料"]
        .iter()
        .any(|word| lower.contains(word))
        || ascii_words(lower).any(|word| matches!(word, "pricing" | "price" | "official"))
        || mentions_official_ja(lower)
        || mentions_plan_ja(lower);
    // On API/usage doc queries with >=2 distinct Latin subjects (e.g. "javascript fetch api 使い方"),
    // demote broad encyclopedia articles that only match one of the subjects (e.g. "JavaScript").
    let subjects: Vec<&str> = ascii_words(lower)
        .filter(|word| word.len() >= 3 && !GENERIC_SUBJECT_FILLER.contains(word))
        .collect();
    if !intent && asks_for_docs(lower) && subjects.len() >= 2 {
        let haystack = format!("{url} {title}");
        let matched = subjects
            .iter()
            .filter(|word| contains_ci(&haystack, word))
            .count();
        if matched <= 1 {
            return -0.22;
        }
    }
    // Long CJK technical prose about a named project wants its real docs;
    // a bare encyclopedia overview of the project itself is a detour.
    if !intent
        && cjk_char_count(lower) >= 12
        && !OVERVIEW_CUES.iter().any(|cue| lower.contains(cue))
        && let Some((authority, preferred)) = named_canonical(lower)
        && preferred != "wikipedia.org"
        && named_wikipedia_overview(url, title, authority)
    {
        return -0.24;
    }
    // Mixed-language queries without pricing intent often want the localized article.
    if !intent && !lower.is_ascii() {
        return 0.0;
    }
    if subjects.is_empty() {
        return 0.0;
    }
    let haystack = format!("{url} {title}");
    if subjects.iter().any(|word| contains_ci(&haystack, word)) {
        0.0
    } else {
        -0.35
    }
}

/// Adjusts authority on Japanese live-utility queries (weather forecasts and
/// stock quotes) so primary Japanese forecast/finance portals beat unrelated
/// overseas sites and encyclopedia pages.
fn live_utility_authority_adjustment(lower: &str, url: &str) -> f64 {
    if !["天気", "気温", "株価"]
        .iter()
        .any(|term| lower.contains(term))
        || lower.contains("wikipedia")
        || ascii_words(lower).any(|word| word == "wiki")
        || ["とは", "意味", "仕組み"].iter().any(|w| lower.contains(w))
    {
        return 0.0;
    }
    let Some(host) = host_of_cow(url) else {
        return 0.0;
    };
    const JA_WEATHER_DOMAINS: &[&str] = &[
        "jma.go.jp",
        "tenki.jp",
        "weather.yahoo.co.jp",
        "weathernews.jp",
    ];
    const JA_FINANCE_DOMAINS: &[&str] = &[
        "finance.yahoo.co.jp",
        "kabutan.jp",
        "nikkei.com",
        "minkabu.jp",
        "irbank.net",
        "bloomberg.co.jp",
    ];
    let weather_query = ["天気予報", "天気", "気温"]
        .iter()
        .any(|word| lower.contains(word));
    let stock_query = ["株価", "株価チャート"]
        .iter()
        .any(|word| lower.contains(word));
    if weather_query {
        if JA_WEATHER_DOMAINS
            .iter()
            .any(|domain| domain_matches(&host, domain))
        {
            return 0.35;
        }
        if host.ends_with(".wikipedia.org") {
            return -0.25;
        }
    } else if stock_query {
        if JA_FINANCE_DOMAINS
            .iter()
            .any(|domain| domain_matches(&host, domain))
        {
            return 0.35;
        }
        if host.ends_with(".wikipedia.org") {
            return -0.25;
        }
    }
    0.0
}

fn wikipedia_edition(host: &str) -> Option<&str> {
    let subdomain = host.strip_suffix(".wikipedia.org")?;
    let edition = subdomain.strip_suffix(".m").unwrap_or(subdomain);
    (!edition.contains('.')).then_some(edition)
}

/// Penalizes Wikipedia editions that do not match the query language.
pub(crate) fn wikipedia_language_penalty(query: &str, url: &str) -> f64 {
    let Some(host) = host_of_cow(url) else {
        return 0.0;
    };
    let Some(subdomain) = wikipedia_edition(&host) else {
        return 0.0;
    };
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

/// Codes that are as often a word or a country: `/it/`, `/id/`, `/cs/`, `/uk/`.
const AMBIGUOUS_LANGUAGES: &[&str] = &[
    "ar", "bg", "bn", "ca", "cs", "da", "el", "et", "fa", "fi", "he", "hi", "hr", "id", "it", "lt",
    "lv", "ms", "nb", "no", "pl", "ro", "sk", "sl", "sr", "ta", "th", "tr", "uk", "ur", "vi",
];

/// Sites that publish every page under a language code.
const MULTI_LOCALE_HOSTS: &[&str] = &[
    "developer.mozilla.org",
    "docs.github.com",
    "docs.python.org",
    "fastapi.tiangolo.com",
    "kubernetes.io",
    "react.dev",
    "vuejs.org",
    "wordpress.org",
];

/// Prefers URL locale markers over Japanese and Korean country domains.
pub fn page_language(url: &str) -> Option<&'static str> {
    url_language(url, true)
}

fn url_language(url: &str, analyzed: bool) -> Option<&'static str> {
    let parsed = url::Url::parse(url).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    if host.ends_with(".wikipedia.org") {
        return None;
    }
    let multi_locale = MULTI_LOCALE_HOSTS
        .iter()
        .any(|known| domain_matches(&host, known));
    let code = |segment: &str, allow_ambiguous: bool| -> Option<&'static str> {
        let lower = segment.to_ascii_lowercase();
        let (language, region) = match lower.split_once(['-', '_']) {
            Some((language, region)) => (language.to_string(), Some(region.to_string())),
            None => (lower, None),
        };
        // "ja-jp", "zh-hans" and "es-419" are locales; "no-js" and "id-card" are not.
        let regional = region.as_ref().is_some_and(|region| match region.len() {
            2 => region.bytes().all(|b| b.is_ascii_alphabetic()) && region != "js",
            3 => region.bytes().all(|b| b.is_ascii_digit()),
            4 => matches!(region.as_str(), "hans" | "hant" | "latn" | "cyrl" | "arab"),
            _ => false,
        });
        if region.is_some() && !regional {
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
            .filter(|known| regional || allow_ambiguous || !AMBIGUOUS_LANGUAGES.contains(known))
    };
    let segments: Vec<&str> = parsed.path_segments()?.filter(|s| !s.is_empty()).collect();
    if let Some(found) = segments
        .first()
        .and_then(|segment| code(segment, multi_locale))
    {
        return Some(found);
    }
    if let Some(index) = segments
        .iter()
        .position(|segment| *segment == "translations")
    {
        if let Some(found) = segments
            .get(index + 1)
            .and_then(|segment| code(segment, multi_locale))
        {
            return Some(found);
        }
    }
    if analyzed && let Some(found) = segments.get(1).and_then(|segment| code(segment, false)) {
        return Some(found);
    }
    let labels: Vec<&str> = host.split('.').collect();
    if labels.len() >= 3
        && let Some(found) = code(labels[0], multi_locale)
    {
        return Some(found);
    }
    if analyzed && host.ends_with(".jp") {
        Some("ja")
    } else if analyzed && host.ends_with(".kr") {
        Some("ko")
    } else {
        None
    }
}

/// True when `seg` is a purely numeric version string such as `14`, `7.1`, or `3.15`.
pub(super) fn is_numeric_version(seg: &str) -> bool {
    let bytes = seg.as_bytes();
    !bytes.is_empty()
        && bytes[0].is_ascii_digit()
        && bytes[bytes.len() - 1].is_ascii_digit()
        && bytes.iter().all(|b| b.is_ascii_digit() || *b == b'.')
        && !seg.contains("..")
}

/// True when `lower` asks for rolling development docs (`devdocs`, `dev`, or `nightly`).
pub(super) fn query_mentions_devdocs(lower: &str) -> bool {
    lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|tok| matches!(tok, "devdocs" | "dev" | "nightly"))
}

/// True when `lower` contains `ver` as a whole version token (with optional leading `v`).
pub(super) fn query_mentions_version(lower: &str, ver: &str) -> bool {
    let bare = ver.strip_prefix('v').unwrap_or(ver);
    lower
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '.')
        .any(|tok| {
            let trimmed = tok.trim_matches('.');
            let tok_bare = trimmed.strip_prefix('v').unwrap_or(trimmed);
            tok_bare == bare
        })
}

/// Extracts an archived version segment on versioned documentation hosts.
fn archived_doc_version<'a>(host: &str, normalized_path: &'a str) -> Option<&'a str> {
    let mut segs = normalized_path.split('/').filter(|s| !s.is_empty());
    if domain_matches(host, "postgresql.org") {
        let first = segs.next()?;
        let ver = segs.next()?;
        if first == "docs" && is_numeric_version(ver) {
            return Some(ver);
        }
    } else if domain_matches(host, "numpy.org") {
        let first = segs.next()?;
        if first == "devdocs" {
            return Some("devdocs");
        }
        let ver = segs.next()?;
        if first == "doc" && is_numeric_version(ver) {
            return Some(ver);
        }
    } else if host == "doc.rust-lang.org" {
        let ver = segs.next()?;
        if is_numeric_version(ver) {
            return Some(ver);
        }
    } else if host == "docs.python.org" {
        let first = segs.next()?;
        let is_locale = first.len() == 2 && first.bytes().all(|b| b.is_ascii_lowercase())
            || first.split_once('-').is_some_and(|(a, b)| {
                a.len() == 2
                    && b.len() == 2
                    && a.bytes().all(|c| c.is_ascii_lowercase())
                    && b.bytes().all(|c| c.is_ascii_lowercase())
            });
        let ver = if is_locale { segs.next()? } else { first };
        if (ver.starts_with("2.") || ver.starts_with("3.")) && is_numeric_version(ver) {
            return Some(ver);
        }
    } else if domain_matches(host, "postgresql.jp") {
        let first = segs.next()?;
        let ver = segs.next()?;
        if first == "document"
            && let Some(digits) = ver.strip_prefix("pg").and_then(|s| s.strip_suffix("doc"))
            && !digits.is_empty()
            && digits.bytes().all(|b| b.is_ascii_digit())
        {
            return Some(ver);
        }
    } else if domain_matches(host, "scikit-learn.org") {
        let ver = segs.next()?;
        if is_numeric_version(ver) {
            return Some(ver);
        }
    } else if domain_matches(host, "pytorch.org") {
        let first = segs.next()?;
        let ver = segs.next()?;
        if first == "docs" && is_numeric_version(ver) {
            return Some(ver);
        }
    } else if host == "docs.docker.jp" {
        let ver = segs.next()?;
        if let Some(rest) = ver.strip_prefix('v')
            && is_numeric_version(rest)
        {
            return Some(ver);
        }
    }
    None
}

/// Whether the URL is only a bare locale folder, as in `numpy.org/ja/`.
fn locale_root_page(url: &str) -> bool {
    url::Url::parse(url)
        .ok()
        .is_some_and(|parsed| is_locale_root(&parsed.path().to_ascii_lowercase()))
}

/// True for long CJK technical prose without official, homepage, or pricing cues.
fn long_cjk_prose_without_official_intent(query: &str) -> bool {
    if cjk_char_count(query) < 12 {
        return false;
    }
    let lower = query.to_lowercase();
    !mentions_official_ja(&lower)
        && !lower.contains("公式")
        && !lower.contains("ホームページ")
        && !lower.contains("トップページ")
        && !lower.contains("공식")
        && !lower.contains("홈페이지")
        && !commercial_intent(&lower)
}

/// Keeps English neutral unless the query explicitly requests a CJK language.
pub(crate) fn page_language_adjustment(query: &str, url: &str) -> f64 {
    let language = match page_language(url) {
        Some(language) => language,
        // A country domain must not outrank an equally relevant matching edition
        // on language alone. Wikipedia mismatches already have their own penalty.
        None => match host_of_cow(url).as_deref().and_then(wikipedia_edition) {
            Some("ja") if query_language(query) == "ja" => "ja",
            Some("ko") if query_language(query) == "ko" => "ko",
            _ => return 0.0,
        },
    };
    let explicit_ja = query.contains("日本語");
    let explicit_ko = query.contains("한국어");
    let explicit_zh = query.contains("中文");
    // The characters in 中文 alone are also common in Japanese.
    let wanted = if explicit_zh && !explicit_ja && !explicit_ko {
        "zh"
    } else {
        query_language(query)
    };
    let explicit = (wanted == "ja" && explicit_ja)
        || (wanted == "ko" && explicit_ko)
        || (wanted == "zh" && explicit_zh);
    // A bare locale folder is a marketing shell, not localized content;
    // long CJK technical prose wants the deep doc page instead.
    if language == wanted && locale_root_page(url) && long_cjk_prose_without_official_intent(query)
    {
        return 0.0;
    }
    if language == wanted {
        match wanted {
            "en" => 0.0,
            _ if explicit => 0.75,
            "ja" | "ko" | "zh" => 0.58,
            _ => 0.3,
        }
    } else if language == "en" {
        if explicit { -0.18 } else { 0.0 }
    } else {
        -0.60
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

/// Every canonical host of the project the query names, so an alternate host of
/// the same project (`rust-lang.org` beside `doc.rust-lang.org`) stays together.
pub(crate) fn canonical_hosts_for_query(query: &str) -> Option<&'static [&'static str]> {
    let lower = query.to_lowercase();
    let (authority, _) = named_canonical(&lower)?;
    Some(authority.canonical)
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
    authority
        .names
        .iter()
        .filter(|name| names_site(lower, words, name))
        .map(|name| name.chars().count())
        .max()
}

/// Whether the query uses `name` as a separate word and in the site's sense.
fn names_site(lower: &str, words: &[&str], name: &str) -> bool {
    let mentioned = if name.is_ascii() {
        words.contains(&name) || (name.len() >= 6 && !word_ranges(lower, name, &[""], 1).is_empty())
    } else {
        // A kanji before the name makes another word, as in "方法令和".
        let latin_start = name.starts_with(|c: char| c.is_ascii());
        lower.match_indices(name).any(|(start, _)| {
            !lower[..start].chars().next_back().is_some_and(|c| {
                if latin_start {
                    c.is_ascii_alphanumeric()
                } else {
                    matches!(c, '\u{3400}'..='\u{9fff}')
                }
            })
        })
    };
    if !mentioned {
        return false;
    }
    let shows_any = |context: &[&str]| {
        context.iter().any(|word| {
            if word.is_ascii() {
                words.contains(word)
            } else {
                lower.contains(word)
            }
        })
    };
    let listed = |table: &'static [(&str, &[&str])]| {
        table
            .iter()
            .find(|(known, _)| *known == name)
            .map(|(_, context)| *context)
    };
    let in_context = listed(NAMES_NEEDING_CONTEXT)
        .is_none_or(|context| lower.trim() == name || shows_any(context));
    in_context && !listed(OTHER_SENSES).is_some_and(shows_any)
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

struct AuthorityQuery {
    lower: String,
    named: Option<(&'static Authority, &'static str)>,
    libraries: Vec<&'static str>,
    pricing: bool,
    official: bool,
}

impl AuthorityQuery {
    fn new(query: &str) -> Self {
        let lower = query.to_lowercase();
        let named = named_canonical(&lower);
        let libraries =
            named.map_or_else(Vec::new, |(site, _)| specific_library_hosts(&lower, site));
        Self {
            named,
            libraries,
            pricing: is_pricing_query(&lower),
            official: official_intent(&lower),
            lower,
        }
    }

    fn score(&self, url: &str, matches: impl Fn(&str, &str) -> bool) -> f64 {
        let host = match host_of_cow(url) {
            Some(host) => host,
            None => return 0.5,
        };
        let is_mirror = || MIRRORS.iter().any(|domain| domain_matches(&host, domain));
        let Some((authority, preferred)) = self.named else {
            return if is_mirror() { 0.2 } else { 0.5 };
        };
        if matches(&host, preferred) {
            return 1.0;
        }
        let lower = self.lower.as_str();
        let pricing = self.pricing;
        if let Some(score) = authority
            .canonical
            .iter()
            .filter(|domain| matches(&host, domain))
            .map(|domain| canonical_host_score(lower, domain, pricing))
            .max()
        {
            return if score == canonical_host_score(lower, preferred, pricing) {
                1.0
            } else {
                0.85
            };
        }
        if self.libraries.iter().any(|domain| matches(&host, domain)) {
            return 1.0;
        }
        if host == "developer.mozilla.org" && non_web_topic(lower) {
            return 0.395;
        }
        if is_mirror() { 0.0 } else { 0.4 }
    }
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

/// Engines that add a genre, official or reference view beside broad sources.
const SPECIALIST_ENGINES: &[&str] = &[
    "arxiv",
    "crates.io",
    "crossref",
    "doc catalog",
    "europepmc",
    "github",
    "npm",
    "official site",
    "openstreetmap",
    "packagist",
    "photon",
    "rubygems",
    "stack overflow",
    "wikisource",
    "wikispecies",
    "wikivoyage",
    "wiktionary",
];

/// Ranks #1 to this one form the head that source interleaving inspects.
const HEAD_LEN: usize = 5;

/// Most results one broad source may keep in ranks #2 to #5.
const HEAD_SOURCE_LIMIT: usize = 2;

/// Share of the displaced score a promoted result must reach.
const PROMOTION_SCORE_SHARE: f64 = 0.75;

fn source_names(result: &SearchResult) -> impl Iterator<Item = &str> {
    let own = result.engines.is_empty().then_some(result.engine.as_str());
    result.engines.iter().map(String::as_str).chain(own)
}

/// Folds every encyclopedia edition and index into one source.
fn source_family(engine: &str) -> &str {
    if engine == "cited link" {
        return "keenable";
    }
    if engine.starts_with("wikipedia") || engine == "wikidata" {
        "wikipedia"
    } else {
        engine
    }
}

/// The lone broad source of a result; specialist or corroborated hits have none.
fn broad_source(result: &SearchResult) -> Option<&str> {
    let mut lone = None;
    for name in source_names(result) {
        let family = source_family(name);
        if SPECIALIST_ENGINES.contains(&name) || lone.is_some_and(|other| other != family) {
            return None;
        }
        lone = Some(family);
    }
    lone
}

/// Lets specialist sources into ranks #2 to #5 when one broad source fills them.
///
/// Rank #1 and all scores are untouched, and no result is dropped. A promoted
/// result takes rank #5 and respects the score share and host allowance.
fn interleave_sources(results: &mut [SearchResult], max_per_host: usize, exempt: Option<&str>) {
    if results.len() <= HEAD_LEN {
        return;
    }
    let exempted = |host: &str| exempt.is_some_and(|site| domain_matches(host, site));
    loop {
        // The lowest-ranked result of an over-represented source gives way.
        let Some(crowded) = (1..HEAD_LEN).rev().find(|&index| {
            broad_source(&results[index]).is_some_and(|source| {
                results[1..HEAD_LEN]
                    .iter()
                    .filter(|other| broad_source(other) == Some(source))
                    .count()
                    > HEAD_SOURCE_LIMIT
            }) && !exempted(&content_host(&results[index].url))
        }) else {
            return;
        };
        let floor = results[crowded].score * PROMOTION_SCORE_SHARE;
        let Some(promoted) = (HEAD_LEN..results.len()).find(|&index| {
            let candidate = &results[index];
            if !(candidate.score > 0.0 && candidate.score >= floor) {
                return false;
            }
            let adds_source = source_names(candidate).any(|name| {
                SPECIALIST_ENGINES.contains(&name)
                    && !results[..HEAD_LEN]
                        .iter()
                        .any(|head| source_names(head).any(|seen| seen == name))
            });
            let host = content_host(&candidate.url);
            let host_fits = host.is_empty()
                || exempted(&host)
                || results[..HEAD_LEN]
                    .iter()
                    .enumerate()
                    .filter(|(index, head)| *index != crowded && content_host(&head.url) == host)
                    .count()
                    < max_per_host;
            adds_source && host_fits
        }) else {
            return;
        };
        results[HEAD_LEN..=promoted].rotate_right(1);
        results[crowded..=HEAD_LEN].rotate_left(1);
    }
}

/// Spreads hosts and sources unless the query asks for one specific site.
///
/// A zero `max_per_host` disables both passes.
pub(crate) fn diversify_for_query(
    results: Vec<SearchResult>,
    max_per_host: usize,
    query: &str,
    understanding: &QueryUnderstanding,
) -> Vec<SearchResult> {
    if max_per_host == 0 || understanding.intent == SearchIntent::Navigational {
        return results;
    }
    let exempt = canonical_host_for_query(query);
    let mut results = diversify_by_host(results, max_per_host, exempt);
    interleave_sources(&mut results, max_per_host, exempt);
    results
}

/// Sorts by descending score; equal scores keep their collection order.
///
/// Categories and thumbnails never move a result, because a weak hit that
/// shares either with the top result would pass stronger ones.
pub(crate) fn order_results(results: &mut [SearchResult]) {
    let key = |result: &SearchResult| {
        if result.score.is_nan() {
            f64::NEG_INFINITY
        } else {
            result.score
        }
    };
    results.sort_by(|a, b| key(b).total_cmp(&key(a)));
}

#[cfg(test)]
mod tests {
    use super::*;

    use super::super::ResultContainer;
    use crate::engine::EngineItem;

    fn authority(query: &str, url: &str) -> f64 {
        AuthorityQuery::new(query).score(url, canonical_matches)
    }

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
            &options,
            &RankingSignals::new(query, None),
            Utc::now(),
        );
        score.total()
    }

    #[test]
    fn mdn_is_demoted_on_named_off_topic_queries() {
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
        assert_eq!(
            generic_wikipedia_penalty(&query.to_lowercase(), wiki, "API"),
            -0.35
        );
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
        assert_eq!(
            generic_wikipedia_penalty(&query.to_lowercase(), kiro, "Kiro"),
            -0.35
        );
        assert!(
            authority_total(query, "https://supabase.com/pricing", "Pricing", &["bing"])
                > authority_total(query, kiro, "Kiro", &["wikipedia"])
        );
        assert_eq!(
            generic_wikipedia_penalty(
                &query.to_lowercase(),
                "https://en.wikipedia.org/wiki/Supabase",
                "Supabase"
            ),
            0.0
        );
        assert_eq!(generic_wikipedia_penalty("Rust 入門", kiro, "Kiro"), 0.0);
    }

    #[test]
    fn named_wikipedia_overviews_are_demoted_on_long_cjk_prose() {
        let prose = "rustの所有権と借用、ライフタイムの仕組みをわかりやすく解説している記事";
        assert_eq!(
            generic_wikipedia_penalty(
                &prose.to_lowercase(),
                "https://ja.wikipedia.org/wiki/Rust",
                "Rust (プログラミング言語)"
            ),
            -0.24
        );
        assert_eq!(
            generic_wikipedia_penalty(
                &prose.to_lowercase(),
                "https://ja.wikipedia.org/wiki/Rust_(プログラミング言語)",
                "Rust (プログラミング言語)"
            ),
            -0.24
        );
        // Explicit Wikipedia queries stay neutral.
        assert_eq!(
            generic_wikipedia_penalty(
                "rust ウィキペディア",
                "https://ja.wikipedia.org/wiki/Rust",
                "Rust"
            ),
            0.0
        );
        assert_eq!(
            generic_wikipedia_penalty(
                "rust 위키백과",
                "https://ko.wikipedia.org/wiki/Rust",
                "Rust"
            ),
            0.0
        );
        // Definition or history questions keep the encyclopedia article.
        assert_eq!(
            generic_wikipedia_penalty(
                "pythonの歴史とこれまでの進化について詳しくまとめて教えてください",
                "https://ja.wikipedia.org/wiki/Python",
                "Python"
            ),
            0.0
        );
        assert_eq!(
            generic_wikipedia_penalty(
                "javascriptとは何ですか？できることを詳しく教えてくださいね",
                "https://ja.wikipedia.org/wiki/JavaScript",
                "JavaScript - Wikipedia"
            ),
            0.0
        );
        // Factual QA without a named tech authority is untouched.
        assert_eq!(
            generic_wikipedia_penalty(
                "東京タワーの高さと完成した年について詳しく教えてください",
                "https://ja.wikipedia.org/wiki/東京タワー",
                "東京タワー"
            ),
            0.0
        );
        // A Wikipedia article that is not an overview of the named authority
        // falls through to the existing mixed-language behavior.
        assert_eq!(
            generic_wikipedia_penalty(
                &prose.to_lowercase(),
                "https://ja.wikipedia.org/wiki/所有権",
                "所有権"
            ),
            0.0
        );
    }

    #[test]
    fn bare_locale_roots_lose_their_lift_on_long_cjk_prose() {
        let prose = "numpyの配列操作とブロードキャストの仕組みをわかりやすく解説しているページ";
        assert_eq!(
            page_language_adjustment(prose, "https://numpy.org/ja/"),
            0.0
        );
        assert_eq!(
            page_language_adjustment(prose, "https://www.docker.com/ja-jp/"),
            0.0
        );
        // Deep localized docs keep the full locale boost.
        assert_eq!(
            page_language_adjustment(prose, "https://docs.python.org/ja/3/library/typing.html"),
            0.58
        );
        // Short or official queries keep the bare-locale lift.
        assert_eq!(
            page_language_adjustment("numpy 使い方", "https://numpy.org/ja/"),
            0.58
        );
        assert_eq!(
            page_language_adjustment("NumPy 公式", "https://numpy.org/ja/"),
            0.58
        );
        assert_eq!(
            page_language_adjustment("Docker 日本語", "https://www.docker.com/ja-jp/"),
            0.75
        );
        let desktop = "dockerのデスクトップ版なしでイメージの脆弱性を調べる手順を教えてください";
        assert_eq!(
            page_language_adjustment(desktop, "https://www.docker.com/ja-jp/"),
            0.0
        );
        let homepage = "dockerのホームページの場所やアカウント管理の入口を教えてください";
        assert!(page_language_adjustment(homepage, "https://www.docker.com/ja-jp/") > 0.0);
        let pricing = "stripeの料金体系について詳しく比較して教えてくれるページを探しています";
        assert!(page_language_adjustment(pricing, "https://www.docker.com/ja-jp/") > 0.0);
        // A locale root in a non-requested language still sinks.
        assert_eq!(
            page_language_adjustment(prose, "https://numpy.org/fr/"),
            -0.60
        );
    }

    #[test]
    fn archived_numeric_doc_versions_yield_to_current_and_stable() {
        let current = page_score(
            "postgresql createuser",
            "https://www.postgresql.org/docs/current/app-createuser.html",
            "createuser",
        );
        let old_pg = page_score(
            "postgresql createuser",
            "https://www.postgresql.org/docs/7.1/static/app-createuser.html",
            "createuser",
        );
        assert!(current.authority > old_pg.authority);
        // Asking for a specific version exempts that version from demotion.
        let asked_pg = page_score(
            "postgresql 14 createuser",
            "https://www.postgresql.org/docs/14/app-createuser.html",
            "createuser",
        );
        let current_pg14 = page_score(
            "postgresql 14 createuser",
            "https://www.postgresql.org/docs/current/app-createuser.html",
            "createuser",
        );
        assert!((asked_pg.authority - current_pg14.authority).abs() < 1e-9);

        let stable_np = page_score(
            "numpy trace",
            "https://numpy.org/doc/stable/reference/generated/numpy.trace.html",
            "numpy.trace",
        );
        let old_np = page_score(
            "numpy trace",
            "https://numpy.org/doc/1.15/reference/generated/numpy.trace.html",
            "numpy.trace",
        );
        assert!(stable_np.authority > old_np.authority);

        let py3 = page_score(
            "python html parser",
            "https://docs.python.org/ja/3/library/html.parser.html",
            "html.parser",
        );
        let py315 = page_score(
            "python html parser",
            "https://docs.python.org/ja/3.15/library/html.parser.html",
            "html.parser",
        );
        assert!(py3.authority > py315.authority);
        assert_eq!(
            archived_doc_version("docs.docker.jp", "/v20.10/engine/reference/"),
            Some("v20.10")
        );
        // Non-numeric suffixes and partial version prefixes must not collide.
        assert_eq!(archived_doc_version("postgresql.org", "/docs/14foo/"), None);
        assert_eq!(
            archived_doc_version("docs.python.org", "/uk/3.12/library/html.html"),
            Some("3.12")
        );
        assert!(!query_mentions_version("postgresql 140 createuser", "14"));
        assert!(!query_mentions_version("python 3.10 html parser", "3.1"));
        assert!(query_mentions_version("docker 20.10 swarm", "v20.10"));
        assert!(query_mentions_version("docker v20.10 swarm", "v20.10"));
        // Archived Rust editions demote; NumPy's rolling build only when dev is not wanted.
        assert_eq!(
            archived_doc_version("doc.rust-lang.org", "/1.38.0/book/ch15-01-rc.html"),
            Some("1.38.0")
        );
        assert_eq!(
            archived_doc_version("numpy.org", "/devdocs/reference/generated/numpy.trace.html"),
            Some("devdocs")
        );
        let dev_unwanted = page_score(
            "numpy trace",
            "https://numpy.org/devdocs/reference/generated/numpy.trace.html",
            "numpy.trace",
        );
        assert!(stable_np.authority > dev_unwanted.authority);
        let dev_wanted = page_score(
            "numpy dev trace",
            "https://numpy.org/devdocs/reference/generated/numpy.trace.html",
            "numpy.trace",
        );
        let dev_stable = page_score(
            "numpy dev trace",
            "https://numpy.org/doc/stable/reference/generated/numpy.trace.html",
            "numpy.trace",
        );
        assert!((dev_wanted.authority - dev_stable.authority).abs() < 1e-9);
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
                &options,
                &RankingSignals::new(query, None),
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
            score_candidate(&hit, 1.0, &query_terms(text), &options, signals, now).1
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

    fn sourced(rows: &[(&str, &str, f64)]) -> Vec<SearchResult> {
        rows.iter()
            .map(|(url, engine, score)| {
                let mut result = SearchResult::new(*url, "page");
                result.engine = (*engine).into();
                result.engines = vec![(*engine).into()];
                result.score = *score;
                result
            })
            .collect()
    }

    #[test]
    fn specialist_sources_join_the_top_five_without_moving_the_winner() {
        let rows = [
            ("https://ja.wikipedia.org/1", "wikipedia", 9.0),
            ("https://en.wikipedia.org/2", "wikipedia", 8.0),
            ("https://de.wikipedia.org/3", "wikipedia", 7.0),
            ("https://fr.wikipedia.org/4", "wikipedia", 6.0),
            ("https://es.wikipedia.org/5", "wikipedia", 5.0),
            ("https://blog.test/6", "mwmbl", 4.9),
            ("https://official.test/7", "official site", 4.8),
            ("https://dictionary.test/8", "wiktionary", 4.5),
            ("https://weak.test/9", "arxiv", 0.5),
        ];
        let order = |query: &str, max_per_host: usize| {
            diversify_for_query(
                sourced(&rows),
                max_per_host,
                query,
                &QueryUnderstanding::analyze(query),
            )
            .into_iter()
            .map(|result| result.url.rsplit('/').next().unwrap().to_owned())
            .collect::<Vec<_>>()
        };
        assert_eq!(
            order("ocean tides", 3),
            ["1", "2", "3", "7", "8", "4", "5", "6", "9"]
        );
        assert_eq!(
            order("ocean tides", 0),
            ["1", "2", "3", "4", "5", "6", "7", "8", "9"]
        );
    }

    #[test]
    fn interleaving_keeps_corroborated_and_clearly_stronger_results() {
        let mut rows = vec![
            ("https://a.test/1", "mwmbl", 9.0),
            ("https://b.test/2", "mwmbl", 8.0),
            ("https://c.test/3", "mwmbl", 7.0),
            ("https://d.test/4", "mwmbl", 6.0),
            ("https://e.test/5", "mwmbl", 5.0),
            ("https://f.test/6", "github", 1.0),
        ];
        let mut results = sourced(&rows);
        let before = results.clone();
        interleave_sources(&mut results, 3, None);
        assert_eq!(urls(&results), urls(&before), "outside the score share");

        rows[5].2 = 5.0;
        let mut results = sourced(&rows);
        for result in &mut results[1..5] {
            result.engines.push("wiby".into());
        }
        let before = results.clone();
        interleave_sources(&mut results, 3, None);
        assert_eq!(urls(&results), urls(&before), "two sources agree");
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
    fn order_results_lets_scores_separate_categories() {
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
        // ... and the lower scored images follow.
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
    fn second_segment_locales_require_an_unambiguous_code() {
        for (path, language) in [
            ("rust-by-example/zh/scope/borrow.html", "zh"),
            ("rust-by-example/ja/scope/move.html", "ja"),
            ("book/ko/index.html", "ko"),
            ("book/it-IT/index.html", "it"),
        ] {
            let url = format!("https://doc.rust-lang.org/{path}");
            assert_eq!(page_language(&url), Some(language));
            assert_eq!(url_language(&url, false), None);
        }
        for path in ["docs/id/123", "api/it/foo", "api/id-card/foo"] {
            assert_eq!(
                page_language(&format!("https://docs.python.org/{path}")),
                None
            );
        }
    }

    #[test]
    fn country_domains_are_fallbacks_for_unmarked_pages() {
        for (url, language) in [
            ("https://www.u-tokyo.ac.jp/", "ja"),
            ("https://www.postgresql.jp/document/", "ja"),
            ("https://www.snu.ac.kr/", "ko"),
            ("https://www.u-tokyo.ac.jp/en/", "en"),
            ("https://en.example.kr/", "en"),
            ("https://www.example.jp/translations/ko/", "ko"),
        ] {
            assert_eq!(page_language(url), Some(language), "{url}");
        }
        assert_eq!(page_language("https://www.example.jp.invalid/"), None);
    }

    #[test]
    fn country_domains_do_not_outweigh_matching_wikipedia_editions() {
        for (query, local, wiki) in [
            (
                "富士山 標高",
                "https://example.jp/",
                "https://ja.wikipedia.org/wiki/富士山",
            ),
            (
                "서울",
                "https://example.kr/",
                "https://ko.m.wikipedia.org/wiki/서울",
            ),
        ] {
            assert_eq!(page_language_adjustment(query, local), 0.58);
            assert_eq!(page_language_adjustment(query, wiki), 0.58);
            assert_eq!(page_language_adjustment("hello", wiki), 0.0);
        }
    }

    #[test]
    fn explicit_language_requests_prefer_localized_docs_over_english() {
        for (query, language) in [
            ("python 日本語", "ja"),
            ("python 한국어", "ko"),
            ("python 中文教程", "zh"),
        ] {
            let url = format!("https://docs.python.org/{language}/");
            assert_eq!(page_language_adjustment(query, &url), 0.75);
            assert_eq!(
                page_language_adjustment(query, "https://example.org/en/"),
                -0.18
            );
        }
        assert_eq!(
            page_language_adjustment("vue 입문", "https://ja.vuejs.org/"),
            -0.60
        );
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
    fn authority_is_lazy_and_preserves_replay_host_rules() {
        let query = "PostgreSQL 公式";
        let analysis = QueryUnderstanding::analyze(query);
        let terms = query_terms(query);
        let now = Utc::now();
        for (understanding, expected) in [(None, 0.4), (Some(&analysis), 1.0)] {
            let signals = RankingSignals::new(query, understanding);
            let score = |url, authority| {
                let result = SearchResult::new(url, "PostgreSQL");
                let options = RankingOptions {
                    authority,
                    ..Default::default()
                };
                score_candidate(&result, 1.0, &terms, &options, &signals, now)
                    .1
                    .authority
            };
            assert_eq!(score("https://postgresql.jp/", 0.0), 0.0);
            assert!(signals.authority.get().is_none());
            assert_eq!(score("https://postgresql.jp/", 1.0), expected - 0.5);
            assert_eq!(score("https://example.org/", 1.0), 0.4 - 0.5);
            assert_eq!(score("https://postgresql.org/", 1.0), 0.5);
        }
    }

    #[test]
    fn public_authority_floor_requires_relevance_unless_official() {
        let query = AuthorityQuery::new("気象庁の公式サイト");
        let floor = |host, rel| official_authority_floor(&query, &SearchResult::new(host, ""), rel);
        assert_eq!(floor("https://jma.go.jp/", 0.0), None);
        assert_eq!(floor("https://jma.go.jp/", 0.25), Some(0.95));
        assert_eq!(floor("https://example.gov/", 0.25), None);
        assert_eq!(floor("https://example.gov/", 0.26), Some(0.95));
        assert_eq!(floor("https://example.org/", 1.0), None);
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
                &options,
                &RankingSignals::new("rust", None),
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
    fn correlated_wikipedia_adapters_count_as_one_source() {
        let votes = |engines: &[&str]| {
            let engines = engines.iter().map(|e| (*e).to_string()).collect::<Vec<_>>();
            let positions = vec![1; engines.len()];
            correlated_votes(&engines, &positions).0
        };
        assert_eq!(votes(&["wikipedia"]), 1);
        assert_eq!(
            votes(&["wikipedia", "wikipedia entities", "wikipedia any words"]),
            1
        );
        // Independent engines still count on their own.
        assert_eq!(votes(&["wikipedia", "keenable"]), 2);
        assert_eq!(votes(&["wikipedia entities", "keenable", "bing"]), 3);
        // A family keeps its best rank, so a second adapter cannot inflate it.
        let engines = ["wikipedia".to_string(), "wikipedia any words".to_string()];
        assert_eq!(correlated_votes(&engines, &[7, 2]), (1, vec![2]));
    }

    #[test]
    fn triple_mediawiki_results_earn_one_engine_of_agreement() {
        let agreement = |engines: &[&str]| {
            let result = SearchResult {
                url: "https://en.wikipedia.org/wiki/Rust_(programming_language)".into(),
                title: "Rust".into(),
                engine: engines[0].into(),
                engines: engines.iter().map(|e| (*e).into()).collect(),
                positions: vec![1; engines.len()],
                ..SearchResult::default()
            };
            let options = RankingOptions {
                consensus: 4.0,
                ..Default::default()
            };
            score_candidate(
                &result,
                1.0,
                &[],
                &options,
                &RankingSignals::new("rust", None),
                Utc::now(),
            )
            .1
            .agreement
        };
        let all_three = ["wikipedia", "wikipedia entities", "wikipedia any words"];
        assert_eq!(agreement(&all_three), agreement(&["wikipedia"]));
        assert_eq!(
            agreement(&[
                "wikipedia",
                "wikipedia entities",
                "wikipedia any words",
                "keenable"
            ]),
            agreement(&["wikipedia", "keenable"])
        );
        assert!(agreement(&["wikipedia", "keenable"]) > agreement(&["wikipedia"]));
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
    fn technical_authorities_match_standards_and_japanese_go_names() {
        for (query, host) in [
            ("Elasticsearch index", "elastic.co"),
            ("W3C specification", "w3.org"),
            ("WebGPU", "w3.org"),
            ("PromQL", "prometheus.io"),
            ("Go言語の使い方", "pkg.go.dev"),
            ("Go 言語", "pkg.go.dev"),
        ] {
            assert_eq!(canonical_host_for_query(query), Some(host), "{query}");
        }
        assert_eq!(canonical_host_for_query("go"), None);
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

    fn analyzed_authority(query: &str, url: &str) -> f64 {
        page_score(query, url, query).authority / 8.0 + 0.5
    }

    #[test]
    fn language_authority_requires_a_subject_match_only_for_analyzed_queries() {
        let raw = |query: &str, url: &str, title: &str| {
            page_score(query, url, title).authority / 8.0 + 0.5
        };
        let query = "uv Python パッケージ管理 インストール 公式";
        let windows = "https://docs.python.org/ja/3/using/windows.html";
        let title = "Windows で Python を使う";
        assert_eq!(raw(query, windows, title), 0.32);
        assert_eq!(authority_total(query, windows, title, &["web"]), 0.5);
        assert!(raw(query, windows, "Installing UV on Windows") >= 0.9);
        assert_eq!(raw("uv python", windows, "Python and uvicorn"), 0.32);
        let text = PreparedText::new(windows, title, "Installing packages with UV");
        let (site, _) = named_canonical("python").unwrap();
        assert!(!language_subject_mismatch(
            site,
            windows,
            &text,
            &query_terms(query),
            &query.to_lowercase(),
        ));
        for (query, url, title) in [
            (
                "python 3.14 release notes",
                "https://docs.python.org/3/whatsnew/3.14.html",
                "What's New",
            ),
            (
                "rust ownership",
                "https://doc.rust-lang.org/book/ch04.html",
                "Ownership",
            ),
            (
                "rust ownership borrowing",
                "https://doc.rust-lang.org/book/ownership.html",
                "The Rust Book",
            ),
            (
                "typescript utility types",
                "https://www.typescriptlang.org/docs/handbook/",
                "Utility",
            ),
        ] {
            assert!(raw(query, url, title) >= 0.9, "{query}");
        }
    }

    #[test]
    fn off_topic_ecosystem_pages_rank_below_the_subject_source() {
        let raw = |query: &str, url: &str, title: &str| {
            page_score(query, url, title).authority / 8.0 + 0.5
        };
        let query = "Ruff Python リンター フォーマッター 公式ドキュメント";
        let off_topic = raw(
            query,
            "https://docs.python.org/ja/3/library/fileformats.html",
            "ファイルフォーマット",
        );
        let subject = raw(query, "https://docs.astral.sh/ruff/", "Ruff");
        assert!((off_topic - 0.32).abs() < 1e-9);
        assert!((subject - 0.4).abs() < 1e-9);

        let query = "how to schedule recurring cron jobs with crontab syntax on linux";
        let man = raw(
            query,
            "https://man7.org/linux/man-pages/man5/crontab.5.html",
            "crontab(5)",
        );
        assert!((man - 0.66).abs() < 1e-9);
        let kernel = raw(
            query,
            "https://docs.kernel.org/admin-guide/b4.html",
            "Configuring b4",
        );
        assert!((kernel - 0.32).abs() < 1e-9);
        // A non-locale subdomain is not canonical, so it keeps the baseline.
        let subdomain = raw(
            query,
            "https://b4.docs.kernel.org/en/latest/config.html",
            "Configuring b4",
        );
        assert!((subdomain - 0.4).abs() < 1e-9 && subdomain < man);

        // Legitimate OS install docs keep canonical authority; language queries never lift syscalls.
        let debian = raw(
            "debian installation instructions",
            "https://www.debian.org/releases/stable/amd64/index.en.html",
            "Debian GNU/Linux Installation Guide",
        );
        assert!((debian - 1.0).abs() < 1e-9);
        let syscall = raw(
            "python open docs",
            "https://man7.org/linux/man-pages/man2/open.2.html",
            "open(2)",
        );
        assert!((syscall - 0.4).abs() < 1e-9);
    }

    #[test]
    fn github_boilerplate_penalty_depends_on_the_requested_file() {
        let query = "qdrant quantization docs";
        for (path, cue) in [
            ("blob/master/LICENSE", "license"),
            ("blob/master/LICENSE.md?plain=1", "ライセンス"),
            ("tree/main/%4CICENSE.txt", "라이선스"),
            ("raw/main/SECURITY.rst", "보안"),
            ("blob/main/CONTRIBUTING.md", "コントリビュート"),
            ("blob/main/package-lock.json", "lock"),
        ] {
            let url = format!("https://github.com/qdrant/mcp-server-qdrant/{path}");
            assert_eq!(analyzed_authority(query, &url), 0.25, "{path}");
            assert_eq!(
                analyzed_authority(&format!("{query} {cue}"), &url),
                0.5,
                "{cue}"
            );
            assert_eq!(authority_total(query, &url, "File", &["web"]), 0.0);
        }
        for url in [
            "https://github.com/qdrant/qdrant/blob/main/README.md",
            "https://github.com/qdrant/license",
            "https://example.org/qdrant/qdrant/blob/main/LICENSE",
        ] {
            assert_eq!(analyzed_authority(query, url), 0.5, "{url}");
        }
    }

    #[test]
    fn project_domains_lift_documentation_over_bare_homepages() {
        let query = "qdrant quantization docs";
        let docs = "https://qdrant.tech/documentation/manage-data/quantization";
        let root = "https://qdrant.tech/";
        assert!((analyzed_authority(query, docs) - 0.72).abs() < 1e-9);
        assert!((analyzed_authority(query, root) - 0.42).abs() < 1e-9);
        assert_eq!(authority_total(query, docs, "Quantization", &["web"]), 0.0);
        assert!(analyzed_authority("qdrant official homepage", root) > 0.5);
        assert_eq!(
            analyzed_authority("readthedocs", "https://docs.readthedocs.org/"),
            0.2
        );
        assert_eq!(analyzed_authority("jq", "https://jq.org/manual/"), 0.5);
        for (term, url) in [
            ("jq", "https://jqlang.org/manual/"),
            ("ffmpeg", "https://ffmpeg.org/ffmpeg.html"),
            ("typst", "https://docs.typst.co.uk/"),
        ] {
            assert!(
                (analyzed_authority(term, url) - 0.66).abs() < 1e-9,
                "{term}"
            );
        }
        for url in [
            "https://qdrant.example.org/docs/",
            "https://qdrant.tech/news/docs/",
            "https://blog.qdrant.tech/docs/",
            "https://qdrant.tech/not-qdrant.html",
        ] {
            assert_eq!(analyzed_authority("qdrant", url), 0.5, "{url}");
        }
    }

    #[test]
    fn cargo_documentation_keeps_its_original_replay_score() {
        let url = "https://doc.rust-lang.org/cargo/reference/manifest.html";
        for query in ["Cargo Book", "Cargo.toml"] {
            assert_eq!(authority_total(query, url, "Manifest", &["web"]), 0.0);
            assert_eq!(analyzed_authority(query, url), 1.0);
        }
    }

    #[test]
    fn named_authorities_demote_unrequested_tutorials_and_blogs() {
        let query = "Elasticsearch index";
        let tutorial = "https://www.geeksforgeeks.org/elasticsearch/";
        let blog = "https://example.org/News-Blog/index";
        let official = "https://www.elastic.co/guide/";
        let other = analyzed_authority(query, "https://example.org/index");
        assert!(analyzed_authority(query, official) > other);
        for url in [tutorial, blog, "https://example.org/%77ordpress/index"] {
            assert!((other - analyzed_authority(query, url) - 0.12).abs() < 1e-9);
        }
        for name in ["GeeksforGeeks", "site:geeksforgeeks.org"] {
            assert_eq!(
                analyzed_authority(&format!("{query} {name}"), tutorial),
                other
            );
        }
        assert_eq!(analyzed_authority("Elasticsearch example.org", blog), other);
        assert_eq!(analyzed_authority("index", tutorial), 0.5);
        assert_eq!(
            analyzed_authority(query, "https://elastic.co/wordpress/a"),
            1.0
        );
        assert_eq!(
            analyzed_authority(query, "https://notgeeksforgeeks.org/"),
            other
        );
    }

    #[test]
    fn release_notes_prefer_whatsnew_unless_a_pep_or_download_is_requested() {
        let notes = "https://docs.python.org/3/whatsnew/3.13.html";
        let pep = "https://www.python.org/dev/peps/pep-0719/";
        let download = "https://www.python.org/downloads/release/python-3130/";
        for query in ["Python release notes", "Python 新機能"] {
            assert_eq!(analyzed_authority(query, notes), 1.0);
            for (url, cue) in [(pep, "PEP"), (download, "ダウンロード")] {
                let score = analyzed_authority(query, url);
                assert!(analyzed_authority(query, notes) > score);
                assert!((authority(query, url) - score - 0.08).abs() < 1e-9);
                assert_eq!(
                    analyzed_authority(&format!("{query} {cue}"), url),
                    authority(query, url)
                );
            }
        }
        assert!((analyzed_authority("changelog", notes) - 0.58).abs() < 1e-9);
    }

    #[test]
    fn specifications_prefer_technical_reports_over_wikipedia() {
        let report = "https://www.w3.org/TR/webgpu/";
        let wiki = "https://en.wikipedia.org/wiki/WebGPU";
        let query = "WebGPU specification";
        assert!(analyzed_authority(query, report) > analyzed_authority(query, wiki));
        assert!((analyzed_authority("仕様", report) - 0.56).abs() < 1e-9);
        assert!((analyzed_authority(query, wiki) - 0.30).abs() < 1e-9);
        assert_eq!(analyzed_authority("WebGPU spec wiki", wiki), 0.4);
    }

    #[test]
    fn laws_prefer_canonical_paths_over_legacy_redirects() {
        let query = "e-Gov 法令検索";
        let law = analyzed_authority(query, "https://laws.e-gov.go.jp/law/129AC0000000089");
        let legacy = analyzed_authority(
            query,
            "https://laws.e-gov.go.jp/document?lawid=129AC0000000089",
        );
        assert!((law - legacy - 0.08).abs() < 1e-9);
    }

    #[test]
    fn analyzed_paths_distinguish_discussion_and_reference_intent() {
        let score = |query: &str, url: &str| page_score(query, url, "Example").authority / 8.0;
        let noisy = "https://example.org/%65vents/2026";
        assert!((score("example", noisy) + 0.12).abs() < 1e-9);
        for cue in ["events", "mailing list", "議論"] {
            assert_eq!(score(&format!("example {cue}"), noisy), 0.0);
        }
        assert_eq!(authority_total("example", noisy, "Example", &["web"]), 0.0);
        let query = "compose networking";
        let docs = "https://docs.example-lib.dev/Compose/%6Eetworking";
        assert!((score(query, docs) - 0.03).abs() < 1e-9);
        for path in [
            "/compose/?networking",
            "/blog/compose/networking",
            "/compose/compose",
        ] {
            assert_eq!(
                score(query, &format!("https://docs.example-lib.dev{path}")),
                0.0
            );
        }
        assert!(!path_aligned("/the/compose", &query_terms("the compose")));
    }

    #[test]
    fn analyzed_authority_lifts_aligned_man_pages_only() {
        let query = "how to configure ssh proxyjump bastion host in ssh_config";
        for url in [
            "https://man.openbsd.org/ssh_config",
            "https://man7.org/linux/man-pages/man5/ssh_config.5.html",
        ] {
            assert!(
                (analyzed_authority(query, url) - 0.66).abs() < 1e-9,
                "{url}"
            );
            assert_eq!(authority_total(query, url, query, &["web"]), 0.0);
        }
        assert!(
            (analyzed_authority(
                "how to synchronize directories with rsync",
                "https://man7.org/linux/man-pages/man1/rsync.1.html"
            ) - 0.66)
                .abs()
                < 1e-9
        );
        assert!(
            (analyzed_authority("tmux pane split", "https://man.openbsd.org/tmux") - 0.66).abs()
                < 1e-9
        );
        // URL scaffolding ("man", "pages") must never lift an unrelated man page.
        assert_eq!(
            analyzed_authority(
                "man pages ssh",
                "https://man7.org/linux/man-pages/man1/rsync.1.html"
            ),
            0.5
        );
        for url in [
            "https://man7.org/linux/man-pages/man1/ls.1.html",
            "https://man7.org/linux/man-pages/index.html",
            "https://notman7.org/ssh_config",
            "https://man.openbsd.org/blog/ssh_config",
        ] {
            assert_eq!(analyzed_authority(query, url), 0.5, "{url}");
        }
    }

    #[test]
    fn man_page_lift_respects_documentation_intent_and_project_boosts() {
        let url = "https://man.openbsd.org/ssh_config";
        assert!((analyzed_authority("ssh_config reference", url) - 0.70).abs() < 1e-9);
        let docs = "https://man.openbsd.org/docs/ssh_config";
        assert!((analyzed_authority("openbsd ssh_config reference", docs) - 0.75).abs() < 1e-9);
    }

    #[test]
    fn explicit_site_queries_prefer_the_official_source() {
        let mut site = SearchResult::new("https://example.org/", "Example");
        site.engines.push("official site".into());
        let wiki = "https://en.wikipedia.org/wiki/Example";
        for query in ["example homepage", "example website", "example 公式サイト"] {
            assert_eq!(
                official_authority_floor(&AuthorityQuery::new(query), &site, 0.0),
                Some(0.96)
            );
            assert!((page_score(query, wiki, "Example").authority / 8.0 + 0.12).abs() < 1e-9);
        }
        assert_eq!(
            page_score("example pricing", wiki, "Example").authority,
            0.0
        );
    }

    #[test]
    fn official_homepage_intent_ignores_locale_and_index_segments() {
        let score = |query: &str, path: &str| {
            let url = format!("https://www.u-tokyo.ac.jp/{path}");
            page_score(query, &url, "東京大学").authority / 8.0
        };
        let query = "東京大学 公式サイト";
        for root in ["", "ja/", "ja-JP/index.html", "en//index.htm"] {
            assert!((score(query, root) - 0.10).abs() < 1e-9, "{root}");
        }
        assert_eq!(score(query, "ja/about/index.html"), 0.0);
        assert!((score(query, "ja/about/numbers.html") + 0.10).abs() < 1e-9);
        assert_eq!(effective_path_depth("/ja/en/index.html"), 1);
        for topic in ["アクセス", "入試", "料金", "download", "docs", "api"] {
            let specific = format!("{query} {topic}");
            assert_eq!(score(&specific, ""), 0.0, "{topic}");
            assert_eq!(score(&specific, "ja/about/numbers.html"), 0.0, "{topic}");
        }
    }

    #[test]
    fn official_documentation_queries_demote_the_bare_root() {
        let query = "PostgreSQL インデックス 公式ドキュメント";
        let root = page_score(query, "https://www.postgresql.org/", "PostgreSQL");
        let docs = page_score(
            query,
            "https://www.postgresql.org/docs/current/indexes.html",
            "PostgreSQL",
        );
        assert!(official_intent(&query.to_lowercase()));
        assert!((docs.authority - root.authority - 8.0 * 0.12).abs() < 1e-9);
        assert!(docs.total() > root.total());
    }

    #[test]
    fn systemd_prefers_systemd_io_as_canonical_domain() {
        assert_eq!(
            named_canonical("systemd unit service").map(|(_, domain)| domain),
            Some("systemd.io")
        );
    }

    #[test]
    fn official_homepage_lifts_only_primary_hosts() {
        for host in [
            "www.u-tokyo.ac.jp",
            "u-tokyo.ac.jp",
            "who.int",
            "www.sony.co.jp",
            "example.gr.jp",
        ] {
            assert!(is_primary_site_host(host), "{host}");
        }
        let query = "東京大学 公式サイト";
        let root = analyzed_authority(query, "https://www.u-tokyo.ac.jp/");
        for host in ["ch.u-tokyo.ac.jp", "treasure.adm.u-tokyo.ac.jp"] {
            assert!(!is_primary_site_host(host), "{host}");
            let score = analyzed_authority(query, &format!("https://{host}/"));
            assert!((score - 0.44).abs() < 1e-9);
            assert!(root > score);
        }
    }

    #[test]
    fn official_homepage_prefers_the_university_over_a_department() {
        let query = "京都大学 公式ホームページ";
        let root = page_score(query, "https://kyoto-u.ac.jp/", "京都大学");
        let department = page_score(query, "https://www.econ.kyoto-u.ac.jp/", "京都大学");
        assert!((department.authority + 8.0 * 0.08).abs() < 1e-9);
        assert!(root.total() > department.total());
        assert!(is_sub_site_host("cs.stanford.edu"));
        for host in [
            "stanford.edu",
            "www.who.int",
            "en.kyoto-u.ac.jp",
            "ja.react.dev",
        ] {
            assert!(!is_sub_site_host(host), "{host}");
        }
    }

    #[test]
    fn named_technical_topics_demote_only_the_canonical_root() {
        let score = |query: &str, url: &str| page_score(query, url, "Docs").authority / 8.0;
        for (query, root) in [
            ("kubernetes サービス 概念", "https://kubernetes.io/"),
            ("numpy 配列 ブロードキャスト", "https://numpy.org/ja/"),
            ("python list methods", "https://docs.python.org/"),
        ] {
            let deep = format!("{root}reference/topic");
            assert!(
                (score(query, &deep) - score(query, root) - 0.12).abs() < 1e-9,
                "{query}"
            );
        }
        for query in [
            "python",
            "python docs",
            "python the docs reference",
            "python ドキュメント",
            "python list guide",
            "python list methods github",
            "python list methods paper",
        ] {
            assert_eq!(score(query, "https://docs.python.org/"), 0.5, "{query}");
        }
        let query = "python list methods";
        assert_eq!(
            score(query, "https://www.python.org/"),
            authority(query, "https://www.python.org/") - 0.5
        );
    }

    #[test]
    fn bare_locale_homepages_do_not_hijack_specific_topic_queries() {
        let query = "numpy 配列 ブロードキャスト";
        let root = page_score(query, "https://numpy.org/ja/", "NumPy");
        let docs = page_score(
            query,
            "https://numpy.org/doc/stable/reference/generated/numpy.polydiv.html",
            "numpy.polydiv",
        );
        assert_eq!(root.language, 0.0);
        assert!(
            docs.total() > root.total(),
            "{} vs {}",
            docs.total(),
            root.total()
        );
        // A marketing path forfeits the lift even below the site root.
        let blog = page_score(query, "https://numpy.org/ja/blog/broadcasting/", "NumPy");
        assert_eq!(blog.language, 0.0);
        // Deep localized documentation keeps the full boost.
        let deep_query = "python リスト メソッド";
        let deep = page_score(
            deep_query,
            "https://docs.python.org/ja/3/library/asyncio-task.html",
            "asyncio — asyncio",
        );
        let ja_root = page_score(deep_query, "https://docs.python.org/ja/", "Python");
        assert!(deep.language > 0.0);
        assert_eq!(ja_root.language, 0.0);
    }

    #[test]
    fn rustdoc_source_pages_lose_authority_unless_source_is_requested() {
        let src = "https://doc.rust-lang.org/src/core/num/f32.rs.html";
        let reference = "https://doc.rust-lang.org/std/primitive.f32.html";
        assert_eq!(rustdoc_source_penalty("rust f32 使い方", src), -0.18);
        assert_eq!(rustdoc_source_penalty("rust f32 source", src), 0.0);
        assert_eq!(rustdoc_source_penalty("rust f32 ソース", src), 0.0);
        assert_eq!(rustdoc_source_penalty("rust f32 実装", src), 0.0);
        assert_eq!(rustdoc_source_penalty("rust f32 使い方", reference), 0.0);
        assert_eq!(
            rustdoc_source_penalty(
                "tokio 使い方",
                "https://docs.rs/tokio/latest/src/tokio/lib.rs.html"
            ),
            -0.18
        );
        let query = "rust f32 使い方";
        let src_score = page_score(query, src, "f32");
        let ref_score = page_score(query, reference, "f32");
        assert!(
            ((ref_score.authority - src_score.authority) - 8.0 * 0.18).abs() < 1e-9,
            "{} vs {}",
            ref_score.authority,
            src_score.authority
        );
        assert_eq!(
            page_score("rust f32 source", src, "f32").authority,
            page_score("rust f32 source", reference, "f32").authority
        );
    }

    #[test]
    fn library_articles_yield_to_docs_when_docs_are_requested() {
        let query = "duckdb 使い方";
        let article = page_score(query, "https://duckdb.org/library/good-practices", "DuckDB");
        let docs = page_score(query, "https://duckdb.org/docs/good-practices", "DuckDB");
        assert!((docs.authority - article.authority - 8.0 * 0.08).abs() < 1e-9);
        assert!(docs.total() > article.total());
        // Naming the library section in the query keeps such pages neutral.
        let named_query = "duckdb library 使い方";
        assert_eq!(
            page_score(
                named_query,
                "https://duckdb.org/library/good-practices",
                "DuckDB"
            )
            .authority,
            page_score(
                named_query,
                "https://duckdb.org/docs/good-practices",
                "DuckDB"
            )
            .authority
        );
        // docs.python.org keeps its /library/ reference unharmed.
        let python = "python list methods documentation";
        let library = page_score(
            python,
            "https://docs.python.org/3/library/asyncio-task.html",
            "Python",
        );
        let reference = page_score(
            python,
            "https://docs.python.org/3/reference/asyncio-task.html",
            "Python",
        );
        assert_eq!(library.authority, reference.authority);
    }

    #[test]
    fn release_notes_reward_exact_version_components_on_authoritative_hosts() {
        let score = |host: &str, version: &str| {
            analyzed_authority(
                "python 3.12 release notes",
                &format!("https://{host}/3/whatsnew/{version}.html"),
            )
        };
        assert!(score("docs.python.org", "3.12") > score("docs.python.org", "3.120"));
        assert_eq!(score("example.org", "3.12"), score("example.org", "3.120"));
        assert_eq!(score("docs.python.org", "3.12"), 1.0);
        assert_eq!(
            analyzed_authority(
                "python (v3.12) release notes",
                "https://docs.python.org/3.12/whatsnew/3.11.html"
            ),
            score("docs.python.org", "3.120")
        );
    }

    #[test]
    fn primary_sources_beat_derivatives_only_for_matching_intent() {
        let root = "https://github.com/acme/widget";
        let issue = "https://github.com/acme/widget/issues/2";
        for query in ["widget repo", "widget repository", "widget リポジトリ"] {
            assert_eq!(page_score(query, root, "Widget").authority, 4.0);
            assert!((page_score(query, issue, "Widget").authority + 0.8).abs() < 1e-9);
        }
        assert_eq!(
            page_score("widget github bug", issue, "Widget").authority,
            0.0
        );
        for path in ["abs/1706.03762v2", "abs/hep-ex/9901001"] {
            let url = format!("https://arxiv.org/{path}");
            assert_eq!(page_score("attention 論文", &url, "Paper").authority, 4.0);
        }
        for path in ["pdf/1706.03762", "abs/1706.03762/related", "abs/invalid"] {
            let url = format!("https://arxiv.org/{path}");
            assert_eq!(page_score("attention paper", &url, "Paper").authority, 0.0);
        }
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
    fn list_intent_needs_whole_words() {
        for query in ["almost finished", "desktop app", "audio recording"] {
            assert!(!PageIntent::new(&query.to_lowercase()).list, "{query}");
        }
        for query in [
            "top-10 films",
            "most-viewed YouTube videos",
            "How many NBA players are there?",
        ] {
            assert!(PageIntent::new(&query.to_lowercase()).list, "{query}");
        }
    }

    #[test]
    fn factual_questions_lift_the_list_article_they_name() {
        let query = "How many of the 50 most-subscribed YouTube channels use English?";
        let authority_of =
            |url: &str, title: &str| page_score(query, url, title).authority / 8.0 + 0.5;
        let list = "https://en.wikipedia.org/wiki/List_of_most-subscribed_YouTube_channels";
        let list_title = "List of most-subscribed YouTube channels";
        let article = "https://en.wikipedia.org/wiki/YouTube";
        let blog = "https://www.koimoi.com/entertainment/most-subscribed-youtube-channels/";
        // The list earns the whole-word boost, up to certainty.
        assert!((authority_of(list, list_title) - 0.74).abs() < 1e-9);
        assert!(authority_of(list, list_title) > authority_of(article, "YouTube"));
        assert!(
            authority_of(list, list_title) > authority_of(blog, "Most subscribed YouTube channels")
        );
    }

    #[test]
    fn synthetic_answer_wrappers_lose_to_primary_sources() {
        let query = "padma awards winners 2024";
        let cards = "https://cards.keenable.ai/p/padma-awards";
        let fb = "https://www.facebook.com/fb-answers/padma-awards/123456789";
        let primary = "https://www.padmaawards.gov.in/Documents/padma-awards-2024.pdf";
        assert!((analyzed_authority(query, cards) - 0.25).abs() < 1e-9);
        assert!((analyzed_authority(query, fb) - 0.25).abs() < 1e-9);
        assert!(analyzed_authority(query, primary) > analyzed_authority(query, cards));
        // Naming the wrapper's own brand keeps its page unpenalized.
        assert!((analyzed_authority("keenable padma awards", cards) - 0.5).abs() < 1e-9);
    }

    #[test]
    fn rust_docs_prefer_the_stable_std_pages() {
        for (stable, other) in [
            (
                "https://doc.rust-lang.org/std/process/struct.ExitCode.html",
                "https://doc.rust-lang.org/beta/std/process/struct.ExitCode.html",
            ),
            (
                "https://doc.rust-lang.org/std/panic/trait.UnwindSafe.html",
                "https://doc.rust-lang.org/core/panic/trait.UnwindSafe.html",
            ),
        ] {
            let query = "rust panic exit code";
            assert!(analyzed_authority(query, stable) > analyzed_authority(query, other));
        }
        // A query that asks for the prerelease edition keeps it.
        assert!(
            (analyzed_authority(
                "rust nightly exitcode",
                "https://doc.rust-lang.org/nightly/std/process/struct.ExitCode.html"
            ) - analyzed_authority(
                "rust nightly exitcode",
                "https://doc.rust-lang.org/std/process/struct.ExitCode.html"
            ))
            .abs()
                < 1e-9
        );
    }

    #[test]
    fn demoted_page_editions_cannot_dodge_the_ecosystem_subject_guard() {
        let query = "rust ownership";
        let raw = |url: &str| page_score(query, url, "ExitCode").authority / 8.0 + 0.5;
        let stable = raw("https://doc.rust-lang.org/std/process/struct.ExitCode.html");
        let beta = raw("https://doc.rust-lang.org/beta/std/process/struct.ExitCode.html");
        let nightly = raw("https://doc.rust-lang.org/nightly/std/process/struct.ExitCode.html");
        // The off-topic stable page already faces the guard.
        assert!((stable - 0.32).abs() < 1e-9, "{stable}");
        // The edition demotion must not lift a page back over the guard.
        assert_eq!(beta, stable);
        assert_eq!(nightly, beta);
        assert!(nightly <= stable, "{nightly} vs {stable}");
    }

    #[test]
    fn localized_marketing_roots_yield_to_the_docs_host() {
        let query = "docker イメージ ビルド 方法 ドキュメント";
        let root = "https://www.docker.com/ja-jp/";
        let docs = "https://docs.docker.com/reference/cli/docker/buildx/build/";
        assert!(analyzed_authority(query, docs) > analyzed_authority(query, root));
        assert!((analyzed_authority(query, root) - 0.71).abs() < 1e-9);
        // A pricing query still wants the marketing page.
        assert!(analyzed_authority("Stripe 料金", "https://stripe.com/") > 0.9);
    }

    #[test]
    fn counting_and_superlative_queries_keep_wikipedia_lists() {
        for query in [
            "How many YouTube videos have surpassed 7 billion views?",
            "top 10 highest-grossing films",
            "歴代 ランキング 映画",
            "최다 조회수 동영상",
        ] {
            assert!(PageIntent::new(&query.to_lowercase()).list, "{query}");
        }
        assert!(!PageIntent::new("tcp ip wikipedia").list);

        let authority_of =
            |query: &str, url: &str, title: &str| page_score(query, url, title).authority;
        let query = "How many YouTube videos have surpassed 7 billion views?";
        let list = "https://en.wikipedia.org/wiki/List_of_most-viewed_YouTube_videos";
        let list_title = "List of most-viewed YouTube videos";
        assert!(
            authority_of(query, list, list_title)
                > authority_of(query, "https://en.wikipedia.org/wiki/YouTube", "YouTube")
        );
        // A blog repeating one engine's snippet must not outrank the article.
        assert!(
            authority_of(query, list, list_title)
                > authority_of(
                    query,
                    "https://www.koimoi.com/entertainment/most-viewed-youtube-videos/",
                    "Most viewed YouTube videos"
                )
        );

        // Without a ranking cue the same list page keeps its penalty.
        let query = "top 10 highest-grossing films";
        let list = "https://en.wikipedia.org/wiki/List_of_highest-grossing_films";
        let title = "List of highest-grossing films";
        assert!(
            authority_of(query, list, title)
                > authority_of("grossing films box office", list, title)
        );
    }

    #[test]
    fn wikipedia_exact_article_titles_outrank_longer_titles() {
        let query = "alan turing wikipedia";
        let exact = "https://en.wikipedia.org/wiki/Alan_Turing";
        let longer = "https://en.wikipedia.org/wiki/Alan_Turing_Year";
        let broader = "https://en.wikipedia.org/wiki/Turing";
        assert!(analyzed_authority(query, exact) > analyzed_authority(query, longer));
        assert!(analyzed_authority(query, exact) > analyzed_authority(query, broader));
    }

    #[test]
    fn documentation_queries_prefer_the_docs_host_to_the_marketing_root() {
        let query = "Deno official documentation";
        assert!(
            analyzed_authority(query, "https://docs.deno.com/")
                > analyzed_authority(query, "https://deno.com/")
        );
    }

    #[test]
    fn reference_pages_beat_glossary_stubs_and_c_api_pages() {
        let query = "mdn promise javascript";
        let reference = "https://developer.mozilla.org/en-US/docs/Web/JavaScript/Reference/Global_Objects/Promise";
        let glossary = "https://developer.mozilla.org/en-US/docs/Glossary/Promise";
        assert!(analyzed_authority(query, reference) > analyzed_authority(query, glossary));

        let query = "python asyncio task documentation";
        assert!(
            analyzed_authority(query, "https://docs.python.org/3/library/asyncio-task.html")
                > analyzed_authority(query, "https://docs.python.org/3/c-api/init.html")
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
                &options,
                &RankingSignals::new(query, None),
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
            score_candidate(&hit, 1.0, &terms, &options, &signals, Utc::now()).1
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
            -0.16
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
            -0.16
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
    fn analyzed_glossary_stubs_pay_one_penalty_and_exempt_definitions() {
        let reference =
            "https://developer.mozilla.org/ja/docs/Web/JavaScript/Reference/Global_Objects/Promise";
        let glossary = "https://developer.mozilla.org/ja/docs/Glossary/Promise";
        let raw = |query: &str, url: &str| page_score(query, url, "Promise").authority;
        // The two former demotions must not stack to 0.30 of raw authority.
        for query in [
            "mdn promise 使い方",
            "mdn promise javascript",
            "promise 使い方",
        ] {
            let penalty = raw(query, reference) - raw(query, glossary);
            assert!((penalty - 8.0 * 0.16).abs() < 1e-9, "{query}: {penalty}");
        }
        // Without a named authority, the reference path also earns +0.03 path
        // alignment for "javascript" (0.16 + 0.03 = 0.19, never stacked 0.33).
        let unaligned_penalty = raw("javascript promise 使い方", reference)
            - raw("javascript promise 使い方", glossary);
        assert!(
            (unaligned_penalty - 8.0 * 0.19).abs() < 1e-9,
            "javascript promise 使い方: {unaligned_penalty}"
        );
        for query in [
            "what is a promise",
            "promise とは",
            "promise meaning of",
            "promise 정의",
        ] {
            assert_eq!(raw(query, glossary), raw(query, reference), "{query}");
        }
    }

    #[test]
    fn factual_wikipedia_lift_counts_distinct_subjects_and_skips_shopping() {
        // A repeated word is one subject, so it cannot satisfy the two-term lift.
        assert_eq!(
            wikipedia_matched_terms("how many tokyo tokyo towers", &["tokyo"]),
            1
        );
        assert_eq!(
            wikipedia_matched_terms("how many tokyo tower records", &["tokyo tower"]),
            2
        );
        for query in [
            "buy tokyo tower tickets",
            "tokyo tower ticket price?",
            "cheap hotels near me?",
            "tokyo tower coupons?",
            "東京タワー 料金",
            "東京タワー 安い ホテル",
            "도쿄타워 입장권 가격",
        ] {
            assert!(commercial_intent(&query.to_lowercase()), "{query}");
        }
        for query in [
            "who designed the tokyo tower?",
            "how many tokyo tower visitors?",
        ] {
            assert!(!commercial_intent(&query.to_lowercase()), "{query}");
        }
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
            page_score(
                "fastapi チュートリアル",
                "https://fastapi.tiangolo.com/ja/unrelated",
                "無関係",
            )
            .language,
            4.0 * 0.58 * 0.5
        );
        assert_eq!(
            page_language_adjustment("react hooks 一覧", "https://ja.react.dev/learn"),
            0.58
        );
        assert_eq!(
            page_language_adjustment("fastapi チュートリアル", "https://fastapi.tiangolo.com/ja/"),
            0.58
        );
        assert_eq!(
            page_language_adjustment(
                "react hooks 입문",
                "https://developer.mozilla.org/ko/docs/Web"
            ),
            0.58
        );
        assert_eq!(
            page_language_adjustment(
                "react hooks 一覧",
                "https://developer.mozilla.org/ja/docs/Web"
            ),
            0.58
        );
    }

    #[test]
    fn regression_mdn_needs_an_off_topic_signal_to_be_demoted() {
        let mdn = "https://developer.mozilla.org/ja/docs/Web/API/Document/querySelector";
        for query in [
            "querySelector 使い方",
            "IntersectionObserver 無限スクロール",
            "addEventListener とは",
            "requestAnimationFrame 사용법",
        ] {
            assert_eq!(mdn_off_topic_penalty(query, mdn), 0.0, "{query}");
            let other = "https://example.jp/ja/docs/querySelector";
            assert!(
                authority_total(query, mdn, "querySelector", &["mdn"])
                    >= authority_total(query, other, "querySelector", &["bing"]),
                "{query}"
            );
        }
        for query in ["東京 観光", "パスポート 申請", "서울 여행"] {
            assert_eq!(mdn_off_topic_penalty(query, mdn), -0.8, "{query}");
        }
    }

    #[test]
    fn regression_weak_results_never_pass_stronger_ones_by_category() {
        let hit = |url: &str, score: f64, category: &str, thumbnail: bool| {
            let mut hit = SearchResult::new(url, "page");
            hit.score = score;
            hit.category = category.into();
            hit.thumbnail = thumbnail.then(|| "https://a.test/t.png".into());
            hit
        };
        let mut results = vec![
            hit("https://a.test/top", 9.0, "general", true),
            hit("https://a.test/strong", 4.6, "general", false),
            hit("https://a.test/news", 3.0, "news", false),
            hit("https://a.test/weak", 0.33, "general", true),
        ];
        results.rotate_left(1);
        order_results(&mut results);
        let scores: Vec<f64> = results.iter().map(|hit| hit.score).collect();
        assert_eq!(scores, [9.0, 4.6, 3.0, 0.33]);
    }

    #[test]
    fn regression_latin_terms_match_whole_words() {
        let terms = query_terms("log rotation rust");
        assert_eq!(
            relevance(
                "https://a.test/entry",
                "Trust the blog",
                "a protation of catalogs in robust thrust",
                &terms
            ),
            0.0
        );
        for (text, term) in [
            ("vectors in rust", "vector"),
            ("the vector type", "vectors"),
            ("window query", "queries"),
            ("many queries", "query"),
            ("rustの所有権", "rust"),
            ("python3 と sqlite3", "python"),
            ("https://a.test/rfc9110", "9110"),
            ("parse_json()", "json"),
        ] {
            assert!(matches_term(text, term), "{term} in {text}");
        }
        for (text, term) in [
            ("javascript", "java"),
            ("version 13.12", "3.12"),
            ("in 2015", "15"),
            ("scatter", "cat"),
        ] {
            assert!(!matches_term(text, term), "{term} in {text}");
        }
    }

    #[test]
    fn regression_joined_slug_and_glued_host_aliases() {
        let pg_terms = query_terms("postgresql create index documentation");
        let create_index = relevance(
            "https://www.postgresql.org/docs/current/sql-createindex.html",
            "sql createindex",
            "postgresql documentation: sql-createindex",
            &pg_terms,
        );
        let create_access_method = relevance(
            "https://www.postgresql.org/docs/current/sql-create-access-method.html",
            "sql create access method",
            "postgresql documentation: sql-create-access-method",
            &pg_terms,
        );
        assert!(
            create_index > create_access_method,
            "createindex={create_index} <= access_method={create_access_method}"
        );

        let django_terms = query_terms("django orm クエリセット");
        let django_ja = relevance(
            "https://docs.djangoproject.com/ja/5.1/topics/db/queries/",
            "クエリセット",
            "データベースクエリを実行する",
            &django_terms,
        );
        let other_ja = relevance(
            "https://unrelated.example.com/ja/5.1/topics/db/queries/",
            "クエリセット",
            "データベースクエリを実行する",
            &django_terms,
        );
        // Glued host `djangoproject` must prevent the 0.15x mixed-script penalty.
        assert!(
            django_ja > 0.5,
            "unexpected mixed_script_miss penalty: django_ja={django_ja}"
        );
        assert!(
            django_ja > other_ja * 3.0,
            "django_ja={django_ja} vs other_ja={other_ja}"
        );

        for (host, term) in [
            ("docs.djangoproject.com", "django"),
            ("www.postgresql.org", "postgres"),
            ("www.typescriptlang.org", "typescript"),
            ("nodejs.org", "node"),
            ("vuejs.org", "vue"),
            ("kotlinlang.org", "kotlin"),
            ("docs.julialang.org", "julia"),
            ("ziglang.org", "zig"),
            ("nixos.org", "nix"),
            ("docs.godotengine.org", "godot"),
            ("expressjs.com", "express"),
            ("getbootstrap.com", "bootstrap"),
            ("getcomposer.org", "composer"),
        ] {
            assert!(matches_host_alias(host, term), "{term} in {host}");
        }
        assert!(!matches_host_alias("javascript.com", "java"));
        assert!(!matches_host_alias("docs.godotengine.org", "go"));
        assert!(!matches_host_alias("protation.test", "rotation"));
    }

    #[test]
    fn regression_language_symbols_and_versions_stay_in_the_terms() {
        for (query, expected) in [
            ("C++ move semantics", &["c++", "move", "semantics"][..]),
            ("C# records", &["c#", "records"]),
            ("F# units", &["f#", "units"]),
            ("R dataframe", &["dataframe", "r"]),
            ("python 3.12", &["3.12", "python"]),
            ("python3.12", &["3.12", "python"]),
            ("postgresql 15", &["15", "postgresql"]),
            (".NET generics", &[".net", "generics"]),
            ("ASP.NET routing", &[".net", "asp", "routing"]),
            ("example.net", &["example", "net"]),
            ("C++ official", &["c++"]),
        ] {
            assert_eq!(query_terms(query), expected, "{query}");
        }
        let terms = query_terms("C++ move semantics");
        let score = |title: &str| relevance("https://a.test/p", title, "", &terms);
        assert!(score("C++ move semantics") > score("C move semantics"));
        for (text, term) in [
            ("https://a.test/cpp/move", "c++"),
            ("c++20 modules", "c++"),
            ("asp.net core", ".net"),
            ("dotnet cli", ".net"),
        ] {
            assert!(matches_term(text, term), "{term} in {text}");
        }
        for (text, term) in [
            ("https://example.net/", ".net"),
            ("c++ and c#", "c"),
            ("r&b music", "r"),
        ] {
            assert!(!matches_term(text, term), "{term} in {text}");
        }
    }

    #[test]
    fn regression_particles_and_fillers_are_not_ranking_terms() {
        for (query, expected) in [
            ("所有権とは", &["所有", "所有権", "有権"][..]),
            ("所有権とは何ですか", &["所有", "所有権", "有権"]),
            ("所有権について教えてください", &["所有", "所有権", "有権"]),
            ("Rustの借用", &["rust", "借用"]),
            ("소유권은 무엇인가", &["소유", "소유권", "유권"]),
            ("러스트에 대해", &["러스", "러스트", "스트"]),
            ("2026年 予算", &["2026", "予算"]),
        ] {
            assert_eq!(query_terms(query), expected, "{query}");
        }
        // Width and the optional final long mark do not change the word.
        for spelling in ["サーバー", "サーバ", "ｻｰﾊﾞｰ"] {
            assert_eq!(query_terms(spelling), query_terms("サーバ"), "{spelling}");
        }
        assert_eq!(query_terms("ＲＵＳＴ"), ["rust"]);
        // A year is no product name, so a page without it is not off topic.
        let terms = query_terms("2026年 予算");
        assert!(relevance("https://a.test/p", "予算", "予算", &terms) > 0.4);
    }

    #[test]
    fn regression_everyday_words_do_not_name_sites() {
        for query in [
            "claude monet paintings",
            "claude debussy clair de lune",
            "pinstripes suit",
            "方法令和",
            "法令遵守 研修",
            "monty python sketches",
            "rust remover for metal",
            "tokio hotel songs",
            "cinnamon bun recipe",
            "astro horoscope",
            "giant pandas at the zoo",
            "ruby ring",
            "ipa beer",
        ] {
            assert_eq!(canonical_host_for_query(query), None, "{query}");
        }
        for (query, host) in [
            ("claude api docs", "docs.claude.com"),
            ("Claude 料金", "claude.com"),
            ("stripe webhooks", "docs.stripe.com"),
            ("duckdb sql", "duckdb.org"),
            ("polars dataframe", "docs.pola.rs"),
            ("bun install", "bun.com"),
            ("astro docs", "docs.astro.build"),
            ("pandas dataframe", "pandas.pydata.org"),
            ("ruby docs", "docs.ruby-lang.org"),
            ("ipa 試験", "ipa.go.jp"),
            ("法令検索", "elaws.e-gov.go.jp"),
            ("python snakecase naming", "docs.python.org"),
            ("django movie app tutorial", "docs.djangoproject.com"),
            ("rust metal shader", "doc.rust-lang.org"),
            ("気象庁の天気予報", "jma.go.jp"),
            ("kubernetes入門", "kubernetes.io"),
        ] {
            assert_eq!(canonical_host_for_query(query), Some(host), "{query}");
        }
    }

    #[test]
    fn regression_formulas_and_maps_are_not_official_site_queries() {
        for query in ["解の公式", "三角関数 公式", "非公式 wiki", "世界地図"] {
            assert!(!official_intent(&query.to_lowercase()), "{query}");
        }
        for query in ["ソニー 公式", "気象庁の公式サイト", "acme official"] {
            assert!(official_intent(query), "{query}");
        }
        assert!(query_terms("三角関数 公式").contains(&"公式".to_string()));
        assert!(query_terms("世界地図").contains(&"世界地図".to_string()));
        assert!(query_terms("不正アクセス").contains(&"不正アクセス".to_string()));
    }

    #[test]
    fn regression_planck_is_not_a_pricing_plan() {
        for query in ["プランク定数", "プランクトン 種類", "プラント 設計"] {
            assert!(!is_pricing_query(query), "{query}");
            assert!(!official_intent(query), "{query}");
        }
        for query in ["supabase プラン", "料金プラン", "プランの比較"] {
            assert!(is_pricing_query(query), "{query}");
            assert!(official_intent(query), "{query}");
        }
    }

    #[test]
    fn regression_short_path_segments_need_a_locale_context() {
        for url in [
            "https://company.test/it/guide",
            "https://api.test/id/123",
            "https://shop.test/no/returns",
            "https://school.test/cs/courses",
            "https://cs.stanford.edu/people",
            "https://a.test/no-js/page",
            "https://a.test/id-card/apply",
        ] {
            assert_eq!(page_language(url), None, "{url}");
            assert_eq!(page_language_adjustment("setup guide", url), 0.0, "{url}");
        }
        for (url, language) in [
            ("https://a.test/ja-jp/guide", "ja"),
            ("https://a.test/en-us/guide", "en"),
            ("https://a.test/it-it/guida", "it"),
            ("https://a.test/zh-hans/x", "zh"),
            ("https://a.test/es-419/x", "es"),
            ("https://a.test/ja/guide", "ja"),
            ("https://kubernetes.io/it/docs/", "it"),
            ("https://kubernetes.io/id/docs/", "id"),
        ] {
            assert_eq!(page_language(url), Some(language), "{url}");
        }
    }

    #[test]
    fn regression_kanji_queries_keep_japanese_wikipedia() {
        let ja = "https://ja.wikipedia.org/wiki/%E6%B2%88%E6%B2%A1%E8%88%B9";
        assert_eq!(wikipedia_language_penalty("沈没船 引揚", ja), 0.0);
    }

    fn analyzed<'a>(query: &'a str, analysis: &'a QueryUnderstanding) -> RankingSignals<'a> {
        RankingSignals::new(query, Some(analysis))
    }

    #[test]
    fn rare_terms_weigh_more_than_terms_every_page_has() {
        let query = "rust tokio";
        let analysis = QueryUnderstanding::analyze(query);
        let terms = query_terms(query);
        let mut pool: Vec<SearchResult> = (0..9)
            .map(|n| SearchResult::new(format!("https://a.test/{n}"), "rust page"))
            .collect();
        pool.push(SearchResult::new("https://a.test/t", "tokio"));
        let pool: Vec<PreparedText> = pool
            .iter()
            .map(|result| PreparedText::new(&result.url, &result.title, &result.content))
            .collect();

        let mut signals = analyzed(query, &analysis);
        signals.weigh_terms(&terms, pool.iter());
        assert!(signals.weight(1) > signals.weight(0));
        assert!(
            signals
                .weights
                .iter()
                .all(|weight| (0.5..=1.0).contains(weight))
        );
        let score = |title: &str| {
            let text = PreparedText::new("https://b.test/p", title, "");
            prepared_relevance(
                "https://b.test/p",
                &text,
                &terms,
                false,
                &signals,
                text.proximity(&terms, &signals).0,
            )
        };
        assert!(score("tokio guide") > score("rust guide"));

        // Too few pages, no terms and unanalyzed queries keep equal weights.
        let mut small = analyzed(query, &analysis);
        small.weigh_terms(&terms, pool[..3].iter());
        assert!(small.weights.is_empty());
        small.weigh_terms(&[], pool.iter());
        assert!(small.weights.is_empty());
        let mut plain = RankingSignals::default();
        plain.weigh_terms(&terms, pool.iter());
        assert!(plain.weights.is_empty());
        // A term on every page or on none stays finite.
        let mut extreme = analyzed(query, &analysis);
        extreme.weigh_terms(&["page".into(), "absent".into()], pool[..9].iter());
        assert!(extreme.weights.iter().all(|weight| weight.is_finite()));
    }

    #[test]
    fn proximity_prefers_phrases_and_is_bounded() {
        let signals = RankingSignals::default();
        let terms = query_terms("borrow checker");
        let near = |text: &str| proximity(text, &terms, &signals);
        let phrase = near("the borrow checker explained");
        let apart = near("borrow a book and ask the checker at the desk");
        assert_eq!(phrase, 1.0);
        assert!(apart > 0.0 && apart < 0.5, "{apart}");
        // The closest pair counts, wherever the first mention is.
        assert_eq!(near("borrow. a long digression. borrow checker"), 1.0);
        assert_eq!(near("only borrow"), 0.0);
        assert_eq!(near(""), 0.0);
        assert_eq!(proximity("anything", &[], &signals), 0.0);
        let repeated = "borrow checker ".repeat(500);
        assert_eq!(near(&repeated), 1.0);
    }

    #[test]
    fn an_exact_title_beats_a_longer_one_with_the_same_words() {
        let query = "alan turing biography";
        let analysis = QueryUnderstanding::analyze(query);
        let terms = query_terms(query);
        let signals = analyzed(query, &analysis);
        let score = |title: &str| {
            let text = PreparedText::new("https://a.test/p", title, "");
            prepared_relevance(
                "https://a.test/p",
                &text,
                &terms,
                false,
                &signals,
                text.proximity(&terms, &signals).0,
            )
        };
        assert!(score("Alan Turing") > score("Alan Turing Memorial Garden"));
        assert_eq!(title_precision("alan turing", &terms), 1.0);
        assert_eq!(title_precision("", &terms), 0.0);
        assert!(score("Alan Turing biography") <= 1.0);
    }

    #[test]
    fn engine_agreement_does_not_grow_quadratically() {
        assert_eq!(fused_position(&[]), 0.0);
        assert_eq!(fused_position(&[1.5]), 1.5);
        assert_eq!(fused_position(&[1.0, 1.0]), 4.0);
        assert_eq!(fused_position(&[1.0, 0.5]), 3.0);
        let mut previous = 0.0;
        for engines in 1..=12 {
            let score = fused_position(&vec![1.0; engines]);
            assert!(score > previous, "another engine never lowers the score");
            assert!(score <= 3.0 * engines as f64);
            previous = score;
        }
        for broken in [f64::NAN, f64::INFINITY, -1.0, 0.0] {
            assert_eq!(fused_position(&[1.0, broken]), 1.0, "{broken}");
        }
    }

    #[test]
    fn japanese_weather_and_stock_queries_prefer_primary_portals_over_noise_and_wiki() {
        let yahoo_weather = authority_total(
            "東京 天気",
            "https://weather.yahoo.co.jp/weather/jp/13/4410.html",
            "東京都の天気 - Yahoo!天気・災害",
            &["mwmbl"],
        );
        let overseas_noise = authority_total(
            "東京 天気",
            "https://spaceref.com/ja/weather/tokyo",
            "東京 天気",
            &["mwmbl"],
        );
        let wiki_tokyo = authority_total(
            "大阪 天気予報",
            "https://ja.wikipedia.org/wiki/大阪",
            "大阪 - Wikipedia",
            &["wikipedia"],
        );
        let tenki_osaka = authority_total(
            "大阪 天気予報",
            "https://tenki.jp/forecast/6/30/",
            "大阪府の天気予報",
            &["mwmbl"],
        );
        assert!(yahoo_weather > overseas_noise);
        assert!(tenki_osaka > wiki_tokyo);

        let yahoo_finance = authority_total(
            "任天堂 株価",
            "https://finance.yahoo.co.jp/quote/7974.T",
            "任天堂(株)【7974】：株価",
            &["mwmbl"],
        );
        let wiki_nintendo = authority_total(
            "任天堂 株価",
            "https://ja.wikipedia.org/wiki/任天堂",
            "任天堂 - Wikipedia",
            &["wikipedia"],
        );
        assert!(yahoo_finance > wiki_nintendo);

        // Explicit encyclopedia/definition queries are never penalized.
        assert_eq!(
            live_utility_authority_adjustment(
                "天気 wikipedia",
                "https://ja.wikipedia.org/wiki/天気"
            ),
            0.0
        );
        assert_eq!(
            live_utility_authority_adjustment("株価 とは", "https://ja.wikipedia.org/wiki/株価"),
            0.0
        );
    }

    #[test]
    fn public_institution_and_raw_document_ranking_is_general_and_bounded() {
        // Unrequested PDFs and raw bitstreams are demoted; explicit PDF queries are untouched.
        assert!(
            unrequested_raw_document_penalty(
                "hypertension guidelines",
                "https://iris.example.int/server/api/core/bitstreams/abc/content"
            ) < 0.0
        );
        assert!(
            unrequested_raw_document_penalty(
                "recall portal",
                "https://example.lg.jp/docs/file.pdf"
            ) < 0.0
        );
        assert_eq!(
            unrequested_raw_document_penalty(
                "recall portal pdf",
                "https://example.lg.jp/docs/file.pdf"
            ),
            0.0
        );

        // HTTPS central government HTML outranks plain HTTP, municipal mirrors, and PR articles.
        let central = public_institution_adjustment(
            "統計 人口推計",
            "https://www.stat.go.jp/data/jinsui/",
            false,
        );
        let http_gov =
            public_institution_adjustment("リコール 情報", "http://recall.go.jp/", false);
        let municipal = public_institution_adjustment(
            "リコール 情報",
            "https://pref.example.lg.jp/recall.html",
            false,
        );
        let local_asked = public_institution_adjustment(
            "東京都 リコール 情報",
            "https://metro.tokyo.lg.jp/recall.html",
            false,
        );
        let pr_article = public_institution_adjustment(
            "年金 ネット",
            "https://gov-online.go.jp/article/201105/entry.html",
            false,
        );
        assert!(central > 0.0);
        assert!(http_gov < 0.0);
        assert!(municipal < 0.0);
        assert_eq!(local_asked, 0.0);
        assert!(pr_article < 0.0);

        // Compound multi-word project domain matching.
        let terms = vec![
            "model".to_string(),
            "context".to_string(),
            "protocol".to_string(),
        ];
        assert_eq!(
            project_domain_term("modelcontextprotocol.io", &terms),
            Some("modelcontextprotocol")
        );

        // Bare-URL title detection recovers relevance from snippets without matching normal titles.
        assert!(is_bare_url_title(
            "https://www.recall.caa.go.jp/result?category=6",
            "recall.caa.go.jp/result"
        ));
        assert!(!is_bare_url_title(
            "https://www.recall.caa.go.jp/result",
            "消費者庁 リコール情報サイト"
        ));

        // Help desk articles, kids portals, and unrequested acronym Wikipedia slugs are demoted.
        let help_score = analyzed_authority(
            "iso 8601 date time format",
            "https://help.iso.org/en/articles/376284-iso-8601",
        );
        let wiki_iso = analyzed_authority(
            "iso 8601 date time format",
            "https://en.wikipedia.org/wiki/ISO_8601",
        );
        assert!(wiki_iso > help_score);

        let jwst_redirect = analyzed_authority(
            "james webb space telescope",
            "https://en.wikipedia.org/wiki/JWST",
        );
        let nasa_webb = analyzed_authority(
            "james webb space telescope",
            "https://science.nasa.gov/mission/webb",
        );
        assert!(nasa_webb > jwst_redirect);

        // Only bare developer TLDs skip www probing; .com/.org/.gov/.jp still probe.
        for bare in [
            "kubernetes.io",
            "redis.io",
            "go.dev",
            "tokio.rs",
            "bun.sh",
            "deno.land",
        ] {
            assert!(is_known_bare_canonical_host(bare), "{bare}");
        }
        for needs_probe in [
            "cloudflare.com",
            "docker.com",
            "elastic.co",
            "php.net",
            "python.org",
            "nasa.gov",
            "who.int",
            "e-gov.go.jp",
        ] {
            assert!(!is_known_bare_canonical_host(needs_probe), "{needs_probe}");
        }

        // Exact Wikipedia subject check accepts the subject article and rejects sub-articles.
        assert!(is_exact_wikipedia_subject_url(
            "源氏物語 wikipedia",
            "https://ja.wikipedia.org/wiki/%E6%BA%90%E6%B0%8F%E7%89%A9%E8%AA%9E"
        ));
        assert!(!is_exact_wikipedia_subject_url(
            "源氏物語 wikipedia",
            "https://ja.wikipedia.org/wiki/%E6%BA%90%E6%B0%8F%E7%89%A9%E8%AA%9E%E3%81%AE%E7%99%BB%E5%A0%B4%E4%BA%BA%E7%89%A9"
        ));
        assert!(!is_exact_wikipedia_subject_url(
            "源氏物語 wikipedia",
            "https://evil.example/wiki/%E6%BA%90%E6%B0%8F%E7%89%A9%E8%AA%9E"
        ));

        // Explicit platform queries prioritize github/npm/crates over generic project docs.
        assert!(
            analyzed_authority("tokio-rs tokio github", "https://github.com/tokio-rs/tokio")
                > analyzed_authority(
                    "tokio-rs tokio github",
                    "https://tokio.rs/tokio/tutorial/hello-tokio"
                )
        );
        assert!(
            analyzed_authority("npm react package", "https://www.npmjs.com/package/react")
                > analyzed_authority("npm react package", "https://react.dev/reference/react")
        );
        assert!(
            analyzed_authority("adam optimizer arxiv", "https://arxiv.org/abs/1412.6980")
                > analyzed_authority("adam optimizer arxiv", "https://arxiv.org/pdf/2612.17227")
        );
        assert!(
            analyzed_authority(
                "model context protocol specification",
                "https://modelcontextprotocol.io/specification/latest"
            ) > analyzed_authority(
                "model context protocol specification",
                "https://raw.githubusercontent.com/modelcontextprotocol/modelcontextprotocol/main/docs/specification/2026-07-28/index.mdx"
            )
        );
        assert!(
            analyzed_authority(
                "terraform s3 backend",
                "https://developer.hashicorp.com/terraform/language/backend/s3"
            ) > analyzed_authority(
                "terraform s3 backend",
                "https://developer.hashicorp.com/terraform/cdktf/concepts/remote-backends"
            )
        );
        // Page-role demotions and web-hygiene rules take effect even on canonical hosts.
        assert!(
            analyzed_authority(
                "mdn fetch api",
                "https://developer.mozilla.org/en-US/docs/Web/API/Fetch_API"
            ) > analyzed_authority(
                "mdn fetch api",
                "https://developer.mozilla.org/en-US/docs/Web/API/Window/fetch"
            )
        );
        assert!(
            analyzed_authority(
                "kubernetes サービス 概念",
                "https://kubernetes.io/ja/docs/concepts/services-networking/"
            ) > analyzed_authority(
                "kubernetes サービス 概念",
                "https://kubernetes.io/ja/docs/tutorials/services/"
            )
        );
        assert!(
            analyzed_authority(
                "python re module regular expressions",
                "https://docs.python.org/3/library/re.html"
            ) > analyzed_authority(
                "python re module regular expressions",
                "https://docs.python.org/3/howto/regex.html"
            )
        );
        assert!(
            analyzed_authority("docker hub 公式", "https://hub.docker.com/")
                > analyzed_authority("docker hub 公式", "https://hub.docker.com/llms.txt")
        );
        assert!(
            analyzed_authority("Cloudflare 料金", "https://www.cloudflare.com/plans")
                > analyzed_authority(
                    "Cloudflare 料金",
                    "https://www.cloudflare.com/ja-jp/plans/faq"
                )
        );
        assert!(
            analyzed_authority(
                "scipy optimize minimize",
                "https://docs.scipy.org/doc/scipy/reference/generated/scipy.optimize.minimize.html"
            ) > analyzed_authority(
                "scipy optimize minimize",
                "https://docs.scipy.org/doc/scipy/reference/reference/optimize.html"
            )
        );
        assert!(
            analyzed_authority(
                "elixir genserver docs",
                "https://hexdocs.pm/elixir/GenServer.html"
            ) > analyzed_authority(
                "elixir genserver docs",
                "https://hexdocs.pm/elixir/master/GenServer.html"
            )
        );
        assert_eq!(
            archived_doc_version("postgresql.jp", "/document/pg953doc"),
            Some("pg953doc")
        );
        assert_eq!(
            archived_doc_version("scikit-learn.org", "/1.0/modules/cross_validation.html"),
            Some("1.0")
        );
        assert_eq!(
            archived_doc_version("docs.pytorch.org", "/docs/2.0/data.html"),
            Some("2.0")
        );
        assert!(
            analyzed_authority(
                "pytorch dataloader documentation",
                "https://docs.pytorch.org/docs/stable/data.html"
            ) > analyzed_authority(
                "pytorch dataloader documentation",
                "https://docs.pytorch.org/docs/main/utils/data.html"
            )
        );
        assert!(
            analyzed_authority(
                "pytorch dataloader documentation",
                "https://docs.pytorch.org/docs/stable/data.html"
            ) > analyzed_authority(
                "pytorch dataloader documentation",
                "https://docs.pytorch.org/cppdocs/api/data/dataloader.html"
            )
        );
        // Post-audit regressions: docs/OS repo queries, unrelated packages, Docker /_/, pg953doc.
        assert!(
            (analyzed_authority(
                "github actions documentation",
                "https://docs.github.com/en/actions"
            ) - 1.0)
                .abs()
                < 1e-9
        );
        assert!(
            analyzed_authority("github rest api docs", "https://docs.github.com/en/rest") > 0.7
        );
        assert!(analyzed_authority("github cli manual", "https://cli.github.com/manual/") > 0.7);
        assert!(
            (analyzed_authority(
                "postgresql apt repository",
                "https://www.postgresql.org/download/linux/debian/"
            ) - 1.0)
                .abs()
                < 1e-9
        );
        assert!(
            analyzed_authority(
                "npm react package",
                "https://www.npmjs.com/package/left-pad"
            ) < 0.9
        );
        assert!(
            analyzed_authority(
                "rust crate visibility pub(crate)",
                "https://crates.io/crates/unrelated"
            ) < 0.9
        );
        assert!(
            (analyzed_authority("nginx docker image", "https://hub.docker.com/_/nginx")
                - analyzed_authority("nginx docker image", "https://hub.docker.com/r/nginx"))
            .abs()
                < 1e-9
        );
        assert!(
            analyzed_authority(
                "postgresql 9.5.3 docs",
                "https://postgresql.jp/document/pg953doc"
            ) > analyzed_authority("postgresql docs", "https://postgresql.jp/document/pg953doc")
        );
        // v10 authority demotions: word-bounded Docker AI, Laravel side docs, bare Wikipedia,
        // docs.rs crate ambiguity, unrelated generated API symbols, and editorial blog posts.
        assert!(
            analyzed_authority(
                "docker container networking",
                "https://docs.docker.com/network/"
            ) > analyzed_authority(
                "docker container networking",
                "https://docs.docker.com/ai/mcp-catalog/"
            )
        );
        assert!(
            analyzed_authority(
                "docker ai mcp server",
                "https://docs.docker.com/ai/mcp-catalog/"
            ) > analyzed_authority(
                "docker container networking",
                "https://docs.docker.com/ai/mcp-catalog/"
            )
        );
        assert!(
            analyzed_authority("docker agents", "https://docs.docker.com/ai/cagent/")
                > analyzed_authority(
                    "docker container networking",
                    "https://docs.docker.com/ai/cagent/"
                )
        );
        assert!(
            analyzed_authority("laravel eloquent", "https://laravel.com/docs/11.x/eloquent")
                > analyzed_authority("laravel eloquent", "https://laravel.com/cloud/docs/deploy")
        );
        assert!(
            analyzed_authority(
                "laravel cloud deploy",
                "https://laravel.com/cloud/docs/deploy"
            ) > analyzed_authority("laravel eloquent", "https://laravel.com/cloud/docs/deploy")
        );
        assert!(
            analyzed_authority("rust wikipedia", "https://en.wikipedia.org/wiki/Rust")
                > analyzed_authority("rust wikipedia", "https://en.wikipedia.org/")
        );
        assert!(
            analyzed_authority(
                "量子力学 ウィキペディア",
                "https://ja.wikipedia.org/wiki/量子力学"
            ) > analyzed_authority("量子力学 ウィキペディア", "https://ja.wikipedia.org/")
        );
        assert!(
            analyzed_authority("wikipedia", "https://en.wikipedia.org/")
                > analyzed_authority("rust wikipedia", "https://en.wikipedia.org/")
        );
        for (home_q, url, topic_q) in [
            (
                "wikipedia official site",
                "https://en.wikipedia.org/",
                "rust wikipedia",
            ),
            (
                "wikipedia homepage",
                "https://en.wikipedia.org/",
                "rust wikipedia",
            ),
            (
                "ウィキペディア 公式",
                "https://ja.wikipedia.org/",
                "量子力学 ウィキペディア",
            ),
            (
                "ウィキペディア日本語版",
                "https://ja.wikipedia.org/",
                "量子力学 ウィキペディア",
            ),
            ("维基百科", "https://zh.wikipedia.org/", "量子力学 维基百科"),
        ] {
            assert!(
                analyzed_authority(home_q, url) > analyzed_authority(topic_q, url),
                "{home_q}"
            );
        }
        assert!(
            analyzed_authority("rust serde crate", "https://crates.io/crates/serde")
                > analyzed_authority("rust serde crate", "https://docs.rs/serde/latest/serde/")
        );
        assert!(
            analyzed_authority(
                "tokio crate api docs",
                "https://docs.rs/tokio/latest/tokio/"
            ) > analyzed_authority("tokio crate", "https://docs.rs/tokio/latest/tokio/")
        );
        assert!(
            analyzed_authority("axum rust crate docs", "https://docs.rs/axum/latest/axum/")
                > analyzed_authority("axum rust crate", "https://docs.rs/axum/latest/axum/")
        );
        assert!(analyzed_authority("axum rust crate docs", "https://crates.io/crates/axum") < 1.0);
        assert!(
            analyzed_authority(
                "scikit-learn cross validation",
                "https://scikit-learn.org/stable/modules/cross_validation.html"
            ) > analyzed_authority(
                "scikit-learn cross validation",
                "https://scikit-learn.org/stable/modules/generated/sklearn.model_selection.GridSearchCV.html"
            )
        );
        assert!(
            analyzed_authority(
                "scikit-learn grid search cv",
                "https://scikit-learn.org/stable/modules/generated/sklearn.model_selection.GridSearchCV.html"
            ) > analyzed_authority(
                "scikit-learn cross validation",
                "https://scikit-learn.org/stable/modules/generated/sklearn.model_selection.GridSearchCV.html"
            )
        );
        assert!(
            analyzed_authority("gcp cloud run docs", "https://cloud.google.com/run/docs")
                > analyzed_authority(
                    "gcp cloud run docs",
                    "https://cloud.google.com/blog/products/serverless/cloud-run"
                )
        );
        assert!(
            analyzed_authority(
                "wordpress rest api posts documentation",
                "https://developer.wordpress.org/rest-api/reference/posts/"
            ) >= analyzed_authority(
                "wordpress rest api posts documentation",
                "https://developer.wordpress.org/rest-api/reference/pages/"
            )
        );
        assert!(
            analyzed_authority(
                "gcp cloud run docs 블로그",
                "https://cloud.google.com/blog/products/serverless/cloud-run"
            ) > analyzed_authority(
                "gcp cloud run docs",
                "https://cloud.google.com/blog/products/serverless/cloud-run"
            )
        );
    }

    #[test]
    fn official_authority_floor_skips_unrequested_subpages_and_etax() {
        let esa_q = AuthorityQuery::new("european space agency official site");
        let esa_root = SearchResult::new("https://www.esa.int/", "ESA");
        let esa_art = SearchResult::new(
            "https://esa.int/articles/news-media/about-the-european-space-agency",
            "About ESA",
        );
        assert_eq!(official_authority_floor(&esa_q, &esa_root, 0.8), Some(0.95));
        assert_eq!(official_authority_floor(&esa_q, &esa_art, 0.8), None);
        assert!(
            authority_total(
                "european space agency official site",
                &esa_root.url,
                "European Space Agency",
                &["keenable"]
            ) > authority_total(
                "european space agency official site",
                &esa_art.url,
                "About the European Space Agency",
                &["keenable"]
            )
        );

        let nta_q = AuthorityQuery::new("国税庁 確定申告");
        let nta_main = SearchResult::new(
            "https://www.nta.go.jp/taxes/shiraberu/shinkoku/kakutei.htm",
            "確定申告",
        );
        let nta_etax = SearchResult::new("https://e-tax.nta.go.jp/kojin.html", "e-Tax 確定申告");
        assert_eq!(official_authority_floor(&nta_q, &nta_main, 0.8), Some(0.95));
        assert_eq!(official_authority_floor(&nta_q, &nta_etax, 0.8), None);
        assert!(
            authority_total("国税庁 確定申告", &nta_main.url, "確定申告", &["keenable"])
                > authority_total(
                    "国税庁 確定申告",
                    &nta_etax.url,
                    "e-Tax 確定申告",
                    &["keenable"]
                )
        );

        let mut official_art = esa_art.clone();
        official_art.engines = vec!["official site".into()];
        assert_eq!(official_authority_floor(&esa_q, &official_art, 0.8), None);
        let mut official_etax = nta_etax.clone();
        official_etax.engines = vec!["official site".into()];
        assert_eq!(official_authority_floor(&nta_q, &official_etax, 0.8), None);

        let etax_q = AuthorityQuery::new("国税庁 e-tax 確定申告");
        assert_eq!(
            official_authority_floor(&etax_q, &nta_etax, 0.8),
            Some(0.95)
        );
    }

    #[test]
    fn simple_wikipedia_mdn_css_resources_and_ja_prose_language_behave_cleanly() {
        assert!(
            analyzed_authority(
                "tcp ip wikipedia",
                "https://en.wikipedia.org/wiki/Internet_protocol_suite"
            ) > analyzed_authority(
                "tcp ip wikipedia",
                "https://simple.wikipedia.org/wiki/TCP/IP_model"
            )
        );
        assert!(
            analyzed_authority(
                "CSSでキーフレームを使ってアニメーションを作りたい",
                "https://developer.mozilla.org/en-US/docs/Web/CSS/Guides/Animations/Using"
            ) > analyzed_authority(
                "CSSでキーフレームを使ってアニメーションを作りたい",
                "https://developer.mozilla.org/ja/docs/Web/API/Animation"
            )
        );
        assert!(
            analyzed_authority(
                "CSSでキーフレームを使ってアニメーションを作りたい",
                "https://developer.mozilla.org/en-US/docs/Web/CSS/Guides/Animations/Using"
            ) > analyzed_authority(
                "CSSでキーフレームを使ってアニメーションを作りたい",
                "https://note.com/example/n/n123456"
            )
        );
        assert!(
            analyzed_authority(
                "二つのDockerイメージの脆弱性を見比べたい",
                "https://docs.docker.com/reference/cli/docker/scout/compare/"
            ) > analyzed_authority(
                "二つのDockerイメージの脆弱性を見比べたい",
                "https://www.docker.com/ja-jp/resources/scout-cheat-sheet"
            )
        );
        assert_eq!(
            page_language_adjustment(
                "Git ブランチ リベース ドキュメント",
                "https://git-scm.com/book/ja/v2/ch00"
            ),
            0.58
        );
        // Long Japanese technical prose caps locale lift inside full scoring so
        // an unrelated /ja/ page does not overpower consensus on the exact doc page.
        let opts = RankingOptions {
            relevance: 4.0,
            authority: 8.0,
            consensus: 0.5,
            text_match: 0.0,
        };
        let q_text = "Kubernetesクラスタを簡単に立ち上げる公式の構築ツールの概要";
        let understanding = QueryUnderstanding::analyze(q_text);
        let terms = query_terms(q_text);
        let signals = RankingSignals::new(q_text, Some(&understanding));
        let mut wrong_ja = SearchResult::new(
            "https://kubernetes.io/ja/docs/setup/best-practices/cluster-large/",
            "大規模クラスタ",
        );
        wrong_ja.engines = vec!["doc catalog".into()];
        let (_, ja_score, _) =
            score_candidate(&wrong_ja, 0.82, &terms, &opts, &signals, Utc::now());
        assert!(
            ja_score.language == 0.0,
            "expected zeroed prose locale lift, got {}",
            ja_score.language
        );
        // Synthetic cross-lingual terms absent from the user query must not
        // trigger language_subject_mismatch on official docs (e.g. async vs asyncio).
        let py_q = "Pythonの非同期処理で、時間切れや取り消しのときに出る例外の一覧";
        let py_u = QueryUnderstanding::analyze(py_q);
        let py_signals = RankingSignals::new(py_q, Some(&py_u));
        let synthetic_terms = vec!["python".to_string(), "async".to_string()];
        let mut py_doc = SearchResult::new(
            "https://docs.python.org/3/library/asyncio-exceptions.html",
            "Exceptions — Python documentation",
        );
        py_doc.engines = vec!["doc catalog".into(), "keenable".into()];
        let (_, py_score, _) = score_candidate(
            &py_doc,
            1.0,
            &synthetic_terms,
            &opts,
            &py_signals,
            Utc::now(),
        );
        assert!(
            py_score.authority >= 3.5,
            "synthetic alias must not penalize official doc, got authority={}",
            py_score.authority
        );
    }
}
