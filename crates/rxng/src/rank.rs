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
    "エロ",
    "同人",
];

fn query_has_adult_intent(query: &str) -> bool {
    ADULT_QUERY_CUES
        .iter()
        .any(|cue| ffi::memmem_ci(query.as_bytes(), cue.as_bytes()).is_some())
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
        out.push(ffi::hash64_fast(run[start..end].as_bytes()));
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

fn merge_snippets(existing: &mut String, incoming: &str) {
    let inc = incoming.trim();
    if inc.is_empty() {
        return;
    }
    if existing.is_empty() {
        existing.push_str(inc);
        return;
    }
    // Keep richer snippet up to ~420 bytes without duplicating identical prefixes.
    let probe_len = inc.len().min(32);
    let mut boundary = probe_len;
    while boundary > 0 && !inc.is_char_boundary(boundary) {
        boundary -= 1;
    }
    let mut prefix = [0u8; 32];
    prefix[..boundary].copy_from_slice(&inc.as_bytes()[..boundary]);
    prefix[..boundary].make_ascii_lowercase();
    if boundary > 0 && ffi::memmem_ci(existing.as_bytes(), &prefix[..boundary]).is_some() {
        if inc.len() > existing.len() {
            *existing = inc.to_owned();
        }
        return;
    }
    if existing.len() < 280 {
        existing.push_str(" ... ");
        existing.push_str(inc);
        if existing.len() > 460 {
            let mut cut = 460;
            while cut > 0 && !existing.is_char_boundary(cut) {
                cut -= 1;
            }
            existing.truncate(cut);
        }
    }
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
            merge_snippets(&mut page.content, &snippet);
            if item.title.len() > page.title.len() && page.title.len() < 20 {
                page.title = item.title.clone();
            }
        } else {
            let pi = pages.len();
            by_key.insert(key, pi);
            if let Some(title_key) = title_key {
                by_host_title.entry(title_key).or_insert(pi);
            }
            pages.push(MergedPage {
                url: clean_url,
                relayed,
                domain,
                title: item.title.clone(),
                content: snippet,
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

    // Apply site authority, language match, path alignment, and cross-engine consensus.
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
                merge_snippets(&mut scored_pages[i].content, &dup_content);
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
}
