//! Pure-function post-processing & ranking pipeline powered by ASM + C11 SIMD kernels.

use std::collections::HashMap;

use crate::ffi;
use crate::router;
use crate::types::{EngineId, QueryCategory, RankedResult, RawResult, SearchRequest};
use crate::words::Words;

const RRF_K: f64 = 6.0;

const QA_FORUMS: &[&str] = &[
    "chiebukuro.yahoo.co.jp",
    "oshiete.goo.ne.jp",
    "okwave.jp",
    "r-jc.jp",
    "detail.chiebukuro.yahoo.co.jp",
];

const ADULT_SPAM_DOMAINS: &[&str] = &[
    "pornhub.com",
    "xvideos.com",
    "xnxx.com",
    "xhamster.com",
    "ura-akiba.jp",
    "hitomi.la",
    "nhentai.net",
    "e-hentai.org",
    "ecchi-island.com",
    "fanza.co.jp",
];

const ADULT_QUERY_CUES: &[&str] = &[
    "nsfw",
    "porn",
    "hentai",
    "adult",
    "erotic",
    "xxx",
    "r18",
    "r-18",
    "アダルト",
    "同人",
];

fn query_has_adult_intent(query: &str) -> bool {
    query
        .match_indices("エロ")
        .any(|(pos, _)| !matches!(query[..pos].chars().next_back(), Some('ァ'..='ヶ' | 'ー')))
        || ADULT_QUERY_CUES
            .iter()
            .any(|cue| ffi::matches_query_term(query, cue))
}

fn is_unsolicited_adult(query_is_adult: bool, domain: &str, title: &str, url: &str) -> bool {
    if query_is_adult {
        return false;
    }
    if ADULT_SPAM_DOMAINS.iter().any(|d| domain_matches(domain, d)) {
        return true;
    }
    if domain_matches(domain, "dmm.co.jp")
        && (url.contains("/dc/doujin") || url.contains("/digital/videoa"))
    {
        return true;
    }
    title.contains("エロ同人") || title.contains("アダルト動画") || title.contains("無修正")
}

const REFERENCE_DOMAINS: &[&str] = &[
    "docs.rs",
    "doc.rust-lang.org",
    "developer.mozilla.org",
    "cppreference.com",
    "man7.org",
    "rfc-editor.org",
    "w3.org",
    "kernel.org",
    "freedesktop.org",
    "arxiv.org",
    "git-scm.com",
    "go.dev",
    "learn.microsoft.com",
    "developers.google.com",
    "developer.apple.com",
    "developer.android.com",
    "docs.python.org",
    "postgresql.org",
    "sqlite.org",
    "nginx.org",
    "kubernetes.io",
    "docs.docker.com",
    "nextjs.org",
    "react.dev",
    "nodejs.org",
    "typescriptlang.org",
    "pytorch.org",
    "docs.djangoproject.com",
    "ziglang.org",
    "tokio.rs",
    "redis.io",
    "wiki.archlinux.org",
    "ffmpeg.org",
    "datatracker.ietf.org",
    "developer.chrome.com",
    "web.dev",
    "caniuse.com",
    "crates.io",
    "pypi.org",
    "npmjs.com",
];

const OFFICIAL_TLDS: &[&str] = &[".go.jp", ".lg.jp", ".ac.jp", ".gov", ".mil", ".int", ".edu"];

const ACADEMIC_REPOS: &[&str] = &[
    "arxiv.org",
    "doi.org",
    "europepmc.org",
    "dblp.org",
    "pubmed.ncbi.nlm.nih.gov",
];

pub fn is_relay_url(url: &str) -> bool {
    url.starts_with("https://search.brave.com/go/")
        || url.starts_with("https://www.google.com/goto?")
}

pub fn domain_matches(host: &str, filter: &str) -> bool {
    if host.is_empty() || filter.is_empty() {
        return false;
    }
    let f = filter.strip_prefix("www.").unwrap_or(filter);
    let h = host.strip_prefix("www.").unwrap_or(host);
    if h.eq_ignore_ascii_case(f) {
        return true;
    }
    h.len() > f.len()
        && h.as_bytes()[h.len() - f.len() - 1] == b'.'
        && h[h.len() - f.len()..].eq_ignore_ascii_case(f)
}

fn is_reference(domain: &str) -> bool {
    REFERENCE_DOMAINS.iter().any(|r| domain_matches(domain, r))
}

fn is_jp_municipality(domain: &str) -> bool {
    let lower = domain.to_ascii_lowercase();
    if !lower.ends_with(".jp") {
        return false;
    }
    lower
        .split('.')
        .any(|lbl| matches!(lbl, "city" | "pref" | "town" | "vill" | "metro"))
}

fn has_domain_label(domain: &str, word: &str) -> bool {
    let Some(last_dot) = domain.rfind('.') else {
        return false;
    };
    for label in domain[..last_dot].split('.') {
        if label
            .get(..word.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(word))
        {
            let rest = &label[word.len()..];
            if rest.is_empty()
                || rest.eq_ignore_ascii_case("-lang")
                || rest.eq_ignore_ascii_case("js")
                || rest.eq_ignore_ascii_case("lang")
            {
                return true;
            }
        }
    }
    false
}

fn is_named_in_query(query: &str, domain: &str) -> bool {
    for raw in query.split(|c: char| {
        matches!(
            c,
            ' ' | '\t'
                | '\r'
                | '\n'
                | ','
                | ';'
                | ':'
                | '/'
                | '('
                | ')'
                | '['
                | ']'
                | '"'
                | '\''
                | '\u{3000}'
        )
    }) {
        let mut clean = String::with_capacity(raw.len());
        let mut ascii_ok = true;
        for b in raw.bytes() {
            if b == b'.' {
                continue;
            }
            if b >= 0x80 || clean.len() >= 32 {
                ascii_ok = false;
                break;
            }
            clean.push((b as char).to_ascii_lowercase());
        }
        if ascii_ok
            && clean.len() >= 3
            && !matches!(
                clean.as_str(),
                "com" | "org" | "gov" | "edu" | "net" | "the" | "api" | "doc" | "app" | "new"
            )
            && has_domain_label(domain, &clean)
        {
            return true;
        }
    }
    false
}

fn site_multiplier(query: &str, words: &Words, domain: &str, category: QueryCategory) -> f64 {
    if QA_FORUMS.iter().any(|f| domain_matches(domain, f)) {
        return 0.45;
    }
    if words.is_long() {
        return if is_reference(domain) { 1.5 } else { 1.0 };
    }
    if is_named_in_query(query, domain) {
        return 2.1;
    }
    let lower_dom = domain.to_ascii_lowercase();
    if OFFICIAL_TLDS.iter().any(|tld| lower_dom.ends_with(tld)) {
        return 1.55;
    }
    if is_jp_municipality(domain) || is_reference(domain) {
        return 1.55;
    }
    // On tech queries, mildly prefer primary docs over generic tutorial aggregators.
    if category == QueryCategory::Tech
        && matches!(
            lower_dom.as_str(),
            "geeksforgeeks.org" | "w3schools.com" | "sejuku.net" | "tutorialspoint.com"
        )
    {
        return 0.65;
    }
    1.0
}

/// Gives a modest boost when key technical identifiers appear in the URL path itself.
fn path_alignment_multiplier(words: &Words, url: &str, category: QueryCategory) -> f64 {
    if category != QueryCategory::Tech || words.is_long() {
        return 1.0;
    }
    let path = url
        .find("://")
        .and_then(|s| url[s + 3..].find('/').map(|p| &url[s + 3 + p..]))
        .unwrap_or("");
    if path.len() < 4 {
        return 1.0;
    }
    let lowers: Vec<String> = words
        .slice()
        .iter()
        .filter(|w| w.len() >= 3 && w.is_ascii())
        .take(32)
        .map(|w| w.to_ascii_lowercase())
        .collect();
    if lowers.is_empty() {
        return 1.0;
    }
    let needles: Vec<&[u8]> = lowers.iter().map(String::as_bytes).collect();
    let matched = ffi::term_hits_mask(path.as_bytes(), &needles).count_ones();
    if matched >= 2 {
        1.18
    } else if matched == 1 {
        1.08
    } else {
        1.0
    }
}

const NOISY_PATH_SEGMENTS: &[&str] = &[
    "/events/",
    "/message-id/",
    "/mailing-list/",
    "/lists/",
    "/archive/",
    "/forum/",
    "/thread/",
];

const NOISY_PATH_QUERY_CUES: &[&str] = &[
    "event",
    "events",
    "list",
    "lists",
    "mailing list",
    "mailing-list",
    "forum",
    "forums",
    "thread",
    "threads",
    "archive",
    "archives",
    "message-id",
    "listserv",
    "イベント",
    "メーリングリスト",
    "フォーラム",
    "スレッド",
    "アーカイブ",
];

fn noisy_path_multiplier(query: &str, url: &str) -> f64 {
    let path = url
        .find("://")
        .and_then(|s| url[s + 3..].find('/').map(|p| &url[s + 3 + p..]))
        .unwrap_or("");
    if path.is_empty() {
        return 1.0;
    }
    let has_noisy_path = NOISY_PATH_SEGMENTS
        .iter()
        .any(|seg| ffi::memmem_ci(path.as_bytes(), seg.as_bytes()).is_some());
    if !has_noisy_path {
        return 1.0;
    }
    let asks_for_discussion = NOISY_PATH_QUERY_CUES
        .iter()
        .any(|cue| ffi::matches_query_term(query, cue));
    if asks_for_discussion { 1.0 } else { 0.78 }
}

fn prepare_query_terms(words: &Words) -> (Vec<String>, Vec<String>) {
    let terms: Vec<String> = words
        .slice()
        .iter()
        .take(16)
        .map(|w| ffi::ascii_lower_str(w))
        .collect();
    let base = words.base_terms();
    let mut bigrams = Vec::new();
    for pair in base.windows(2) {
        if pair[0].is_ascii() && pair[1].is_ascii() {
            bigrams.push(format!("{} {}", pair[0], pair[1]));
        } else {
            bigrams.push(format!("{}{}", pair[0], pair[1]));
            bigrams.push(format!("{} {}", pair[0], pair[1]));
        }
    }
    if base.len() == 1 && base[0].chars().count() >= 6 {
        bigrams.push(base[0].clone());
    }
    (terms, bigrams)
}

fn text_relevance_multiplier(
    title: &str,
    url: &str,
    content: &str,
    terms: &[&[u8]],
    bigrams: &[&[u8]],
) -> f64 {
    let n_terms = terms.len().min(16);
    if n_terms == 0 {
        return 1.0;
    }
    let title_mask = ffi::term_hits_mask(title.as_bytes(), &terms[..n_terms]);
    if title_mask == 0 {
        return 0.88;
    }
    let url_mask = ffi::term_hits_mask(url.as_bytes(), &terms[..n_terms]);
    let body_mask = ffi::term_hits_mask(content.as_bytes(), &terms[..n_terms]);

    let title_cov = title_mask.count_ones() as f64 / n_terms as f64;
    let combined_cov = (title_mask | url_mask | body_mask).count_ones() as f64 / n_terms as f64;

    let mut mult = 1.0 + 0.14 * title_cov + 0.06 * combined_cov;
    if !bigrams.is_empty()
        && bigrams
            .iter()
            .any(|bg| ffi::memmem_ci(title.as_bytes(), bg).is_some())
    {
        mult += 0.12;
    }
    mult.clamp(0.88, 1.35)
}

fn is_noise(words: &Words, page: &MergedPage) -> bool {
    if page.engines.iter().any(|e| e.weight() >= 1.0) {
        return false;
    }
    // An unsegmented CJK query need not occur as one literal phrase.
    if words
        .slice()
        .iter()
        .any(|word| router::contains_japanese(word))
    {
        return false;
    }
    words.share(&[&page.title, &page.content, &page.url]) == 0.0
}

fn effective_domain_cap(category: QueryCategory, domain: &str, base_cap: usize) -> usize {
    if base_cap == 0 {
        return usize::MAX;
    }
    if category == QueryCategory::Academic
        && ACADEMIC_REPOS.iter().any(|d| domain_matches(domain, d))
    {
        return base_cap.max(4);
    }
    base_cap
}

struct MergedPage {
    url: String,
    relayed: bool,
    domain: String,
    title: String,
    content: String,
    published_date: Option<String>,
    engines: Vec<EngineId>,
    best_hits: Vec<usize>,
    score: f64,
    authority: f64,
    bonus: f64,
    primary_engine: EngineId,
    best_engine_score: f64,
}

fn is_protected_reference_domain(domain: &str) -> bool {
    if domain_matches(domain, "wikipedia.org") || is_jp_municipality(domain) {
        return true;
    }
    let lower = domain.to_ascii_lowercase();
    OFFICIAL_TLDS.iter().any(|tld| lower.ends_with(tld))
}

fn push_char_shingles(run: &str, out: &mut Vec<u64>) {
    let chars: Vec<usize> = run.char_indices().map(|(i, _)| i).collect();
    if chars.len() < 2 {
        return;
    }
    let width = if chars.len() == 2 { 2 } else { 3 };
    for w in 0..=chars.len() - width {
        let start = chars[w];
        let end = if w + width < chars.len() {
            chars[w + width]
        } else {
            run.len()
        };
        out.push(ffi::hash64_fast(&run.as_bytes()[start..end]));
    }
}

/// Builds sorted deduplicated 64-bit word/shingle fingerprints from a page title.
fn title_fingerprint(title: &str) -> Vec<u64> {
    let lower = ffi::ascii_lower_str(title.trim());
    let mut hashes = Vec::with_capacity(16);
    let mut tok_start: Option<usize> = None;

    let flush = |slice: &str, out: &mut Vec<u64>| {
        if slice.is_ascii() {
            if slice.len() >= 2 {
                out.push(ffi::hash64_fast(slice.as_bytes()));
            }
        } else {
            push_char_shingles(slice, out);
        }
    };

    for (idx, ch) in lower.char_indices() {
        let keep = ch.is_alphanumeric() || (ch == '-' && tok_start.is_some());
        if keep {
            if tok_start.is_none() {
                tok_start = Some(idx);
            }
        } else if let Some(s) = tok_start.take() {
            flush(lower[s..idx].trim_end_matches('-'), &mut hashes);
        }
    }
    if let Some(s) = tok_start {
        flush(lower[s..].trim_end_matches('-'), &mut hashes);
    }

    hashes.sort_unstable();
    hashes.dedup();
    hashes
}

fn is_vertical_host_engine(engine: EngineId) -> bool {
    matches!(
        engine,
        EngineId::Github
            | EngineId::StackExchange
            | EngineId::HackerNews
            | EngineId::CratesIo
            | EngineId::Zenn
            | EngineId::Qiita
            | EngineId::GoogleNews
    )
}

fn diversity_host(domain: &str) -> &str {
    for root in ["reddit.com", "github.com"] {
        if domain_matches(domain, root) {
            return root;
        }
    }
    domain
}

const SNIPPET_TARGET_BYTES: usize = 320;
const SIMHASH_DUP_HAMMING: u32 = 28;

fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

fn push_simhash_token(acc: &mut [i32; 256], bytes: &[u8]) {
    let h0 = ffi::hash64_fast(bytes);
    let h1 = splitmix64(h0);
    let h2 = splitmix64(h1);
    let h3 = splitmix64(h2);
    for (word_idx, mut bits) in [h0, h1, h2, h3].into_iter().enumerate() {
        let base = word_idx * 64;
        for bit in 0..64 {
            acc[base + bit] += if (bits & 1) != 0 { 1 } else { -1 };
            bits >>= 1;
        }
    }
}

/// Builds a 256-bit SimHash signature over normalized word and CJK shingle tokens.
fn simhash_256(text: &str) -> [u64; 4] {
    let lower = ffi::ascii_lower_str(text.trim());
    if lower.is_empty() {
        return [0; 4];
    }
    let mut acc = [0i32; 256];
    let mut tok_count = 0usize;
    let mut tok_start: Option<usize> = None;

    let mut add_run = |slice: &str| {
        if slice.is_ascii() {
            if slice.len() >= 2 {
                push_simhash_token(&mut acc, slice.as_bytes());
                tok_count += 1;
            }
            return;
        }
        let mut chars: Vec<usize> = slice.char_indices().map(|(i, _)| i).collect();
        if chars.is_empty() {
            return;
        }
        chars.push(slice.len());
        let n = chars.len() - 1;
        if n == 1 {
            push_simhash_token(&mut acc, slice.as_bytes());
            tok_count += 1;
            return;
        }
        for w in 0..=(n - 2) {
            push_simhash_token(&mut acc, &slice.as_bytes()[chars[w]..chars[w + 2]]);
            tok_count += 1;
        }
        if n >= 3 {
            for w in 0..=(n - 3) {
                push_simhash_token(&mut acc, &slice.as_bytes()[chars[w]..chars[w + 3]]);
                tok_count += 1;
            }
        }
    };

    for (idx, ch) in lower.char_indices() {
        let keep = ch.is_alphanumeric() || (ch == '-' && tok_start.is_some());
        if keep {
            if tok_start.is_none() {
                tok_start = Some(idx);
            }
        } else if let Some(s) = tok_start.take() {
            add_run(lower[s..idx].trim_end_matches('-'));
        }
    }
    if let Some(s) = tok_start {
        add_run(lower[s..].trim_end_matches('-'));
    }

    if tok_count == 0 {
        return [0; 4];
    }
    let mut sig = [0u64; 4];
    for (word_idx, word) in sig.iter_mut().enumerate() {
        let base = word_idx * 64;
        let mut v = 0u64;
        for bit in 0..64 {
            if acc[base + bit] > 0 {
                v |= 1u64 << bit;
            }
        }
        *word = v;
    }
    sig
}

const MAX_SENTENCES: usize = 16;

fn split_sentences(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < text.len() && out.len() < MAX_SENTENCES {
        let rest = &text[i..];
        if rest.starts_with(" ... ") {
            let sent = text[start..i].trim();
            if !sent.is_empty() {
                out.push(sent);
            }
            i += 5;
            start = i;
            continue;
        }
        if rest.starts_with(". ") || rest.starts_with("! ") || rest.starts_with("? ") {
            let sent = text[start..=i].trim();
            if !sent.is_empty() {
                out.push(sent);
            }
            i += 2;
            start = i;
            continue;
        }
        if rest.starts_with('。') {
            let end = i + '。'.len_utf8();
            let sent = text[start..end].trim();
            if !sent.is_empty() {
                out.push(sent);
            }
            i = end;
            start = i;
            continue;
        }
        let ch = rest.chars().next().unwrap();
        i += ch.len_utf8();
    }
    if out.len() == MAX_SENTENCES {
        return out;
    }
    let tail = text[start..].trim();
    if !tail.is_empty() {
        out.push(tail);
    }
    out
}

fn truncate_utf8_clean(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut cut = max_bytes;
    while cut > 0 && !s.is_char_boundary(cut) {
        cut -= 1;
    }
    let slice = &s[..cut];
    if let Some(space) = slice.rfind(' ')
        && space >= max_bytes / 2
    {
        return slice[..space].trim_end();
    }
    slice.trim_end()
}

fn merge_snippets(existing: &mut String, incoming: &str, terms_lower: &[&[u8]]) {
    let inc = truncate_utf8_clean(incoming, 2048).trim();
    if inc.is_empty() {
        return;
    }

    struct Sent<'a> {
        text: &'a str,
        sim: [u64; 4],
        hits: u32,
        orig_idx: usize,
    }

    let prev = truncate_utf8_clean(existing, 2048);
    let mut unique: Vec<Sent<'_>> = Vec::new();
    for raw_sent in split_sentences(prev.trim())
        .into_iter()
        .chain(split_sentences(inc))
    {
        let s = raw_sent.trim();
        if s.is_empty() {
            continue;
        }
        let sim = simhash_256(s);
        let is_dup = unique.iter().any(|u| {
            if sim == [0; 4] || u.sim == [0; 4] {
                u.text.eq_ignore_ascii_case(s)
            } else {
                ffi::simhash_hamming_256(&sim, &u.sim) <= SIMHASH_DUP_HAMMING
            }
        });
        if is_dup {
            continue;
        }
        let hits = if terms_lower.is_empty() {
            0
        } else {
            ffi::term_hits_mask(s.as_bytes(), terms_lower).count_ones()
        };
        unique.push(Sent {
            text: s,
            sim,
            hits,
            orig_idx: unique.len(),
        });
    }

    if unique.is_empty() {
        return;
    }
    unique.sort_by(|a, b| {
        b.hits
            .cmp(&a.hits)
            .then_with(|| a.orig_idx.cmp(&b.orig_idx))
    });

    let mut out = String::with_capacity(SNIPPET_TARGET_BYTES);
    let mut prev_ended_punct = true;
    for s in unique {
        if out.is_empty() {
            let piece = truncate_utf8_clean(s.text, SNIPPET_TARGET_BYTES);
            out.push_str(piece);
            prev_ended_punct = piece.ends_with(['.', '!', '?', '。', '！', '？']);
            continue;
        }
        let sep = if prev_ended_punct { " " } else { " ... " };
        let needed = sep.len() + s.text.len();
        if out.len() + needed <= SNIPPET_TARGET_BYTES {
            out.push_str(sep);
            out.push_str(s.text);
            prev_ended_punct = s.text.ends_with(['.', '!', '?', '。', '！', '？']);
        } else if out.len() < SNIPPET_TARGET_BYTES / 2 {
            let rem = SNIPPET_TARGET_BYTES.saturating_sub(out.len() + sep.len());
            let piece = truncate_utf8_clean(s.text, rem);
            if !piece.is_empty() {
                out.push_str(sep);
                out.push_str(piece);
            }
            break;
        }
    }

    *existing = out;
}

pub fn hint_domain(hint: &str) -> String {
    let lower = hint.trim().to_ascii_lowercase();
    if let Some(host) = lower.strip_prefix("www.") {
        host.to_owned()
    } else {
        lower
    }
}

pub fn rank_results(
    req: &SearchRequest,
    category: QueryCategory,
    raw_items: &[RawResult],
    now_sec: i64,
) -> Vec<RankedResult> {
    if raw_items.is_empty() {
        return Vec::new();
    }

    let words = Words::of(&req.query);
    let (query_terms, query_bigrams) = prepare_query_terms(&words);
    let term_slices: Vec<&[u8]> = query_terms.iter().map(String::as_bytes).collect();
    let bigram_slices: Vec<&[u8]> = query_bigrams.iter().map(String::as_bytes).collect();
    let query_has_ja = router::contains_japanese(&req.query);
    let query_adult = query_has_adult_intent(&req.query);

    const BATCH: usize = 64;
    let n = raw_items.len();
    let mut rrf_scores = vec![0.0; n];
    let mut ranks = [0; BATCH];
    let mut weights = [0.0; BATCH];
    let mut mults = [1.0; BATCH];
    for (items, out) in raw_items.chunks(BATCH).zip(rrf_scores.chunks_mut(BATCH)) {
        for (i, item) in items.iter().enumerate() {
            ranks[i] = u32::try_from(item.position.max(1)).unwrap_or(u32::MAX);
            weights[i] = item.engine.weight();
            if words.is_long() {
                mults[i] = if item.engine == EngineId::Brave {
                    2.0
                } else {
                    0.5 + words.share(&[&item.title, &item.content, &item.url])
                };
            }
        }
        ffi::rrf_score_batch(&ranks, &weights, &mults, RRF_K, out);
    }

    let mut by_key: HashMap<(u64, String), usize> = HashMap::with_capacity(n);
    let mut by_host_title = HashMap::new();
    let mut title_counts = HashMap::new();
    if raw_items.iter().any(|item| is_relay_url(&item.url)) {
        for item in raw_items {
            *title_counts
                .entry(item.title.trim().to_ascii_lowercase())
                .or_insert(0usize) += 1;
        }
    }
    let mut pages: Vec<MergedPage> = Vec::with_capacity(n);

    for (idx, item) in raw_items.iter().enumerate() {
        let relayed = is_relay_url(&item.url);
        let (clean_url, dedup_key, domain, hash) = if relayed {
            let dom = hint_domain(&item.host_hint);
            let dk = format!("relay:{}:{}", dom, item.url);
            let h = ffi::url_hash64(dk.as_bytes());
            (item.url.clone(), dk, dom, h)
        } else {
            let Some(norm) = ffi::normalize_url(&item.url) else {
                continue;
            };
            let dom = if !item.host_hint.is_empty() && norm.domain == "news.google.com" {
                hint_domain(&item.host_hint)
            } else {
                norm.domain
            };
            (norm.url, norm.dedup_key, dom, norm.hash)
        };

        if domain.is_empty() {
            continue;
        }
        if !req.include_domains.is_empty()
            && !req
                .include_domains
                .iter()
                .any(|d| domain_matches(&domain, d))
        {
            continue;
        }
        if req
            .exclude_domains
            .iter()
            .any(|d| domain_matches(&domain, d))
        {
            continue;
        }

        // Normalize or extract publication dates from explicit field, snippet prefix, or URL slug.
        let mut snippet = item.content.clone();
        let mut pub_date = item
            .published_date
            .as_deref()
            .and_then(|d| ffi::date_normalize(d, now_sec));
        if let Some((lead_iso, rest_off)) = ffi::date_take_leading(&snippet, now_sec) {
            if pub_date.is_none() {
                pub_date = Some(lead_iso);
            }
            if let Some(rest) = snippet.get(rest_off..) {
                snippet = rest.trim().to_owned();
            }
        }
        if pub_date.is_none() && !relayed {
            pub_date = ffi::date_from_url(&clean_url);
        }

        let contrib = rrf_scores[idx];
        let key = (hash, dedup_key);
        // Only infer a destination for an unambiguous relay and page pair.
        let title_key = (!title_counts.is_empty() && !item.title.trim().is_empty())
            .then(|| item.title.trim().to_ascii_lowercase())
            .filter(|title| title_counts.get(title) == Some(&2))
            .map(|title| (domain.clone(), title));
        let existing_idx = by_key.get(&key).copied().or_else(|| {
            let pi: usize = *by_host_title.get(title_key.as_ref()?)?;
            (pages[pi].relayed != relayed).then_some(pi)
        });

        if let Some(pi) = existing_idx {
            let page = &mut pages[pi];
            // Upgrade relay URL to real URL when a non-relay engine found the same page.
            if page.relayed && !relayed {
                page.url = clean_url;
                page.relayed = false;
                by_key.insert(key, pi);
            }
            // Multiple hits from one provider represent a single vote.
            if let Some(slot) = page
                .engines
                .iter()
                .position(|&engine| engine == item.engine)
            {
                let old = page.best_hits[slot];
                if contrib > rrf_scores[old] {
                    page.score += contrib - rrf_scores[old];
                    page.best_hits[slot] = idx;
                }
            } else {
                page.score += contrib;
                page.engines.push(item.engine);
                page.best_hits.push(idx);
            }
            if contrib > page.best_engine_score {
                page.best_engine_score = contrib;
                page.primary_engine = item.engine;
            }
            if page.published_date.is_none() && pub_date.is_some() {
                page.published_date = pub_date;
            }
            merge_snippets(&mut page.content, &snippet, &term_slices);
            if item.title.len() > page.title.len() && page.title.len() < 20 {
                page.title = item.title.clone();
            }
        } else {
            let pi = pages.len();
            by_key.insert(key, pi);
            if let Some(title_key) = title_key {
                by_host_title.entry(title_key).or_insert(pi);
            }
            let mut synthesized = String::new();
            merge_snippets(&mut synthesized, &snippet, &term_slices);
            pages.push(MergedPage {
                url: clean_url,
                relayed,
                domain,
                title: item.title.clone(),
                content: synthesized,
                published_date: pub_date,
                engines: vec![item.engine],
                best_hits: vec![idx],
                score: contrib,
                authority: 1.0,
                bonus: 0.0,
                primary_engine: item.engine,
                best_engine_score: contrib,
            });
        }
    }

    // Apply site authority, language match, path alignment, text relevance, and consensus.
    let mut scored_pages: Vec<MergedPage> = pages
        .into_iter()
        .filter(|p| !is_unsolicited_adult(query_adult, &p.domain, &p.title, &p.url))
        .filter(|p| !is_noise(&words, p))
        .filter_map(|mut p| {
            let cross_script = !query_has_ja && router::contains_japanese(&p.title);
            if cross_script
                && !words.slice().is_empty()
                && words.share(&[&p.title, &p.content, &p.url]) == 0.0
            {
                return None;
            }
            let mut auth = site_multiplier(&req.query, &words, &p.domain, category);
            auth *= path_alignment_multiplier(&words, &p.url, category);
            auth *= text_relevance_multiplier(
                &p.title,
                &p.url,
                &p.content,
                &term_slices,
                &bigram_slices,
            );
            auth *= noisy_path_multiplier(&req.query, &p.url);
            if cross_script {
                auth *= 0.5;
            }
            let consensus_extra = 0.14 * (p.engines.len().saturating_sub(1).min(3) as f64);
            p.authority = auth;
            p.bonus = p.score * auth * consensus_extra;
            Some(p)
        })
        .collect();

    let mut base_vec: Vec<f64> = scored_pages.iter().map(|p| p.score).collect();
    let mut auth_vec: Vec<f64> = scored_pages.iter().map(|p| p.authority).collect();
    let mut bonus_vec: Vec<f64> = scored_pages.iter().map(|p| p.bonus).collect();
    let mut decay_vec = vec![1.0; scored_pages.len()];
    let mut fused_vec = vec![0.0; scored_pages.len()];
    ffi::rank_fuse_batch(&base_vec, &auth_vec, &bonus_vec, &decay_vec, &mut fused_vec);
    for (p, &sc) in scored_pages.iter_mut().zip(&fused_vec) {
        p.score = sc;
    }

    scored_pages.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.relayed.cmp(&b.relayed))
            .then_with(|| a.url.cmp(&b.url))
    });

    // Collapse near-duplicate / syndicated articles across different domains.
    let collapse_limit = scored_pages.len().min(48);
    let fps: Vec<Vec<u64>> = scored_pages[..collapse_limit]
        .iter()
        .map(|p| title_fingerprint(&p.title))
        .collect();
    let mut dropped = vec![false; scored_pages.len()];
    for i in 0..collapse_limit {
        if dropped[i]
            || fps[i].len() < 4
            || is_protected_reference_domain(&scored_pages[i].domain)
        {
            continue;
        }
        for j in (i + 1)..collapse_limit {
            if dropped[j]
                || fps[j].len() < 4
                || scored_pages[j].domain == scored_pages[i].domain
                || is_protected_reference_domain(&scored_pages[j].domain)
            {
                continue;
            }
            if ffi::jaccard_u64(&fps[i], &fps[j]) >= 0.80 {
                dropped[j] = true;
                let dup_content = scored_pages[j].content.clone();
                let dup_date = scored_pages[j].published_date.clone();
                merge_snippets(&mut scored_pages[i].content, &dup_content, &term_slices);
                if scored_pages[i].published_date.is_none() && dup_date.is_some() {
                    scored_pages[i].published_date = dup_date;
                }
            }
        }
    }
    let mut idx_keep = 0usize;
    scored_pages.retain(|_| {
        let keep = !dropped[idx_keep];
        idx_keep += 1;
        keep
    });

    // Apply soft domain diversity decay and vertical spread, then fuse final scores in batch.
    if req.include_domains.is_empty() && !scored_pages.is_empty() {
        let mut seen_domains: HashMap<String, usize> = HashMap::new();
        let mut seen_verticals: [usize; EngineId::ALL.len()] = [0; EngineId::ALL.len()];
        base_vec.clear();
        auth_vec.clear();
        bonus_vec.clear();
        decay_vec.clear();
        for p in &scored_pages {
            let d_cnt = seen_domains
                .entry(diversity_host(&p.domain).to_owned())
                .or_insert(0);
            let dom_decay = match *d_cnt {
                0 => 1.0,
                1 => 0.80,
                2 => 0.60,
                _ => 0.45,
            };
            *d_cnt += 1;

            let v_decay = if category != QueryCategory::Academic
                && is_vertical_host_engine(p.primary_engine)
            {
                let v_cnt = &mut seen_verticals[p.primary_engine as usize];
                let factor = match *v_cnt {
                    0 | 1 => 1.0,
                    2 => 0.85,
                    _ => 0.65,
                };
                *v_cnt += 1;
                factor
            } else {
                1.0
            };

            // `p.score` already holds `base * authority + bonus`; apply decay via `rank_fuse_batch`.
            base_vec.push(p.score);
            auth_vec.push(1.0);
            bonus_vec.push(0.0);
            decay_vec.push(dom_decay * v_decay);
        }
        fused_vec.resize(scored_pages.len(), 0.0);
        ffi::rank_fuse_batch(&base_vec, &auth_vec, &bonus_vec, &decay_vec, &mut fused_vec);
        for (p, &sc) in scored_pages.iter_mut().zip(&fused_vec) {
            p.score = sc;
        }
        scored_pages.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| a.relayed.cmp(&b.relayed))
                .then_with(|| a.url.cmp(&b.url))
        });
    }

    let apply_cap = req.include_domains.is_empty() && req.max_per_domain > 0;
    let mut domain_counts: HashMap<String, usize> = HashMap::new();
    let mut out = Vec::with_capacity(req.max_results.min(scored_pages.len()));
    let mut total_chars = 0usize;

    for p in scored_pages {
        if out.len() >= req.max_results {
            break;
        }
        if apply_cap {
            let cap = effective_domain_cap(category, &p.domain, req.max_per_domain);
            let cnt = domain_counts.entry(p.domain.clone()).or_insert(0);
            if *cnt >= cap {
                continue;
            }
            *cnt += 1;
        }
        let mut content = p.content;
        if req.max_chars > 0 {
            let rem = req.max_chars.saturating_sub(total_chars);
            if rem == 0 {
                content.clear();
            } else if content.len() > rem {
                let mut cut = rem;
                while cut > 0 && !content.is_char_boundary(cut) {
                    cut -= 1;
                }
                content.truncate(cut);
            }
            total_chars += content.len();
        }
        out.push(RankedResult {
            rank: out.len() + 1,
            url: p.url,
            title: p.title,
            content,
            engine: p.primary_engine,
            engines: p.engines,
            positions: p
                .best_hits
                .into_iter()
                .map(|i| raw_items[i].position)
                .collect(),
            score: p.score,
            category: p.primary_engine.category_str(),
            domain: p.domain,
            published_date: p.published_date,
            relayed: p.relayed,
        });
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(url: &str, position: usize) -> RawResult {
        RawResult {
            url: url.to_owned(),
            title: "Example title".to_owned(),
            content: "Shared Text 日本語".to_owned(),
            engine: EngineId::Brave,
            position,
            published_date: None,
            host_hint: "WWW.Example.org".to_owned(),
            is_second_query: false,
        }
    }

    fn ranked(items: &[RawResult]) -> Vec<RankedResult> {
        let req = SearchRequest {
            max_per_domain: 0,
            max_results: 100,
            ..Default::default()
        };
        rank_results(&req, QueryCategory::EnGeneral, items, 1_798_329_600)
    }

    #[test]
    fn provider_votes_once_across_queries_and_batches() {
        let best = hit("https://example.org/page", 1);
        let mut weaker = hit(&best.url, 6);
        weaker.is_second_query = true;
        let mut batch = vec![weaker; 64];
        batch.push(best.clone());
        let expected = ranked(&[best])[0].score;
        for _ in 0..2 {
            let results = ranked(&batch);
            assert_eq!(results.len(), 1);
            assert_eq!(results[0].positions, [1]);
            assert_eq!(results[0].content, "Shared Text 日本語");
            assert_eq!(results[0].score, expected);
            batch.reverse();
        }
    }

    #[test]
    fn ambiguous_relay_titles_stay_separate() {
        let real = hit("https://example.org/a", 1);
        let relay = hit("https://search.brave.com/go/one", 2);
        let pair = ranked(&[relay.clone(), real.clone()]);
        assert_eq!(pair.len(), 1);
        assert_eq!(pair[0].url, real.url);
        let other = hit("https://example.org/b", 3);
        assert_eq!(ranked(&[real, relay, other]).len(), 3);
    }

    #[test]
    fn domain_labels_are_utf8_safe_and_specific() {
        assert!(!has_domain_label("日本語.jp", "rust"));
        assert!(!has_domain_label("rust-other.com", "rust"));
        assert!(has_domain_label("doc.rust-lang.org", "rust"));
    }

    fn dated(url: &str, title: &str, content: &str, published_date: Option<&str>) -> RawResult {
        RawResult {
            url: url.to_owned(),
            title: title.to_owned(),
            content: content.to_owned(),
            engine: EngineId::Brave,
            position: 1,
            published_date: published_date.map(str::to_owned),
            host_hint: String::new(),
            is_second_query: false,
        }
    }

    #[test]
    fn pub_date_falls_back_to_url_and_snippet_prefix() {
        let items = vec![
            dated(
                "https://example.org/news/2025/04/01/post-a",
                "Post A",
                "Body text without dates",
                None,
            ),
            dated(
                "https://example.org/post-b",
                "Post B",
                "2025/03/05 - Snippet body text",
                None,
            ),
            dated(
                "https://example.org/post-c",
                "Post C",
                "Explicit field",
                Some("2025年4月1日"),
            ),
        ];
        let out = ranked(&items);
        assert_eq!(out.len(), 3);
        let by_title = |t: &str| out.iter().find(|r| r.title == t).unwrap();
        assert_eq!(
            by_title("Post A").published_date.as_deref(),
            Some("2025-04-01")
        );
        assert_eq!(
            by_title("Post B").published_date.as_deref(),
            Some("2025-03-05")
        );
        assert_eq!(by_title("Post B").content, "Snippet body text");
        assert_eq!(
            by_title("Post C").published_date.as_deref(),
            Some("2025-04-01")
        );
    }

    #[test]
    fn year_only_prefix_snippet_is_not_mangled() {
        let items = vec![dated(
            "https://example.org/history",
            "History page",
            "2025 was a year of changes in rust",
            None,
        )];
        let out = ranked(&items);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].content, "2025 was a year of changes in rust");
        assert!(out[0].published_date.is_none());
    }

    #[test]
    fn multi_engine_consensus_lifts_and_domain_decay_diversifies() {
        let items = vec![
            RawResult {
                url: "https://single.example.com/pos1".to_owned(),
                title: "Single engine top hit".to_owned(),
                content: "Single engine summary".to_owned(),
                engine: EngineId::YahooJp,
                position: 1,
                published_date: None,
                host_hint: String::new(),
                is_second_query: false,
            },
            RawResult {
                url: "https://single.example.com/pos2".to_owned(),
                title: "Single engine second hit".to_owned(),
                content: "Another page on the same host".to_owned(),
                engine: EngineId::YahooJp,
                position: 2,
                published_date: None,
                host_hint: String::new(),
                is_second_query: false,
            },
            RawResult {
                url: "https://diverse.example.org/guide".to_owned(),
                title: "Diverse host guide".to_owned(),
                content: "Distinct domain rank 3".to_owned(),
                engine: EngineId::Brave,
                position: 3,
                published_date: None,
                host_hint: String::new(),
                is_second_query: false,
            },
            RawResult {
                url: "https://consensus.example.net/home".to_owned(),
                title: "Consensus authoritative answer".to_owned(),
                content: "Returned by two independent engines".to_owned(),
                engine: EngineId::YahooJp,
                position: 2,
                published_date: None,
                host_hint: String::new(),
                is_second_query: false,
            },
            RawResult {
                url: "https://consensus.example.net/home".to_owned(),
                title: "Consensus authoritative answer".to_owned(),
                content: "Returned by two independent engines".to_owned(),
                engine: EngineId::Brave,
                position: 2,
                published_date: None,
                host_hint: String::new(),
                is_second_query: false,
            },
        ];
        let req = SearchRequest {
            max_per_domain: 3,
            max_results: 10,
            ..Default::default()
        };
        let out = rank_results(&req, QueryCategory::EnGeneral, &items, 1_798_329_600);
        assert_eq!(out[0].domain, "consensus.example.net");
        assert_eq!(out[1].domain, "single.example.com");
        // Diverse host at pos 3 (1/9 = 0.1111) beats decayed 2nd hit on single.example.com (0.8 * 1/8 = 0.10).
        assert_eq!(out[2].domain, "diverse.example.org");
        assert_eq!(out[3].url, "https://single.example.com/pos2");
    }

    #[test]
    fn syndicated_near_duplicates_collapse_and_merge_metadata() {
        let items = vec![
            RawResult {
                url: "https://primary.news.org/story-1".to_owned(),
                title: "Global renewable energy capacity reaches record high".to_owned(),
                content: "Primary report summary".to_owned(),
                engine: EngineId::YahooJp,
                position: 1,
                published_date: None,
                host_hint: String::new(),
                is_second_query: false,
            },
            RawResult {
                url: "https://mirror.aggregator.net/copy-1".to_owned(),
                title: "Global renewable energy capacity reaches record high".to_owned(),
                content: "Detailed mirror paragraph with extra context".to_owned(),
                engine: EngineId::Brave,
                position: 3,
                published_date: Some("2026-12-20".to_owned()),
                host_hint: String::new(),
                is_second_query: false,
            },
            RawResult {
                url: "https://en.wikipedia.org/wiki/Renewable_energy".to_owned(),
                title: "Global renewable energy capacity reaches record high".to_owned(),
                content: "Protected reference page".to_owned(),
                engine: EngineId::Wikipedia,
                position: 1,
                published_date: None,
                host_hint: String::new(),
                is_second_query: false,
            },
        ];
        let req = SearchRequest::default();
        let out = rank_results(&req, QueryCategory::EnGeneral, &items, 1_798_329_600);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].url, "https://primary.news.org/story-1");
        assert_eq!(out[0].published_date.as_deref(), Some("2026-12-20"));
        assert!(out[0].content.contains("extra context"));
        assert_eq!(out[1].domain, "en.wikipedia.org");
    }

    #[test]
    fn ffi_kernels_and_vertical_spread_work_end_to_end() {
        assert_ne!(ffi::hash64_fast(b"rxng"), 0);
        assert_eq!(ffi::hash64_fast(b"rxng"), ffi::hash64_fast(b"rxng"));

        let a = [10u64, 20, 30, 40];
        let b = [20u64, 30, 40, 50];
        assert!((ffi::jaccard_u64(&a, &b) - 0.6).abs() < 1e-12);

        let mask = ffi::term_hits_mask(
            b"/std/sync/Mutex.html",
            &[b"mutex", b"async", b"sync"],
        );
        assert_eq!(mask, 0b101);

        let mut fused = [0.0; 2];
        ffi::rank_fuse_batch(&[2.0, 3.0], &[1.5, 2.0], &[0.5, 1.0], &[0.8, 0.5], &mut fused);
        assert!((fused[0] - 2.8).abs() < 1e-12);
        assert!((fused[1] - 3.5).abs() < 1e-12);

        let mut items = Vec::new();
        for pos in 1..=5 {
            items.push(RawResult {
                url: format!("https://github.com/org/repo{pos}"),
                title: format!("Repo {pos}"),
                content: "rust async runtime".to_owned(),
                engine: EngineId::Github,
                position: pos,
                published_date: None,
                host_hint: String::new(),
                is_second_query: false,
            });
        }
        items.push(RawResult {
            url: "https://docs.rs/tokio/latest/tokio/".to_owned(),
            title: "tokio - Rust".to_owned(),
            content: "rust async runtime".to_owned(),
            engine: EngineId::YahooJp,
            position: 4,
            published_date: None,
            host_hint: String::new(),
            is_second_query: false,
        });
        let req = SearchRequest {
            query: "rust async runtime".to_owned(),
            ..SearchRequest::default()
        };
        let out = rank_results(&req, QueryCategory::Tech, &items, 1_798_329_600);
        assert_eq!(out[0].domain, "docs.rs");
        assert!(out.iter().filter(|r| r.domain == "github.com").count() <= 2);
    }

    #[test]
    fn query_cues_respect_word_boundaries() {
        for query in [
            "イエロー",
            "スーパーエロ",
            "adulthood",
            "pornography",
            "xxx2",
            "r-180",
        ] {
            assert!(!query_has_adult_intent(query), "{query}");
        }
        for query in ["イエロー エロ動画", "日英NSFW", "(R-18)", "adult"] {
            assert!(query_has_adult_intent(query), "{query}");
        }
        let url = "https://example.org/events/tokio";
        for query in ["prevent", "listening", "archived", "multithreading"] {
            assert!(noisy_path_multiplier(query, url) < 1.0);
        }
        assert_eq!(noisy_path_multiplier("event list", url), 1.0);
    }

    #[test]
    fn snippet_work_is_bounded() {
        assert_eq!(split_sentences(&"文。".repeat(1000)).len(), MAX_SENTENCES);
        let mut merged = String::new();
        merge_snippets(
            &mut merged,
            &format!("{}。 marker", "文".repeat(1000)),
            &[b"marker"],
        );
        assert!(!merged.is_empty() && !merged.contains("marker"));
    }

    #[test]
    fn simhash_deduplicates_sentences_and_prioritizes_query_density() {
        let a = simhash_256("Tokio is an asynchronous runtime for the Rust programming language.");
        let b = simhash_256("Tokio is an asynchronous runtime for the Rust programming language!");
        let c = simhash_256("PostgreSQL MVCC vacuum internals and transaction ID wraparound.");
        assert_eq!(ffi::simhash_hamming_256(&a, &a), 0);
        assert!(ffi::simhash_hamming_256(&a, &b) <= 28);
        assert!(ffi::simhash_hamming_256(&a, &c) > 28);

        let terms: [&[u8]; 3] = [b"tokio", b"async", b"runtime"];
        let mut snippet = String::from(
            "Cookie notice for all visitors. Tokio is an async runtime in Rust. Cookie notice for all visitors.",
        );
        merge_snippets(
            &mut snippet,
            "Tokio is an async runtime in Rust. Task scheduling uses work-stealing.",
            &terms,
        );
        assert!(snippet.starts_with("Tokio is an async runtime in Rust."));
        assert_eq!(snippet.matches("Cookie notice").count(), 1);
        assert!(snippet.contains("Task scheduling"));
        assert!(snippet.len() <= SNIPPET_TARGET_BYTES);
    }

    #[test]
    fn avx2_title_relevance_and_noisy_path_demotion_work() {
        let items = vec![
            RawResult {
                url: "https://lists.example.org/events/2026/tokio-meetup".to_owned(),
                title: "Tokio Async Runtime Meetup".to_owned(),
                content: "Community meetup schedule".to_owned(),
                engine: EngineId::Brave,
                position: 1,
                published_date: None,
                host_hint: String::new(),
                is_second_query: false,
            },
            RawResult {
                url: "https://guide.example.org/tokio-async-runtime".to_owned(),
                title: "Tokio Async Runtime Internals".to_owned(),
                content: "Scheduler and I/O driver overview".to_owned(),
                engine: EngineId::Brave,
                position: 2,
                published_date: None,
                host_hint: String::new(),
                is_second_query: false,
            },
            RawResult {
                url: "https://offtopic.example.org/misc".to_owned(),
                title: "General Programming Notes".to_owned(),
                content: "Mentions tokio briefly in passing".to_owned(),
                engine: EngineId::Brave,
                position: 1,
                published_date: None,
                host_hint: String::new(),
                is_second_query: false,
            },
        ];
        let req = SearchRequest {
            query: "tokio async runtime".to_owned(),
            max_results: 10,
            ..Default::default()
        };
        let out = rank_results(&req, QueryCategory::Tech, &items, 1_798_329_600);
        assert_eq!(out[0].url, "https://guide.example.org/tokio-async-runtime");
        assert!(out[0].score > out[1].score);
        assert_eq!(out[1].url, "https://lists.example.org/events/2026/tokio-meetup");
        assert_eq!(out[2].url, "https://offtopic.example.org/misc");
        assert!(out[1].score > out[2].score);

        // When the query explicitly asks for events, /events/ is not demoted.
        let req_events = SearchRequest {
            query: "tokio async runtime events".to_owned(),
            max_results: 10,
            ..Default::default()
        };
        assert_eq!(
            noisy_path_multiplier(&req_events.query, "https://lists.example.org/events/2026/tokio"),
            1.0
        );
        assert!(
            noisy_path_multiplier("tokio async runtime", "https://lists.example.org/events/2026/tokio")
                < 1.0
        );
    }
}
