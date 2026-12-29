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
    let spelled_out = match term {
        ".net" => "dotnet",
        "c++" => "cpp",
        "c#" => "csharp",
        "f#" => "fsharp",
        _ => return ranges,
    };
    if ranges.is_empty() {
        ranges = word_ranges(text, spelled_out, &[""], limit);
    }
    ranges
}

pub(crate) fn matches_term(text: &str, term: &str) -> bool {
    !term_ranges(text, term, 1).is_empty()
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
    let heading_coverage = coverage(&hit_heading);
    // The snippet is what the agent actually reads. A page whose text talks
    // about the query is a better answer than a page that only mentions it in
    // the URL, so blend the body coverage in at a lower weight.
    let body_coverage = coverage(&hit_body);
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
        score.agreement =
            consensus_weight * consensus(result.engines.len()) * normalized_rrf(&result.positions);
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
        let authority = signals.authority.get_or_init(|| AuthorityQuery::new(query));
        let mut raw = if let Some(intent) = &signals.page_intent {
            intent.adjust_authority(
                result,
                terms,
                authority,
                authority.score(&result.url, canonical_matches),
            )
        } else {
            // Unanalyzed ranking preserves the original host set for offline replay.
            authority.score(&result.url, |host, domain| {
                domain != "postgresql.jp" && exact_site_matches(host, domain)
            })
        };
        // Apply the page-type demotion before the resolver floor: a resolver
        // URL is the page the query named, so it keeps the full canonical lift.
        raw += glossary_stub_penalty(&signals.lower, &result.url);
        raw += mdn_off_topic_penalty(&signals.lower, &result.url)
            + tag_archive_penalty(&signals.lower, &result.url)
            + generic_wikipedia_penalty(&signals.lower, &result.url, &result.title)
            + live_utility_authority_adjustment(&authority.lower, &result.url);
        if let Some(floor) = official_authority_floor(authority, result, rel) {
            raw = raw.max(floor);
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
    "意味",
    "用語",
    "定義",
    "とは",
    "용어",
    "정의",
];

struct PageIntent {
    homepage: bool,
    repository: bool,
    issue: bool,
    discussion: bool,
    paper: bool,
    list: bool,
    faq: bool,
    c_api: bool,
    tutorial: bool,
}

impl PageIntent {
    fn new(lower: &str) -> Self {
        let asks = |terms: &[&str]| terms.iter().any(|term| contains_concept(lower, term));
        Self {
            homepage: explicit_site_query(lower)
                && !asks_for_docs(lower)
                && !asks(&[
                    "pricing",
                    "price",
                    "fee",
                    "download",
                    "login",
                    "料金",
                    "価格",
                    "アクセス",
                    "入試",
                    "採用",
                    "ダウンロード",
                    "地図",
                    "営業時間",
                    "時刻表",
                ]),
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
    ) -> f64 {
        let url = &result.url;
        let path = url
            .split(['?', '#'])
            .next()
            .unwrap_or_default()
            .split_once("://")
            .and_then(|(_, rest)| rest.find('/').map(|start| &rest[start..]))
            .unwrap_or("");
        let host = host_of_cow(url).unwrap_or_default();
        let decoded = percent_encoding::percent_decode_str(path).decode_utf8_lossy();
        let normalized = super::lower_cow(&decoded);
        let mut segments = normalized.trim_matches('/').split('/');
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
                None if (owner_match || repo_match) && !is_mirror_owner => return 1.0,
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
            return 1.0;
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
        if noisy {
            if !self.discussion {
                raw -= 0.12;
            }
        } else if query.named.is_none()
            && host != "github.com"
            && (host.starts_with("docs.")
                || host.starts_with("doc.")
                || normalized.split('/').any(|s| {
                    matches!(s, "docs" | "doc" | "api" | "reference" | "manual" | "guide")
                }))
            && !normalized
                .split('/')
                .any(|s| matches!(s, "blog" | "posts" | "news"))
            && path_aligned(&normalized, terms)
        {
            raw += 0.03;
        }

        if domain_matches(&host, "wikipedia.org") {
            if query.official && explicit_site_query(&query.lower) {
                raw -= 0.12;
            }
            if (path.starts_with("/wiki/List_of_") || result.title.starts_with("List of "))
                && !self.list
            {
                raw -= 0.1;
            }
        } else if query.official && self.homepage {
            if is_sub_site_host(&host) {
                raw -= 0.08;
            } else {
                match effective_path_depth(&normalized) {
                    // Avoid lifting non-matching hosts.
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

fn is_sub_site_host(host: &str) -> bool {
    const TWO_PART_SUFFIXES: &[&str] = &[
        ".ac.jp", ".co.jp", ".go.jp", ".or.jp", ".ne.jp", ".ed.jp", ".lg.jp", ".ac.uk", ".co.uk",
        ".gov.uk", ".org.uk", ".ac.kr", ".co.kr", ".go.kr", ".or.kr", ".com.cn", ".edu.cn",
        ".gov.cn", ".com.au", ".edu.au", ".gov.au",
    ];
    let host = host.trim_end_matches('.');
    let host = host.strip_prefix("www.").unwrap_or(host);
    // A department like cs.stanford.edu is not a Czech edition.
    let host = match host.split_once('.') {
        Some((label, _)) if !AMBIGUOUS_LANGUAGES.contains(&label) => without_locale(host),
        _ => host,
    };
    let two_part = TWO_PART_SUFFIXES
        .iter()
        .any(|suffix| host.ends_with(suffix));
    host.split('.').count() > 2 + usize::from(two_part)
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
    let official = result
        .engines
        .iter()
        .any(|engine| engine == "official site");
    if official {
        return Some(0.96);
    }
    let public = rel > 0.0
        && host_of_cow(&result.url).is_some_and(|host| {
            [".go.jp", ".gov", ".lg.jp"]
                .iter()
                .any(|suffix| host.ends_with(suffix))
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

/// Demotes Wikipedia articles that mention none of the Latin subject words of
/// the query (generic topic hits, not the named product).
fn generic_wikipedia_penalty(lower: &str, url: &str, title: &str) -> f64 {
    if !host_of_cow(url).is_some_and(|host| host.ends_with(".wikipedia.org")) {
        return 0.0;
    }
    if lower.contains("wikipedia") || ascii_words(lower).any(|word| word == "wiki") {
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
}
