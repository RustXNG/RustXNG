//! Zero-DOM AVX2-accelerated search engine request builders and response parsers (25 engines).

use crate::doc_catalog;
use crate::ffi::{self, HttpIdentity, HttpPool, HttpRequestSpec, HttpResponse};
use crate::json::{self, Json};
use crate::types::{
    EngineErrorKind, EngineFailure, EngineId, InstantAnswer, RankedResult, RawResult,
    SearchRequest, TimeRange,
};
use crate::words::Words;

pub enum ParsedEngine {
    Ok {
        results: Vec<RawResult>,
        set_cookies: Vec<String>,
        session_token: Option<String>,
    },
    Err(EngineFailure),
}

pub fn url_encode(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len() * 2);
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else if b == b' ' {
            out.push('+');
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0F) as usize] as char);
        }
    }
    out
}

pub fn url_encode_path_segment(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len() * 2);
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~' | b'(' | b')' | b':') {
            out.push(b as char);
        } else if b == b' ' {
            out.push('_');
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0F) as usize] as char);
        }
    }
    out
}

/// Applies `site:` domain clause for engines that support it when `--include-domains` has 1..=6 domains.
pub fn effective_query(engine: EngineId, query: &str, include_domains: &[String]) -> String {
    if !engine.supports_site_op()
        || include_domains.is_empty()
        || include_domains.len() > 6
        || query.contains("site:")
    {
        return query.to_owned();
    }
    if include_domains.len() == 1 {
        format!("{} site:{}", query, include_domains[0])
    } else {
        let joined: Vec<String> = include_domains
            .iter()
            .map(|d| format!("site:{d}"))
            .collect();
        format!("{} ({})", query, joined.join(" OR "))
    }
}

/// Zero-DOM balanced HTML element finder backed by AVX2 `html_scan_structural`.
fn find_balanced_elements<'a>(
    html: &'a str,
    tag_lower: &str,
    required_attrs: &[&str],
    max_items: usize,
) -> Vec<(&'a str, &'a str)> {
    let bytes = html.as_bytes();
    let tag_bytes = tag_lower.as_bytes();
    let mut out = Vec::new();
    let mut pos = 0usize;

    while pos < bytes.len() && out.len() < max_items {
        let next = ffi::html_scan_structural(bytes, pos);
        if next >= bytes.len() {
            break;
        }
        if bytes[next] != b'<' {
            pos = next + 1;
            continue;
        }
        let after_lt = next + 1;
        if after_lt + tag_bytes.len() >= bytes.len() {
            break;
        }
        if !bytes[after_lt..after_lt + tag_bytes.len()].eq_ignore_ascii_case(tag_bytes) {
            pos = after_lt;
            continue;
        }
        let boundary = bytes[after_lt + tag_bytes.len()];
        if !matches!(boundary, b' ' | b'\t' | b'\r' | b'\n' | b'>' | b'/') {
            pos = after_lt;
            continue;
        }
        // Locate closing '>' of opening tag respecting quotes.
        let Some(tag_end) = find_tag_close(bytes, after_lt + tag_bytes.len()) else {
            break;
        };
        let open_tag = &html[next..=tag_end];
        let attrs_ok = required_attrs
            .iter()
            .all(|needle| ffi::memmem_ci(open_tag.as_bytes(), needle.as_bytes()).is_some());
        if !attrs_ok {
            pos = tag_end + 1;
            continue;
        }
        if tag_end > next && bytes[tag_end - 1] == b'/' {
            out.push((open_tag, ""));
            pos = tag_end + 1;
            continue;
        }
        // Scan forward for matching balanced closing tag `</tag>`.
        let inner_start = tag_end + 1;
        let mut depth = 1usize;
        let mut cur = inner_start;
        let mut inner_end = bytes.len();
        while cur < bytes.len() {
            let p = ffi::html_scan_structural(bytes, cur);
            if p >= bytes.len() {
                break;
            }
            if bytes[p] != b'<' {
                cur = p + 1;
                continue;
            }
            let is_close = bytes.get(p + 1) == Some(&b'/');
            let name_start = if is_close { p + 2 } else { p + 1 };
            if name_start + tag_bytes.len() <= bytes.len()
                && bytes[name_start..name_start + tag_bytes.len()].eq_ignore_ascii_case(tag_bytes)
            {
                let after = bytes
                    .get(name_start + tag_bytes.len())
                    .copied()
                    .unwrap_or(b'>');
                if matches!(after, b' ' | b'\t' | b'\r' | b'\n' | b'>' | b'/')
                    && let Some(gt) = find_tag_close(bytes, name_start + tag_bytes.len())
                {
                    if is_close {
                        depth -= 1;
                        if depth == 0 {
                            inner_end = p;
                            cur = gt + 1;
                            break;
                        }
                    } else if bytes[gt - 1] != b'/' {
                        depth += 1;
                    }
                    cur = gt + 1;
                    continue;
                }
            }
            cur = p + 1;
        }
        out.push((open_tag, &html[inner_start..inner_end]));
        pos = cur;
    }
    out
}

fn find_tag_close(bytes: &[u8], mut pos: usize) -> Option<usize> {
    let mut quote = 0u8;
    while pos < bytes.len() {
        let p = ffi::html_scan_structural(bytes, pos);
        if p >= bytes.len() {
            return None;
        }
        let b = bytes[p];
        if quote != 0 {
            if b == quote {
                quote = 0;
            }
        } else if b == b'"' || b == b'\'' {
            quote = b;
        } else if b == b'>' {
            return Some(p);
        }
        pos = p + 1;
    }
    None
}

fn extract_attr(tag: &str, attr_lower: &str) -> Option<String> {
    let bytes = tag.as_bytes();
    let mut pos = 0usize;
    while let Some(idx) = ffi::memmem_ci(&bytes[pos..], attr_lower.as_bytes()) {
        let abs = pos + idx;
        let prev_ok = abs == 0
            || matches!(
                bytes[abs - 1],
                b' ' | b'\t' | b'\r' | b'\n' | b'<' | b'/'
            );
        let after = abs + attr_lower.len();
        if prev_ok && after < bytes.len() {
            let mut p = after;
            while p < bytes.len() && bytes[p].is_ascii_whitespace() {
                p += 1;
            }
            if p < bytes.len() && bytes[p] == b'=' {
                p += 1;
                while p < bytes.len() && bytes[p].is_ascii_whitespace() {
                    p += 1;
                }
                if p < bytes.len() {
                    let val_slice = if bytes[p] == b'"' || bytes[p] == b'\'' {
                        let q = bytes[p];
                        let s = p + 1;
                        let e = bytes[s..].iter().position(|&b| b == q).map(|x| s + x)?;
                        &tag[s..e]
                    } else {
                        let s = p;
                        let e = bytes[s..]
                            .iter()
                            .position(|&b| b.is_ascii_whitespace() || b == b'>')
                            .map_or(bytes.len(), |x| s + x);
                        &tag[s..e]
                    };
                    return Some(ffi::decode_entities(val_slice));
                }
            }
        }
        pos = after;
    }
    None
}

fn extract_xml_tag<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    let open1 = format!("<{tag}>");
    let open2 = format!("<{tag} ");
    let close = format!("</{tag}>");
    let start_pos = xml.find(&open1).map(|i| i + open1.len()).or_else(|| {
        let i = xml.find(&open2)?;
        let gt = xml[i..].find('>')?;
        Some(i + gt + 1)
    })?;
    let end_rel = xml[start_pos..].find(&close)?;
    let raw = xml[start_pos..start_pos + end_rel].trim();
    if let Some(rest) = raw.strip_prefix("<![CDATA[")
        && let Some(inner) = rest.strip_suffix("]]>")
    {
        return Some(inner);
    }
    Some(raw)
}

pub fn is_web_url(url: &str) -> bool {
    (url.starts_with("http://") || url.starts_with("https://"))
        && !url.contains("search.brave.com/go/")
        && !url.starts_with("https://www.google.com/goto?")
}

fn host_from_cite(cite: &str) -> Option<String> {
    let after = cite.find("://").map_or(cite, |i| &cite[i + 3..]);
    let end = after.find([' ', '/', '›', '>']).unwrap_or(after.len());
    let host = after[..end].trim_matches([' ', '/', '›', '.']);
    if host.contains('.') && !host.is_empty() {
        Some(host.to_ascii_lowercase())
    } else {
        None
    }
}

fn now_unix_sec() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// ISO date from the first date-like `tag` element whose attributes contain `class_needle`.
fn el_date(card: &str, tag: &str, class_needle: &str, now_sec: i64) -> Option<String> {
    find_balanced_elements(card, tag, &[class_needle], 1)
        .into_iter()
        .find_map(|(_, inner)| {
            let text = ffi::html_to_text(inner, 48);
            text.chars().any(|c| c.is_ascii_digit())
                .then(|| ffi::date_normalize(&text, now_sec))
                .flatten()
        })
}

/// Splits a leading date (plus separator) off snippet text, returning (ISO, rest).
fn take_leading_date(snippet: &str, now_sec: i64) -> Option<(String, &str)> {
    let (iso, off) = ffi::date_take_leading(snippet, now_sec)?;
    let rest = snippet.get(off..)?;
    Some((iso, rest.trim()))
}

/// Converts Unix epoch seconds to `YYYY-MM-DD` (Hinnant civil-from-days).
fn epoch_to_iso_date(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

/// Dedicated span date, else leading snippet date (stripped), else URL path date.
fn result_date(card: &str, span_specs: &[(&str, &str)], snippet: &mut String, url: &str, now_sec: i64) -> Option<String> {
    for (tag, class_needle) in span_specs {
        if let Some(iso) = el_date(card, tag, class_needle, now_sec) {
            return Some(iso);
        }
    }
    if let Some((iso, rest)) = take_leading_date(snippet, now_sec) {
        *snippet = rest.to_owned();
        return Some(iso);
    }
    if is_web_url(url) {
        return ffi::date_from_url(url);
    }
    None
}

pub fn map_http_err(engine: EngineId, resp: &HttpResponse) -> EngineFailure {
    let detail_or = |fallback: &str| {
        if resp.error_detail.is_empty() { fallback } else { &resp.error_detail }.to_owned()
    };
    let (kind, detail) = match resp.err {
        ffi::HttpErr::Timeout => (EngineErrorKind::Timeout, "request timed out".to_owned()),
        ffi::HttpErr::Cancelled => (
            EngineErrorKind::Timeout,
            "stopped early after sufficient results".to_owned(),
        ),
        ffi::HttpErr::TooLarge => (
            EngineErrorKind::Network,
            detail_or("response exceeded size limit"),
        ),
        ffi::HttpErr::SsrfBlocked => (EngineErrorKind::Blocked, "SSRF guard blocked destination".to_owned()),
        ffi::HttpErr::Network | ffi::HttpErr::InvalidReq => (
            EngineErrorKind::Network,
            detail_or("transport error"),
        ),
        ffi::HttpErr::Ok => (EngineErrorKind::Network, format!("HTTP {}", resp.status_code)),
    };
    EngineFailure {
        engine,
        kind,
        detail,
        http_status: resp.status_code,
        elapsed_ms: resp.elapsed_ms,
        retry_after_secs: resp.retry_after_secs,
    }
}

/// Builds a single-roundtrip HTTP request for engines that can run directly in `curl_multi`.
pub fn build_single_req(
    tag: u32,
    engine: EngineId,
    query: &str,
    req: &SearchRequest,
    is_japanese: bool,
    identity: HttpIdentity,
    cookie: Option<String>,
) -> Option<HttpRequestSpec> {
    let q = effective_query(engine, query, &req.include_domains);
    let enc = url_encode(&q);
    let lang_hdr = if is_japanese {
        "ja,en-US;q=0.8,en;q=0.6"
    } else {
        "en-US,en;q=0.9"
    };
    let timeout = req.timeout_ms.clamp(1_000, 15_000);

    let mut spec = match engine {
        EngineId::YahooJp => {
            let period = match req.time_range {
                TimeRange::Any => "",
                TimeRange::Day => "&vd=d",
                TimeRange::Week => "&vd=w",
                TimeRange::Month => "&vd=m1",
                TimeRange::Year => "&vd=y",
            };
            let mut s = HttpRequestSpec::get(
                tag,
                format!("https://search.yahoo.co.jp/search?p={enc}&ei=UTF-8{period}"),
            );
            s.identity = identity;
            s.accept_language = Some("ja,en-US;q=0.8,en;q=0.6".to_owned());
            s.cookie = cookie;
            s
        }
        EngineId::Brave => {
            let period = match req.time_range {
                TimeRange::Any => "",
                TimeRange::Day => "&tf=pd",
                TimeRange::Week => "&tf=pw",
                TimeRange::Month => "&tf=pm",
                TimeRange::Year => "&tf=py",
            };
            let mut s = HttpRequestSpec::get(
                tag,
                format!("https://search.brave.com/search?q={enc}&source=web{period}"),
            );
            s.identity = identity;
            s.accept_language = Some(lang_hdr.to_owned());
            s.cookie = cookie;
            s
        }
        EngineId::Bing => {
            let mut s = HttpRequestSpec::get(tag, format!("https://www.bing.com/search?q={enc}"));
            s.identity = identity;
            s.accept_language = Some(lang_hdr.to_owned());
            s.cookie = cookie;
            s
        }
        EngineId::Google => {
            let period = match req.time_range {
                TimeRange::Any => "",
                TimeRange::Day => "&tbs=qdr:d",
                TimeRange::Week => "&tbs=qdr:w",
                TimeRange::Month => "&tbs=qdr:m",
                TimeRange::Year => "&tbs=qdr:y",
            };
            let hl = if is_japanese { "ja" } else { "en" };
            let mut s = HttpRequestSpec::get(
                tag,
                format!("https://www.google.com/search?q={enc}&hl={hl}&gbv=1{period}"),
            );
            s.identity = identity;
            s.accept_language = Some(lang_hdr.to_owned());
            s.cookie = cookie;
            s
        }
        EngineId::GoogleNews => {
            let q_time = match req.time_range {
                TimeRange::Any => q.clone(),
                TimeRange::Day => format!("{q} when:1d"),
                TimeRange::Week => format!("{q} when:7d"),
                TimeRange::Month => format!("{q} when:30d"),
                TimeRange::Year => format!("{q} when:1y"),
            };
            let loc = if is_japanese {
                "hl=ja&gl=JP&ceid=JP:ja"
            } else {
                "hl=en-US&gl=US&ceid=US:en"
            };
            let mut s = HttpRequestSpec::get(
                tag,
                format!("https://news.google.com/rss/search?q={}&{loc}", url_encode(&q_time)),
            );
            s.identity = identity;
            s.accept_language = Some(lang_hdr.to_owned());
            s.extra_headers = Some("Accept: application/rss+xml, application/xml;q=0.9".to_owned());
            s
        }
        EngineId::Mwmbl => {
            let mut s = HttpRequestSpec::get(
                tag,
                format!("https://api.mwmbl.org/api/v2/search/?q={enc}"),
            );
            s.extra_headers = Some("Accept: application/json".to_owned());
            s
        }
        EngineId::Mojeek => {
            let mut s = HttpRequestSpec::get(tag, format!("https://www.mojeek.com/search?q={enc}"));
            s.identity = identity;
            s.accept_language = Some(lang_hdr.to_owned());
            s.cookie = Some(if is_japanese {
                "lb=ja; arc=JP".to_owned()
            } else {
                "lb=en; arc=US".to_owned()
            });
            s
        }
        EngineId::Marginalia => {
            let key = std::env::var("MARGINALIA_API_KEY").unwrap_or_else(|_| "public".to_owned());
            let mut s = HttpRequestSpec::get(
                tag,
                format!("https://api.marginalia.nu/{key}/search/{enc}?count=10"),
            );
            s.extra_headers = Some("Accept: application/json".to_owned());
            s
        }
        EngineId::Mdn => {
            let loc = if is_japanese { "ja" } else { "en-US" };
            let mut s = HttpRequestSpec::get(
                tag,
                format!("https://developer.mozilla.org/api/v1/search?q={enc}&locale={loc}&page=1"),
            );
            s.extra_headers = Some("Accept: application/json".to_owned());
            s
        }
        EngineId::Zenn => {
            let order = match req.time_range {
                TimeRange::Day | TimeRange::Week => "daily",
                _ => "alltime",
            };
            let mut s = HttpRequestSpec::get(
                tag,
                format!("https://zenn.dev/api/search?q={enc}&order={order}&source=articles"),
            );
            s.extra_headers = Some("Accept: application/json".to_owned());
            s
        }
        EngineId::Qiita => {
            let per_page = req.max_results.clamp(6, 8);
            let mut s = HttpRequestSpec::get(
                tag,
                format!("https://qiita.com/api/v2/items?query={enc}&per_page={per_page}"),
            );
            s.extra_headers = Some("Accept: application/json".to_owned());
            s.max_body_bytes = 8 * 1024 * 1024;
            s
        }
        EngineId::StackExchange => {
            let mut s = HttpRequestSpec::get(
                tag,
                format!(
                    "https://api.stackexchange.com/2.3/search/advanced?order=desc&sort=relevance&q={enc}&site=stackoverflow&pagesize=10"
                ),
            );
            s.extra_headers = Some("Accept: application/json".to_owned());
            s
        }
        EngineId::Github => {
            let mut s = HttpRequestSpec::get(
                tag,
                format!("https://api.github.com/search/repositories?q={enc}&per_page=10"),
            );
            let mut hdrs = "Accept: application/vnd.github+json".to_owned();
            if let Ok(tok) = std::env::var("GITHUB_TOKEN")
                && !tok.trim().is_empty()
            {
                hdrs.push_str(&format!("\nAuthorization: Bearer {}", tok.trim()));
            }
            s.extra_headers = Some(hdrs);
            s
        }
        EngineId::HackerNews => {
            let mut s = HttpRequestSpec::get(
                tag,
                format!(
                    "https://hn.algolia.com/api/v1/search?query={enc}&tags=story&hitsPerPage=10"
                ),
            );
            s.extra_headers = Some("Accept: application/json".to_owned());
            s
        }
        EngineId::CratesIo => {
            let mut s = HttpRequestSpec::get(
                tag,
                format!("https://crates.io/api/v1/crates?q={enc}&per_page=10"),
            );
            s.extra_headers = Some("Accept: application/json".to_owned());
            s
        }
        EngineId::Arxiv => {
            let words = Words::of(&q);
            let sq = if words.is_long() {
                words
                    .slice()
                    .iter()
                    .take(8)
                    .map(|w| format!("all:{w}"))
                    .collect::<Vec<_>>()
                    .join(" OR ")
            } else {
                format!("all:{q}")
            };
            HttpRequestSpec::get(
                tag,
                format!(
                    "https://export.arxiv.org/api/query?search_query={}&start=0&max_results=10",
                    url_encode(&sq)
                ),
            )
        }
        EngineId::OpenAlex => {
            let mut s = HttpRequestSpec::get(
                tag,
                format!(
                    "https://api.openalex.org/works?search={enc}&per-page=10&select=id,doi,title,publication_year,publication_date,cited_by_count,primary_location,abstract_inverted_index"
                ),
            );
            s.extra_headers = Some("Accept: application/json".to_owned());
            s
        }
        EngineId::EuropePmc => {
            let mut s = HttpRequestSpec::get(
                tag,
                format!(
                    "https://www.ebi.ac.uk/europepmc/webservices/rest/search?query={enc}&format=json&pageSize=10&resultType=core"
                ),
            );
            s.extra_headers = Some("Accept: application/json".to_owned());
            s
        }
        EngineId::Dblp => {
            let mut s = HttpRequestSpec::get(
                tag,
                format!("https://api.dblp.org/v1/search/publ/api?q={enc}&format=json&h=10&c=0&app=rxng"),
            );
            s.extra_headers = Some("Accept: application/json".to_owned());
            s
        }
        EngineId::SemanticScholar => {
            let mut s = HttpRequestSpec::get(
                tag,
                format!(
                    "https://api.semanticscholar.org/graph/v1/paper/search?query={enc}&limit=10&fields=title,url,year,venue,abstract,publicationDate,externalIds"
                ),
            );
            s.extra_headers = Some("Accept: application/json".to_owned());
            s
        }
        EngineId::Wikipedia => {
            let host = if is_japanese { "ja" } else { "en" };
            let mut s = HttpRequestSpec::get(
                tag,
                format!(
                    "https://{host}.wikipedia.org/w/api.php?action=query&list=search&srsearch={enc}&srlimit=10&format=json&utf8=1"
                ),
            );
            s.extra_headers = Some("Accept: application/json".to_owned());
            s
        }
        EngineId::EgovLaws => {
            let law_name = detect_jp_law_name(&q);
            let url = if let Some(name) = law_name {
                format!(
                    "https://laws.e-gov.go.jp/api/2/laws?law_title={}&limit=5&response_format=json",
                    url_encode(name)
                )
            } else {
                let two: String = q
                    .replace('\u{3000}', " ")
                    .split_whitespace()
                    .take(2)
                    .collect::<Vec<_>>()
                    .join(" ");
                format!(
                    "https://laws.e-gov.go.jp/api/2/keyword?keyword={}&limit=10&sentences_limit=1&sentence_text_size=180&response_format=json",
                    url_encode(&two)
                )
            };
            let mut s = HttpRequestSpec::get(tag, url);
            s.extra_headers = Some("Accept: application/json".to_owned());
            s
        }
        // Handled separately (zero-network local or multi-step handshake).
        EngineId::DocCatalog | EngineId::Startpage | EngineId::Ddg => return None,
    };

    spec.timeout_ms = timeout;
    spec.proxy_url = req.proxy.clone();
    Some(spec)
}

fn detect_jp_law_name(q: &str) -> Option<&str> {
    for tok in q.split(|c: char| c.is_whitespace() || c == '\u{3000}') {
        if tok.len() < 6 {
            continue;
        }
        if tok.ends_with("方法") || tok.ends_with("手法") || tok.ends_with("製法") {
            continue;
        }
        if tok.ends_with("法")
            || tok.ends_with("法律")
            || tok.ends_with("法施行令")
            || tok.ends_with("法施行規則")
        {
            return Some(tok);
        }
    }
    None
}

pub fn run_doc_catalog(query: &str, max_results: usize) -> ParsedEngine {
    let items = doc_catalog::search(query, max_results);
    if items.is_empty() {
        ParsedEngine::Err(EngineFailure {
            engine: EngineId::DocCatalog,
            kind: EngineErrorKind::Empty,
            detail: "no catalog match".to_owned(),
            http_status: 200,
            elapsed_ms: 0,
            retry_after_secs: 0,
        })
    } else {
        ParsedEngine::Ok {
            results: items,
            set_cookies: Vec::new(),
            session_token: None,
        }
    }
}

/// Parses a completed single-roundtrip engine HTTP response into typed `ParsedEngine`.
pub fn parse_response(
    engine: EngineId,
    query: &str,
    is_japanese: bool,
    is_second_query: bool,
    resp: &HttpResponse,
) -> ParsedEngine {
    if resp.err != ffi::HttpErr::Ok {
        return ParsedEngine::Err(map_http_err(engine, resp));
    }
    let body = String::from_utf8_lossy(&resp.body);
    let status = resp.status_code;

    if status == 429 || (engine == EngineId::EuropePmc && status == 503) {
        return ParsedEngine::Err(EngineFailure {
            engine,
            kind: EngineErrorKind::RateLimited,
            detail: format!("HTTP {status}"),
            http_status: status,
            elapsed_ms: resp.elapsed_ms,
            retry_after_secs: resp.retry_after_secs.max(60),
        });
    }
    if status == 403 || status == 202 {
        return ParsedEngine::Err(EngineFailure {
            engine,
            kind: if engine == EngineId::Qiita {
                EngineErrorKind::RateLimited
            } else {
                EngineErrorKind::Blocked
            },
            detail: format!("HTTP {status} blocked/challenge"),
            http_status: status,
            elapsed_ms: resp.elapsed_ms,
            retry_after_secs: resp.retry_after_secs,
        });
    }
    if engine == EngineId::EgovLaws && status == 404 && body.contains("404001") {
        return ParsedEngine::Err(EngineFailure {
            engine,
            kind: EngineErrorKind::Empty,
            detail: "0 e-Gov laws matched".to_owned(),
            http_status: 404,
            elapsed_ms: resp.elapsed_ms,
            retry_after_secs: 0,
        });
    }
    if engine == EngineId::Mdn && status == 400 {
        return ParsedEngine::Err(EngineFailure {
            engine,
            kind: EngineErrorKind::Empty,
            detail: "MDN HTTP 400".to_owned(),
            http_status: 400,
            elapsed_ms: resp.elapsed_ms,
            retry_after_secs: 0,
        });
    }
    if status != 200 {
        return ParsedEngine::Err(EngineFailure {
            engine,
            kind: EngineErrorKind::Network,
            detail: format!("non-200 HTTP {status}"),
            http_status: status,
            elapsed_ms: resp.elapsed_ms,
            retry_after_secs: 0,
        });
    }

    let mut res = match engine {
        EngineId::YahooJp => parse_yahoo_jp(&body, resp),
        EngineId::Brave => parse_brave(&body, resp),
        EngineId::Bing => parse_bing(query, &body, resp),
        EngineId::Google => parse_google(&body, resp),
        EngineId::GoogleNews => parse_google_news(&body, resp),
        EngineId::Mwmbl => parse_mwmbl(&body, resp),
        EngineId::Mojeek => parse_mojeek(&body, resp),
        EngineId::Marginalia => parse_marginalia(&body, resp),
        EngineId::Mdn => parse_mdn(&body, resp),
        EngineId::Zenn => parse_zenn(&body, resp),
        EngineId::Qiita => parse_qiita(&body, resp),
        EngineId::StackExchange => parse_stackexchange(&body, resp),
        EngineId::Github => parse_github(&body, resp),
        EngineId::HackerNews => parse_hackernews(&body, resp),
        EngineId::CratesIo => parse_crates_io(&body, resp),
        EngineId::Arxiv => parse_arxiv(&body, resp),
        EngineId::OpenAlex => parse_openalex(&body, resp),
        EngineId::EuropePmc => parse_europepmc(&body, resp),
        EngineId::Dblp => parse_dblp(&body, resp),
        EngineId::SemanticScholar => parse_semantic_scholar(&body, resp),
        EngineId::Wikipedia => parse_wikipedia(&body, is_japanese, resp),
        EngineId::EgovLaws => parse_egov(&body, resp),
        _ => ParsedEngine::Err(EngineFailure {
            engine,
            kind: EngineErrorKind::Unsupported,
            detail: "unsupported parser path".to_owned(),
            http_status: 200,
            elapsed_ms: resp.elapsed_ms,
            retry_after_secs: 0,
        }),
    };

    if let ParsedEngine::Ok {
        ref mut results,
        ref mut set_cookies,
        ..
    } = res
    {
        for item in results.iter_mut() {
            item.is_second_query = is_second_query;
        }
        if set_cookies.is_empty() {
            *set_cookies = resp.set_cookies.clone();
        }
    }
    res
}

fn parse_yahoo_jp(html: &str, resp: &HttpResponse) -> ParsedEngine {
    let cards = find_balanced_elements(html, "div", &["sw-card", "algo"], 30);
    let now = now_unix_sec();
    let mut out = Vec::new();
    for (_open, card) in cards {
        let anchors = find_balanced_elements(card, "a", &["sw-card__titleinner", "href="], 1);
        let anchor = anchors.first().copied().or_else(|| {
            let title_div = find_balanced_elements(card, "div", &["sw-card__title"], 1);
            if let Some((_, td)) = title_div.first() {
                find_balanced_elements(td, "a", &["href="], 1).into_iter().next()
            } else {
                None
            }
        });
        let Some((a_open, a_inner)) = anchor else {
            continue;
        };
        let Some(href) = extract_attr(a_open, "href") else {
            continue;
        };
        if href.is_empty() {
            continue;
        }
        let title_els = find_balanced_elements(a_inner, "h3", &["sw-card__titlemain"], 1);
        let title = if let Some((_, inner)) = title_els.first() {
            ffi::html_to_text(inner, 300)
        } else {
            ffi::html_to_text(a_inner, 300)
        };
        if title.is_empty() {
            continue;
        }
        let mut snip = find_balanced_elements(card, "p", &["sw-card__summary"], 1)
            .pop()
            .or_else(|| find_balanced_elements(card, "div", &["sw-card__summary"], 1).pop())
            .map(|(_, s)| ffi::html_to_text(s, 600))
            .unwrap_or_default();
        let mut pub_date = find_balanced_elements(card, "span", &["date"], 1)
            .pop()
            .or_else(|| find_balanced_elements(card, "time", &[], 1).pop())
            .map(|(open, d)| {
                extract_attr(open, "datetime").unwrap_or_else(|| ffi::html_to_text(d, 48))
            })
            .filter(|d| !d.is_empty());
        if pub_date.is_none()
            && let Some((iso, rest)) = take_leading_date(&snip, now)
        {
            snip = rest.to_owned();
            pub_date = Some(iso);
        }
        if pub_date.is_none() && is_web_url(&href) {
            pub_date = ffi::date_from_url(&href);
        }

        out.push(RawResult {
            url: href,
            title,
            content: snip,
            engine: EngineId::YahooJp,
            position: out.len() + 1,
            published_date: pub_date,
            host_hint: String::new(),
            is_second_query: false,
        });
    }
    if out.is_empty() {
        let kind = if html.contains("一致する情報は見つかりませんでした") {
            EngineErrorKind::Empty
        } else {
            EngineErrorKind::ParserBroken
        };
        return ParsedEngine::Err(EngineFailure {
            engine: EngineId::YahooJp,
            kind,
            detail: "0 yahoo_jp results extracted".to_owned(),
            http_status: 200,
            elapsed_ms: resp.elapsed_ms,
            retry_after_secs: 0,
        });
    }
    ParsedEngine::Ok {
        results: out,
        set_cookies: resp.set_cookies.clone(),
        session_token: None,
    }
}

fn brave_challenge(html: &str) -> bool {
    let mut end = html.len().min(8192);
    while !html.is_char_boundary(end) {
        end -= 1;
    }
    let head = html[..end].to_ascii_lowercase();
    let mut rest = head.as_str();
    let mut in_form = false;
    while !rest.is_empty() {
        let (piece, tail) = if rest.starts_with('<') {
            let Some(gt) = find_tag_close(rest.as_bytes(), 1) else {
                break;
            };
            rest.split_at(gt + 1)
        } else {
            rest.split_at(rest.find('<').unwrap_or(rest.len()))
        };
        rest = tail;
        let tag = piece
            .split([' ', '\t', '\r', '\n', '>', '/'])
            .next()
            .unwrap_or_default();
        match tag {
            "<title" | "<textarea" => {
                let close = if tag == "<title" {
                    "</title>"
                } else {
                    "</textarea>"
                };
                rest = rest.split_once(close).map_or("", |(_, after)| after);
                continue;
            }
            "<input" => {
                if in_form
                    && ["name", "id", "class"].iter().any(|attr| {
                        extract_attr(piece, attr).is_some_and(|value| value.contains("captcha"))
                    })
                {
                    return true;
                }
                continue;
            }
            "<form" => in_form = true,
            _ if piece.starts_with("</form>") => in_form = false,
            _ => {}
        }
        if (in_form && piece.contains("captcha"))
            || [
                "pow-challenge",
                "js-challenge",
                "cf-chl",
                "hcaptcha",
                "recaptcha",
                "captcha-container",
                "verify you are human",
                "checking your browser",
                "attention required!",
            ]
            .iter()
            .any(|marker| piece.contains(marker))
        {
            return true;
        }
    }
    false
}

fn parse_brave(html: &str, resp: &HttpResponse) -> ParsedEngine {
    let cards = find_balanced_elements(html, "div", &["data-type=\"web\""], 35);
    let now = now_unix_sec();
    let mut out = Vec::new();
    for (_open, card) in cards {
        let links = find_balanced_elements(card, "a", &["href="], 4);
        let chosen = links
            .iter()
            .find(|(o, _)| ffi::contains_ci(o, "l1"))
            .or_else(|| links.first());
        let Some((a_open, a_inner)) = chosen else {
            continue;
        };
        let Some(raw_href) = extract_attr(a_open, "href") else {
            continue;
        };
        let (url, host_hint) = if is_web_url(&raw_href) {
            (raw_href, String::new())
        } else if raw_href.starts_with("/go/") {
            let cite_txt = find_balanced_elements(card, "cite", &[], 1)
                .first()
                .map(|(_, c)| ffi::html_to_text(c, 200))
                .unwrap_or_default();
            let Some(h) = host_from_cite(&cite_txt) else {
                continue;
            };
            (format!("https://search.brave.com{raw_href}"), h)
        } else {
            continue;
        };

        let title = find_balanced_elements(card, "div", &["title"], 1)
            .first()
            .map(|(_, t)| ffi::html_to_text(t, 300))
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| ffi::html_to_text(a_inner, 300));
        if title.is_empty() {
            continue;
        }
        let mut snip = find_balanced_elements(card, "div", &["snippet-description"], 1)
            .pop()
            .or_else(|| find_balanced_elements(card, "div", &["generic-snippet"], 1).pop())
            .or_else(|| find_balanced_elements(card, "div", &["content"], 1).pop())
            .or_else(|| find_balanced_elements(card, "p", &["snippet"], 1).pop())
            .map(|(_, s)| ffi::html_to_text(s, 600))
            .unwrap_or_default();
        let pub_date = result_date(
            card,
            &[("span", "t-secondary"), ("span", "age"), ("div", "age")],
            &mut snip,
            &url,
            now,
        );

        out.push(RawResult {
            url,
            title,
            content: snip,
            engine: EngineId::Brave,
            position: out.len() + 1,
            published_date: pub_date,
            host_hint,
            is_second_query: false,
        });
    }
    if out.is_empty() {
        let (kind, detail) = if brave_challenge(html) {
            (EngineErrorKind::Blocked, "Brave challenge detected")
        } else {
            (
                EngineErrorKind::ParserBroken,
                "0 Brave web snippets extracted",
            )
        };
        return ParsedEngine::Err(EngineFailure {
            engine: EngineId::Brave,
            kind,
            detail: detail.to_owned(),
            http_status: 200,
            elapsed_ms: resp.elapsed_ms,
            retry_after_secs: 0,
        });
    }
    ParsedEngine::Ok {
        results: out,
        set_cookies: resp.set_cookies.clone(),
        session_token: None,
    }
}

/// Detects Bing's silent bot-poisoning decoy SERPs (HTTP 200 with valid `li.b_algo` cards
/// for a completely unrelated topic, often adult/spam pages). Uses non-stopword content terms
/// from `Words::of(query)` so generic words like "what/the/behind" never mask a decoy.
fn looks_like_bing_decoy(query: &str, items: &[RawResult]) -> bool {
    if items.is_empty() {
        return false;
    }
    let words = Words::of(query);
    let check_n = items.len().min(5);
    let terms: Vec<&str> = words
        .slice()
        .iter()
        .map(String::as_str)
        .filter(|t| t.len() >= 3)
        .collect();
    if terms.is_empty() {
        return false;
    }
    // Check whether at least one distinctive query term appears in the top results.
    let mut matched_any = false;
    for tok in terms.iter().take(6) {
        let lower = ffi::ascii_lower_str(tok);
        if items[..check_n].iter().any(|it| {
            ffi::contains_ci(&it.title, &lower)
                || ffi::contains_ci(&it.content, &lower)
                || ffi::contains_ci(&it.url, &lower)
        }) {
            matched_any = true;
            break;
        }
    }
    if !matched_any {
        return true;
    }
    // Also reject if majority of top results have zero query-term overlap (partial poisoning).
    let relevant_count = items[..check_n]
        .iter()
        .filter(|it| {
            terms.iter().any(|tok| {
                let lower = ffi::ascii_lower_str(tok);
                ffi::contains_ci(&it.title, &lower)
                    || ffi::contains_ci(&it.content, &lower)
                    || ffi::contains_ci(&it.url, &lower)
            })
        })
        .count();
    check_n >= 3 && relevant_count == 0
}

fn parse_bing(query: &str, html: &str, resp: &HttpResponse) -> ParsedEngine {
    if html.contains("b_captcha") || ffi::contains_ci(html, "solve this puzzle") {
        return ParsedEngine::Err(EngineFailure {
            engine: EngineId::Bing,
            kind: EngineErrorKind::Blocked,
            detail: "Bing captcha challenge".to_owned(),
            http_status: 200,
            elapsed_ms: resp.elapsed_ms,
            retry_after_secs: 0,
        });
    }
    let cards = find_balanced_elements(html, "li", &["b_algo"], 30);
    let now = now_unix_sec();
    let mut out = Vec::new();
    for (_open, card) in cards {
        let h2s = find_balanced_elements(card, "h2", &[], 1);
        let Some((_, h2)) = h2s.first() else {
            continue;
        };
        let links = find_balanced_elements(h2, "a", &["href="], 1);
        let Some((a_open, a_inner)) = links.first() else {
            continue;
        };
        let Some(href) = extract_attr(a_open, "href") else {
            continue;
        };
        let title = ffi::html_to_text(a_inner, 300);
        if href.is_empty() || title.is_empty() {
            continue;
        }
        let mut snip = find_balanced_elements(card, "p", &[], 2)
            .into_iter()
            .map(|(_, p)| ffi::html_to_text(p, 500))
            .find(|s| s.len() >= 12)
            .unwrap_or_default();
        let pub_date = result_date(
            card,
            &[("span", "news_dt"), ("span", "b_factrow"), ("div", "b_factrow")],
            &mut snip,
            &href,
            now,
        );
        out.push(RawResult {
            url: href,
            title,
            content: snip,
            engine: EngineId::Bing,
            position: out.len() + 1,
            published_date: pub_date,
            host_hint: String::new(),
            is_second_query: false,
        });
    }
    if out.is_empty() {
        let lower = ffi::ascii_lower_str(html);
        let challenge_cue = html.len() > 512
            && (["turnstile", "challenge", "captcha", "please enable javascript", "checking your browser", "b_challenge"]
                .iter()
                .any(|cue| lower.contains(cue))
                || (!html.contains("<ol id=\"b_results\"") && lower.contains("<script")));
        if challenge_cue {
            return ParsedEngine::Err(EngineFailure {
                engine: EngineId::Bing,
                kind: EngineErrorKind::Blocked,
                detail: "Bing JS challenge/bot shell".to_owned(),
                http_status: 200,
                elapsed_ms: resp.elapsed_ms,
                retry_after_secs: 0,
            });
        }
        return ParsedEngine::Err(EngineFailure {
            engine: EngineId::Bing,
            kind: EngineErrorKind::ParserBroken,
            detail: "0 Bing li.b_algo extracted".to_owned(),
            http_status: 200,
            elapsed_ms: resp.elapsed_ms,
            retry_after_secs: 0,
        });
    }
    if looks_like_bing_decoy(query, &out) {
        return ParsedEngine::Err(EngineFailure {
            engine: EngineId::Bing,
            kind: EngineErrorKind::Blocked,
            detail: "Bing decoy SERP detected".to_owned(),
            http_status: 200,
            elapsed_ms: resp.elapsed_ms,
            retry_after_secs: 0,
        });
    }
    ParsedEngine::Ok {
        results: out,
        set_cookies: resp.set_cookies.clone(),
        session_token: None,
    }
}

fn parse_google(html: &str, resp: &HttpResponse) -> ParsedEngine {
    if resp.effective_url.contains("/sorry/")
        || html.contains("unusual traffic")
        || html.contains("enablejs")
    {
        return ParsedEngine::Err(EngineFailure {
            engine: EngineId::Google,
            kind: EngineErrorKind::Blocked,
            detail: "Google challenge/JS wall".to_owned(),
            http_status: 200,
            elapsed_ms: resp.elapsed_ms,
            retry_after_secs: 0,
        });
    }
    let anchors = find_balanced_elements(html, "a", &["href="], 120);
    let mut out = Vec::new();
    for (a_open, a_inner) in anchors {
        let Some(href) = extract_attr(a_open, "href") else {
            continue;
        };
        let url = if href.starts_with("/url?q=") {
            href
        } else if href.starts_with("/goto?") {
            format!("https://www.google.com{href}")
        } else if href.starts_with("https://") && !href.contains("google.com") {
            href
        } else {
            continue;
        };
        let title = find_balanced_elements(a_inner, "h3", &[], 1)
            .first()
            .map(|(_, h)| ffi::html_to_text(h, 300))
            .unwrap_or_else(|| ffi::html_to_text(a_inner, 300));
        if title.len() < 4 {
            continue;
        }
        out.push(RawResult {
            url,
            title,
            content: String::new(),
            engine: EngineId::Google,
            position: out.len() + 1,
            published_date: None,
            host_hint: String::new(),
            is_second_query: false,
        });
        if out.len() >= 15 {
            break;
        }
    }
    if out.is_empty() {
        return ParsedEngine::Err(EngineFailure {
            engine: EngineId::Google,
            kind: EngineErrorKind::Blocked,
            detail: "0 Google results (JS/consent wall)".to_owned(),
            http_status: 200,
            elapsed_ms: resp.elapsed_ms,
            retry_after_secs: 0,
        });
    }
    ParsedEngine::Ok {
        results: out,
        set_cookies: resp.set_cookies.clone(),
        session_token: None,
    }
}

fn parse_google_news(xml: &str, resp: &HttpResponse) -> ParsedEngine {
    let mut out = Vec::new();
    let mut cur = 0usize;
    while out.len() < 20 {
        let Some(s) = xml[cur..].find("<item>").map(|i| cur + i + 6) else {
            break;
        };
        let Some(e) = xml[s..].find("</item>").map(|i| s + i) else {
            break;
        };
        let block = &xml[s..e];
        cur = e + 7;
        let Some(raw_title) = extract_xml_tag(block, "title") else {
            continue;
        };
        let Some(link) = extract_xml_tag(block, "link") else {
            continue;
        };
        let mut title = ffi::decode_entities(raw_title);
        let source = extract_xml_tag(block, "source")
            .map(ffi::decode_entities)
            .unwrap_or_default();
        if !source.is_empty() {
            let suffix = format!(" - {source}");
            if title.ends_with(&suffix) {
                title.truncate(title.len() - suffix.len());
                title = title.trim_end().to_owned();
            }
        }
        let host_hint = block
            .find("<source url=\"")
            .and_then(|i| {
                let s = &block[i + 13..];
                let end = s.find('"')?;
                host_from_cite(&s[..end])
            })
            .unwrap_or_default();
        let pub_date = extract_xml_tag(block, "pubDate").map(str::to_owned);
        out.push(RawResult {
            url: link.to_owned(),
            title,
            content: source,
            engine: EngineId::GoogleNews,
            position: out.len() + 1,
            published_date: pub_date,
            host_hint,
            is_second_query: false,
        });
    }
    if out.is_empty() {
        return ParsedEngine::Err(EngineFailure {
            engine: EngineId::GoogleNews,
            kind: EngineErrorKind::Empty,
            detail: "0 RSS items".to_owned(),
            http_status: 200,
            elapsed_ms: resp.elapsed_ms,
            retry_after_secs: 0,
        });
    }
    ParsedEngine::Ok {
        results: out,
        set_cookies: Vec::new(),
        session_token: None,
    }
}

fn parse_mwmbl(body: &str, resp: &HttpResponse) -> ParsedEngine {
    let Some(val) = json::parse(body.as_bytes()) else {
        return ParsedEngine::Err(EngineFailure {
            engine: EngineId::Mwmbl,
            kind: EngineErrorKind::ParserBroken,
            detail: "invalid Mwmbl JSON".to_owned(),
            http_status: 200,
            elapsed_ms: resp.elapsed_ms,
            retry_after_secs: 0,
        });
    };
    let arr = val
        .as_arr()
        .or_else(|| val.get("results").and_then(Json::as_arr))
        .unwrap_or(&[]);
    let mut out = Vec::new();
    for item in arr.iter().take(15) {
        let Some(url) = item.get_str("url") else { continue };
        let title = item
            .get("title")
            .and_then(|t| {
                t.as_str().map(str::to_owned).or_else(|| {
                    t.as_arr().map(|a| {
                        a.iter()
                            .filter_map(|p| p.get_str("value"))
                            .collect::<Vec<_>>()
                            .join("")
                    })
                })
            })
            .unwrap_or_default();
        let content = item
            .get("extract")
            .and_then(|t| {
                t.as_str().map(str::to_owned).or_else(|| {
                    t.as_arr().map(|a| {
                        a.iter()
                            .filter_map(|p| p.get_str("value"))
                            .collect::<Vec<_>>()
                            .join("")
                    })
                })
            })
            .unwrap_or_default();
        if title.is_empty() {
            continue;
        }
        out.push(RawResult {
            url: url.to_owned(),
            title: ffi::collapse_ws(&title),
            content: ffi::collapse_ws(&content),
            engine: EngineId::Mwmbl,
            position: out.len() + 1,
            published_date: None,
            host_hint: String::new(),
            is_second_query: false,
        });
    }
    if out.is_empty() {
        return ParsedEngine::Err(EngineFailure {
            engine: EngineId::Mwmbl,
            kind: EngineErrorKind::Empty,
            detail: "0 Mwmbl results".to_owned(),
            http_status: 200,
            elapsed_ms: resp.elapsed_ms,
            retry_after_secs: 0,
        });
    }
    ParsedEngine::Ok {
        results: out,
        set_cookies: Vec::new(),
        session_token: None,
    }
}

fn parse_mojeek(html: &str, resp: &HttpResponse) -> ParsedEngine {
    let cards = find_balanced_elements(html, "li", &[], 40);
    let mut out = Vec::new();
    for (_, card) in cards {
        let links = find_balanced_elements(card, "a", &["class=\"title\"", "href="], 1);
        let Some((a_open, a_inner)) = links.first() else {
            continue;
        };
        let Some(href) = extract_attr(a_open, "href") else { continue };
        let title = ffi::html_to_text(a_inner, 300);
        if href.is_empty() || title.is_empty() {
            continue;
        }
        let snip = find_balanced_elements(card, "p", &["class=\"s\""], 1)
            .first()
            .map(|(_, s)| ffi::html_to_text(s, 400))
            .unwrap_or_default();
        out.push(RawResult {
            url: href,
            title,
            content: snip,
            engine: EngineId::Mojeek,
            position: out.len() + 1,
            published_date: None,
            host_hint: String::new(),
            is_second_query: false,
        });
    }
    if out.is_empty() {
        return ParsedEngine::Err(EngineFailure {
            engine: EngineId::Mojeek,
            kind: EngineErrorKind::Blocked,
            detail: "0 Mojeek results".to_owned(),
            http_status: 200,
            elapsed_ms: resp.elapsed_ms,
            retry_after_secs: 0,
        });
    }
    ParsedEngine::Ok {
        results: out,
        set_cookies: resp.set_cookies.clone(),
        session_token: None,
    }
}

fn parse_marginalia(body: &str, resp: &HttpResponse) -> ParsedEngine {
    let Some(val) = json::parse(body.as_bytes()) else {
        return ParsedEngine::Err(EngineFailure {
            engine: EngineId::Marginalia,
            kind: EngineErrorKind::ParserBroken,
            detail: "invalid Marginalia JSON".to_owned(),
            http_status: 200,
            elapsed_ms: resp.elapsed_ms,
            retry_after_secs: 0,
        });
    };
    let mut out = Vec::new();
    if let Some(arr) = val.get("results").and_then(Json::as_arr) {
        for item in arr.iter().take(12) {
            let Some(url) = item.get_str("url") else { continue };
            let Some(title) = item.get_str("title") else { continue };
            let desc = item.get_str("description").unwrap_or("");
            out.push(RawResult {
                url: url.to_owned(),
                title: ffi::collapse_ws(title),
                content: ffi::collapse_ws(desc),
                engine: EngineId::Marginalia,
                position: out.len() + 1,
                published_date: None,
                host_hint: String::new(),
                is_second_query: false,
            });
        }
    }
    if out.is_empty() {
        return ParsedEngine::Err(EngineFailure {
            engine: EngineId::Marginalia,
            kind: EngineErrorKind::Empty,
            detail: "0 Marginalia results".to_owned(),
            http_status: 200,
            elapsed_ms: resp.elapsed_ms,
            retry_after_secs: 0,
        });
    }
    ParsedEngine::Ok {
        results: out,
        set_cookies: Vec::new(),
        session_token: None,
    }
}

fn parse_mdn(body: &str, resp: &HttpResponse) -> ParsedEngine {
    let Some(val) = json::parse(body.as_bytes()) else {
        return ParsedEngine::Err(EngineFailure {
            engine: EngineId::Mdn,
            kind: EngineErrorKind::ParserBroken,
            detail: "invalid MDN JSON".to_owned(),
            http_status: 200,
            elapsed_ms: resp.elapsed_ms,
            retry_after_secs: 0,
        });
    };
    let mut out = Vec::new();
    if let Some(docs) = val.get("documents").and_then(Json::as_arr) {
        for d in docs.iter().take(10) {
            let Some(mdn_url) = d.get_str("mdn_url") else { continue };
            let Some(title) = d.get_str("title") else { continue };
            let url = if mdn_url.starts_with("http") {
                mdn_url.to_owned()
            } else {
                format!("https://developer.mozilla.org{mdn_url}")
            };
            let summary = d.get_str("summary").unwrap_or("");
            out.push(RawResult {
                url,
                title: ffi::collapse_ws(title),
                content: ffi::collapse_ws(summary),
                engine: EngineId::Mdn,
                position: out.len() + 1,
                published_date: None,
                host_hint: String::new(),
                is_second_query: false,
            });
        }
    }
    if out.is_empty() {
        return ParsedEngine::Err(EngineFailure {
            engine: EngineId::Mdn,
            kind: EngineErrorKind::Empty,
            detail: "0 MDN docs".to_owned(),
            http_status: 200,
            elapsed_ms: resp.elapsed_ms,
            retry_after_secs: 0,
        });
    }
    ParsedEngine::Ok {
        results: out,
        set_cookies: Vec::new(),
        session_token: None,
    }
}

fn parse_zenn(body: &str, resp: &HttpResponse) -> ParsedEngine {
    let Some(val) = json::parse(body.as_bytes()) else {
        return ParsedEngine::Err(EngineFailure {
            engine: EngineId::Zenn,
            kind: EngineErrorKind::ParserBroken,
            detail: "invalid Zenn JSON".to_owned(),
            http_status: 200,
            elapsed_ms: resp.elapsed_ms,
            retry_after_secs: 0,
        });
    };
    let Some(articles) = val.get("articles").and_then(Json::as_arr) else {
        return ParsedEngine::Err(EngineFailure {
            engine: EngineId::Zenn,
            kind: EngineErrorKind::ParserBroken,
            detail: "missing articles field".to_owned(),
            http_status: 200,
            elapsed_ms: resp.elapsed_ms,
            retry_after_secs: 0,
        });
    };
    let mut out = Vec::new();
    for a in articles.iter().take(10) {
        let Some(path) = a.get_str("path") else { continue };
        let Some(title) = a.get_str("title") else { continue };
        let url = if path.starts_with("http") {
            path.to_owned()
        } else {
            format!("https://zenn.dev{path}")
        };
        let author = a
            .get("user")
            .and_then(|u| u.get_str("name").or_else(|| u.get_str("username")))
            .unwrap_or("Zenn");
        let likes = a.get("liked_count").and_then(Json::as_i64).unwrap_or(0);
        let chars = a
            .get("body_letters_count")
            .and_then(Json::as_i64)
            .unwrap_or(0);
        let atype = a.get_str("article_type").unwrap_or("tech");
        let pub_date = a
            .get_str("published_at")
            .and_then(|s| s.get(..10))
            .map(str::to_owned);
        out.push(RawResult {
            url,
            title: ffi::collapse_ws(title),
            content: format!("Zenn {atype}記事 by {author} (いいね {likes}, 約{chars}文字)"),
            engine: EngineId::Zenn,
            position: out.len() + 1,
            published_date: pub_date,
            host_hint: String::new(),
            is_second_query: false,
        });
    }
    if out.is_empty() {
        return ParsedEngine::Err(EngineFailure {
            engine: EngineId::Zenn,
            kind: EngineErrorKind::Empty,
            detail: "0 Zenn articles".to_owned(),
            http_status: 200,
            elapsed_ms: resp.elapsed_ms,
            retry_after_secs: 0,
        });
    }
    ParsedEngine::Ok {
        results: out,
        set_cookies: Vec::new(),
        session_token: None,
    }
}

fn parse_qiita(body: &str, resp: &HttpResponse) -> ParsedEngine {
    let Some(val) = json::parse(body.as_bytes()) else {
        return ParsedEngine::Err(EngineFailure {
            engine: EngineId::Qiita,
            kind: EngineErrorKind::ParserBroken,
            detail: "invalid Qiita JSON".to_owned(),
            http_status: 200,
            elapsed_ms: resp.elapsed_ms,
            retry_after_secs: 0,
        });
    };
    let Some(arr) = val.as_arr() else {
        return ParsedEngine::Err(EngineFailure {
            engine: EngineId::Qiita,
            kind: EngineErrorKind::ParserBroken,
            detail: "Qiita response not array".to_owned(),
            http_status: 200,
            elapsed_ms: resp.elapsed_ms,
            retry_after_secs: 0,
        });
    };
    let mut out = Vec::new();
    for it in arr.iter().take(8) {
        let Some(url) = it.get_str("url") else { continue };
        let Some(title) = it.get_str("title") else { continue };
        let mut snip = String::new();
        if let Some(tags) = it.get("tags").and_then(Json::as_arr) {
            let names: Vec<&str> = tags.iter().take(4).filter_map(|t| t.get_str("name")).collect();
            if !names.is_empty() {
                snip.push('[');
                snip.push_str(&names.join(", "));
                snip.push_str("] ");
            }
        }
        if let Some(md) = it.get_str("body") {
            let mut cut = md.len().min(2048);
            while cut > 0 && !md.is_char_boundary(cut) {
                cut -= 1;
            }
            let cleaned = ffi::collapse_ws(&md[..cut]);
            let trimmed = cleaned.trim_start_matches(['#', '*', '>', '-', '`', ' ']);
            let mut sc = trimmed.len().min(260);
            while sc > 0 && !trimmed.is_char_boundary(sc) {
                sc -= 1;
            }
            snip.push_str(&trimmed[..sc]);
        }
        let pub_date = it
            .get_str("updated_at")
            .or_else(|| it.get_str("created_at"))
            .and_then(|s| s.get(..10))
            .map(str::to_owned);
        out.push(RawResult {
            url: url.to_owned(),
            title: ffi::collapse_ws(title),
            content: snip,
            engine: EngineId::Qiita,
            position: out.len() + 1,
            published_date: pub_date,
            host_hint: String::new(),
            is_second_query: false,
        });
    }
    if out.is_empty() {
        return ParsedEngine::Err(EngineFailure {
            engine: EngineId::Qiita,
            kind: EngineErrorKind::Empty,
            detail: "0 Qiita items".to_owned(),
            http_status: 200,
            elapsed_ms: resp.elapsed_ms,
            retry_after_secs: 0,
        });
    }
    ParsedEngine::Ok {
        results: out,
        set_cookies: Vec::new(),
        session_token: None,
    }
}

fn parse_stackexchange(body: &str, resp: &HttpResponse) -> ParsedEngine {
    let Some(val) = json::parse(body.as_bytes()) else {
        return ParsedEngine::Err(EngineFailure {
            engine: EngineId::StackExchange,
            kind: EngineErrorKind::ParserBroken,
            detail: "invalid SE JSON".to_owned(),
            http_status: 200,
            elapsed_ms: resp.elapsed_ms,
            retry_after_secs: 0,
        });
    };
    let mut out = Vec::new();
    if let Some(items) = val.get("items").and_then(Json::as_arr) {
        for it in items.iter().take(10) {
            let Some(url) = it.get_str("link") else { continue };
            let Some(title) = it.get_str("title") else { continue };
            let score = it.get("score").and_then(Json::as_i64).unwrap_or(0);
            let ans = it.get("answer_count").and_then(Json::as_i64).unwrap_or(0);
            let tags = it
                .get("tags")
                .and_then(Json::as_arr)
                .map(|a| a.iter().filter_map(Json::as_str).collect::<Vec<_>>().join(", "))
                .unwrap_or_default();
            let pub_date = it
                .get("last_activity_date")
                .and_then(Json::as_i64)
                .or_else(|| it.get("creation_date").and_then(Json::as_i64))
                .map(epoch_to_iso_date);
            out.push(RawResult {
                url: url.to_owned(),
                title: ffi::decode_entities(title),
                content: format!("Stack Overflow ({score} votes, {ans} answers) [{tags}]"),
                engine: EngineId::StackExchange,
                position: out.len() + 1,
                published_date: pub_date,
                host_hint: String::new(),
                is_second_query: false,
            });
        }
    }
    if out.is_empty() {
        return ParsedEngine::Err(EngineFailure {
            engine: EngineId::StackExchange,
            kind: EngineErrorKind::Empty,
            detail: "0 StackExchange items".to_owned(),
            http_status: 200,
            elapsed_ms: resp.elapsed_ms,
            retry_after_secs: 0,
        });
    }
    ParsedEngine::Ok {
        results: out,
        set_cookies: Vec::new(),
        session_token: None,
    }
}

fn parse_github(body: &str, resp: &HttpResponse) -> ParsedEngine {
    let Some(val) = json::parse(body.as_bytes()) else {
        return ParsedEngine::Err(EngineFailure {
            engine: EngineId::Github,
            kind: EngineErrorKind::ParserBroken,
            detail: "invalid GitHub JSON".to_owned(),
            http_status: 200,
            elapsed_ms: resp.elapsed_ms,
            retry_after_secs: 0,
        });
    };
    let mut out = Vec::new();
    if let Some(items) = val.get("items").and_then(Json::as_arr) {
        for it in items.iter().take(10) {
            let Some(url) = it.get_str("html_url") else { continue };
            let Some(name) = it.get_str("full_name") else { continue };
            let desc = it.get_str("description").unwrap_or("");
            let stars = it.get("stargazers_count").and_then(Json::as_i64).unwrap_or(0);
            let lang = it.get_str("language").unwrap_or("");
            let pub_date = it
                .get_str("pushed_at")
                .or_else(|| it.get_str("updated_at"))
                .and_then(|s| s.get(..10))
                .map(str::to_owned);
            let content = if lang.is_empty() {
                format!("{desc} ({stars} stars)")
            } else {
                format!("{desc} [{lang}, {stars} stars]")
            };
            out.push(RawResult {
                url: url.to_owned(),
                title: name.to_owned(),
                content: ffi::collapse_ws(&content),
                engine: EngineId::Github,
                position: out.len() + 1,
                published_date: pub_date,
                host_hint: String::new(),
                is_second_query: false,
            });
        }
    }
    if out.is_empty() {
        return ParsedEngine::Err(EngineFailure {
            engine: EngineId::Github,
            kind: EngineErrorKind::Empty,
            detail: "0 GitHub repos".to_owned(),
            http_status: 200,
            elapsed_ms: resp.elapsed_ms,
            retry_after_secs: 0,
        });
    }
    ParsedEngine::Ok {
        results: out,
        set_cookies: Vec::new(),
        session_token: None,
    }
}

fn parse_hackernews(body: &str, resp: &HttpResponse) -> ParsedEngine {
    let Some(val) = json::parse(body.as_bytes()) else {
        return ParsedEngine::Err(EngineFailure {
            engine: EngineId::HackerNews,
            kind: EngineErrorKind::ParserBroken,
            detail: "invalid HN JSON".to_owned(),
            http_status: 200,
            elapsed_ms: resp.elapsed_ms,
            retry_after_secs: 0,
        });
    };
    let mut out = Vec::new();
    if let Some(hits) = val.get("hits").and_then(Json::as_arr) {
        for h in hits.iter().take(10) {
            let Some(title) = h.get_str("title") else { continue };
            let url = h
                .get_str("url")
                .map(str::to_owned)
                .or_else(|| h.get_str("objectID").map(|id| format!("https://news.ycombinator.com/item?id={id}")));
            let Some(url) = url else { continue };
            let pts = h.get("points").and_then(Json::as_i64).unwrap_or(0);
            let cmts = h.get("num_comments").and_then(Json::as_i64).unwrap_or(0);
            let pub_date = h
                .get_str("created_at")
                .and_then(|s| s.get(..10))
                .map(str::to_owned);
            out.push(RawResult {
                url,
                title: ffi::collapse_ws(title),
                content: format!("Hacker News ({pts} points, {cmts} comments)"),
                engine: EngineId::HackerNews,
                position: out.len() + 1,
                published_date: pub_date,
                host_hint: String::new(),
                is_second_query: false,
            });
        }
    }
    if out.is_empty() {
        return ParsedEngine::Err(EngineFailure {
            engine: EngineId::HackerNews,
            kind: EngineErrorKind::Empty,
            detail: "0 HN hits".to_owned(),
            http_status: 200,
            elapsed_ms: resp.elapsed_ms,
            retry_after_secs: 0,
        });
    }
    ParsedEngine::Ok {
        results: out,
        set_cookies: Vec::new(),
        session_token: None,
    }
}

fn parse_crates_io(body: &str, resp: &HttpResponse) -> ParsedEngine {
    let Some(val) = json::parse(body.as_bytes()) else {
        return ParsedEngine::Err(EngineFailure {
            engine: EngineId::CratesIo,
            kind: EngineErrorKind::ParserBroken,
            detail: "invalid crates.io JSON".to_owned(),
            http_status: 200,
            elapsed_ms: resp.elapsed_ms,
            retry_after_secs: 0,
        });
    };
    let mut out = Vec::new();
    if let Some(crates) = val.get("crates").and_then(Json::as_arr) {
        for c in crates.iter().take(10) {
            let Some(name) = c.get_str("name") else { continue };
            let url = c
                .get_str("documentation")
                .map(str::to_owned)
                .unwrap_or_else(|| format!("https://crates.io/crates/{name}"));
            let desc = c.get_str("description").unwrap_or("");
            let ver = c.get_str("max_version").unwrap_or("");
            let pub_date = c
                .get_str("updated_at")
                .and_then(|s| s.get(..10))
                .map(str::to_owned);
            out.push(RawResult {
                url,
                title: format!("{name} {ver} — crates.io"),
                content: ffi::collapse_ws(desc),
                engine: EngineId::CratesIo,
                position: out.len() + 1,
                published_date: pub_date,
                host_hint: String::new(),
                is_second_query: false,
            });
        }
    }
    if out.is_empty() {
        return ParsedEngine::Err(EngineFailure {
            engine: EngineId::CratesIo,
            kind: EngineErrorKind::Empty,
            detail: "0 crates".to_owned(),
            http_status: 200,
            elapsed_ms: resp.elapsed_ms,
            retry_after_secs: 0,
        });
    }
    ParsedEngine::Ok {
        results: out,
        set_cookies: Vec::new(),
        session_token: None,
    }
}

fn parse_arxiv(xml: &str, resp: &HttpResponse) -> ParsedEngine {
    let mut out = Vec::new();
    let mut cur = 0usize;
    while out.len() < 12 {
        let Some(s) = xml[cur..].find("<entry>").map(|i| cur + i + 7) else {
            break;
        };
        let Some(e) = xml[s..].find("</entry>").map(|i| s + i) else {
            break;
        };
        let block = &xml[s..e];
        cur = e + 8;
        let Some(id) = extract_xml_tag(block, "id") else { continue };
        let Some(title) = extract_xml_tag(block, "title") else { continue };
        let summary = extract_xml_tag(block, "summary").unwrap_or("");
        let pub_date = extract_xml_tag(block, "published")
            .and_then(|s| s.get(..10))
            .map(str::to_owned);
        out.push(RawResult {
            url: id.replace("http://", "https://"),
            title: ffi::collapse_ws(&ffi::decode_entities(title)),
            content: ffi::html_to_text(summary, 380),
            engine: EngineId::Arxiv,
            position: out.len() + 1,
            published_date: pub_date,
            host_hint: String::new(),
            is_second_query: false,
        });
    }
    if out.is_empty() {
        return ParsedEngine::Err(EngineFailure {
            engine: EngineId::Arxiv,
            kind: EngineErrorKind::Empty,
            detail: "0 arXiv entries".to_owned(),
            http_status: 200,
            elapsed_ms: resp.elapsed_ms,
            retry_after_secs: 0,
        });
    }
    ParsedEngine::Ok {
        results: out,
        set_cookies: Vec::new(),
        session_token: None,
    }
}

fn parse_openalex(body: &str, resp: &HttpResponse) -> ParsedEngine {
    let Some(val) = json::parse(body.as_bytes()) else {
        return ParsedEngine::Err(EngineFailure {
            engine: EngineId::OpenAlex,
            kind: EngineErrorKind::ParserBroken,
            detail: "invalid OpenAlex JSON".to_owned(),
            http_status: 200,
            elapsed_ms: resp.elapsed_ms,
            retry_after_secs: 0,
        });
    };
    let mut out = Vec::new();
    if let Some(items) = val.get("results").and_then(Json::as_arr) {
        for it in items.iter().take(10) {
            let Some(title) = it.get_str("title") else { continue };
            let url = it
                .get_str("doi")
                .or_else(|| {
                    it.get("primary_location")
                        .and_then(|l| l.get_str("landing_page_url"))
                })
                .or_else(|| it.get_str("id"));
            let Some(url) = url else { continue };
            let venue = it
                .get("primary_location")
                .and_then(|l| l.get("source"))
                .and_then(|s| s.get_str("display_name"))
                .unwrap_or("OpenAlex");
            let cited = it.get("cited_by_count").and_then(Json::as_i64).unwrap_or(0);
            let mut abstract_words = vec![""; 60];
            let mut max_pos = 0usize;
            if let Some(inv) = it.get("abstract_inverted_index").and_then(Json::as_obj) {
                for (word, positions) in inv {
                    if let Some(arr) = positions.as_arr() {
                        for p in arr {
                            if let Some(idx) = p.as_u64().map(|v| v as usize)
                                && idx < 60
                            {
                                abstract_words[idx] = word.as_str();
                                max_pos = max_pos.max(idx + 1);
                            }
                        }
                    }
                }
            }
            let abs_str: String = abstract_words[..max_pos]
                .iter()
                .filter(|w| !w.is_empty())
                .copied()
                .collect::<Vec<_>>()
                .join(" ");
            let content = if abs_str.is_empty() {
                format!("{venue} · cited by {cited}")
            } else {
                format!("{venue} · cited by {cited} · {}", ffi::html_to_text(&abs_str, 340))
            };
            let pub_date = it
                .get_str("publication_date")
                .map(str::to_owned)
                .or_else(|| it.get("publication_year").and_then(Json::as_i64).map(|y| y.to_string()));
            out.push(RawResult {
                url: url.to_owned(),
                title: ffi::html_to_text(title, 300),
                content,
                engine: EngineId::OpenAlex,
                position: out.len() + 1,
                published_date: pub_date,
                host_hint: String::new(),
                is_second_query: false,
            });
        }
    }
    if out.is_empty() {
        return ParsedEngine::Err(EngineFailure {
            engine: EngineId::OpenAlex,
            kind: EngineErrorKind::Empty,
            detail: "0 OpenAlex works".to_owned(),
            http_status: 200,
            elapsed_ms: resp.elapsed_ms,
            retry_after_secs: 0,
        });
    }
    ParsedEngine::Ok {
        results: out,
        set_cookies: Vec::new(),
        session_token: None,
    }
}

fn parse_europepmc(body: &str, resp: &HttpResponse) -> ParsedEngine {
    let Some(val) = json::parse(body.as_bytes()) else {
        return ParsedEngine::Err(EngineFailure {
            engine: EngineId::EuropePmc,
            kind: EngineErrorKind::ParserBroken,
            detail: "invalid Europe PMC JSON".to_owned(),
            http_status: 200,
            elapsed_ms: resp.elapsed_ms,
            retry_after_secs: 0,
        });
    };
    let mut out = Vec::new();
    if let Some(items) = val
        .get("resultList")
        .and_then(|r| r.get("result"))
        .and_then(Json::as_arr)
    {
        for it in items.iter().take(10) {
            let Some(title) = it.get_str("title") else { continue };
            let url = if let Some(doi) = it.get_str("doi") {
                if doi.starts_with("http") {
                    doi.to_owned()
                } else {
                    format!("https://doi.org/{doi}")
                }
            } else if let (Some(src), Some(id)) = (it.get_str("source"), it.get_str("id")) {
                format!("https://europepmc.org/article/{src}/{id}")
            } else {
                continue;
            };
            let content = if let Some(abs) = it.get_str("abstractText") {
                ffi::html_to_text(abs, 380)
            } else {
                let journal = it.get_str("journalTitle").unwrap_or("Europe PMC");
                let year = it.get_str("pubYear").unwrap_or("");
                format!("{journal} ({year})")
            };
            let pub_date = it
                .get_str("firstPublicationDate")
                .or_else(|| it.get_str("pubYear"))
                .map(str::to_owned);
            out.push(RawResult {
                url,
                title: ffi::html_to_text(title, 300),
                content,
                engine: EngineId::EuropePmc,
                position: out.len() + 1,
                published_date: pub_date,
                host_hint: String::new(),
                is_second_query: false,
            });
        }
    }
    if out.is_empty() {
        return ParsedEngine::Err(EngineFailure {
            engine: EngineId::EuropePmc,
            kind: EngineErrorKind::Empty,
            detail: "0 Europe PMC results".to_owned(),
            http_status: 200,
            elapsed_ms: resp.elapsed_ms,
            retry_after_secs: 0,
        });
    }
    ParsedEngine::Ok {
        results: out,
        set_cookies: Vec::new(),
        session_token: None,
    }
}

fn parse_dblp(body: &str, resp: &HttpResponse) -> ParsedEngine {
    let Some(val) = json::parse(body.as_bytes()) else {
        return ParsedEngine::Err(EngineFailure {
            engine: EngineId::Dblp,
            kind: EngineErrorKind::ParserBroken,
            detail: "invalid DBLP JSON".to_owned(),
            http_status: 200,
            elapsed_ms: resp.elapsed_ms,
            retry_after_secs: 0,
        });
    };
    let mut out = Vec::new();
    if let Some(hits) = val
        .get("result")
        .and_then(|r| r.get("hits"))
        .and_then(|h| h.get("hit"))
        .and_then(Json::as_arr)
    {
        for h in hits.iter().take(10) {
            let Some(info) = h.get("info") else { continue };
            let Some(title) = info.get_str("title") else { continue };
            let ee_url = info.get("ee").and_then(|ee| {
                ee.as_str()
                    .or_else(|| ee.as_arr().and_then(|a| a.iter().find_map(Json::as_str)))
            });
            let Some(url) = ee_url.or_else(|| info.get_str("url")) else { continue };
            let venue = info.get_str("venue").unwrap_or("DBLP");
            let year = info.get_str("year").unwrap_or("");
            let ptype = info.get_str("type").unwrap_or("");
            let content = if !year.is_empty() && !ptype.is_empty() {
                format!("{venue} ({year}) · {ptype}")
            } else if !year.is_empty() {
                format!("{venue} ({year})")
            } else {
                venue.to_owned()
            };
            out.push(RawResult {
                url: url.to_owned(),
                title: ffi::collapse_ws(&ffi::decode_entities(title)),
                content,
                engine: EngineId::Dblp,
                position: out.len() + 1,
                published_date: (!year.is_empty()).then(|| year.to_owned()),
                host_hint: String::new(),
                is_second_query: false,
            });
        }
    }
    if out.is_empty() {
        return ParsedEngine::Err(EngineFailure {
            engine: EngineId::Dblp,
            kind: EngineErrorKind::Empty,
            detail: "0 DBLP hits".to_owned(),
            http_status: 200,
            elapsed_ms: resp.elapsed_ms,
            retry_after_secs: 0,
        });
    }
    ParsedEngine::Ok {
        results: out,
        set_cookies: Vec::new(),
        session_token: None,
    }
}

fn parse_semantic_scholar(body: &str, resp: &HttpResponse) -> ParsedEngine {
    let Some(val) = json::parse(body.as_bytes()) else {
        return ParsedEngine::Err(EngineFailure {
            engine: EngineId::SemanticScholar,
            kind: EngineErrorKind::ParserBroken,
            detail: "invalid S2 JSON".to_owned(),
            http_status: 200,
            elapsed_ms: resp.elapsed_ms,
            retry_after_secs: 0,
        });
    };
    let mut out = Vec::new();
    if let Some(items) = val.get("data").and_then(Json::as_arr) {
        for it in items.iter().take(10) {
            let Some(title) = it.get_str("title") else { continue };
            let url = it
                .get("externalIds")
                .and_then(|e| e.get_str("ArXiv").map(|id| format!("https://arxiv.org/abs/{id}")))
                .or_else(|| it.get_str("url").map(str::to_owned));
            let Some(url) = url else { continue };
            let content = it
                .get_str("abstract")
                .map(|a| ffi::html_to_text(a, 380))
                .unwrap_or_else(|| it.get_str("venue").unwrap_or("Semantic Scholar").to_owned());
            let pub_date = it
                .get_str("publicationDate")
                .map(str::to_owned)
                .or_else(|| it.get("year").and_then(Json::as_i64).map(|y| y.to_string()));
            out.push(RawResult {
                url,
                title: ffi::collapse_ws(title),
                content,
                engine: EngineId::SemanticScholar,
                position: out.len() + 1,
                published_date: pub_date,
                host_hint: String::new(),
                is_second_query: false,
            });
        }
    }
    if out.is_empty() {
        return ParsedEngine::Err(EngineFailure {
            engine: EngineId::SemanticScholar,
            kind: EngineErrorKind::Empty,
            detail: "0 Semantic Scholar results".to_owned(),
            http_status: 200,
            elapsed_ms: resp.elapsed_ms,
            retry_after_secs: 0,
        });
    }
    ParsedEngine::Ok {
        results: out,
        set_cookies: Vec::new(),
        session_token: None,
    }
}

fn parse_wikipedia(body: &str, is_japanese: bool, resp: &HttpResponse) -> ParsedEngine {
    let Some(val) = json::parse(body.as_bytes()) else {
        return ParsedEngine::Err(EngineFailure {
            engine: EngineId::Wikipedia,
            kind: EngineErrorKind::ParserBroken,
            detail: "invalid Wikipedia JSON".to_owned(),
            http_status: 200,
            elapsed_ms: resp.elapsed_ms,
            retry_after_secs: 0,
        });
    };
    if let Some(err) = val.get("error") {
        let code = err.get_str("code").unwrap_or("api_error");
        let kind = if code.contains("busy") || code == "ratelimited" {
            EngineErrorKind::RateLimited
        } else {
            EngineErrorKind::ParserBroken
        };
        return ParsedEngine::Err(EngineFailure {
            engine: EngineId::Wikipedia,
            kind,
            detail: code.to_owned(),
            http_status: 200,
            elapsed_ms: resp.elapsed_ms,
            retry_after_secs: 60,
        });
    }
    let host = if is_japanese { "ja" } else { "en" };
    let mut out = Vec::new();
    if let Some(arr) = val
        .get("query")
        .and_then(|q| q.get("search"))
        .and_then(Json::as_arr)
    {
        for it in arr.iter().take(10) {
            let Some(title) = it.get_str("title") else { continue };
            let url = format!(
                "https://{host}.wikipedia.org/wiki/{}",
                url_encode_path_segment(title)
            );
            let snip = it
                .get_str("snippet")
                .map(|s| ffi::html_to_text(s, 380))
                .unwrap_or_default();
            let pub_date = it
                .get_str("timestamp")
                .and_then(|s| s.get(..10))
                .map(str::to_owned);
            out.push(RawResult {
                url,
                title: title.to_owned(),
                content: snip,
                engine: EngineId::Wikipedia,
                position: out.len() + 1,
                published_date: pub_date,
                host_hint: String::new(),
                is_second_query: false,
            });
        }
    }
    if out.is_empty() {
        return ParsedEngine::Err(EngineFailure {
            engine: EngineId::Wikipedia,
            kind: EngineErrorKind::Empty,
            detail: "0 Wikipedia results".to_owned(),
            http_status: 200,
            elapsed_ms: resp.elapsed_ms,
            retry_after_secs: 0,
        });
    }
    ParsedEngine::Ok {
        results: out,
        set_cookies: Vec::new(),
        session_token: None,
    }
}

fn parse_egov(body: &str, resp: &HttpResponse) -> ParsedEngine {
    let Some(val) = json::parse(body.as_bytes()) else {
        return ParsedEngine::Err(EngineFailure {
            engine: EngineId::EgovLaws,
            kind: EngineErrorKind::ParserBroken,
            detail: "invalid e-Gov JSON".to_owned(),
            http_status: 200,
            elapsed_ms: resp.elapsed_ms,
            retry_after_secs: 0,
        });
    };
    let arr = val
        .get("items")
        .and_then(Json::as_arr)
        .or_else(|| val.get("laws").and_then(Json::as_arr));
    let Some(arr) = arr else {
        return ParsedEngine::Err(EngineFailure {
            engine: EngineId::EgovLaws,
            kind: EngineErrorKind::ParserBroken,
            detail: "missing items/laws".to_owned(),
            http_status: 200,
            elapsed_ms: resp.elapsed_ms,
            retry_after_secs: 0,
        });
    };
    let mut out = Vec::new();
    for it in arr.iter().take(10) {
        let Some(law_info) = it.get("law_info") else { continue };
        let Some(law_id) = law_info.get_str("law_id") else { continue };
        let rev = it.get("revision_info");
        let law_title = rev.and_then(|r| r.get_str("law_title")).unwrap_or(law_id);
        let law_num = law_info.get_str("law_num").unwrap_or("");
        let title = if law_num.is_empty() {
            format!("{law_title}｜e-Gov法令検索")
        } else {
            format!("{law_title}（{law_num}）｜e-Gov法令検索")
        };
        let snip = it
            .get("sentences")
            .and_then(Json::as_arr)
            .and_then(|s| s.first())
            .and_then(|s| s.get_str("text"))
            .map(|t| ffi::html_to_text(t, 340))
            .unwrap_or_else(|| {
                let cat = rev.and_then(|r| r.get_str("category")).unwrap_or("法令");
                format!("{law_num} {cat}").trim().to_owned()
            });
        let pub_date = law_info.get_str("promulgation_date").map(str::to_owned);
        out.push(RawResult {
            url: format!("https://laws.e-gov.go.jp/law/{law_id}"),
            title,
            content: snip,
            engine: EngineId::EgovLaws,
            position: out.len() + 1,
            published_date: pub_date,
            host_hint: String::new(),
            is_second_query: false,
        });
    }
    if out.is_empty() {
        return ParsedEngine::Err(EngineFailure {
            engine: EngineId::EgovLaws,
            kind: EngineErrorKind::Empty,
            detail: "0 e-Gov laws".to_owned(),
            http_status: 200,
            elapsed_ms: resp.elapsed_ms,
            retry_after_secs: 0,
        });
    }
    ParsedEngine::Ok {
        results: out,
        set_cookies: Vec::new(),
        session_token: None,
    }
}

/// Maps DuckDuckGo d.js result items, taking dates from the snippet prefix or URL slug.
fn parse_ddg_djs(items: Option<Json>) -> Vec<RawResult> {
    let now = now_unix_sec();
    let mut out = Vec::new();
    let Some(Json::Arr(items)) = items else {
        return out;
    };
    for it in items {
        let Some(url) = it.get_str("u") else { continue };
        if (!url.starts_with("http://") && !url.starts_with("https://"))
            || url.contains("duckduckgo.com/y.js")
        {
            continue;
        }
        let Some(title_raw) = it.get_str("t") else { continue };
        let title = ffi::html_to_text(title_raw, 300);
        if title.is_empty() {
            continue;
        }
        let mut snip = it
            .get_str("a")
            .map(|a| ffi::html_to_text(a, 500))
            .unwrap_or_default();
        let mut pub_date = None;
        if let Some((iso, rest)) = take_leading_date(&snip, now) {
            snip = rest.to_owned();
            pub_date = Some(iso);
        }
        if pub_date.is_none() && is_web_url(url) {
            pub_date = ffi::date_from_url(url);
        }
        out.push(RawResult {
            url: url.to_owned(),
            title,
            content: snip,
            engine: EngineId::Ddg,
            position: out.len() + 1,
            published_date: pub_date,
            host_hint: String::new(),
            is_second_query: false,
        });
    }
    out
}

/// Multi-step DuckDuckGo `d.js` execution reusing the warm C11 connection pool.
pub fn run_ddg(
    pool: &HttpPool,
    query: &str,
    req: &SearchRequest,
    is_japanese: bool,
    identity: HttpIdentity,
    cookie_in: Option<String>,
) -> ParsedEngine {
    let q = effective_query(EngineId::Ddg, query, &req.include_domains);
    let kl = if is_japanese { "jp-jp" } else { "us-en" };
    let period = match req.time_range {
        TimeRange::Any => "",
        TimeRange::Day => "&df=d",
        TimeRange::Week => "&df=w",
        TimeRange::Month => "&df=m",
        TimeRange::Year => "&df=y",
    };
    let lang_hdr = if is_japanese {
        "ja,en-US;q=0.8,en;q=0.6"
    } else {
        "en-US,en;q=0.9"
    };
    let mut init = HttpRequestSpec::get(
        0,
        format!("https://duckduckgo.com/?q={}&kl={kl}&ia=web{period}", url_encode(&q)),
    );
    init.identity = identity;
    init.accept_language = Some(lang_hdr.to_owned());
    init.cookie = cookie_in.clone();
    init.timeout_ms = req.timeout_ms.min(5_000);
    init.proxy_url = req.proxy.clone();

    let r1 = pool.exec_one(&init);
    if r1.err != ffi::HttpErr::Ok {
        return ParsedEngine::Err(map_http_err(EngineId::Ddg, &r1));
    }
    let body1 = String::from_utf8_lossy(&r1.body);
    if r1.status_code == 202 || body1.contains("anomaly-modal") {
        return ParsedEngine::Err(EngineFailure {
            engine: EngineId::Ddg,
            kind: EngineErrorKind::Blocked,
            detail: "DDG anomaly-modal challenge".to_owned(),
            http_status: r1.status_code,
            elapsed_ms: r1.elapsed_ms,
            retry_after_secs: 0,
        });
    }
    if r1.status_code == 429 {
        return ParsedEngine::Err(EngineFailure {
            engine: EngineId::Ddg,
            kind: EngineErrorKind::RateLimited,
            detail: "DDG HTTP 429".to_owned(),
            http_status: 429,
            elapsed_ms: r1.elapsed_ms,
            retry_after_secs: r1.retry_after_secs.max(60),
        });
    }
    let Some(start) = body1.find("https://links.duckduckgo.com/d.js") else {
        return ParsedEngine::Err(EngineFailure {
            engine: EngineId::Ddg,
            kind: EngineErrorKind::Blocked,
            detail: "DDG missing embedded d.js URL".to_owned(),
            http_status: r1.status_code,
            elapsed_ms: r1.elapsed_ms,
            retry_after_secs: 0,
        });
    };
    let end = body1[start..]
        .find(['"', '\'', '<', '>', ' ', '\t', '\r', '\n'])
        .map_or(body1.len(), |x| start + x);
    let djs_url = ffi::decode_entities(&body1[start..end]);

    let merged_cookie = merge_cookies(cookie_in.as_deref().unwrap_or(""), &r1.set_cookies);
    let mut step2 = HttpRequestSpec::get(0, djs_url);
    step2.identity = identity;
    step2.accept_language = Some(lang_hdr.to_owned());
    step2.referer = Some("https://duckduckgo.com/".to_owned());
    step2.cookie = (!merged_cookie.is_empty()).then_some(merged_cookie);
    step2.extra_headers =
        Some("Accept: */*\nSec-Fetch-Dest: script\nSec-Fetch-Mode: no-cors\nSec-Fetch-Site: same-site".to_owned());
    step2.timeout_ms = req.timeout_ms.min(5_000);
    step2.proxy_url = req.proxy.clone();

    let r2 = pool.exec_one(&step2);
    if r2.err != ffi::HttpErr::Ok {
        return ParsedEngine::Err(map_http_err(EngineId::Ddg, &r2));
    }
    if r2.status_code == 202 || r2.status_code == 403 {
        return ParsedEngine::Err(EngineFailure {
            engine: EngineId::Ddg,
            kind: EngineErrorKind::Blocked,
            detail: "DDG d.js challenge".to_owned(),
            http_status: r2.status_code,
            elapsed_ms: r1.elapsed_ms + r2.elapsed_ms,
            retry_after_secs: 0,
        });
    }
    if r2.status_code == 429 {
        return ParsedEngine::Err(EngineFailure {
            engine: EngineId::Ddg,
            kind: EngineErrorKind::RateLimited,
            detail: "DDG d.js 429".to_owned(),
            http_status: 429,
            elapsed_ms: r1.elapsed_ms + r2.elapsed_ms,
            retry_after_secs: r2.retry_after_secs.max(60),
        });
    }

    let body2 = String::from_utf8_lossy(&r2.body);
    let marker = "DDG.pageLayout.load('d',";
    let Some(mpos) = body2.find(marker) else {
        return ParsedEngine::Err(EngineFailure {
            engine: EngineId::Ddg,
            kind: EngineErrorKind::Empty,
            detail: "0 DDG d.js results".to_owned(),
            http_status: 200,
            elapsed_ms: r1.elapsed_ms + r2.elapsed_ms,
            retry_after_secs: 0,
        });
    };
    let Some(arr_rel) = body2[mpos + marker.len()..].find('[') else {
        return ParsedEngine::Err(EngineFailure {
            engine: EngineId::Ddg,
            kind: EngineErrorKind::ParserBroken,
            detail: "DDG d.js missing array".to_owned(),
            http_status: 200,
            elapsed_ms: r1.elapsed_ms + r2.elapsed_ms,
            retry_after_secs: 0,
        });
    };
    let arr_start = mpos + marker.len() + arr_rel;
    let Some(slice) = json::slice_balanced(body2.as_bytes(), arr_start, b'[', b']') else {
        return ParsedEngine::Err(EngineFailure {
            engine: EngineId::Ddg,
            kind: EngineErrorKind::ParserBroken,
            detail: "DDG d.js unbalanced JSON".to_owned(),
            http_status: 200,
            elapsed_ms: r1.elapsed_ms + r2.elapsed_ms,
            retry_after_secs: 0,
        });
    };
    let out = parse_ddg_djs(json::parse(slice));
    let mut all_cookies = r1.set_cookies;
    all_cookies.extend(r2.set_cookies);
    if out.is_empty() {
        return ParsedEngine::Err(EngineFailure {
            engine: EngineId::Ddg,
            kind: EngineErrorKind::Empty,
            detail: "0 DDG organic results".to_owned(),
            http_status: 200,
            elapsed_ms: r1.elapsed_ms + r2.elapsed_ms,
            retry_after_secs: 0,
        });
    }
    ParsedEngine::Ok {
        results: out,
        set_cookies: all_cookies,
        session_token: None,
    }
}

/// Startpage with hardware SHA-NI ASM Anubis PoW solver (solves difficulty 4-5 in < 4ms!) & HTTP/1.1.
pub fn run_startpage(
    pool: &HttpPool,
    query: &str,
    req: &SearchRequest,
    is_japanese: bool,
    identity: HttpIdentity,
    cookie_in: Option<String>,
    token_in: Option<String>,
) -> ParsedEngine {
    let lang_hdr = if is_japanese {
        "ja,en-US;q=0.8,en;q=0.5"
    } else {
        "en-US,en;q=0.5"
    };
    let mut cookie_hdr = cookie_in.unwrap_or_default();
    let mut all_cookies: Vec<String> = Vec::new();

    if let Some(sc) = token_in.filter(|s| !s.is_empty()) {
        let outcome = startpage_post(
            pool,
            query,
            req,
            is_japanese,
            lang_hdr,
            identity,
            &mut cookie_hdr,
            &mut all_cookies,
            &sc,
        );
        if !matches!(&outcome, ParsedEngine::Err(f) if f.detail == "session_ended") {
            return outcome;
        }
        cookie_hdr.clear();
        all_cookies.clear();
    }

    let mut home_req = HttpRequestSpec::get(0, "https://www.startpage.com/".to_owned());
    home_req.identity = identity;
    home_req.accept_language = Some(lang_hdr.to_owned());
    home_req.cookie = (!cookie_hdr.is_empty()).then(|| cookie_hdr.clone());
    home_req.use_http2 = false; // HTTP/1.1 drops Anubis difficulty from 6 -> 4!
    home_req.timeout_ms = req.timeout_ms.min(5_000);
    home_req.proxy_url = req.proxy.clone();

    let mut home = pool.exec_one(&home_req);
    if home.err != ffi::HttpErr::Ok {
        return ParsedEngine::Err(map_http_err(EngineId::Startpage, &home));
    }
    cookie_hdr = merge_cookies(&cookie_hdr, &home.set_cookies);
    all_cookies.extend(home.set_cookies.iter().cloned());

    let mut body = String::from_utf8_lossy(&home.body).into_owned();
    if body.contains("anubis_challenge") {
        let Some(passed) = solve_anubis_shani(pool, &body, &cookie_hdr, req, lang_hdr, identity) else {
            return ParsedEngine::Err(EngineFailure {
                engine: EngineId::Startpage,
                kind: EngineErrorKind::Blocked,
                detail: "Startpage Anubis PoW rejected".to_owned(),
                http_status: home.status_code,
                elapsed_ms: home.elapsed_ms,
                retry_after_secs: 0,
            });
        };
        cookie_hdr = merge_cookies(&cookie_hdr, &passed);
        all_cookies.extend(passed);
        home_req.cookie = (!cookie_hdr.is_empty()).then(|| cookie_hdr.clone());
        home_req.referer = Some("https://www.startpage.com/".to_owned());
        home = pool.exec_one(&home_req);
        if home.err != ffi::HttpErr::Ok {
            return ParsedEngine::Err(map_http_err(EngineId::Startpage, &home));
        }
        cookie_hdr = merge_cookies(&cookie_hdr, &home.set_cookies);
        all_cookies.extend(home.set_cookies.iter().cloned());
        body = String::from_utf8_lossy(&home.body).into_owned();
    }

    let Some(sc_token) = extract_startpage_sc(&body) else {
        return ParsedEngine::Err(EngineFailure {
            engine: EngineId::Startpage,
            kind: EngineErrorKind::Blocked,
            detail: "Startpage missing sc token".to_owned(),
            http_status: home.status_code,
            elapsed_ms: home.elapsed_ms,
            retry_after_secs: 0,
        });
    };

    startpage_post(
        pool,
        query,
        req,
        is_japanese,
        lang_hdr,
        identity,
        &mut cookie_hdr,
        &mut all_cookies,
        &sc_token,
    )
}

#[allow(clippy::too_many_arguments)]
fn startpage_post(
    pool: &HttpPool,
    query: &str,
    req: &SearchRequest,
    is_japanese: bool,
    lang_hdr: &str,
    identity: HttpIdentity,
    cookie_hdr: &mut String,
    all_cookies: &mut Vec<String>,
    sc_token: &str,
) -> ParsedEngine {
    let q = effective_query(EngineId::Startpage, query, &req.include_domains);
    let with_date = match req.time_range {
        TimeRange::Any => "",
        TimeRange::Day => "d",
        TimeRange::Week => "w",
        TimeRange::Month => "m",
        TimeRange::Year => "y",
    };
    let lang_name = if is_japanese { "japanese" } else { "english" };
    let form = format!(
        "query={}&cat=web&t=device&sc={}&with_date={with_date}&abd=1&abe=1&qsr=all&qadf=none&language={lang_name}&lui={lang_name}&segment=startpage.udog",
        url_encode(&q),
        url_encode(sc_token)
    );
    let mut post = HttpRequestSpec::get(0, "https://www.startpage.com/sp/search".to_owned());
    post.method = Some("POST".to_owned());
    post.post_body = Some(form.into_bytes());
    post.identity = identity;
    post.accept_language = Some(lang_hdr.to_owned());
    post.referer = Some("https://www.startpage.com/".to_owned());
    post.cookie = (!cookie_hdr.is_empty()).then(|| cookie_hdr.clone());
    post.extra_headers = Some(
        "Origin: https://www.startpage.com\nContent-Type: application/x-www-form-urlencoded"
            .to_owned(),
    );
    post.use_http2 = false;
    post.timeout_ms = req.timeout_ms.min(6_000);
    post.proxy_url = req.proxy.clone();

    let resp = pool.exec_one(&post);
    if resp.err != ffi::HttpErr::Ok {
        return ParsedEngine::Err(map_http_err(EngineId::Startpage, &resp));
    }
    *cookie_hdr = merge_cookies(cookie_hdr, &resp.set_cookies);
    all_cookies.extend(resp.set_cookies.iter().cloned());

    if resp.status_code == 429 {
        return ParsedEngine::Err(EngineFailure {
            engine: EngineId::Startpage,
            kind: EngineErrorKind::RateLimited,
            detail: "Startpage 429".to_owned(),
            http_status: 429,
            elapsed_ms: resp.elapsed_ms,
            retry_after_secs: resp.retry_after_secs.max(60),
        });
    }
    if resp.status_code == 403 || resp.effective_url.contains("/sp/captcha") {
        return ParsedEngine::Err(EngineFailure {
            engine: EngineId::Startpage,
            kind: EngineErrorKind::Blocked,
            detail: "Startpage CAPTCHA/403".to_owned(),
            http_status: resp.status_code,
            elapsed_ms: resp.elapsed_ms,
            retry_after_secs: 0,
        });
    }
    let body = String::from_utf8_lossy(&resp.body);
    let items = parse_startpage_serp(&body);
    if items.is_empty() {
        if body.contains("/sp/captcha") {
            return ParsedEngine::Err(EngineFailure {
                engine: EngineId::Startpage,
                kind: EngineErrorKind::Blocked,
                detail: "Startpage CAPTCHA".to_owned(),
                http_status: 200,
                elapsed_ms: resp.elapsed_ms,
                retry_after_secs: 0,
            });
        }
        if body.contains("id=\"anubis_challenge\"") {
            return ParsedEngine::Err(EngineFailure {
                engine: EngineId::Startpage,
                kind: EngineErrorKind::Blocked,
                detail: "session_ended".to_owned(),
                http_status: 200,
                elapsed_ms: resp.elapsed_ms,
                retry_after_secs: 0,
            });
        }
        return ParsedEngine::Err(EngineFailure {
            engine: EngineId::Startpage,
            kind: EngineErrorKind::ParserBroken,
            detail: "0 Startpage results".to_owned(),
            http_status: 200,
            elapsed_ms: resp.elapsed_ms,
            retry_after_secs: 0,
        });
    }
    let next_sc = extract_startpage_sc(&body).unwrap_or_else(|| sc_token.to_owned());
    ParsedEngine::Ok {
        results: items,
        set_cookies: all_cookies.clone(),
        session_token: Some(next_sc),
    }
}

fn solve_anubis_shani(
    pool: &HttpPool,
    html: &str,
    cookie_hdr: &str,
    req: &SearchRequest,
    lang_hdr: &str,
    identity: HttpIdentity,
) -> Option<Vec<String>> {
    let mpos = html.find("id=\"anubis_challenge\"")?;
    let gt = html[mpos..].find('>')? + mpos;
    let end = html[gt + 1..].find("</script>")? + gt + 1;
    let parsed = json::parse(html[gt + 1..end].trim().as_bytes())?;
    let diff = parsed
        .get("rules")
        .and_then(|r| r.get("difficulty"))
        .and_then(Json::as_u64)
        .unwrap_or(4) as u32;
    let ch = parsed.get("challenge")?;
    let id = ch.get_str("id")?;
    let rdata = ch.get_str("randomData")?;
    // Hardware SHA-NI solves up to difficulty 5 in ~3ms; cap at 5.
    if diff == 0 || diff > 5 {
        return None;
    }
    let max_iters = if diff <= 4 { 1_000_000 } else { 8_000_000 };
    let (nonce, hex) = ffi::solve_sha256_pow(rdata.as_bytes(), diff, 0, max_iters)?;

    let pass_url = format!(
        "https://www.startpage.com/.within.website/x/cmd/anubis/api/pass-challenge?id={}&response={hex}&nonce={nonce}&redir=%2F&elapsedTime=1",
        url_encode(id)
    );
    let mut pass_req = HttpRequestSpec::get(0, pass_url);
    pass_req.identity = identity;
    pass_req.accept_language = Some(lang_hdr.to_owned());
    pass_req.referer = Some("https://www.startpage.com/".to_owned());
    pass_req.cookie = (!cookie_hdr.is_empty()).then(|| cookie_hdr.to_owned());
    pass_req.use_http2 = false;
    pass_req.follow_redirects = false;
    pass_req.timeout_ms = req.timeout_ms.min(4_000);
    pass_req.proxy_url = req.proxy.clone();

    let resp = pool.exec_one(&pass_req);
    if resp.set_cookies.is_empty() {
        None
    } else {
        Some(resp.set_cookies)
    }
}

fn extract_startpage_sc(html: &str) -> Option<String> {
    for (open, _) in find_balanced_elements(html, "input", &["name=\"sc\""], 4) {
        if let Some(val) = extract_attr(open, "value")
            && val.len() >= 16
        {
            return Some(val);
        }
    }
    let marker = "\"sc\":\"";
    let mut pos = 0usize;
    while let Some(rel) = html[pos..].find(marker) {
        let start = pos + rel + marker.len();
        let end = html[start..].find('"')? + start;
        let val = &html[start..end];
        if val.len() >= 20 && val.len() <= 256 {
            return Some(val.to_owned());
        }
        pos = end + 1;
    }
    None
}

fn parse_startpage_serp(html: &str) -> Vec<RawResult> {
    let now = now_unix_sec();
    let mut out = Vec::new();
    let mut pos = 0usize;
    while let Some(rel) = html[pos..].find("UIStartpage.AppSerpWeb") {
        let after = pos + rel + "UIStartpage.AppSerpWeb".len();
        pos = after;
        let Some(brace_rel) = html[after..].find('{') else { continue };
        if brace_rel > 16 {
            continue;
        }
        let Some(slice) = json::slice_balanced(html.as_bytes(), after + brace_rel, b'{', b'}') else {
            continue;
        };
        let Some(val) = json::parse(slice) else { continue };
        let Some(mainline) = val
            .get("render")
            .and_then(|r| r.get("presenter"))
            .and_then(|p| p.get("regions"))
            .and_then(|r| r.get("mainline"))
            .and_then(Json::as_arr)
        else {
            continue;
        };
        for reg in mainline {
            let dt = reg.get_str("display_type").unwrap_or("");
            if dt != "web-google" && dt != "web-bing" {
                continue;
            }
            if let Some(results) = reg.get("results").and_then(Json::as_arr) {
                for it in results {
                    let Some(url) = it.get_str("clickUrl").or_else(|| it.get_str("url")) else {
                        continue;
                    };
                    let Some(title_raw) = it.get_str("title") else { continue };
                    let title = ffi::html_to_text(title_raw, 300);
                    if title.is_empty() {
                        continue;
                    }
                    let mut desc = it
                        .get_str("description")
                        .map(|d| ffi::html_to_text(d, 500))
                        .unwrap_or_default();
                    let mut pub_date = None;
                    if let Some((iso, rest)) = take_leading_date(&desc, now) {
                        desc = rest.to_owned();
                        pub_date = Some(iso);
                    }
                    if pub_date.is_none() && is_web_url(url) {
                        pub_date = ffi::date_from_url(url);
                    }
                    out.push(RawResult {
                        url: url.to_owned(),
                        title,
                        content: desc,
                        engine: EngineId::Startpage,
                        position: out.len() + 1,
                        published_date: pub_date,
                        host_hint: String::new(),
                        is_second_query: false,
                    });
                }
            }
        }
        if !out.is_empty() {
            return out;
        }
    }
    out
}

/// Resolves a Brave (`/go/...`) or Google (`/goto?...`) relay link on a single warm connection.
#[allow(dead_code)]
pub fn resolve_relay(
    pool: &HttpPool,
    link: &str,
    identity: HttpIdentity,
    cookie: Option<String>,
    proxy: Option<String>,
    timeout_ms: u32,
) -> RelayResolution {
    let Some(spec) = build_relay_req(0, link, identity, cookie, proxy, timeout_ms) else {
        return RelayResolution::Unknown;
    };
    parse_relay_response(pool.exec_one(&spec))
}

/// Builds a relay-resolution request for a Brave (`/go/...`) or Google (`/goto?...`) link.
pub fn build_relay_req(
    tag: u32,
    link: &str,
    identity: HttpIdentity,
    cookie: Option<String>,
    proxy: Option<String>,
    timeout_ms: u32,
) -> Option<HttpRequestSpec> {
    let referer = if link.starts_with("https://search.brave.com/go/") {
        "https://search.brave.com/"
    } else if link.starts_with("https://www.google.com/goto?") {
        "https://www.google.com/"
    } else {
        return None;
    };
    let mut spec = HttpRequestSpec::get(tag, link.to_owned());
    spec.identity = identity;
    spec.referer = Some(referer.to_owned());
    spec.cookie = cookie;
    spec.follow_redirects = false;
    spec.timeout_ms = timeout_ms.clamp(200, 1_500);
    spec.proxy_url = proxy;
    Some(spec)
}

/// Parses a relay-resolution response into a destination verdict.
pub fn parse_relay_response(resp: HttpResponse) -> RelayResolution {
    if resp.err != ffi::HttpErr::Ok {
        return RelayResolution::Failed;
    }
    if resp.status_code == 429
        || resp.status_code == 403
        || resp.location.contains("/sorry/")
    {
        return RelayResolution::Refused(resp.status_code, resp.retry_after_secs);
    }
    if is_web_url(&resp.location) && ffi::is_safe_url(&resp.location) {
        return RelayResolution::Found(resp.location);
    }
    if resp.status_code == 200 {
        let html = String::from_utf8_lossy(&resp.body);
        for (a_open, _) in find_balanced_elements(&html, "a", &["destination", "href="], 2) {
            if let Some(href) = extract_attr(a_open, "href")
                && is_web_url(&href)
                && ffi::is_safe_url(&href)
            {
                return RelayResolution::Found(href);
            }
        }
    }
    RelayResolution::Unknown
}

pub enum RelayResolution {
    Found(String),
    Refused(i32, u32),
    Unknown,
    Failed,
}

pub fn merge_cookies(existing: &str, set_cookies: &[String]) -> String {
    if set_cookies.is_empty() {
        return existing.to_owned();
    }
    let mut pairs: Vec<(String, String)> = Vec::new();
    for part in existing.split(';') {
        if let Some((k, v)) = part.trim().split_once('=') {
            pairs.push((k.trim().to_owned(), v.trim().to_owned()));
        }
    }
    for sc in set_cookies {
        let first = sc.split(';').next().unwrap_or("").trim();
        if let Some((k, v)) = first.split_once('=') {
            let k = k.trim();
            let v = v.trim();
            if let Some(slot) = pairs.iter_mut().find(|(ek, _)| ek == k) {
                slot.1 = v.to_owned();
            } else {
                pairs.push((k.to_owned(), v.to_owned()));
            }
        }
    }
    pairs
        .into_iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("; ")
}

struct ArithParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> ArithParser<'a> {
    fn parse(mut self) -> Option<f64> {
        let value = self.expr()?;
        self.skip_ws();
        (self.pos == self.bytes.len() && value.is_finite()).then_some(value)
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.skip_ws();
        self.bytes.get(self.pos).copied()
    }

    fn expr(&mut self) -> Option<f64> {
        let mut lhs = self.term()?;
        loop {
            match self.peek() {
                Some(b'+') => {
                    self.pos += 1;
                    lhs += self.term()?;
                }
                Some(b'-') => {
                    self.pos += 1;
                    lhs -= self.term()?;
                }
                _ => return Some(lhs),
            }
            if !lhs.is_finite() {
                return None;
            }
        }
    }

    fn term(&mut self) -> Option<f64> {
        let mut lhs = self.unary()?;
        loop {
            match self.peek() {
                Some(b'*') => {
                    self.pos += 1;
                    lhs *= self.unary()?;
                }
                Some(b'/') => {
                    self.pos += 1;
                    let rhs = self.unary()?;
                    if rhs == 0.0 {
                        return None;
                    }
                    lhs /= rhs;
                }
                Some(b'%') => {
                    self.pos += 1;
                    let rhs = self.unary()?;
                    if rhs == 0.0 {
                        return None;
                    }
                    lhs %= rhs;
                }
                _ => return Some(lhs),
            }
            if !lhs.is_finite() {
                return None;
            }
        }
    }

    fn unary(&mut self) -> Option<f64> {
        match self.peek() {
            Some(b'+') => {
                self.pos += 1;
                self.unary()
            }
            Some(b'-') => {
                self.pos += 1;
                self.unary().map(|v| -v)
            }
            _ => self.power(),
        }
    }

    fn power(&mut self) -> Option<f64> {
        let base = self.atom()?;
        if self.peek() == Some(b'^') {
            self.pos += 1;
            let exp = self.unary()?;
            let value = base.powf(exp);
            value.is_finite().then_some(value)
        } else {
            Some(base)
        }
    }

    fn atom(&mut self) -> Option<f64> {
        match self.peek()? {
            b'(' => {
                self.pos += 1;
                let value = self.expr()?;
                if self.peek() != Some(b')') {
                    return None;
                }
                self.pos += 1;
                Some(value)
            }
            b'0'..=b'9' | b'.' => {
                let start = self.pos;
                let mut dots = 0usize;
                while let Some(c) = self.bytes.get(self.pos).copied() {
                    if c.is_ascii_digit() {
                        self.pos += 1;
                    } else if c == b'.' && dots == 0 {
                        dots += 1;
                        self.pos += 1;
                    } else {
                        break;
                    }
                }
                std::str::from_utf8(&self.bytes[start..self.pos])
                    .ok()?
                    .parse::<f64>()
                    .ok()
            }
            _ => None,
        }
    }
}

fn format_decimal(value: f64, decimals: usize) -> String {
    if !value.is_finite() {
        return String::new();
    }
    if value == 0.0 {
        return "0".to_owned();
    }
    if value.abs() < 1e15 && (value - value.round()).abs() < 1e-9 {
        return format!("{}", value.round() as i64);
    }
    let raw = format!("{value:.decimals$}");
    let trimmed = raw.trim_end_matches('0').trim_end_matches('.');
    if trimmed == "-0" { "0".to_owned() } else { trimmed.to_owned() }
}

fn eval_math_query(query: &str) -> Option<InstantAnswer> {
    let trimmed = query.trim().trim_end_matches('=').trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return None;
    }
    let b = trimmed.as_bytes();
    let looks_like_date = b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b[..4].iter().all(u8::is_ascii_digit)
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[8..10].iter().all(u8::is_ascii_digit);
    if looks_like_date {
        return None;
    }
    let mut normalized = String::with_capacity(trimmed.len());
    let mut has_digit = false;
    let mut operator_count = 0;
    for ch in trimmed.chars() {
        match ch {
            '0'..='9' => {
                has_digit = true;
                normalized.push(ch);
            }
            '.' | ' ' | '\t' | '(' | ')' => normalized.push(ch),
            '+' | '-' | '*' | '/' | '^' | '%' | '×' | '÷' | '−' => {
                operator_count += 1;
                normalized.push(match ch {
                    '×' => '*',
                    '÷' => '/',
                    '−' => '-',
                    _ => ch,
                });
            }
            _ => return None,
        }
    }
    if !has_digit
        || operator_count == 0
        || (operator_count == 1
            && trimmed.contains(['/', '-'])
            && !trimmed.contains([' ', '\t', '(', ')']))
    {
        return None;
    }
    let parser = ArithParser {
        bytes: normalized.as_bytes(),
        pos: 0,
    };
    let value = parser.parse()?;
    let formatted = format_decimal(value, 10);
    Some(InstantAnswer {
        kind: "math",
        title: format!("{} = {}", trimmed, formatted),
        value: formatted,
        source: "rxng calculator".to_owned(),
        url: None,
    })
}

fn normalize_unit(raw: &str) -> Option<&'static str> {
    match raw.trim() {
        "mm" | "millimeter" | "millimeters" | "millimetre" | "millimetres" => Some("mm"),
        "cm" | "centimeter" | "centimeters" | "centimetre" | "centimetres" => Some("cm"),
        "m" | "meter" | "meters" | "metre" | "metres" => Some("m"),
        "km" | "kilometer" | "kilometers" | "kilometre" | "kilometres" => Some("km"),
        "in" | "inch" | "inches" => Some("in"),
        "ft" | "foot" | "feet" => Some("ft"),
        "yd" | "yard" | "yards" => Some("yd"),
        "mi" | "mile" | "miles" => Some("mi"),
        "nmi" | "nauticalmile" | "nauticalmiles" => Some("nmi"),
        "mg" | "milligram" | "milligrams" => Some("mg"),
        "g" | "gram" | "grams" => Some("g"),
        "kg" | "kilogram" | "kilograms" => Some("kg"),
        "t" | "ton" | "tons" | "tonne" | "tonnes" => Some("t"),
        "oz" | "ounce" | "ounces" => Some("oz"),
        "lb" | "lbs" | "pound" | "pounds" => Some("lb"),
        "st" | "stone" | "stones" => Some("st"),
        "bit" | "bits" => Some("bit"),
        "byte" | "bytes" => Some("byte"),
        "kb" | "kilobyte" | "kilobytes" => Some("kb"),
        "mb" | "megabyte" | "megabytes" => Some("mb"),
        "gb" | "gigabyte" | "gigabytes" => Some("gb"),
        "tb" | "terabyte" | "terabytes" => Some("tb"),
        "pb" | "petabyte" | "petabytes" => Some("pb"),
        "kib" | "kibibyte" | "kibibytes" => Some("kib"),
        "mib" | "mebibyte" | "mebibytes" => Some("mib"),
        "gib" | "gibibyte" | "gibibytes" => Some("gib"),
        "tib" | "tebibyte" | "tebibytes" => Some("tib"),
        "pib" | "pebibyte" | "pebibytes" => Some("pib"),
        "ms" | "millisecond" | "milliseconds" => Some("ms"),
        "s" | "sec" | "secs" | "second" | "seconds" => Some("s"),
        "min" | "mins" | "minute" | "minutes" => Some("min"),
        "h" | "hr" | "hrs" | "hour" | "hours" => Some("h"),
        "d" | "day" | "days" => Some("d"),
        "km/h" | "kmh" | "kph" | "kmph" => Some("km/h"),
        "mph" => Some("mph"),
        "m/s" | "mps" => Some("m/s"),
        "kn" | "knot" | "knots" => Some("kn"),
        "ml" | "milliliter" | "milliliters" | "millilitre" | "millilitres" => Some("ml"),
        "l" | "liter" | "liters" | "litre" | "litres" => Some("l"),
        "gal" | "gallon" | "gallons" => Some("gal"),
        "m2" | "sqm" => Some("m2"),
        "km2" | "sqkm" => Some("km2"),
        "ha" | "hectare" | "hectares" => Some("ha"),
        "acre" | "acres" => Some("acre"),
        "ft2" | "sqft" => Some("ft2"),
        "mi2" | "sqmi" => Some("mi2"),
        "c" | "celsius" | "°c" => Some("c"),
        "f" | "fahrenheit" | "°f" => Some("f"),
        "k" | "kelvin" => Some("k"),
        _ => None,
    }
}

fn unit_display(code: &str) -> &str {
    match code {
        "kb" => "kB",
        "mb" => "MB",
        "gb" => "GB",
        "tb" => "TB",
        "pb" => "PB",
        "kib" => "KiB",
        "mib" => "MiB",
        "gib" => "GiB",
        "tib" => "TiB",
        "pib" => "PiB",
        "c" => "°C",
        "f" => "°F",
        "m2" => "m²",
        "km2" => "km²",
        "ft2" => "ft²",
        "mi2" => "mi²",
        other => other,
    }
}

fn unit_factor(code: &str) -> Option<(u8, f64)> {
    // Categories: 1 length (m), 2 mass (kg), 3 data (bytes), 4 time (s), 5 speed (m/s), 6 volume (L), 7 area (m2).
    let (cat, factor) = match code {
        "mm" => (1, 0.001),
        "cm" => (1, 0.01),
        "m" => (1, 1.0),
        "km" => (1, 1_000.0),
        "in" => (1, 0.0254),
        "ft" => (1, 0.3048),
        "yd" => (1, 0.9144),
        "mi" => (1, 1_609.344),
        "nmi" => (1, 1_852.0),
        "mg" => (2, 1e-6),
        "g" => (2, 0.001),
        "kg" => (2, 1.0),
        "t" => (2, 1_000.0),
        "oz" => (2, 0.028_349_523_125),
        "lb" => (2, 0.453_592_37),
        "st" => (2, 6.350_293_18),
        "bit" => (3, 0.125),
        "byte" => (3, 1.0),
        "kb" => (3, 1_000.0),
        "mb" => (3, 1e6),
        "gb" => (3, 1e9),
        "tb" => (3, 1e12),
        "pb" => (3, 1e15),
        "kib" => (3, 1_024.0),
        "mib" => (3, 1_048_576.0),
        "gib" => (3, 1_073_741_824.0),
        "tib" => (3, 1_099_511_627_776.0),
        "pib" => (3, 1_125_899_906_842_624.0),
        "ms" => (4, 0.001),
        "s" => (4, 1.0),
        "min" => (4, 60.0),
        "h" => (4, 3_600.0),
        "d" => (4, 86_400.0),
        "km/h" => (5, 1.0 / 3.6),
        "mph" => (5, 0.447_04),
        "m/s" => (5, 1.0),
        "kn" => (5, 0.514_444_444),
        "ml" => (6, 0.001),
        "l" => (6, 1.0),
        "gal" => (6, 3.785_411_784),
        "m2" => (7, 1.0),
        "km2" => (7, 1e6),
        "ha" => (7, 1e4),
        "acre" => (7, 4_046.856_422_4),
        "ft2" => (7, 0.092_903_04),
        "mi2" => (7, 2_589_988.110_336),
        _ => return None,
    };
    Some((cat, factor))
}

fn eval_unit_query(query: &str) -> Option<InstantAnswer> {
    let mut s = query.trim().to_lowercase();
    if let Some(rest) = s.strip_prefix("convert ") {
        s = rest.trim().to_owned();
    }
    let (left, right) = [" to ", " in ", "->", "=>"]
        .iter()
        .find_map(|sep| s.split_once(sep))?;
    let target_raw = right.trim().trim_end_matches(['.', '?']);
    if target_raw.is_empty() || target_raw.contains(char::is_whitespace) {
        return None;
    }
    let parts: Vec<&str> = left.split_whitespace().collect();
    if parts.len() != 2 {
        return None;
    }
    let value: f64 = parts[0].replace(',', "").parse().ok()?;
    if !value.is_finite() {
        return None;
    }
    let from = normalize_unit(parts[1])?;
    let to = normalize_unit(target_raw)?;
    let result = if matches!(from, "c" | "f" | "k") && matches!(to, "c" | "f" | "k") {
        let k = match from {
            "c" => value + 273.15,
            "f" => (value - 32.0) * 5.0 / 9.0 + 273.15,
            _ => value,
        };
        match to {
            "c" => k - 273.15,
            "f" => (k - 273.15) * 9.0 / 5.0 + 32.0,
            _ => k,
        }
    } else {
        let (from_cat, from_factor) = unit_factor(from)?;
        let (to_cat, to_factor) = unit_factor(to)?;
        if from_cat != to_cat {
            return None;
        }
        value * from_factor / to_factor
    };
    if !result.is_finite() {
        return None;
    }
    let formatted = format!("{} {}", format_decimal(result, 6), unit_display(to));
    Some(InstantAnswer {
        kind: "unit",
        title: format!("{} → {}", query.trim(), formatted),
        value: formatted,
        source: "rxng unit converter".to_owned(),
        url: None,
    })
}

fn authoritative_summary(query: &str, results: &[RankedResult]) -> Option<InstantAnswer> {
    let top = results.first()?;
    let authoritative = matches!(
        top.engine,
        EngineId::Wikipedia | EngineId::EgovLaws | EngineId::CratesIo | EngineId::DocCatalog
    ) || top.domain == "wikipedia.org"
        || top.domain.ends_with(".wikipedia.org")
        || top.domain.ends_with("e-gov.go.jp")
        || top.domain == "crates.io"
        || top.domain == "docs.rs";
    if !authoritative {
        return None;
    }
    let title = top.title.trim();
    let cleaned = ffi::collapse_ws(top.content.trim());
    let snippet = cleaned.as_str();
    if title.len() < 2 || snippet.len() < 30 || snippet.len() > 600 {
        return None;
    }
    let q_low = ffi::ascii_lower_str(query.trim());
    if q_low.is_empty() {
        return None;
    }
    let title_low = ffi::ascii_lower_str(title);
    let snip_low = ffi::ascii_lower_str(snippet);
    let direct_match = title_low.contains(&q_low)
        || snip_low.contains(&q_low)
        || q_low
            .split_whitespace()
            .filter(|w| w.len() >= 2)
            .any(|w| title_low.contains(w) || snip_low.contains(w));
    if !direct_match {
        return None;
    }
    let mut cut = snippet.len().min(400);
    while cut > 0 && !snippet.is_char_boundary(cut) {
        cut -= 1;
    }
    Some(InstantAnswer {
        kind: "summary",
        title: title.to_owned(),
        value: snippet[..cut].trim().to_owned(),
        source: top.engine.as_str().to_owned(),
        url: Some(top.url.clone()),
    })
}

pub fn compute_instant_answers(query: &str, results: &[RankedResult]) -> Vec<InstantAnswer> {
    if query.trim().is_empty() {
        return Vec::new();
    }
    if let Some(answer) = eval_math_query(query) {
        return vec![answer];
    }
    if let Some(answer) = eval_unit_query(query) {
        return vec![answer];
    }
    if let Some(answer) = authoritative_summary(query, results) {
        return vec![answer];
    }
    Vec::new()
}

/// Primes a session cookie/token for a multistep engine without running a search.
pub fn prewarm_session(
    pool: &HttpPool,
    engine: EngineId,
    proxy: Option<String>,
) -> Option<(String, Option<String>)> {
    match engine {
        EngineId::Ddg => {
            let mut req = HttpRequestSpec::get(0, "https://duckduckgo.com/".to_owned());
            req.identity = HttpIdentity::Chrome;
            req.accept_language = Some("en-US,en;q=0.9".to_owned());
            req.timeout_ms = 3_500;
            req.proxy_url = proxy;
            let resp = pool.exec_one(&req);
            if resp.err != ffi::HttpErr::Ok || resp.status_code >= 400 {
                return None;
            }
            let cookie = merge_cookies("", &resp.set_cookies);
            (!cookie.is_empty()).then_some((cookie, None))
        }
        EngineId::Startpage => {
            let search_req = SearchRequest {
                timeout_ms: 3_500,
                proxy,
                ..SearchRequest::default()
            };
            let identity = HttpIdentity::Chrome;
            let lang_hdr = "en-US,en;q=0.5";
            let mut home_req = HttpRequestSpec::get(0, "https://www.startpage.com/".to_owned());
            home_req.identity = identity;
            home_req.accept_language = Some(lang_hdr.to_owned());
            home_req.use_http2 = false;
            home_req.timeout_ms = 3_500;
            home_req.proxy_url = search_req.proxy.clone();
            let mut home = pool.exec_one(&home_req);
            if home.err != ffi::HttpErr::Ok || home.status_code >= 400 {
                return None;
            }
            let mut cookie_hdr = merge_cookies("", &home.set_cookies);
            let mut body = String::from_utf8_lossy(&home.body).into_owned();
            if body.contains("anubis_challenge") {
                let passed = solve_anubis_shani(
                    pool,
                    &body,
                    &cookie_hdr,
                    &search_req,
                    lang_hdr,
                    identity,
                )?;
                cookie_hdr = merge_cookies(&cookie_hdr, &passed);
                home_req.cookie = (!cookie_hdr.is_empty()).then(|| cookie_hdr.clone());
                home_req.referer = Some("https://www.startpage.com/".to_owned());
                home = pool.exec_one(&home_req);
                if home.err != ffi::HttpErr::Ok {
                    return None;
                }
                cookie_hdr = merge_cookies(&cookie_hdr, &home.set_cookies);
                body = String::from_utf8_lossy(&home.body).into_owned();
            }
            let token = extract_startpage_sc(&body);
            if cookie_hdr.is_empty() && token.is_none() {
                None
            } else {
                Some((cookie_hdr, token))
            }
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resp_200(body: &str) -> HttpResponse {
        HttpResponse {
            tag: 1,
            err: ffi::HttpErr::Ok,
            status_code: 200,
            elapsed_ms: 0,
            retry_after_secs: 0,
            body: body.as_bytes().to_vec(),
            effective_url: String::new(),
            location: String::new(),
            set_cookies: Vec::new(),
            error_detail: String::new(),
        }
    }

    fn ok_results(parsed: ParsedEngine) -> Vec<RawResult> {
        match parsed {
            ParsedEngine::Ok { results, .. } => results,
            ParsedEngine::Err(f) => panic!("parser failed: {}", f.detail),
        }
    }

    #[test]
    fn epoch_conversion_is_exact() {
        assert_eq!(epoch_to_iso_date(0), "1970-01-01");
        assert_eq!(epoch_to_iso_date(946_684_800), "2000-01-01");
        assert_eq!(epoch_to_iso_date(1_743_465_600), "2025-04-01");
        assert_eq!(epoch_to_iso_date(1_743_552_000), "2025-04-02");
    }

    #[test]
    fn stackexchange_epoch_dates_become_iso() {
        let body = r#"{"items":[
            {"link":"https://stackoverflow.com/q/1","title":"How to parse rust?","score":5,"answer_count":2,"tags":["rust"],"last_activity_date":1743465600,"creation_date":946684800},
            {"link":"https://stackoverflow.com/q/2","title":"Second rust question","score":1,"answer_count":0,"tags":["rust"],"creation_date":946684800}
        ]}"#;
        let results = ok_results(parse_stackexchange(body, &resp_200(body)));
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].published_date.as_deref(), Some("2025-04-01"));
        assert_eq!(results[1].published_date.as_deref(), Some("2000-01-01"));
    }

    #[test]
    fn bing_extracts_dates_from_spans_snippet_and_url() {
        let news = r#"<li class="b_algo"><h2><a href="https://example.org/rust-guide">Rust guide example</a></h2><p>A rust parser guide about rust ownership and borrowing.</p><span class="news_dt">2025/04/01</span></li>"#;
        let results = ok_results(parse_bing("rust guide", news, &resp_200(news)));
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].published_date.as_deref(), Some("2025-04-01"));

        let factrow = r#"<li class="b_algo"><h2><a href="https://example.org/rust-facts">Rust facts example</a></h2><p>Another rust snippet about rust lifetimes in practice.</p><div class="b_factrow">2025-03-05</div></li>"#;
        let results = ok_results(parse_bing("rust guide", factrow, &resp_200(factrow)));
        assert_eq!(results[0].published_date.as_deref(), Some("2025-03-05"));

        let lead = r#"<li class="b_algo"><h2><a href="https://example.org/rust-post">Second rust example</a></h2><p>Jan 15, 2025 - A rust snippet explaining rust traits</p></li>"#;
        let results = ok_results(parse_bing("rust guide", lead, &resp_200(lead)));
        assert_eq!(results[0].published_date.as_deref(), Some("2025-01-15"));
        assert_eq!(results[0].content, "A rust snippet explaining rust traits");

        let dated_url = r#"<li class="b_algo"><h2><a href="https://example.org/2025/03/05/rust-news">Third rust example</a></h2><p>Plain rust snippet without any leading date marker here</p></li>"#;
        let results = ok_results(parse_bing("rust guide", dated_url, &resp_200(dated_url)));
        assert_eq!(results[0].published_date.as_deref(), Some("2025-03-05"));
    }

    #[test]
    fn brave_extracts_dates_from_spans_snippet_and_url() {
        let age_span = r#"<div data-type="web"><a class="l1" href="https://example.org/rust-one"><div class="title">Rust one example</div></a><div class="snippet-description">A rust snippet describing rust example one</div><span class="age">Mar 5, 2025</span></div>"#;
        let results = ok_results(parse_brave(age_span, &resp_200(age_span)));
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].published_date.as_deref(), Some("2025-03-05"));

        let lead = r#"<div data-type="web"><a class="l1" href="https://example.org/rust-two"><div class="title">Rust two example</div></a><div class="snippet-description">2025-04-01 - A rust snippet about rust example two</div></div>"#;
        let results = ok_results(parse_brave(lead, &resp_200(lead)));
        assert_eq!(results[0].published_date.as_deref(), Some("2025-04-01"));
        assert_eq!(results[0].content, "A rust snippet about rust example two");

        let dated_url = r#"<div data-type="web"><a class="l1" href="https://example.org/2025/04/02/rust-three"><div class="title">Rust three example</div></a><div class="snippet-description">A plain rust snippet for rust example three</div></div>"#;
        let results = ok_results(parse_brave(dated_url, &resp_200(dated_url)));
        assert_eq!(results[0].published_date.as_deref(), Some("2025-04-02"));
    }

    #[test]
    fn yahoo_jp_extracts_dates_and_keeps_japanese_snippets() {
        let span = r#"<div class="sw-card algo"><a class="sw-card__titleinner" href="https://example.org/yahoo-a"><h3 class="sw-card__titlemain">ヤフーのrust記事</h3></a><span class="date">2025年4月1日</span><p class="sw-card__summary">rustについての日本語の要約文です。</p></div>"#;
        let results = ok_results(parse_yahoo_jp(span, &resp_200(span)));
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].published_date.as_deref(), Some("2025年4月1日"));
        assert_eq!(results[0].content, "rustについての日本語の要約文です。");

        let time_el = r#"<div class="sw-card algo"><a class="sw-card__titleinner" href="https://example.org/yahoo-b"><h3 class="sw-card__titlemain">二番目のrust記事</h3></a><time datetime="2025-04-01T09:00:00">2025年4月1日 9:00</time><p class="sw-card__summary">2025/04/01 - 日本語の要約文その二です。</p></div>"#;
        let results = ok_results(parse_yahoo_jp(time_el, &resp_200(time_el)));
        assert_eq!(
            results[0].published_date.as_deref(),
            Some("2025-04-01T09:00:00")
        );
        assert_eq!(results[0].content, "2025/04/01 - 日本語の要約文その二です。");

        let lead = r#"<div class="sw-card algo"><a class="sw-card__titleinner" href="https://example.org/2025/03/05/yahoo-c"><h3 class="sw-card__titlemain">三番目のrust記事</h3></a><p class="sw-card__summary">2025/03/05 - 日本語の要約文その三です。</p></div>"#;
        let results = ok_results(parse_yahoo_jp(lead, &resp_200(lead)));
        assert_eq!(results[0].published_date.as_deref(), Some("2025-03-05"));
        assert_eq!(results[0].content, "日本語の要約文その三です。");
    }

    #[test]
    fn ddg_djs_takes_snippet_prefix_and_url_dates() {
        let items = r#"[{"u":"https://example.org/ddg-a","t":"<b>DDG result A</b> about rust","a":"2025-03-05 - A ddg snippet about rust topics"},{"u":"https://example.org/2025/04/01/ddg-b","t":"<b>DDG result B</b> about rust","a":"Plain ddg snippet without dates"}]"#;
        let results = parse_ddg_djs(json::parse(items.as_bytes()));
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].published_date.as_deref(), Some("2025-03-05"));
        assert_eq!(results[0].content, "A ddg snippet about rust topics");
        assert_eq!(results[1].published_date.as_deref(), Some("2025-04-01"));
    }

    #[test]
    fn startpage_takes_snippet_prefix_and_url_dates() {
        let html = r#"UIStartpage.AppSerpWeb = {"render":{"presenter":{"regions":{"mainline":[{"display_type":"web-google","results":[{"clickUrl":"https://example.org/sp-a","title":"Startpage <b>result A</b>","description":"2025-03-05 - A startpage description about rust"},{"clickUrl":"https://example.org/2025/04/01/sp-b","title":"Startpage <b>result B</b>","description":"Plain startpage description"}]}]}}}}};"#;
        let results = parse_startpage_serp(html);
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].published_date.as_deref(), Some("2025-03-05"));
        assert_eq!(results[0].content, "A startpage description about rust");
        assert_eq!(results[1].published_date.as_deref(), Some("2025-04-01"));
    }

    #[test]
    fn wikipedia_extracts_timestamp_dates() {
        let body = r#"{"query":{"search":[
            {"title":"Rust (programming language)","snippet":"A <b>rust</b> language snippet","timestamp":"2025-04-01T12:34:56Z"},
            {"title":"Mojo (programming language)","snippet":"A mojo snippet","timestamp":"2025-03-05T00:00:00Z"}
        ]}}"#;
        let results = ok_results(parse_wikipedia(body, false, &resp_200(body)));
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].published_date.as_deref(), Some("2025-04-01"));
        assert_eq!(results[1].published_date.as_deref(), Some("2025-03-05"));
    }

    #[test]
    fn bing_js_challenge_is_classified_as_blocked() {
        let mut html = String::from("<html><head><title>Just a moment...</title></head><body>");
        html.push_str("<div id=\"challenge\">Checking your browser before accessing Bing. Please enable JavaScript and complete the Turnstile challenge.</div>");
        html.push_str("<script>window.__b_challenge = true;");
        while html.len() < 900 {
            html.push_str("var probe = 'captcha-shell';");
        }
        html.push_str("</script></body></html>");
        match parse_bing("rust guide", &html, &resp_200(&html)) {
            ParsedEngine::Err(f) => assert_eq!(f.kind, EngineErrorKind::Blocked),
            ParsedEngine::Ok { results, .. } => panic!("challenge parsed as results: {results:?}"),
        }
        let shell = format!(
            "<html><body><div id=\"app\"></div><script>{}</script></body></html>",
            "var x = 1;".repeat(80)
        );
        match parse_response(EngineId::Bing, "rust", false, false, &resp_200(&shell)) {
            ParsedEngine::Err(f) => assert_eq!(f.kind, EngineErrorKind::Blocked),
            ParsedEngine::Ok { results, .. } => panic!("script shell parsed as results: {results:?}"),
        }
    }

    #[test]
    fn brave_distinguishes_query_echoes_from_challenges() {
        let echo = r#"<TITLE>PoW captcha hcaptcha</TITLE><form><input value="recaptcha"><textarea>verify you are human</textarea></form>"#;
        assert!(!brave_challenge(echo));
        for html in [
            "<form action='/captcha'>",
            "<form>CAPTCHA</form>",
            "<form><input name='captcha'></form>",
            "PoW-challenge",
            "<div id='cf-chl'>",
            "Verify you are human",
            "Attention Required!",
        ] {
            assert!(
                matches!(parse_brave(html, &resp_200(html)), ParsedEngine::Err(f) if f.kind == EngineErrorKind::Blocked)
            );
        }
    }

    #[test]
    fn calculator_skips_compact_ranges_and_idioms() {
        for query in ["24/7", "9-11", "10-20", "2025-01-01"] {
            assert!(eval_math_query(query).is_none(), "{query}");
        }
        for query in ["24 / 7", "100 - 20", "2 + 3 * 4", "(10-2)/4", "2^10"] {
            assert!(eval_math_query(query).is_some(), "{query}");
        }
    }

    #[test]
    fn instant_answers_evaluate_math_units_and_summary() {
        let math = compute_instant_answers("2 + 3 * 4", &[]);
        assert_eq!(math.len(), 1);
        assert_eq!(math[0].kind, "math");
        assert_eq!(math[0].value, "14");
        assert_eq!(compute_instant_answers("(100 - 20) / 4", &[])[0].value, "20");
        assert_eq!(compute_instant_answers("2^10", &[])[0].value, "1024");

        let distance = compute_instant_answers("100 km to miles", &[]);
        assert_eq!(distance[0].kind, "unit");
        assert!(distance[0].value.ends_with(" mi"));
        assert!(distance[0].value.starts_with("62.137"));
        let temp = compute_instant_answers("32 f to c", &[]);
        assert_eq!(temp[0].value, "0 °C");
        let data = compute_instant_answers("1024 mib to gib", &[]);
        assert_eq!(data[0].value, "1 GiB");
        let mass = compute_instant_answers("10 kg to lb", &[]);
        assert!(mass[0].value.ends_with(" lb"));
        assert!(mass[0].value.starts_with("22.046"));

        let top = RankedResult {
            rank: 1,
            url: "https://en.wikipedia.org/wiki/Rust".to_owned(),
            title: "Rust (programming language)".to_owned(),
            content: "Rust is a general-purpose programming language emphasizing performance and memory safety.".to_owned(),
            engine: EngineId::Wikipedia,
            engines: vec![EngineId::Wikipedia],
            positions: vec![1],
            score: 1.0,
            category: "reference",
            domain: "en.wikipedia.org".to_owned(),
            published_date: None,
            relayed: false,
        };
        let summary = compute_instant_answers("rust programming language", &[top]);
        assert_eq!(summary.len(), 1);
        assert_eq!(summary[0].kind, "summary");
        assert_eq!(summary[0].url.as_deref(), Some("https://en.wikipedia.org/wiki/Rust"));
        assert!(compute_instant_answers("rust", &[]).is_empty());
    }
}
