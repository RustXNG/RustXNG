//! Official websites of the entities a search found on Wikipedia.
//!
//! A navigational query ("npm official", "気象庁 天気予報") wants the entity's
//! own site. Without a web search engine the site is still known: Wikidata
//! records it as "official website" (P856) on the item behind the Wikipedia
//! article the search already found. One SPARQL request to the Wikidata Query
//! Service (a documented public endpoint) maps the top articles to their
//! official sites, so this works without any web search provider or API key.

use std::time::Duration;

use crate::engine::EngineRequest;
use crate::network::Network;
use crate::results::SearchResult;

/// The Wikidata Query Service endpoint.
const ENDPOINT: &str = "https://query.wikidata.org/sparql";

/// At most this many articles are looked up per search.
pub const MAX_ARTICLES: usize = 3;

/// A Wikipedia article: wiki language and title (spaces, not underscores).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Article {
    pub language: String,
    pub title: String,
}

/// The article behind a Wikipedia URL (`https://<lang>.wikipedia.org/wiki/<title>`).
pub fn article_of(url: &str) -> Option<Article> {
    let parsed = url::Url::parse(url).ok()?;
    let host = parsed.host_str()?;
    let language = host.strip_suffix(".wikipedia.org")?;
    if language.is_empty()
        || language.contains('.')
        || !language
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-')
    {
        return None;
    }
    let encoded = parsed.path().strip_prefix("/wiki/")?;
    if encoded.is_empty() || parsed.query().is_some() {
        return None;
    }
    let title = percent_encoding::percent_decode_str(encoded)
        .decode_utf8()
        .ok()?
        .replace('_', " ");
    // Namespaced pages (Category:, File:, …) are not articles. Article
    // titles may contain a colon ("Star Wars: Andor"), so only known
    // namespace prefixes are refused.
    const NAMESPACES: &[&str] = &[
        "category:",
        "file:",
        "image:",
        "template:",
        "help:",
        "portal:",
        "wikipedia:",
        "talk:",
        "user:",
        "special:",
        "draft:",
        "module:",
        "mediawiki:",
    ];
    let lowered = title.to_lowercase();
    if title.trim().is_empty() || NAMESPACES.iter().any(|prefix| lowered.starts_with(prefix)) {
        return None;
    }
    Some(Article {
        language: language.to_string(),
        title,
    })
}

/// The article IRI as Wikidata stores it (`schema:about` subjects): the title
/// with underscores, percent-encoded like MediaWiki's `wfUrlencode`, which
/// keeps `;@$!*(),/~:` literal.
pub fn article_iri(article: &Article) -> String {
    format!(
        "https://{}.wikipedia.org/wiki/{}",
        article.language,
        crate::engines::wikipedia::wiki_title_path(&article.title)
    )
}

/// What a search can want from the item behind an article.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Official website (P856).
    Site,
    /// Source code repository (P1324), for "... github".
    Repository,
    /// arXiv ID (P818), for "... arxiv" / "... paper".
    Paper,
}

impl Kind {
    fn property(self) -> &'static str {
        match self {
            Self::Site => "P856",
            Self::Repository => "P1324",
            Self::Paper => "P818",
        }
    }

    fn tag(self) -> &'static str {
        match self {
            Self::Site => "site",
            Self::Repository => "repo",
            Self::Paper => "arxiv",
        }
    }

    /// The link for a property value (an arXiv ID becomes its abstract page).
    fn url(self, value: &str) -> Option<String> {
        match self {
            Self::Paper => {
                let id = value.trim();
                (!id.is_empty() && !id.contains(char::is_whitespace))
                    .then(|| format!("https://arxiv.org/abs/{id}"))
            }
            _ => (value.starts_with("https://") || value.starts_with("http://"))
                .then(|| value.to_string()),
        }
    }

    fn label(self, title: &str) -> (String, String) {
        match self {
            Self::Site => (
                format!("{title} (official website)"),
                format!("Official website of {title}, as recorded on Wikidata."),
            ),
            Self::Repository => (
                format!("{title} (source code repository)"),
                format!("Source code repository of {title}, as recorded on Wikidata."),
            ),
            Self::Paper => (
                format!("{title} (arXiv)"),
                format!("The arXiv paper of {title}, as recorded on Wikidata."),
            ),
        }
    }
}

/// The kinds a query asks for, most wanted first. The official website is
/// always included; a repository or paper only when the query names one.
pub fn kinds_for(query: &str) -> Vec<Kind> {
    let lower = query.to_lowercase();
    // Use ASCII-only word boundaries so Japanese/Korean compounds like "tokioのgithub" match.
    let has_ascii = |name: &str| {
        let mut from = 0;
        while let Some(offset) = lower[from..].find(name) {
            let start = from + offset;
            let end = start + name.len();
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
    };
    let has_sub = |names: &[&str]| names.iter().any(|name| lower.contains(name));
    let mut kinds = Vec::new();
    if [
        "github",
        "gitlab",
        "codeberg",
        "repo",
        "repository",
        "source",
    ]
    .into_iter()
    .any(has_ascii)
        || has_sub(&["リポジトリ", "ソースコード", "깃허브", "저장소"])
    {
        kinds.push(Kind::Repository);
    }
    if ["arxiv", "paper"].into_iter().any(has_ascii) || has_sub(&["論文", "논문"]) {
        kinds.push(Kind::Paper);
    }
    kinds.push(Kind::Site);
    kinds
}

/// The Wikidata QID (`Q123...`) behind a Wikidata entity URL.
pub fn entity_id_of(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    if host != "www.wikidata.org" && host != "wikidata.org" {
        return None;
    }
    let path = parsed.path();
    let id = path
        .strip_prefix("/wiki/")
        .or_else(|| path.strip_prefix("/entity/"))?;
    let digits = id.strip_prefix('Q')?;
    (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())).then(|| id.to_string())
}

/// Longer suffixes must match before shorter ones such as "ホームページ".
const SITE_NOISE: &[&str] = &[
    "公式ウェブサイト",
    "公式ホームページ",
    "ホームページ",
    "公式サイト",
    "公式ページ",
    "公式HP",
    "公式hp",
    "公式",
    "料金プラン",
    "料金",
    "価格",
    "手数料",
    "確定申告",
    "営業時間",
    "時刻表",
    "入園料",
    "利用料",
    "運賃",
];

/// Qualifiers that also end ordinary compounds such as "世界地図".
const COMPOUND_NOISE: &[&str] = &["アクセス", "予約", "地図", "住所", "電話番号", "おすすめ"];

/// Like [`COMPOUND_NOISE`], but also a qualifier after a Latin product name.
const PRODUCT_NOISE: &[&str] = &["プラン", "費用", "値段", "見積もり", "見積", "無料", "有料"];

/// Endings that mark the stem of a compound as a place or an institution.
const FACILITY_ENDINGS: &[&str] = &[
    "駅",
    "空港",
    "港",
    "園",
    "館",
    "城",
    "寺",
    "院",
    "神社",
    "神宮",
    "大学",
    "学校",
    "庁",
    "省",
    "市",
    "区",
    "銀行",
    "ホテル",
    "タワー",
    "センター",
    "ランド",
    "ホール",
    "ドーム",
];

const SITE_WORDS: &[&str] = &[
    "official",
    "homepage",
    "website",
    "pricing",
    "price",
    "prices",
    "cost",
    "costs",
    "plan",
    "plans",
    "billing",
    "fee",
    "fees",
    "hours",
    "timetable",
    "tickets",
    "admission",
    "address",
    "phone",
];

fn without_particle(stem: &str) -> &str {
    stem.strip_suffix(['の', 'が', 'は']).unwrap_or(stem)
}

/// Removes one trailing qualifier, or returns `None` when the word is a name.
fn strip_one_noise(word: &str) -> Option<&str> {
    for suffix in SITE_NOISE {
        let Some(stem) = word.strip_suffix(suffix) else {
            continue;
        };
        // "解の公式" is a formula and "非公式" the opposite of official.
        let other_sense = (*suffix == "公式" && stem.ends_with('の'))
            || (suffix.starts_with("公式") && stem.ends_with('非'));
        return (!other_sense).then(|| without_particle(stem));
    }
    let product = PRODUCT_NOISE
        .iter()
        .find_map(|suffix| word.strip_suffix(suffix));
    let stem = product.or_else(|| {
        COMPOUND_NOISE
            .iter()
            .find_map(|suffix| word.strip_suffix(suffix))
    })?;
    let name = without_particle(stem);
    let qualifies = name.is_empty()
        || FACILITY_ENDINGS.iter().any(|ending| name.ends_with(ending))
        || (product.is_some() && name.is_ascii());
    qualifies.then_some(name)
}

fn strip_site_noise(mut word: &str) -> &str {
    while !word.is_empty()
        && let Some(subject) = strip_one_noise(word)
    {
        word = subject;
    }
    word
}

fn official_subject(query: &str) -> (String, bool) {
    if crate::query::asks_for_formula(&query.to_lowercase()) {
        return (
            query.split_whitespace().collect::<Vec<_>>().join(" "),
            false,
        );
    }
    let mut kept = Vec::new();
    let mut intent = false;
    let mut after_official = false;
    for word in query.split_whitespace() {
        let stripped = strip_site_noise(word);
        let lower = stripped.to_ascii_lowercase();
        let site_word = SITE_WORDS.contains(&lower.as_str()) || (after_official && lower == "site");
        intent |= stripped != word || site_word;
        after_official = lower == "official";
        // Product qualifiers alone do not justify a network lookup.
        if !stripped.is_empty()
            && !site_word
            && !matches!(
                lower.as_str(),
                "api" | "sdk" | "cli" | "docs" | "documentation"
            )
        {
            kept.push(stripped);
        }
    }
    (kept.join(" "), intent)
}

/// Returns the entity name without site, pricing, or service qualifiers.
pub fn official_search_term(query: &str) -> String {
    official_subject(query).0
}

/// Checks for a named subject and intent to find official information.
pub fn wants_official_lookup(query: &str) -> bool {
    let (term, intent) = official_subject(query);
    intent && !term.is_empty()
}

/// The Wikidata `wbsearchentities` API URL for `term` in `language` ("ja",
/// "en", ...; empty defaults to "en").
///
/// How `aggregator.rs` can use this for a Japanese/English official-site
/// query: call `official_entity_search_url(query, language)`, fetch it, parse
/// the answer with `parse_wbsearchentities`, turn each candidate into a
/// `Target::Entity { id, label }` and pass those to `lookup_targets_cached`
/// with `Kind::Site` to get the P856 official website.
pub fn wbsearchentities_url(term: &str, language: &str) -> String {
    let language = if language.is_empty() { "en" } else { language };
    format!(
        "https://www.wikidata.org/w/api.php?action=wbsearchentities&search={}&language={}&format=json&type=item&limit=5",
        crate::engine::util::encode(term),
        crate::engine::util::encode(language)
    )
}

/// Returns the entity-search URL if a subject remains.
pub fn official_entity_search_url(query: &str, language: &str) -> Option<String> {
    let term = official_search_term(query);
    (!term.is_empty()).then(|| wbsearchentities_url(&term, language))
}

/// Checks that `label` names `term`, allowing CJK compound continuations.
pub(crate) fn label_matches_term(label: &str, term: &str) -> bool {
    let label = label.to_lowercase();
    let term = term.to_lowercase();
    // Keep hyphenated names intact so a shared prefix cannot identify a different entity.
    // Japanese compounds ("ソニーグループ") have no separator after the name.
    let compounds = term.chars().next_back().is_some_and(|c| !c.is_ascii());
    label.match_indices(&term).any(|(start, _)| {
        let boundary = |c: char| c.is_whitespace() || "(),（）・".contains(c);
        label[..start].chars().next_back().is_none_or(boundary)
            && (compounds
                || label[start + term.len()..]
                    .chars()
                    .next()
                    .is_none_or(boundary))
    })
}

/// Candidate `(QID, label)` pairs from a `wbsearchentities` response, at
/// most `limit`. Only items (`Q...`) are kept, not properties or lexemes.
pub fn parse_wbsearchentities(json: &serde_json::Value, limit: usize) -> Vec<(String, String)> {
    let Some(entries) = json.get("search").and_then(|value| value.as_array()) else {
        return Vec::new();
    };
    let term = json
        .pointer("/searchinfo/search")
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|term| !term.is_empty());
    let mut matches: Vec<(bool, String, String)> = entries
        .iter()
        .filter_map(|entry| {
            let id = entry.get("id")?.as_str()?;
            let digits = id.strip_prefix('Q')?;
            if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let label = entry
                .get("label")
                .and_then(|value| value.as_str())
                .unwrap_or(id);
            if term.is_some_and(|term| !label_matches_term(label, term)) {
                return None;
            }
            let exact = term.is_some_and(|term| label.eq_ignore_ascii_case(term));
            Some((exact, id.to_string(), label.to_string()))
        })
        .collect();
    // Prefer exact entity-label matches over broader compound names.
    matches.sort_by_key(|(exact, _, _)| !*exact);
    matches
        .into_iter()
        .take(limit)
        .map(|(_, id, label)| (id, label))
        .collect()
}

/// An entity target for Wikidata official-site lookup: either a Wikipedia
/// article (resolved via `schema:about`) or a direct Wikidata QID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Article(Article),
    Entity { id: String, label: String },
}

impl Target {
    fn iri(&self) -> String {
        match self {
            Self::Article(article) => article_iri(article),
            Self::Entity { id, .. } => format!("http://www.wikidata.org/entity/{id}"),
        }
    }

    fn label(&self) -> &str {
        match self {
            Self::Article(article) => &article.title,
            Self::Entity { label, .. } => label,
        }
    }

    fn is_entity(&self) -> bool {
        matches!(self, Self::Entity { .. })
    }
}

/// The SPARQL query mapping articles and/or Wikidata QIDs to their wanted links.
fn sparql_for_targets(targets: &[Target], kinds: &[Kind]) -> String {
    let branches: Vec<String> = kinds
        .iter()
        .map(|kind| {
            format!(
                "{{ ?item wdt:{} ?value . BIND(\"{}\" AS ?kind) }}",
                kind.property(),
                kind.tag()
            )
        })
        .collect();
    let articles: Vec<String> = targets
        .iter()
        .filter(|t| !t.is_entity())
        .map(|t| format!("<{}>", t.iri()))
        .collect();
    let entities: Vec<String> = targets
        .iter()
        .filter(|t| t.is_entity())
        .map(|t| format!("<{}>", t.iri()))
        .collect();
    let selector = match (articles.is_empty(), entities.is_empty()) {
        (false, true) => format!(
            "VALUES ?article {{ {} }} ?article schema:about ?item .",
            articles.join(" ")
        ),
        (true, false) => format!(
            "VALUES ?item {{ {} }} BIND(?item AS ?article) .",
            entities.join(" ")
        ),
        _ => format!(
            "{{ VALUES ?article {{ {} }} ?article schema:about ?item . }} UNION \
             {{ VALUES ?item {{ {} }} BIND(?item AS ?article) . }}",
            articles.join(" "),
            entities.join(" ")
        ),
    };
    format!(
        "SELECT ?article ?kind ?value WHERE {{ {selector} {} }} ORDER BY ?article ?kind ?value LIMIT 60",
        branches.join(" UNION ")
    )
}

/// Parse a SPARQL answer into `(target_index, kind, url)` in kind then target order.
pub fn parse_targets(
    json: &serde_json::Value,
    targets: &[Target],
    kinds: &[Kind],
) -> Vec<(usize, Kind, String)> {
    parse_targets_for_locale(json, targets, kinds, "")
}

/// Like [`parse_targets`], preferring HTTPS and URLs matching `locale` when an item
/// lists multiple official websites (e.g. `/en/index.html` and `/ja/index.html`).
fn parse_targets_for_locale(
    json: &serde_json::Value,
    targets: &[Target],
    kinds: &[Kind],
    locale: &str,
) -> Vec<(usize, Kind, String)> {
    let Some(rows) = json
        .pointer("/results/bindings")
        .and_then(|value| value.as_array())
    else {
        return Vec::new();
    };
    let field = |row: &serde_json::Value, name: &str| {
        row.pointer(&format!("/{name}/value"))
            .and_then(|value| value.as_str())
            .map(str::to_string)
    };
    let wanted = locale
        .split(['-', '_'])
        .next()
        .map(str::to_ascii_lowercase)
        .filter(|lang| !lang.is_empty() && lang != "all");
    let site_rank = |url: &str| -> (u8, bool, bool) {
        let https = url.starts_with("https://");
        let root = path_is_root(url);
        let lang_rank = match (wanted.as_deref(), crate::results::page_language(url)) {
            (Some(want), Some(lang)) if lang == want => 3,
            (Some(_), None) => 2,
            (None, _) => 2,
            (_, Some("en")) => 1,
            _ => 0,
        };
        (lang_rank, https, root)
    };
    let mut found: Vec<(usize, Kind, String)> = Vec::new();
    for kind in kinds {
        for (index, target) in targets.iter().enumerate() {
            let iri = target.iri();
            let https_iri = iri.replace("http://", "https://");
            let mut candidates = rows.iter().filter_map(|row| {
                let row_article = field(row, "article")?;
                if (row_article != iri && row_article != https_iri)
                    || field(row, "kind").as_deref() != Some(kind.tag())
                {
                    return None;
                }
                kind.url(&field(row, "value")?)
            });
            let url = if *kind == Kind::Site && wanted.is_some() {
                let mut best: Option<String> = None;
                for candidate in candidates {
                    if best
                        .as_deref()
                        .is_none_or(|current| site_rank(&candidate) > site_rank(current))
                    {
                        best = Some(candidate);
                    }
                }
                best
            } else {
                candidates.next()
            };
            let Some(url) = url else { continue };
            if found.iter().any(|(_, _, known)| *known == url) {
                continue;
            }
            found.push((index, *kind, url));
        }
    }
    found
}

/// The SPARQL query mapping articles to the wanted links of their items.
#[cfg(test)]
fn sparql(articles: &[Article], kinds: &[Kind]) -> String {
    let targets: Vec<Target> = articles.iter().cloned().map(Target::Article).collect();
    sparql_for_targets(&targets, kinds)
}

/// Parse the SPARQL answer into (article, kind, url): for every article in
/// order, one link per wanted kind (kinds in the order given), no URL twice.
pub fn parse(
    json: &serde_json::Value,
    articles: &[Article],
    kinds: &[Kind],
) -> Vec<(Article, Kind, String)> {
    let targets: Vec<Target> = articles.iter().cloned().map(Target::Article).collect();
    parse_targets(json, &targets, kinds)
        .into_iter()
        .map(|(index, kind, url)| (articles[index].clone(), kind, url))
        .collect()
}

/// Reuse the search cache and validate optional localized entry points through
/// the public-page reader (including DNS, redirects and robots.txt).
pub(crate) async fn lookup_targets_cached(
    network: &Network,
    cache: &crate::cache::Cache,
    reader: &crate::fetch::PageReader,
    targets: &[Target],
    kinds: &[Kind],
    timeout: Duration,
    locale: &str,
) -> Vec<SearchResult> {
    lookup_inner(
        network,
        Some(cache),
        Some(reader),
        targets,
        kinds,
        timeout,
        locale,
    )
    .await
}

async fn lookup_inner(
    network: &Network,
    cache: Option<&crate::cache::Cache>,
    reader: Option<&crate::fetch::PageReader>,
    targets: &[Target],
    kinds: &[Kind],
    timeout: Duration,
    locale: &str,
) -> Vec<SearchResult> {
    let started = std::time::Instant::now();
    if targets.is_empty() || kinds.is_empty() || timeout.is_zero() {
        return Vec::new();
    }
    let query = sparql_for_targets(targets, kinds);
    let url = format!(
        "{ENDPOINT}?format=json&query={}",
        crate::engine::util::encode(&query)
    );
    let request = EngineRequest::get(url).header("Accept", "application/sparql-results+json");
    let response = match network.fetch(request, timeout, cache, None).await {
        Ok(response) if response.status == 200 => response,
        Ok(response) => {
            tracing::debug!(status = response.status, "official site lookup refused");
            return Vec::new();
        }
        Err(error) => {
            tracing::debug!(%error, "official site lookup failed");
            return Vec::new();
        }
    };
    let Ok(json) = response.json() else {
        return Vec::new();
    };
    let language = locale
        .split(['-', '_'])
        .next()
        .unwrap_or_default()
        .to_string();
    let site_locale = if language.is_empty() || language.eq_ignore_ascii_case("all") {
        "en"
    } else {
        language.as_str()
    };
    let found = parse_targets_for_locale(&json, targets, kinds, site_locale);
    let mut results = Vec::new();
    // Probe only the first (most relevant) official site, and only a bare
    // root: a deep path has its own language routing.
    let mut probe: Option<(usize, String)> = None;
    for (index, (target_idx, kind, url)) in found.iter().enumerate() {
        let (title, content) = kind.label(targets[*target_idx].label());
        let mut result = SearchResult::new(url.clone(), title);
        result.content = content;
        results.push(result);
        if probe.is_none()
            && *kind == Kind::Site
            && (2..=3).contains(&language.len())
            && language.bytes().all(|c| c.is_ascii_alphabetic())
            && language != "en"
            && path_is_root(url)
            && !host_matches_language_cctld(url, &language)
        {
            probe = Some((index, format!("{}/{}", url.trim_end_matches("/"), language)));
        }
    }
    if let Some((index, variant)) = probe {
        let remaining = timeout.saturating_sub(started.elapsed());
        if let Some(reader) = reader.filter(|reader| reader.is_direct())
            && reachable(reader, &variant, &language, remaining.min(PROBE_TIMEOUT)).await
        {
            let (target_idx, kind, _) = &found[index];
            let (title, content) = kind.label(targets[*target_idx].label());
            let mut result = SearchResult::new(variant, title);
            result.content = format!("{content} ({language} entry point)");
            results.push(result);
        }
    }
    results
}

/// The largest time one language-variant probe may take.
const PROBE_TIMEOUT: Duration = Duration::from_millis(600);

/// Whether the URL points at the site root (empty or `/` path).
fn path_is_root(url: &str) -> bool {
    url::Url::parse(url)
        .ok()
        .map(|parsed| {
            let path = parsed.path();
            (path.is_empty() || path == "/")
                && parsed.query().is_none()
                && parsed.fragment().is_none()
                && parsed.username().is_empty()
                && parsed.password().is_none()
        })
        .unwrap_or(false)
}

/// Whether the site's country TLD already matches the requested language.
fn host_matches_language_cctld(url: &str, language: &str) -> bool {
    let Ok(parsed) = url::Url::parse(url) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    let suffix = match language.to_ascii_lowercase().as_str() {
        "ja" => ".jp",
        "ko" => ".kr",
        "de" => ".de",
        "fr" => ".fr",
        "it" => ".it",
        "es" => ".es",
        "ru" => ".ru",
        "zh" => return host.ends_with(".cn") || host.ends_with(".tw"),
        _ => return false,
    };
    host.ends_with(suffix)
}

/// Whether the URL answers 200 within the timeout.
async fn reachable(
    reader: &crate::fetch::PageReader,
    url: &str,
    language: &str,
    timeout: Duration,
) -> bool {
    if timeout.is_zero() {
        return false;
    }
    let Ok(language) = crate::fetch::AcceptLanguage::parse(language) else {
        return false;
    };
    matches!(
        tokio::time::timeout(timeout, reader.read_with_language(url, 512, &language)).await,
        Ok(Ok(_))
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn localized_probe_refuses_private_destinations_and_zero_budget() {
        let reader =
            crate::fetch::PageReader::new(&crate::settings::Outgoing::default(), &[]).unwrap();
        assert!(
            !reachable(
                &reader,
                "http://127.0.0.1:9/ja",
                "ja",
                Duration::from_millis(50)
            )
            .await
        );
        assert!(!reachable(&reader, "https://example.org/ja", "ja", Duration::ZERO).await);
    }

    #[test]
    fn language_probe_only_uses_unambiguous_roots() {
        assert!(path_is_root("https://example.org/"));
        assert!(!path_is_root("https://example.org/?redirect=1"));
        assert!(!path_is_root("https://example.org/#fragment"));
        assert!(!path_is_root("https://user@example.org/"));
        assert!(!path_is_root("https://example.org/docs"));
        assert!(host_matches_language_cctld("https://www.boj.or.jp/", "ja"));
        assert!(host_matches_language_cctld("https://www.korea.kr/", "ko"));
        assert!(!host_matches_language_cctld("https://www.sony.com/", "ja"));
        assert!(!host_matches_language_cctld("https://www.boj.or.jp/", "ko"));
    }

    #[test]
    fn articles_are_read_from_wikipedia_urls() {
        assert_eq!(
            article_of("https://ja.wikipedia.org/wiki/%E6%B0%97%E8%B1%A1%E5%BA%81"),
            Some(Article {
                language: "ja".into(),
                title: "気象庁".into()
            })
        );
        assert_eq!(
            article_of("https://en.wikipedia.org/wiki/Rust_%28programming_language%29")
                .unwrap()
                .title,
            "Rust (programming language)"
        );
        assert!(article_of("https://en.wikipedia.org/wiki/Category:Japan").is_none());
        assert_eq!(
            article_of("https://en.wikipedia.org/wiki/Star_Wars%3A_Andor")
                .unwrap()
                .title,
            "Star Wars: Andor"
        );
        assert!(article_of("https://en.wikipedia.org/w/index.php?curid=1").is_none());
        assert!(article_of("https://example.org/wiki/Npm").is_none());
        assert!(article_of("https://evil.example.wikipedia.org.attacker/wiki/X").is_none());
    }

    #[test]
    fn iris_match_the_wikidata_encoding() {
        let article = |language: &str, title: &str| Article {
            language: language.into(),
            title: title.into(),
        };
        assert_eq!(
            article_iri(&article("en", "Rust (programming language)")),
            "https://en.wikipedia.org/wiki/Rust_(programming_language)"
        );
        assert_eq!(
            article_iri(&article("ja", "気象庁")),
            "https://ja.wikipedia.org/wiki/%E6%B0%97%E8%B1%A1%E5%BA%81"
        );
        assert_eq!(
            article_iri(&article("en", "AT&T \"x\" ?#")),
            "https://en.wikipedia.org/wiki/AT%26T_%22x%22_%3F%23"
        );
        assert!(
            sparql(&[article("en", "Npm")], &[Kind::Site])
                .contains("<https://en.wikipedia.org/wiki/Npm>")
        );
    }

    #[test]
    fn answers_follow_the_wanted_kinds_and_skip_duplicates() {
        let articles = vec![
            Article {
                language: "en".into(),
                title: "Npm".into(),
            },
            Article {
                language: "en".into(),
                title: "Tokio (software)".into(),
            },
        ];
        let row = |title: &str, kind: &str, value: &str| {
            serde_json::json!({
                "article": {"value": format!("https://en.wikipedia.org/wiki/{title}")},
                "kind": {"value": kind},
                "value": {"value": value}
            })
        };
        let json = serde_json::json!({"results": {"bindings": [
            row("Tokio_(software)", "site", "https://tokio.rs/"),
            row("Tokio_(software)", "repo", "https://github.com/tokio-rs/tokio"),
            row("Npm", "site", "ftp://bad"),
            row("Npm", "site", "https://www.npmjs.com/"),
            row("Npm", "arxiv", "1706.03762"),
        ]}});
        let found = parse(&json, &articles, &[Kind::Repository, Kind::Site]);
        let urls: Vec<&str> = found.iter().map(|(_, _, url)| url.as_str()).collect();
        assert_eq!(
            urls,
            [
                "https://github.com/tokio-rs/tokio",
                "https://www.npmjs.com/",
                "https://tokio.rs/"
            ]
        );
        let found = parse(&json, &articles, &[Kind::Paper]);
        assert_eq!(found[0].2, "https://arxiv.org/abs/1706.03762");
    }

    #[test]
    fn the_query_says_which_links_it_wants() {
        assert_eq!(kinds_for("npm 公式"), vec![Kind::Site]);
        assert_eq!(
            kinds_for("tokio-rs tokio github"),
            vec![Kind::Repository, Kind::Site]
        );
        assert_eq!(
            kinds_for("attention is all you need arxiv"),
            vec![Kind::Paper, Kind::Site]
        );
    }

    #[test]
    fn entity_ids_are_parsed_from_wikidata_urls() {
        assert_eq!(
            entity_id_of("https://www.wikidata.org/wiki/Q10185"),
            Some("Q10185".into())
        );
        assert_eq!(
            entity_id_of("https://wikidata.org/entity/Q42"),
            Some("Q42".into())
        );
        assert!(entity_id_of("https://www.wikidata.org/wiki/Property:P856").is_none());
        assert!(entity_id_of("https://en.wikipedia.org/wiki/Q42").is_none());
    }

    #[test]
    fn sparql_and_parse_support_direct_wikidata_entities() {
        let targets = vec![
            Target::Article(Article {
                language: "ja".into(),
                title: "気象庁".into(),
            }),
            Target::Entity {
                id: "Q12345".into(),
                label: "Example Corp".into(),
            },
        ];
        let query = sparql_for_targets(&targets, &[Kind::Site]);
        assert!(query.contains("<https://ja.wikipedia.org/wiki/%E6%B0%97%E8%B1%A1%E5%BA%81>"));
        assert!(query.contains("<http://www.wikidata.org/entity/Q12345>"));
        assert!(query.contains("BIND(?item AS ?article)"));
        assert!(query.contains("ORDER BY ?article ?kind ?value LIMIT 60"));
        let json = serde_json::json!({"results": {"bindings": [
            {
                "article": {"value": "https://www.wikidata.org/entity/Q12345"},
                "kind": {"value": "site"},
                "value": {"value": "https://example.co.jp/"}
            }
        ]}});
        let found = parse_targets(&json, &targets, &[Kind::Site]);
        assert_eq!(
            found,
            vec![(1, Kind::Site, "https://example.co.jp/".into())]
        );
    }

    #[test]
    fn official_site_words_are_stripped_from_the_subject() {
        assert_eq!(official_search_term("気象庁 公式"), "気象庁");
        assert_eq!(official_search_term("気象庁公式サイト"), "気象庁");
        assert_eq!(official_search_term("気象庁 ホームページ"), "気象庁");
        assert_eq!(official_search_term("npm official site"), "npm");
        assert_eq!(official_search_term("Rust Official"), "Rust");
        assert_eq!(official_search_term("npmofficial"), "npmofficial");
        // "site" alone is a subject word, not noise.
        assert_eq!(official_search_term("rust site"), "rust site");
        assert_eq!(official_search_term("公式"), "");
        assert_eq!(official_search_term("official site"), "");
    }

    #[test]
    fn official_subject_preserves_names_and_regional_context() {
        for (query, expected) in [
            ("OpenAI API 料金 公式", "OpenAI"),
            ("OpenAIの料金", "OpenAI"),
            ("Claude API 料金", "Claude"),
            ("Supabase 料金 プラン", "Supabase"),
            ("Stripe 決済 手数料", "Stripe 決済"),
            ("金沢 兼六園 入園料", "金沢 兼六園"),
            ("Acme SDK CLI Docs PRICING", "Acme"),
            ("pricing api", ""),
        ] {
            assert_eq!(official_search_term(query), expected, "{query}");
        }
        assert_eq!(official_entity_search_url("pricing api", "en"), None);
        for query in [
            "capital city",
            "coffee shop",
            "planet earth",
            "unofficial guide",
            "fastapi",
            "airfareprices",
        ] {
            assert_eq!(official_search_term(query), query);
            assert!(!wants_official_lookup(query));
        }
    }

    #[test]
    fn ordinary_compounds_keep_their_qualifier_like_endings() {
        for query in [
            "世界地図",
            "不正アクセス",
            "ランダムアクセス 仕組み",
            "解の公式",
            "二次方程式の解の公式",
            "三角関数 公式",
            "ゼルダ非公式",
            "ゼルダ非公式サイト",
            "プランク定数",
            "テストプラン",
        ] {
            assert_eq!(official_search_term(query), query);
            assert!(!wants_official_lookup(query), "{query}");
        }
        for (query, subject) in [
            ("国土地理院 地図", "国土地理院"),
            ("東京駅アクセス", "東京駅"),
            ("兼六園の地図", "兼六園"),
            ("ChatGPTプラン", "ChatGPT"),
            ("ソニー公式", "ソニー"),
            ("OpenAI 料金プラン", "OpenAI"),
        ] {
            assert_eq!(official_search_term(query), subject);
            assert!(wants_official_lookup(query), "{query}");
        }
    }

    #[test]
    fn japanese_particles_are_removed_only_with_site_suffixes() {
        for suffix in [
            "の公式サイト",
            "公式HP",
            "の公式hp",
            "が公式ページ",
            "は公式ウェブサイト",
            "の公式ホームページ",
        ] {
            assert_eq!(official_search_term(&format!("気象庁{suffix}")), "気象庁");
        }
        assert_eq!(official_search_term("東京観光の公式HP"), "東京観光");
        for plain in ["もののけ", "東京の天気", "もの", "滋賀が", "いろは"] {
            assert_eq!(official_search_term(plain), plain);
        }
    }

    #[test]
    fn english_site_terms_require_whole_words() {
        assert_eq!(official_search_term("python official website"), "python");
        assert_eq!(official_search_term("rust homepage"), "rust");
        assert_eq!(official_search_term("mywebsite"), "mywebsite");
    }

    #[test]
    fn wbsearchentities_url_encodes_term_and_language() {
        assert_eq!(
            wbsearchentities_url("npm", "en"),
            "https://www.wikidata.org/w/api.php?action=wbsearchentities&search=npm&language=en&format=json&type=item&limit=5"
        );
        let url = wbsearchentities_url("気象庁", "ja");
        assert!(url.contains("language=ja"));
        assert!(url.contains("search=%E6%B0%97%E8%B1%A1%E5%BA%81"));
        assert_eq!(
            official_entity_search_url("気象庁 公式", "ja"),
            Some(wbsearchentities_url("気象庁", "ja"))
        );
        assert_eq!(official_entity_search_url("公式", "ja"), None);
    }

    #[test]
    fn filters_unrelated_labels_before_limiting_candidates() {
        let json = serde_json::json!({"searchinfo":{"search":"Vercel"}, "search":[
            {"id":"Q1","label":"Vercel-Villedieu-le-Camp"},
            {"id":"Q2","label":"Unrelated agency"},
            {"id":"Q3","label":"vercel Inc."}
        ]});
        assert_eq!(
            parse_wbsearchentities(&json, 1),
            [("Q3".into(), "vercel Inc.".into())]
        );
        assert!(!label_matches_term("韓国気象庁", "気象庁"));
        assert!(label_matches_term("気象庁（日本）", "気象庁"));
        assert!(label_matches_term("ソニーグループ", "ソニー"));
        assert!(label_matches_term("ソニー・ミュージック", "ソニー"));
        assert!(!label_matches_term("ソニック", "ソニー"));
        assert!(!label_matches_term("Vercel-Villedieu-le-Camp", "vercel"));
    }

    #[test]
    fn prefers_exact_entity_label_matches_first() {
        let json = serde_json::json!({"searchinfo":{"search":"European Space Agency"}, "search":[
            {"id":"Q5412279","label":"European Space Agency Directorate"},
            {"id":"Q42262","label":"European Space Agency"}
        ]});
        assert_eq!(
            parse_wbsearchentities(&json, 2),
            vec![
                ("Q42262".into(), "European Space Agency".into()),
                (
                    "Q5412279".into(),
                    "European Space Agency Directorate".into()
                ),
            ]
        );
    }

    #[test]
    fn parse_targets_prefers_locale_matching_https_site() {
        let targets = [Target::Entity {
            id: "Q7842".into(),
            label: "東京大学".into(),
        }];
        let json = serde_json::json!({
            "results": {"bindings": [
                {"article": {"value": "http://www.wikidata.org/entity/Q7842"}, "kind": {"value": "site"}, "value": {"value": "https://www.u-tokyo.ac.jp/en/index.html"}},
                {"article": {"value": "http://www.wikidata.org/entity/Q7842"}, "kind": {"value": "site"}, "value": {"value": "https://www.u-tokyo.ac.jp/ja/index.html"}},
                {"article": {"value": "http://www.wikidata.org/entity/Q7842"}, "kind": {"value": "site"}, "value": {"value": "http://www.u-tokyo.ac.jp/ja/index.html"}}
            ]}
        });
        let ja = parse_targets_for_locale(&json, &targets, &[Kind::Site], "ja-JP");
        assert_eq!(ja[0].2, "https://www.u-tokyo.ac.jp/ja/index.html");
        let en = parse_targets_for_locale(&json, &targets, &[Kind::Site], "en");
        assert_eq!(en[0].2, "https://www.u-tokyo.ac.jp/en/index.html");
    }

    #[test]
    fn wbsearchentities_answers_yield_item_qids_only() {
        let json = serde_json::json!({"search": [
            {"id": "Q8169", "label": "気象庁", "description": "Japan Meteorological Agency"},
            {"id": "P856", "label": "official website"},
            {"id": "Q42"},
            {"id": "Qnotanumber", "label": "bad"}
        ]});
        assert_eq!(
            parse_wbsearchentities(&json, 5),
            vec![
                ("Q8169".to_string(), "気象庁".to_string()),
                ("Q42".to_string(), "Q42".to_string()),
            ]
        );
        assert_eq!(parse_wbsearchentities(&json, 1).len(), 1);
        assert!(parse_wbsearchentities(&serde_json::json!({}), 5).is_empty());
        assert!(parse_wbsearchentities(&serde_json::json!({"search": "nope"}), 5).is_empty());
    }

    #[test]
    fn kinds_for_matches_cjk_and_compound_repository_terms() {
        assert_eq!(
            kinds_for("tokioのgithub"),
            vec![Kind::Repository, Kind::Site]
        );
        assert_eq!(
            kinds_for("Rustソースコード"),
            vec![Kind::Repository, Kind::Site]
        );
        assert_eq!(
            kinds_for("러스트 저장소"),
            vec![Kind::Repository, Kind::Site]
        );
        assert_eq!(kinds_for("Transformer論文"), vec![Kind::Paper, Kind::Site]);
        assert_eq!(kinds_for("rust official site"), vec![Kind::Site]);
        assert_eq!(
            official_search_term("unofficial rust guide"),
            "unofficial rust guide"
        );
        assert_eq!(official_search_term("気象庁公式サイト"), "気象庁");
    }
}
