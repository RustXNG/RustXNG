//! Multi-source comparison and deterministic contradiction detection.
//!
//! Sentences ("claims") that share strong topic/entity overlap (stop words
//! excluded) are grouped into topics. Conflicts are only flagged between
//! claims from different independence clusters, so self-contrast inside one
//! source never produces a conflict.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::OnceLock;

use regex::Regex;
use rmcp::schemars::{self, JsonSchema};
use serde::{Deserialize, Serialize};

use crate::evidence::{
    EvidenceParagraph, IndependenceReport, SourceDocument, UnionFind, bounded_documents,
    content_terms, split_sentences,
};

/// How much independent agreement a topic has.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConsensusLevel {
    StrongConsensus,
    PartialAgreement,
    SingleSource,
    Conflicting,
}

/// The kind of deterministic contradiction found between two claims.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConflictKind {
    NumericDiscrepancy,
    DateDiscrepancy,
    PolarityConflict,
}

/// One claim sentence with its provenance.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, JsonSchema)]
pub struct ClaimExcerpt {
    pub source_id: String,
    pub source_url: String,
    pub paragraph_id: String,
    pub text: String,
    pub char_start: usize,
    pub char_end: usize,
}

/// Claims from different sources that talk about the same topic.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, JsonSchema)]
pub struct TopicComparison {
    pub topic_terms: Vec<String>,
    pub supporting_sources: Vec<String>,
    pub independent_support_count: usize,
    pub excerpts: Vec<ClaimExcerpt>,
    pub consensus: ConsensusLevel,
}

/// A concrete contradiction between two independent sources.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, JsonSchema)]
pub struct EvidenceConflict {
    pub conflict_kind: ConflictKind,
    pub topic_terms: Vec<String>,
    pub claim_a: ClaimExcerpt,
    pub claim_b: ClaimExcerpt,
    pub summary: String,
}

/// Claims considered in total; pairwise comparison is quadratic in this.
const MAX_CLAIMS: usize = 400;
/// Minimum sentence length to count as a claim.
const MIN_CLAIM_CHARS: usize = 8;
/// Longer "sentences" are tables or unpunctuated dumps, not claims.
const MAX_CLAIM_CHARS: usize = 500;
/// Minimum shared content terms for two claims to share a topic.
const MIN_SHARED_TERMS: usize = 2;
/// Minimum Jaccard similarity as an exact fraction.
const TOPIC_JACCARD: (usize, usize) = (1, 5);
/// Excerpts kept per topic.
const MAX_EXCERPTS: usize = 6;
/// Conflicts kept per topic.
const MAX_TOPIC_CONFLICTS: usize = 50;
/// Topic terms kept per comparison.
const MAX_TOPIC_TERMS: usize = 8;

/// One sentence claim, with everything pairwise comparison needs.
struct Claim {
    excerpt: ClaimExcerpt,
    cluster: usize,
    terms: BTreeSet<String>,
    numbers: BTreeMap<String, BTreeSet<String>>,
    dates: BTreeMap<String, BTreeSet<String>>,
    polarity: Polarity,
}

fn intern_terms(claims: &[Claim]) -> Vec<Vec<u64>> {
    let mut ids = HashMap::new();
    claims
        .iter()
        .map(|claim| {
            // Claims and their distinct terms have stable iteration order.
            let mut term_ids: Vec<_> = claim
                .terms
                .iter()
                .map(|term| {
                    let next = ids.len() as u64;
                    *ids.entry(term.as_str()).or_insert(next)
                })
                .collect();
            term_ids.sort_unstable();
            term_ids
        })
        .collect()
}

fn shares_topic(a: &[u64], b: &[u64]) -> bool {
    if a.len().min(b.len()) < MIN_SHARED_TERMS {
        return false;
    }
    // shared / (total - shared) >= p / q iff shared * (p + q) >= total * p.
    let (p, q) = TOPIC_JACCARD;
    let required = MIN_SHARED_TERMS.max(((a.len() + b.len()) * p).div_ceil(p + q));
    let (mut i, mut j, mut shared) = (0, 0, 0);
    while shared + (a.len() - i).min(b.len() - j) >= required {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            std::cmp::Ordering::Equal => {
                shared += 1;
                if shared == required {
                    return true;
                }
                i += 1;
                j += 1;
            }
        }
    }
    false
}

/// Groups claims into topics across sources and detects deterministic
/// conflicts between claims from different independence clusters.
///
/// The claim budget is split evenly across sources, so one huge document
/// cannot crowd out the others.
pub fn compare_and_detect_conflicts(
    docs: &[SourceDocument],
    paragraphs: &[EvidenceParagraph],
    independence: &IndependenceReport,
) -> (Vec<TopicComparison>, Vec<EvidenceConflict>) {
    let mut cluster_of: HashMap<&str, usize> = HashMap::new();
    for cluster in &independence.clusters {
        for id in &cluster.member_source_ids {
            cluster_of.insert(id.as_str(), cluster.cluster_id);
        }
    }
    // Sources missing from the report get their own singleton cluster.
    let mut next_cluster = independence
        .clusters
        .iter()
        .map(|cluster| cluster.cluster_id.saturating_add(1))
        .max()
        .unwrap_or(0);
    for doc in bounded_documents(docs) {
        cluster_of.entry(doc.id.as_str()).or_insert_with(|| {
            let id = next_cluster;
            next_cluster = next_cluster.saturating_add(1);
            id
        });
    }

    let source_count = paragraphs
        .iter()
        .map(|paragraph| paragraph.source_id.as_str())
        .collect::<HashSet<_>>()
        .len();
    let claims_per_source = (MAX_CLAIMS / source_count.max(1)).max(1);
    let mut source_claims: HashMap<&str, HashSet<&str>> = HashMap::new();
    let mut claims: Vec<Claim> = Vec::new();
    'paragraphs: for paragraph in paragraphs {
        let cluster = cluster_of.get(paragraph.source_id.as_str()).copied();
        let seen = source_claims
            .entry(paragraph.source_id.as_str())
            .or_default();
        if seen.len() >= claims_per_source {
            continue;
        }
        for sentence in split_sentences(&paragraph.text) {
            let length = sentence.char_end - sentence.char_start;
            if !(MIN_CLAIM_CHARS..=MAX_CLAIM_CHARS).contains(&length) {
                continue;
            }
            let terms = content_terms(sentence.text);
            // Repeating a sentence adds no evidence but would use up the budget.
            if terms.len() < MIN_SHARED_TERMS || !seen.insert(sentence.text) {
                continue;
            }
            claims.push(Claim {
                excerpt: ClaimExcerpt {
                    source_id: paragraph.source_id.clone(),
                    source_url: paragraph.source_url.clone(),
                    paragraph_id: paragraph.paragraph_id.clone(),
                    text: sentence.text.to_string(),
                    char_start: paragraph.char_start + sentence.char_start,
                    char_end: paragraph.char_start + sentence.char_end,
                },
                cluster: cluster.unwrap_or(usize::MAX),
                numbers: numeric_mentions(sentence.text),
                dates: date_tokens(sentence.text),
                polarity: polarity(sentence.text, &terms),
                terms,
            });
            if claims.len() >= MAX_CLAIMS {
                break 'paragraphs;
            }
            if seen.len() >= claims_per_source {
                break;
            }
        }
    }

    // Topic grouping: union claims with strong term overlap.
    let term_ids = intern_terms(&claims);
    let mut uf = UnionFind::new(claims.len());
    for (i, left) in term_ids.iter().enumerate() {
        for (j, right) in term_ids.iter().enumerate().skip(i + 1) {
            if shares_topic(left, right) {
                uf.union(i, j);
            }
        }
    }
    let mut groups: HashMap<usize, Vec<usize>> = HashMap::new();
    for i in 0..claims.len() {
        groups.entry(uf.find(i)).or_default().push(i);
    }
    let mut ordered: Vec<Vec<usize>> = groups
        .into_values()
        .filter(|members| members.len() >= 2)
        .collect();
    ordered.sort_by_key(|members| members.iter().min().copied().unwrap_or(0));

    let mut comparisons = Vec::new();
    let mut conflicts = Vec::new();
    for members in ordered {
        // Deterministic claim order inside the topic.
        let mut members = members;
        members.sort_by(|&a, &b| {
            claims[a]
                .excerpt
                .source_id
                .cmp(&claims[b].excerpt.source_id)
                .then(
                    claims[a]
                        .excerpt
                        .char_start
                        .cmp(&claims[b].excerpt.char_start),
                )
        });

        // Topic terms: terms carried by at least two claims of the topic.
        let mut term_count: HashMap<&str, usize> = HashMap::new();
        for &i in &members {
            for term in &claims[i].terms {
                *term_count.entry(term.as_str()).or_insert(0) += 1;
            }
        }
        let mut topic_terms: Vec<String> = term_count
            .iter()
            .filter(|(_, count)| **count >= 2)
            .map(|(term, _)| (*term).to_string())
            .collect();
        topic_terms.sort();
        topic_terms.truncate(MAX_TOPIC_TERMS);

        let supporting_sources: Vec<String> = {
            let set: BTreeSet<&str> = members
                .iter()
                .map(|&i| claims[i].excerpt.source_id.as_str())
                .collect();
            set.into_iter().map(str::to_string).collect()
        };
        let independent_support_count: usize = {
            let set: BTreeSet<usize> = members.iter().map(|&i| claims[i].cluster).collect();
            set.len()
        };
        let excerpts: Vec<ClaimExcerpt> = members
            .iter()
            .take(MAX_EXCERPTS)
            .map(|&i| claims[i].excerpt.clone())
            .collect();

        // Conflicts only between claims from different clusters.
        let mut topic_conflicts = Vec::new();
        'pairs: for a in 0..members.len() {
            for b in (a + 1)..members.len() {
                let (ca, cb) = (&claims[members[a]], &claims[members[b]]);
                if ca.cluster == cb.cluster {
                    continue;
                }
                topic_conflicts.extend(pair_conflicts(ca, cb, &topic_terms));
                if topic_conflicts.len() >= MAX_TOPIC_CONFLICTS {
                    topic_conflicts.truncate(MAX_TOPIC_CONFLICTS);
                    break 'pairs;
                }
            }
        }
        let consensus = if !topic_conflicts.is_empty() {
            ConsensusLevel::Conflicting
        } else {
            match independent_support_count {
                count if count >= 3 => ConsensusLevel::StrongConsensus,
                2 => ConsensusLevel::PartialAgreement,
                _ => ConsensusLevel::SingleSource,
            }
        };
        conflicts.extend(topic_conflicts);
        comparisons.push(TopicComparison {
            topic_terms,
            supporting_sources,
            independent_support_count,
            excerpts,
            consensus,
        });
    }
    (comparisons, conflicts)
}

/// All deterministic conflicts between two cross-cluster claims.
fn pair_conflicts(a: &Claim, b: &Claim, topic_terms: &[String]) -> Vec<EvidenceConflict> {
    let mut out = Vec::new();
    let label = topic_terms.join(", ");

    if let Some((unit, values_a, values_b)) = first_numeric_discrepancy(&a.numbers, &b.numbers) {
        out.push(EvidenceConflict {
            conflict_kind: ConflictKind::NumericDiscrepancy,
            topic_terms: topic_terms.to_vec(),
            claim_a: a.excerpt.clone(),
            claim_b: b.excerpt.clone(),
            summary: format!(
                "Numeric discrepancy ({unit}) on [{label}]: {} reports {values_a:?}, {} reports {values_b:?}",
                a.excerpt.source_id, b.excerpt.source_id
            ),
        });
    }

    if let Some((role, dates_a, dates_b)) = first_date_discrepancy(&a.dates, &b.dates) {
        out.push(EvidenceConflict {
            conflict_kind: ConflictKind::DateDiscrepancy,
            topic_terms: topic_terms.to_vec(),
            claim_a: a.excerpt.clone(),
            claim_b: b.excerpt.clone(),
            summary: format!(
                "Date discrepancy ({role}) on [{label}]: {} mentions {dates_a:?}, {} mentions {dates_b:?}",
                a.excerpt.source_id, b.excerpt.source_id
            ),
        });
    }

    let contradicted: Vec<String> = a
        .polarity
        .negated
        .intersection(&b.polarity.positive)
        .chain(b.polarity.negated.intersection(&a.polarity.positive))
        .cloned()
        .collect();
    if !contradicted.is_empty() {
        out.push(EvidenceConflict {
            conflict_kind: ConflictKind::PolarityConflict,
            topic_terms: topic_terms.to_vec(),
            claim_a: a.excerpt.clone(),
            claim_b: b.excerpt.clone(),
            summary: format!(
                "Polarity conflict on [{label}]: one source negates {contradicted:?}, the other asserts it ({} vs {})",
                a.excerpt.source_id, b.excerpt.source_id
            ),
        });
    }
    out
}

/// Canonical numeric values grouped by normalized unit. Version
/// numbers (`1.2.3`) get unit `version`; years and ISO dates are excluded
/// (they are handled by [`date_tokens`]). Values keep their sign, so a
/// reversal (`-5%` vs `+5%`) is a discrepancy.
fn numeric_mentions(text: &str) -> BTreeMap<String, BTreeSet<String>> {
    let mut excluded: Vec<(usize, usize)> = Vec::new();
    let mut out: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for m in version_regex().find_iter(text) {
        excluded.push((m.start(), m.end()));
        out.entry("version".to_string())
            .or_default()
            .insert(m.as_str().to_string());
    }
    for m in date_regex().find_iter(text) {
        excluded.push((m.start(), m.end()));
    }
    for m in year_mentions(text) {
        excluded.push((m.start(), m.end()));
    }
    for m in number_regex().find_iter(text) {
        // A leading sign belongs to the number but never to a date or
        // version it is attached to, so the exclusion check uses the first
        // digit.
        let core = m.as_str().trim_start_matches(['-', '−', '－', '+']);
        let core_start = m.start() + (m.as_str().len() - core.len());
        if excluded
            .iter()
            .any(|(s, e)| core_start >= *s && core_start < *e)
        {
            continue;
        }
        let value = canonical_number(m.as_str());
        let unit = unit_after(&text[m.end()..])
            .or_else(|| unit_before(&text[..m.start()]))
            .unwrap_or_default();
        out.entry(unit).or_default().insert(value);
    }
    out
}

/// First unit (alphabetical order) whose value set differs between the two
/// claims. The unitless bucket (`""`) is skipped: bare numbers in unrelated
/// claims ("3 releases" vs "5 pages") are not a discrepancy.
fn first_numeric_discrepancy<'a>(
    a: &'a BTreeMap<String, BTreeSet<String>>,
    b: &'a BTreeMap<String, BTreeSet<String>>,
) -> Option<(&'a str, &'a BTreeSet<String>, &'a BTreeSet<String>)> {
    a.iter().find_map(|(unit, values_a)| {
        if unit.is_empty() {
            return None;
        }
        let values_b = b.get(unit)?;
        (values_a != values_b).then_some((unit.as_str(), values_a, values_b))
    })
}

/// `1,234.50` -> `1234.5` so equal numbers compare equal across formats.
/// Textual normalization preserves precision and the sign of negative values.
fn canonical_number(raw: &str) -> String {
    let (sign, digits) = match raw.chars().next() {
        Some('-') => ("-", &raw[1..]),
        // U+2212, the typographic minus many pages use.
        Some('−') => ("-", &raw['−'.len_utf8()..]),
        Some('－') => ("-", &raw['－'.len_utf8()..]),
        Some('+') => ("", &raw[1..]),
        _ => ("", raw),
    };
    let cleaned = digits.replace(',', "");
    let (integer, fraction) = cleaned.split_once('.').unwrap_or((&cleaned, ""));
    let integer = match integer.trim_start_matches('0') {
        "" => "0",
        digits => digits,
    };
    let normalized = match fraction.trim_end_matches('0') {
        "" => integer.to_string(),
        digits => format!("{integer}.{digits}"),
    };
    if sign == "-" && normalized != "0" {
        format!("-{normalized}")
    } else {
        normalized
    }
}

/// Unit written right after a number (`12 ms`, `25%`, `100円`).
fn unit_after(rest: &str) -> Option<String> {
    let caps = unit_regex().captures(rest)?;
    caps.get(1).map(|m| normalize_unit(m.as_str()))
}

/// Currency symbol written right before a number (`$12`, `¥100`).
fn unit_before(before: &str) -> Option<String> {
    let trimmed = before.trim_end();
    let last = trimmed.chars().last()?;
    match last {
        '$' => Some("usd".to_string()),
        '¥' | '￥' => Some("jpy".to_string()),
        '₩' => Some("krw".to_string()),
        '€' => Some("eur".to_string()),
        _ => None,
    }
}

fn normalize_unit(raw: &str) -> String {
    match raw.trim().to_lowercase().as_str() {
        "円" => "jpy".to_string(),
        "원" => "krw".to_string(),
        "ドル" => "usd".to_string(),
        "ユーロ" => "eur".to_string(),
        "ミリ秒" | "밀리초" => "ms".to_string(),
        "％" => "%".to_string(),
        other => other.to_string(),
    }
}

/// Explicit years and ISO dates in a claim, grouped by lifecycle role
/// (`released`, `updated`, ...). Dates with no known role word before them
/// land in the `""` bucket, which is never compared.
fn date_tokens(text: &str) -> BTreeMap<String, BTreeSet<String>> {
    fn push(out: &mut BTreeMap<String, BTreeSet<String>>, text: &str, m: regex::Match<'_>) {
        let role = date_role(&text[..m.start()]);
        out.entry(role).or_default().insert(m.as_str().to_string());
    }
    let mut out = BTreeMap::new();
    for m in date_regex().find_iter(text) {
        push(&mut out, text, m);
    }
    for m in year_mentions(text) {
        push(&mut out, text, m);
    }
    out
}

/// First role (alphabetical order) whose date set differs between the two
/// claims. Only roles named by both claims are compared, so a benign
/// lifecycle pair ("released 2024" vs "updated 2025") is not a contradiction.
fn first_date_discrepancy<'a>(
    a: &'a BTreeMap<String, BTreeSet<String>>,
    b: &'a BTreeMap<String, BTreeSet<String>>,
) -> Option<(&'a str, &'a BTreeSet<String>, &'a BTreeSet<String>)> {
    a.iter().find_map(|(role, dates_a)| {
        if role.is_empty() {
            return None;
        }
        let dates_b = b.get(role)?;
        (dates_a != dates_b).then_some((role.as_str(), dates_a, dates_b))
    })
}

/// Lifecycle role of a date: the nearest role keyword in the ~32 chars
/// before it, canonicalized (`published` -> `released`); empty when none.
/// ASCII keywords match only at word boundaries; CJK keywords match anywhere.
fn date_role(before: &str) -> String {
    let window: String = before
        .chars()
        .rev()
        .take(32)
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    let lower = window.to_lowercase();
    let bytes = lower.as_bytes();
    let mut best: Option<(usize, &str)> = None;
    for &(marker, role) in DATE_ROLE_MARKERS {
        // Scan leftward past invalid hits, so "restarted" after a valid
        // "started" does not shadow the boundary-valid occurrence.
        let mut search_end = lower.len();
        while let Some(pos) = lower[..search_end].rfind(marker) {
            let end = pos + marker.len();
            let bounded = !marker.is_ascii()
                || (pos == 0 || !bytes[pos - 1].is_ascii_alphanumeric())
                    && (end == bytes.len() || !bytes[end].is_ascii_alphanumeric());
            if bounded {
                if best.is_none_or(|(best_pos, _)| pos >= best_pos) {
                    best = Some((pos, role));
                }
                break;
            }
            search_end = pos;
        }
    }
    best.map_or(String::new(), |(_, role)| role.to_string())
}

/// Role keywords mapped to their canonical role; the keyword closest to the
/// date wins.
const DATE_ROLE_MARKERS: &[(&str, &str)] = &[
    ("released", "released"),
    ("release", "released"),
    ("launched", "released"),
    ("announced", "released"),
    ("published", "released"),
    ("shipped", "released"),
    ("debuted", "released"),
    ("updated", "updated"),
    ("modified", "updated"),
    ("revised", "updated"),
    ("created", "created"),
    ("founded", "created"),
    ("introduced", "created"),
    ("established", "created"),
    ("started", "created"),
    ("began", "created"),
    ("adopted", "created"),
    ("enacted", "created"),
    ("originated", "created"),
    ("invented", "created"),
    ("designed", "created"),
    ("リリース", "released"),
    ("公開", "released"),
    ("更新", "updated"),
    ("導入", "created"),
    ("設立", "created"),
    ("創設", "created"),
    ("制定", "created"),
    ("開始", "created"),
    ("출시", "released"),
    ("공개", "released"),
    ("업데이트", "updated"),
    ("도입", "created"),
    ("설립", "created"),
    ("제정", "created"),
];

/// Excludes longer digit runs and quantities such as `2000円`.
fn year_mentions(text: &str) -> impl Iterator<Item = regex::Match<'_>> {
    year_regex().find_iter(text).filter(|m| {
        let before = &text[..m.start()];
        let after = &text[m.end()..];
        !before.ends_with(char::is_numeric)
            && !after.starts_with(char::is_numeric)
            && unit_before(before).is_none()
            && unit_after(after).is_none_or(|unit| unit == "年")
    })
}

/// Which content terms a claim asserts vs negates.
struct Polarity {
    positive: BTreeSet<String>,
    negated: BTreeSet<String>,
}

fn polarity(text: &str, terms: &BTreeSet<String>) -> Polarity {
    let lower = text.to_lowercase();
    let mut negated: BTreeSet<String> = BTreeSet::new();
    // English markers negate the terms that follow them.
    for marker in EN_NEGATION_MARKERS {
        mark_window(&lower, terms, marker, 0, 48, &mut negated);
    }
    // Japanese and Korean markers negate the terms around them.
    for marker in JA_NEGATION_MARKERS.iter().chain(KO_NEGATION_MARKERS) {
        let back = 24;
        let forward = marker.chars().count() + 8;
        mark_window(&lower, terms, marker, back, forward, &mut negated);
    }
    let positive = terms.difference(&negated).cloned().collect();
    Polarity { positive, negated }
}

/// Marks every term that starts inside the window from `back` chars before a
/// marker occurrence to `forward` chars after its start as negated.
fn mark_window(
    lower: &str,
    terms: &BTreeSet<String>,
    marker: &str,
    back: usize,
    forward: usize,
    negated: &mut BTreeSet<String>,
) {
    for (marker_byte, _) in lower.match_indices(marker) {
        let window_start = lower[..marker_byte]
            .char_indices()
            .rev()
            .take(back)
            .last()
            .map_or(marker_byte, |(byte, _)| byte);
        let window_end = lower[marker_byte..]
            .char_indices()
            .nth(forward)
            .map_or(lower.len(), |(byte, _)| marker_byte + byte);
        for term in terms {
            // Only the first occurrence at or after the start can decide this.
            let in_window = lower[window_start..]
                .find(term.as_str())
                .is_some_and(|offset| window_start + offset < window_end);
            if in_window {
                negated.insert(term.clone());
            }
        }
    }
}

const EN_NEGATION_MARKERS: &[&str] = &[
    "not ",
    "n't ",
    "cannot",
    "never ",
    "no ",
    "without ",
    "lacks ",
    "lack of ",
    "unable to ",
    "fails to ",
];

const JA_NEGATION_MARKERS: &[&str] = &[
    "非対応",
    "対応していない",
    "対応していません",
    "サポートしていない",
    "サポートされていない",
    "使えない",
    "できない",
    "含まれていない",
];

const KO_NEGATION_MARKERS: &[&str] = &["미지원", "지원하지 않", "불가능", "사용할 수 없"];

fn version_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\d+\.\d+\.\d+").expect("static regex"))
}

fn number_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[-−－+]?\d[\d,]*(?:\.\d+)?").expect("static regex"))
}

fn date_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\d{4}-\d{2}-\d{2}").expect("static regex"))
}

fn year_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?:19|20)\d{2}").expect("static regex"))
}

fn unit_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)^\s*(million|billion|trillion|ms|gb|mb|tb|kb|usd|eur|jpy|krw|km|kg|cm|ミリ秒|밀리초|ドル|ユーロ|秒|分|時間|週間|か月|日|年|人|個|倍|兆|億|万|円|원|%|％)",
        )
        .expect("static regex")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::evidence::{SourceTimestamps, evaluate_independence, extract_paragraphs};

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

    fn conflicts_of(docs: &[SourceDocument]) -> Vec<EvidenceConflict> {
        let mut paragraphs = Vec::new();
        for d in docs {
            paragraphs.extend(extract_paragraphs(d));
        }
        let independence = evaluate_independence(docs);
        compare_and_detect_conflicts(docs, &paragraphs, &independence).1
    }

    #[test]
    fn topic_scan_matches_set_intersection_at_and_around_cutoffs() {
        let a = BTreeSet::from([1, 3, 5, 7, 9, 11]);
        let left: Vec<u64> = a.iter().copied().collect();
        for start in 0..=12 {
            for len in 0..=12 {
                let b: BTreeSet<_> = (start..start + len).collect();
                let right: Vec<_> = b.iter().copied().collect();
                let shared = a.intersection(&b).count();
                let expected =
                    shared >= MIN_SHARED_TERMS && shared as f64 / a.union(&b).count() as f64 >= 0.2;
                assert_eq!(shares_topic(&left, &right), expected, "{a:?} vs {b:?}");
                assert_eq!(shares_topic(&right, &left), expected, "{b:?} vs {a:?}");
            }
        }
    }

    #[test]
    fn fullwidth_minus_and_percent_preserve_numeric_conflict() {
        let docs = [
            doc(
                "a",
                "https://a-docs.com/x",
                "平均気温は－5％です\nMountain station observations.",
            ),
            doc(
                "b",
                "https://b-forum.net/x",
                "平均気温は5%です\nRegional forecast bulletin.",
            ),
        ];
        let conflicts = conflicts_of(&docs);
        assert_eq!(conflicts.len(), 1, "{conflicts:?}");
        assert_eq!(conflicts[0].conflict_kind, ConflictKind::NumericDiscrepancy);
        assert!(conflicts[0].summary.contains("-5"));
    }

    #[test]
    fn currency_and_duration_aliases_share_numeric_units() {
        for (left, right, expected) in [
            ("Latency is 12 ms", "Latency is 25ミリ秒", "ms"),
            ("Latency is 12 ms", "Latency is 25밀리초", "ms"),
            ("Price is ￥1,000", "Price is 2000円", "jpy"),
            ("Price is ₩5,000", "Price is 9000원", "krw"),
            ("Price is $12", "Price is 25ドル", "usd"),
            ("Price is €12", "Price is 25ユーロ", "eur"),
        ] {
            let a = numeric_mentions(left);
            let b = numeric_mentions(right);
            let (unit, _, _) = first_numeric_discrepancy(&a, &b).expect("different amounts");
            assert_eq!(unit, expected);
        }
        assert_eq!(numeric_mentions("₩2000"), numeric_mentions("2000 KRW"));
        assert_eq!(unit_after("秒").as_deref(), Some("秒"));
        assert!(date_tokens("Price is 2000円").is_empty());
        assert!(date_tokens("公開 2000年")["released"].contains("2000"));
    }

    #[test]
    fn korean_negation_conflicts_with_positive_support() {
        let docs = [
            doc(
                "a",
                "https://a-docs.com/x",
                "Widget feature 미지원\nCompatibility matrix for desktop clients.",
            ),
            doc(
                "b",
                "https://b-forum.net/x",
                "Widget feature 지원\nMobile application release notes.",
            ),
        ];
        let conflicts = conflicts_of(&docs);
        assert_eq!(conflicts.len(), 1, "{conflicts:?}");
        assert_eq!(conflicts[0].conflict_kind, ConflictKind::PolarityConflict);
    }

    #[test]
    fn korean_dates_distinguish_release_from_update() {
        let released = date_tokens("Widget 출시 2021");
        let published = date_tokens("Widget 공개 2024");
        let updated = date_tokens("Widget 업데이트 2025");
        assert!(first_date_discrepancy(&released, &published).is_some());
        assert!(first_date_discrepancy(&released, &updated).is_none());
        assert!(updated["updated"].contains("2025"));
    }

    #[test]
    fn unitless_numbers_are_never_compared_across_claims() {
        let a = numeric_mentions("The product X shipped 3 releases in total.");
        let b = numeric_mentions("The product X shipped 5 pages of notes.");
        assert!(a.contains_key("") && b.contains_key(""));
        assert!(first_numeric_discrepancy(&a, &b).is_none());
    }

    #[test]
    fn same_unit_numbers_conflict_only_on_value() {
        let a = numeric_mentions("The product X latency is 12 ms under load.");
        let b = numeric_mentions("The product X latency is 85 ms under load.");
        let (unit, values_a, values_b) =
            first_numeric_discrepancy(&a, &b).expect("same-unit values differ");
        assert_eq!(unit, "ms");
        assert!(values_a.contains("12") && values_b.contains("85"));

        let c = numeric_mentions("The product X capacity is 1,234.50 gb today.");
        let d = numeric_mentions("The product X capacity is 1234.5 gb today.");
        assert!(first_numeric_discrepancy(&c, &d).is_none());
    }

    #[test]
    fn unitless_numeric_claims_produce_no_conflict_end_to_end() {
        let docs = [
            doc(
                "a",
                "https://a-docs.com/x",
                "The product X shipped 3 releases in total.",
            ),
            doc(
                "b",
                "https://b-forum.net/x",
                "The product X shipped 5 pages of notes.",
            ),
        ];
        let conflicts = conflicts_of(&docs);
        assert!(
            !conflicts
                .iter()
                .any(|c| c.conflict_kind == ConflictKind::NumericDiscrepancy),
            "{conflicts:?}"
        );
    }

    #[test]
    fn same_unit_numeric_claims_conflict_end_to_end() {
        let docs = [
            doc(
                "a",
                "https://a-docs.com/x",
                "The product X latency is 12 ms under load. The product X documentation covers installation steps for servers.",
            ),
            doc(
                "b",
                "https://b-forum.net/x",
                "The product X latency is 85 ms under load. Independent product X benchmarks show steady trends across regions.",
            ),
        ];
        let conflicts = conflicts_of(&docs);
        assert_eq!(conflicts.len(), 1, "{conflicts:?}");
        assert_eq!(conflicts[0].conflict_kind, ConflictKind::NumericDiscrepancy);
    }

    #[test]
    fn date_conflicts_require_a_shared_lifecycle_role() {
        let released_a = date_tokens("Product X was released in 2021.");
        let released_b = date_tokens("Product X was released in 2024.");
        assert!(first_date_discrepancy(&released_a, &released_b).is_some());

        let updated = date_tokens("Product X was updated in 2025.");
        assert!(first_date_discrepancy(&released_b, &updated).is_none());

        let roleless_a = date_tokens("The widget event happened in 2021.");
        let roleless_b = date_tokens("The widget event happened in 2024.");
        assert!(first_date_discrepancy(&roleless_a, &roleless_b).is_none());
    }

    #[test]
    fn same_role_dates_with_different_values_conflict_end_to_end() {
        let docs = [
            doc(
                "a",
                "https://a-history.com/x",
                "Product X was released in 2021 for everyone. The product X team described the launch as a major milestone.",
            ),
            doc(
                "b",
                "https://b-history.net/x",
                "Product X was released in 2024 for everyone. Editors at the tech desk noted the product X announcement arrived late.",
            ),
        ];
        let conflicts = conflicts_of(&docs);
        assert_eq!(conflicts.len(), 1, "{conflicts:?}");
        assert_eq!(conflicts[0].conflict_kind, ConflictKind::DateDiscrepancy);
        assert!(conflicts[0].summary.contains("2021"));
        assert!(conflicts[0].summary.contains("2024"));
    }

    #[test]
    fn different_role_lifecycle_dates_do_not_conflict_end_to_end() {
        let docs = [
            doc(
                "a",
                "https://a-history.com/x",
                "Product X was released in 2024 for everyone. The product X team described the launch as a major milestone.",
            ),
            doc(
                "b",
                "https://b-history.net/x",
                "Product X was updated in 2025 for everyone. Editors at the tech desk noted the product X announcement arrived late.",
            ),
        ];
        let conflicts = conflicts_of(&docs);
        assert!(
            !conflicts
                .iter()
                .any(|c| c.conflict_kind == ConflictKind::DateDiscrepancy),
            "{conflicts:?}"
        );
    }

    #[test]
    fn prefixed_role_words_do_not_match_their_markers() {
        // The earlier boundary-valid "started" beats the later "restarted".
        assert_eq!(date_role("started in 2019, restarted in "), "created");
        for (a, b) in [
            (
                "The product X was restarted in 2022.",
                "The product X was created in 2020.",
            ),
            (
                "The product X was redesigned in 2024.",
                "The product X was designed in 2020.",
            ),
        ] {
            assert!(
                first_date_discrepancy(&date_tokens(a), &date_tokens(b)).is_none(),
                "{a} / {b}"
            );
        }
        let docs = [
            doc(
                "a",
                "https://a-history.com/x",
                "The product X was restarted in 2022 for the project. The product X team described the rollout as a milestone.",
            ),
            doc(
                "b",
                "https://b-history.net/x",
                "The product X was created in 2020 for the project. The product X team described the rollout as a milestone.",
            ),
        ];
        let conflicts = conflicts_of(&docs);
        assert!(
            !conflicts
                .iter()
                .any(|c| c.conflict_kind == ConflictKind::DateDiscrepancy),
            "{conflicts:?}"
        );
    }

    #[test]
    fn introduced_dates_conflict_only_within_the_created_role() {
        let introduced_2021 = date_tokens("The claim protocol was introduced in 2021.");
        let introduced_2019 = date_tokens("The claim protocol was introduced in 2019.");
        let (role, dates_a, dates_b) = first_date_discrepancy(&introduced_2021, &introduced_2019)
            .expect("same role, different year");
        assert_eq!(role, "created");
        assert!(dates_a.contains("2021") && dates_b.contains("2019"));

        let updated_2021 = date_tokens("The claim protocol was updated in 2021.");
        assert!(first_date_discrepancy(&introduced_2019, &updated_2021).is_none());

        let docs = [
            doc(
                "a",
                "https://a-history.com/x",
                "The claim protocol was introduced in 2021. The protocol was later revised twice and remains in wide use across queue implementations.",
            ),
            doc(
                "b",
                "https://b-history.net/x",
                "The claim protocol was introduced in 2019. The paper also describes the renewal deadline and the crash recovery path in detail.",
            ),
        ];
        let conflicts = conflicts_of(&docs);
        assert_eq!(conflicts.len(), 1, "{conflicts:?}");
        assert_eq!(conflicts[0].conflict_kind, ConflictKind::DateDiscrepancy);
        assert!(conflicts[0].summary.contains("2021"));
        assert!(conflicts[0].summary.contains("2019"));

        let docs = [
            doc(
                "a",
                "https://a-history.com/x",
                "The claim protocol was introduced in 2019 for the project. The claim protocol team described the rollout as a milestone.",
            ),
            doc(
                "b",
                "https://b-history.net/x",
                "The claim protocol was updated in 2021 for the project. The claim protocol team described the rollout as a milestone.",
            ),
        ];
        let conflicts = conflicts_of(&docs);
        assert!(
            !conflicts
                .iter()
                .any(|c| c.conflict_kind == ConflictKind::DateDiscrepancy),
            "{conflicts:?}"
        );
    }
}
