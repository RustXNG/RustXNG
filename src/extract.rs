//! Site map and structured extraction for agents (`/map` and `/extract`).
//!
//! `/map` answers "which pages does this site have" without crawling the whole
//! site: it reads `robots.txt` for sitemap declarations, follows sitemap
//! indexes, and falls back to the links on the seed page.
//!
//! `/extract` turns one page into records. The schema is resolved from the
//! page itself (JSON-LD, definition lists, tables) so the caller gets
//! structure instead of prose; a page without any of those yields one record
//! of reduced page text. Nothing is invented: every field carries the
//! selector or JSON-LD path it came from.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;

use rmcp::schemars::{self, JsonSchema};
use scraper::{ElementRef, Html, Selector};
use tokio::time::Instant;

use crate::content::{parse_html, run_parser};
use crate::crawl::{page_links_limited, sitemap_locations};
use crate::fetch::PageReader;
use crate::research::CancelToken;
use crate::robots::Robots;

/// Most URLs one `/map` call returns.
pub const MAX_MAP_URLS: usize = 5_000;
/// Most sitemaps followed from one seed (index files expand to more).
pub const MAX_SITEMAPS: usize = 32;
/// Wall-clock bound for one `/map` call: each fetch is already capped by
/// `FETCH_TIMEOUT`, but an index chain could otherwise multiply that by
/// `MAX_SITEMAPS`.
const MAP_DEADLINE: std::time::Duration = std::time::Duration::from_secs(60);
/// Most links kept from the seed page when no sitemap exists.
const MAX_SEED_LINKS: usize = 2_000;
/// Most records one `/extract` call returns.
pub const MAX_RECORDS: usize = 200;
/// Most characters of a field value.
const MAX_FIELD_CHARS: usize = 2_000;
/// Most characters of a field name, which for JSON-LD is the whole key path.
const MAX_KEY_CHARS: usize = 256;
/// Most fields of one record.
const MAX_RECORD_FIELDS: usize = 256;
/// Most bytes all records of one page hold together.
const MAX_EXTRACTED_BYTES: usize = 1024 * 1024;
/// Deepest JSON-LD object or array that is still flattened.
const MAX_JSON_DEPTH: usize = 32;
/// Nodes and text bytes one page may make the record builders visit. Nested
/// tables and lists are read once per level, so size alone is no bound.
const MAX_EXTRACTION_WORK: usize = 32 * 1024 * 1024;

/// Where one URL in a `/map` answer came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UrlSource {
    /// Declared in `robots.txt`.
    RobotsSitemap,
    /// Found in a sitemap that was reached from `robots.txt`.
    SitemapIndex,
    /// A link on the seed page.
    SeedLinks,
}

/// One URL of a `/map` answer.
#[derive(Debug, Clone, serde::Serialize)]
pub struct MappedUrl {
    pub url: String,
    /// 1 for a sitemap reached from `robots.txt`, 2 for one nested in an index.
    pub depth: u8,
    pub source: UrlSource,
    /// The `<lastmod>` the sitemap declared for this URL, when present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lastmod: Option<String>,
}

/// The result of a `/map` call.
#[derive(Debug, Clone, serde::Serialize)]
pub struct MapReport {
    /// The seed the caller asked about.
    pub seed: String,
    /// Origin the URLs were restricted to.
    pub origin: String,
    /// Whether a sitemap was used at all.
    pub used_sitemap: bool,
    /// Whether a limit or interruption cut the map short.
    pub truncated: bool,
    /// URLs in discovery order, deduplicated and normalised.
    pub urls: Vec<MappedUrl>,
    /// Sitemaps that could not be read, with a short reason.
    pub errors: Vec<String>,
    /// Wall time for the whole mapping — parity with `CrawlReport`.
    pub elapsed_ms: u64,
}

/// Read one body with the shared page reader.
///
/// The raw markup is required, not the extracted text: `robots.txt` and
/// sitemap declarations are line- and tag-sensitive, seed links live in
/// `<a href>` attributes, and `/extract`/`/scrape` parse `<script>` and
/// `<table>` elements — all of which text extraction discards.
pub(crate) async fn body(reader: &PageReader, url: &str) -> Result<String, String> {
    reader.raw(url).await
}

/// Read one body and learn the address it was finally served from.
///
/// Callers that resolve the page's own links or label their answer with the
/// fetched URL need the final URL: redirects are followed hop by hop, so the
/// requested address may name a different place than the markup came from.
pub(crate) async fn body_resolved(
    reader: &PageReader,
    url: &str,
    language: &crate::fetch::AcceptLanguage,
) -> Result<(String, String), String> {
    reader.raw_resolved(url, language).await
}

/// Whether `candidate` belongs to `seed`'s origin (scheme, host and port).
///
/// A shared string prefix is not enough: `https://example.com` is a prefix of
/// `https://example.com.evil.example`, `https://example.computer` and
/// `https://example.com:8443`, none of which is the same origin.
fn same_origin(seed: &reqwest::Url, candidate: &str) -> bool {
    reqwest::Url::parse(candidate)
        .map(|url| url.origin() == seed.origin())
        .unwrap_or(false)
}

/// Collect the URLs of a site.
///
/// Discovery order: sitemaps named by `robots.txt`, then sitemap indexes
/// declared inside them, then (only when none of those produced a URL) the
/// links on the seed page. Every URL is normalised, restricted to the seed's
/// origin, and deduplicated. `include_seed_links` turns the seed-page
/// fallback on: `/map` wants it, while `/crawl` walks the seed itself and
/// only needs the declared sitemap URLs.
pub async fn map_site(
    reader: &PageReader,
    seed: &str,
    limit: usize,
    include_seed_links: bool,
) -> Result<MapReport, String> {
    map_site_with_deadline(
        reader,
        seed,
        limit,
        include_seed_links,
        Instant::now() + MAP_DEADLINE,
        &CancelToken::never(),
    )
    .await
}

/// Preserves collected URLs if mapping is interrupted.
pub(crate) async fn map_site_with_deadline(
    reader: &PageReader,
    seed: &str,
    limit: usize,
    include_seed_links: bool,
    deadline: Instant,
    cancel: &CancelToken,
) -> Result<MapReport, String> {
    let started = Instant::now();
    let limit = limit.clamp(1, MAX_MAP_URLS);
    let seed_url = reqwest::Url::parse(seed).map_err(|_| "not a valid URL".to_string())?;
    let origin = seed_url.origin().ascii_serialization();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut urls: Vec<MappedUrl> = Vec::new();
    let mut errors: Vec<String> = Vec::new();
    let mut used_sitemap = false;

    let root = format!("{origin}/robots.txt");
    let mut queue: Vec<(String, u8, UrlSource)> = Vec::new();
    match map_fetch(deadline, cancel, body(reader, &root)).await {
        Some(Ok(text)) => {
            let robots = Robots::parse(&text, crate::crawl::PRODUCT);
            for sitemap in robots.sitemaps().iter().take(MAX_SITEMAPS) {
                queue.push((sitemap.clone(), 1, UrlSource::RobotsSitemap));
            }
        }
        // A missing robots.txt is not an error: the seed links still work.
        Some(Err(error)) => errors.push(format!("robots.txt: {error}")),
        None => {}
    }

    let mut followed = 0usize;
    while let Some((sitemap, depth, source)) = queue.pop() {
        if followed >= MAX_SITEMAPS || urls.len() >= limit {
            break;
        }
        followed += 1;
        let text = match map_fetch(deadline, cancel, body(reader, &sitemap)).await {
            Some(Ok(text)) => text,
            Some(Err(error)) => {
                errors.push(format!("{sitemap}: {error}"));
                continue;
            }
            None => break,
        };
        let parse = run_parser(move || sitemap_locations(text.as_bytes(), MAX_MAP_URLS));
        let Some(parsed) = map_fetch(deadline, cancel, parse).await else {
            break;
        };
        match parsed.and_then(|locations| locations) {
            Ok((is_index, locations)) => {
                used_sitemap = true;
                if is_index {
                    for entry in locations {
                        if queue.len() >= MAX_SITEMAPS {
                            break;
                        }
                        queue.push((entry.url, depth.saturating_add(1), UrlSource::SitemapIndex));
                    }
                    continue;
                }
                for entry in locations {
                    if urls.len() >= limit {
                        break;
                    }
                    if !same_origin(&seed_url, &entry.url) {
                        continue;
                    }
                    if seen.insert(entry.url.clone()) {
                        urls.push(MappedUrl {
                            url: entry.url,
                            depth,
                            source,
                            lastmod: entry.lastmod,
                        });
                    }
                }
            }
            Err(error) => errors.push(format!("{sitemap}: {error}")),
        }
    }

    let seed_body = if include_seed_links && urls.is_empty() {
        let language = crate::fetch::AcceptLanguage::default();
        match map_fetch(deadline, cancel, body_resolved(reader, seed, &language)).await {
            Some(Ok(resolved)) => Some(resolved),
            Some(Err(error)) => {
                errors.push(format!("{seed}: {error}"));
                None
            }
            None => None,
        }
    } else {
        None
    };
    if let Some((text, final_url)) = seed_body {
        let base = reqwest::Url::parse(&final_url).unwrap_or_else(|_| seed_url.clone());
        let parse = run_parser(move || seed_links(&text, &base));
        let links = match map_fetch(deadline, cancel, parse).await {
            Some(parsed) => parsed.and_then(|links| links).unwrap_or_else(|error| {
                errors.push(format!("{seed}: {error}"));
                Vec::new()
            }),
            None => Vec::new(),
        };
        for link in links
            .into_iter()
            .filter(|link| same_origin(&seed_url, link))
        {
            if urls.len() >= limit {
                break;
            }
            if seen.insert(link.clone()) {
                urls.push(MappedUrl {
                    url: link,
                    depth: 0,
                    source: UrlSource::SeedLinks,
                    lastmod: None,
                });
            }
        }
    }

    let interrupted = if cancel.is_cancelled() {
        errors.push("map cancelled".into());
        true
    } else if Instant::now() >= deadline {
        errors.push("map deadline reached".into());
        true
    } else {
        false
    };
    let truncated = interrupted || urls.len() >= limit;
    Ok(MapReport {
        seed: crate::crawl::normalize_url(seed).unwrap_or_else(|| seed.to_string()),
        origin,
        used_sitemap,
        truncated,
        urls,
        errors,
        elapsed_ms: started.elapsed().as_millis() as u64,
    })
}

/// The pages a seed page leads to, normalised like the sitemap entries.
fn seed_links(body: &str, base: &reqwest::Url) -> Result<Vec<String>, String> {
    let document = parse_html(body)?;
    // A `<meta http-equiv=refresh>` is a page-declared navigation like any
    // anchor — a redirect stub's target should appear in the map.
    Ok(crate::content::meta_refresh_target(&document, Some(base))
        .into_iter()
        .chain(page_links_limited(&document, base, MAX_SEED_LINKS))
        .take(MAX_SEED_LINKS)
        .filter_map(|link| crate::crawl::normalize_url(&link))
        .collect())
}

async fn map_fetch<T>(
    deadline: Instant,
    cancel: &CancelToken,
    work: impl Future<Output = T>,
) -> Option<T> {
    tokio::select! {
        biased;
        () = cancel.cancelled() => None,
        () = tokio::time::sleep_until(deadline) => None,
        result = work => Some(result),
    }
}

/// One extracted record and where each field came from.
#[derive(Debug, Clone, serde::Serialize, JsonSchema)]
pub struct Record {
    /// The record's own identity, when the page names one.
    pub id: Option<String>,
    /// Field name to value.
    pub fields: std::collections::BTreeMap<String, String>,
    /// Where the record was found: `jsonld`, `definition-list`, `table`,
    /// or `document` for the reduced page text used as the last resort.
    pub source: &'static str,
    /// Path inside the source (JSON-LD key path, table row number, ...).
    pub path: String,
}

/// One record for a page that carries no structured data.
///
/// The text is the same main-content reduction the fetch path uses: the
/// largest article-like container when the page has one, the whole body text
/// otherwise — a prose page without semantic containers may still carry site
/// chrome in its text. A page with neither a title nor readable text yields
/// no record at all: an empty record would look like a match.
fn document_record(
    url: &str,
    document: &Html,
    budget: &ExtractionBudget,
    text_chars: usize,
) -> Vec<Record> {
    let mut fields = std::collections::BTreeMap::new();
    if let Some(title) = document
        .select(&Selector::parse("title").expect("static selector"))
        .next()
    {
        let title: String = title.text().collect::<String>().trim().to_string();
        if !title.is_empty() {
            let title = budget.cut(&title, MAX_FIELD_CHARS).to_string();
            fields.insert("title".to_string(), title);
        }
    }
    let text = crate::content::main_text_limited(document, text_chars);
    let text = text.trim();
    if text.is_empty() && fields.is_empty() {
        return Vec::new();
    }
    fields.insert("url".to_string(), url.to_string());
    if !text.is_empty() {
        let text = budget.cut(text, MAX_FIELD_CHARS).to_string();
        fields.insert("text".to_string(), text);
    }
    vec![Record {
        id: None,
        fields,
        source: "document",
        path: "body".to_string(),
    }]
}

/// The result of an `/extract` call.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ExtractReport {
    pub url: String,
    /// Records found, in document order.
    pub records: Vec<Record>,
    /// Whether the page held more than the limits let through.
    pub truncated: bool,
    /// Wall time for the fetch plus extraction — parity with `ScrapeResult`.
    pub elapsed_ms: u64,
}

/// What the record builders may still spend on one page.
struct ExtractionBudget {
    bytes: Cell<usize>,
    work: Cell<usize>,
    /// Something was left out because a bound was reached.
    clipped: Cell<bool>,
}

impl ExtractionBudget {
    fn new() -> Self {
        Self {
            bytes: Cell::new(MAX_EXTRACTED_BYTES),
            work: Cell::new(MAX_EXTRACTION_WORK),
            clipped: Cell::new(false),
        }
    }

    fn spend(&self, left: &Cell<usize>, amount: usize) -> bool {
        let rest = left.get().checked_sub(amount);
        left.set(rest.unwrap_or(0));
        if rest.is_none() {
            self.clipped.set(true);
        }
        rest.is_some()
    }

    fn keep(&self, bytes: usize) -> bool {
        self.spend(&self.bytes, bytes)
    }

    fn visit(&self, amount: usize) -> bool {
        self.spend(&self.work, amount)
    }

    /// The descendants of `root` with one of the given names.
    fn select<'a>(
        &self,
        root: ElementRef<'a>,
        names: &'static [&'static str],
    ) -> impl Iterator<Item = ElementRef<'a>> {
        root.descendants()
            .skip(1)
            .take_while(|_| self.visit(1))
            .filter_map(ElementRef::wrap)
            .filter(move |element| names.contains(&element.value().name()))
    }

    /// Remembers that content was left out, when `cut` says so.
    fn note_cut(&self, cut: bool) {
        if cut {
            self.clipped.set(true);
        }
    }

    /// The first `max_chars` characters of `text`.
    fn cut<'t>(&self, text: &'t str, max_chars: usize) -> &'t str {
        let kept = crate::content::utf8_prefix(text, max_chars);
        self.note_cut(kept.len() < text.len());
        kept
    }

    /// The text of `root` with its whitespace collapsed, cut at `max_chars`.
    fn text(&self, root: ElementRef<'_>, max_chars: usize) -> String {
        let (text, cut) = self.probe_text(root, max_chars);
        self.note_cut(cut);
        text
    }

    /// [`text`](Self::text), and whether it was cut, for text that may go unused.
    fn probe_text(&self, root: ElementRef<'_>, max_chars: usize) -> (String, bool) {
        let mut out = String::new();
        let mut chars = 0;
        let mut space = false;
        for node in root.descendants() {
            let text = node.value().as_text().map_or("", |text| &**text);
            if !self.visit(1 + text.len()) {
                break;
            }
            for character in text.chars() {
                if character.is_whitespace() {
                    space = !out.is_empty();
                    continue;
                }
                if space && chars < max_chars {
                    out.push(' ');
                    chars += 1;
                    space = false;
                }
                if chars >= max_chars {
                    return (out, true);
                }
                out.push(character);
                chars += 1;
            }
        }
        (out, false)
    }
}

/// The fields of one record, bounded in number, name length and size.
struct Fields<'b> {
    values: BTreeMap<String, String>,
    budget: &'b ExtractionBudget,
}

impl<'b> Fields<'b> {
    fn new(budget: &'b ExtractionBudget) -> Self {
        Self {
            values: BTreeMap::new(),
            budget,
        }
    }

    /// Adds a field; `false` means the record takes no more of them.
    fn insert(&mut self, name: &str, value: &str) -> bool {
        if self.values.len() >= MAX_RECORD_FIELDS && !self.values.contains_key(name) {
            self.budget.clipped.set(true);
            return false;
        }
        let value = self.budget.cut(value, MAX_FIELD_CHARS);
        if !self.budget.keep(name.len() + value.len()) {
            return false;
        }
        self.values.insert(name.to_string(), value.to_string());
        true
    }

    /// Adds the scalars of a JSON value under their key paths.
    fn flatten(&mut self, value: &serde_json::Value, path: &mut String, depth: usize) -> bool {
        match value {
            serde_json::Value::Object(_) | serde_json::Value::Array(_)
                if depth >= MAX_JSON_DEPTH =>
            {
                self.budget.clipped.set(true);
                true
            }
            serde_json::Value::Object(map) => map.iter().all(|(key, value)| {
                let dot = if path.is_empty() { "" } else { "." };
                self.flatten_under(&[dot, key], value, path, depth)
            }),
            serde_json::Value::Array(items) => items.iter().enumerate().all(|(index, item)| {
                self.flatten_under(&["[", &index.to_string(), "]"], item, path, depth)
            }),
            serde_json::Value::String(text) => {
                let text = text.trim();
                text.is_empty() || self.insert(path, text)
            }
            serde_json::Value::Number(number) => self.insert(path, &number.to_string()),
            serde_json::Value::Bool(flag) => self.insert(path, &flag.to_string()),
            serde_json::Value::Null => true,
        }
    }

    fn flatten_under(
        &mut self,
        segment: &[&str],
        value: &serde_json::Value,
        path: &mut String,
        depth: usize,
    ) -> bool {
        let parent = path.len();
        path.extend(segment.iter().copied());
        // A shortened path would name another field, so the branch is dropped.
        let more = if path.chars().count() > MAX_KEY_CHARS {
            self.budget.clipped.set(true);
            true
        } else {
            self.flatten(value, path, depth + 1)
        };
        path.truncate(parent);
        more
    }
}

/// The record of one JSON-LD node, or `None` when it has no scalar.
fn jsonld_record(
    node: &serde_json::Value,
    path: String,
    budget: &ExtractionBudget,
) -> Option<Record> {
    let mut fields = Fields::new(budget);
    fields.flatten(node, &mut String::new(), 0);
    if fields.values.is_empty() {
        return None;
    }
    let id = node
        .get("@id")
        .and_then(|id| id.as_str())
        .map(|id| budget.cut(id, MAX_FIELD_CHARS))
        .filter(|id| budget.keep(id.len()));
    Some(Record {
        id: id.map(str::to_string),
        path,
        fields: fields.values,
        source: "jsonld",
    })
}

fn jsonld_parse_error(index: usize, error: &serde_json::Error) -> String {
    format!("script[{index}]: invalid JSON-LD ({error})")
}

/// Up to `limit` objects of `<script type="application/ld+json">` elements.
fn jsonld_records(document: &Html, limit: usize, budget: &ExtractionBudget) -> Vec<Record> {
    let Ok(selector) = Selector::parse(r#"script[type="application/ld+json"]"#) else {
        return Vec::new();
    };
    let mut records = Vec::new();
    for (index, element) in document.select(&selector).enumerate() {
        if records.len() >= limit || budget.bytes.get() == 0 {
            break;
        }
        let raw = element.text().collect::<String>();
        let value = match serde_json::from_str::<serde_json::Value>(&raw) {
            Ok(value) => value,
            Err(error) => {
                tracing::debug!("{}", jsonld_parse_error(index, &error));
                continue;
            }
        };
        // A graph container holds several records; anything else is one record.
        if let Some(graph) = value.get("@graph").and_then(|g| g.as_array()) {
            for (position, item) in graph.iter().enumerate() {
                if records.len() >= limit || budget.bytes.get() == 0 {
                    break;
                }
                let path = format!("script[{index}].@graph[{position}]");
                records.extend(jsonld_record(item, path, budget));
            }
            continue;
        }
        records.extend(jsonld_record(&value, format!("script[{index}]"), budget));
    }
    records
}

/// Definition lists as one record per list, up to `limit` of them.
fn definition_records(document: &Html, limit: usize, budget: &ExtractionBudget) -> Vec<Record> {
    let mut records = Vec::new();
    for (index, list) in budget.select(document.root_element(), &["dl"]).enumerate() {
        if records.len() >= limit {
            break;
        }
        let mut fields = Fields::new(budget);
        let mut pending: Option<(String, bool)> = None;
        for child in budget.select(list, &["dt", "dd"]) {
            if child.value().name() == "dt" {
                let (term, cut) = budget.probe_text(child, MAX_KEY_CHARS);
                if !term.is_empty() {
                    pending = Some((term, cut));
                }
            } else if pending.is_some() {
                let value = budget.text(child, MAX_FIELD_CHARS);
                if !value.is_empty()
                    && let Some((term, cut)) = pending.take()
                {
                    budget.note_cut(cut);
                    if !fields.insert(&term, &value) {
                        break;
                    }
                }
            }
        }
        if !fields.values.is_empty() {
            records.push(Record {
                id: None,
                path: format!("dl[{index}]"),
                fields: fields.values,
                source: "definition-list",
            });
        }
    }
    records
}

/// The first row of a table as field names, one record per following row.
fn table_records(document: &Html, limit: usize, budget: &ExtractionBudget) -> Vec<Record> {
    const CELLS: &[&str] = &["th", "td"];
    let mut records = Vec::new();
    for (index, table) in budget
        .select(document.root_element(), &["table"])
        .enumerate()
    {
        if records.len() >= limit {
            break;
        }
        let mut rows = budget.select(table, &["tr"]);
        let Some(header) = rows.next() else {
            continue;
        };
        // One name past the limit tells a full header from a cut one.
        let mut names: Vec<(String, bool)> = budget
            .select(header, CELLS)
            .map(|cell| budget.probe_text(cell, MAX_KEY_CHARS))
            .filter(|(name, _)| !name.is_empty())
            .take(MAX_RECORD_FIELDS + 1)
            .collect();
        // Layout tables yield no records, so what they hold was not cut.
        if names.len() < 2 {
            continue;
        }
        budget.note_cut(names.len() > MAX_RECORD_FIELDS || names.iter().any(|(_, cut)| *cut));
        names.truncate(MAX_RECORD_FIELDS);
        for (row_index, row) in rows.enumerate() {
            if records.len() >= limit || budget.bytes.get() == 0 {
                break;
            }
            let mut columns = budget.select(row, CELLS);
            let cells: Vec<(String, bool)> = columns
                .by_ref()
                .take(names.len())
                .map(|cell| budget.probe_text(cell, MAX_FIELD_CHARS))
                .collect();
            if cells.len() < 2 {
                continue;
            }
            // Cells without a header name have no field to go to.
            let unnamed = columns.any(|cell| !budget.probe_text(cell, 1).0.is_empty());
            budget.note_cut(unnamed || cells.iter().any(|(_, cut)| *cut));
            let mut fields = Fields::new(budget);
            for ((name, _), (value, _)) in names.iter().zip(&cells) {
                if !value.is_empty() && !fields.insert(name, value) {
                    break;
                }
            }
            if !fields.values.is_empty() {
                records.push(Record {
                    id: None,
                    path: format!("table[{index}].row[{row_index}]"),
                    fields: fields.values,
                    source: "table",
                });
            }
        }
    }
    records
}

/// The record pipeline of `/extract`, run on an already-parsed document.
///
/// Sources are tried in order and the first that yields records wins, so a
/// page does not report the same data four times: JSON-LD, then definition
/// lists, then tables. Prose pages carry no schema, and most pages an agent
/// asks about are prose, so the page's own text is the last resort — clearly
/// labelled as `document` rather than dressed up as extracted structure.
///
/// `/scrape` shares this: it fetches and parses a page once, then derives
/// every requested format — records included — from that single document.
pub fn records_from_document(url: &str, document: &Html, limit: usize) -> Vec<Record> {
    bounded_records(url, document, limit).0
}

/// [`records_from_document`] with a caller-selected prose fallback text limit.
/// The record field-size cap still applies.
pub fn records_from_document_with_text_limit(
    url: &str,
    document: &Html,
    limit: usize,
    text_chars: usize,
) -> Vec<Record> {
    bounded_records_with_text_limit(url, document, limit, text_chars).0
}

/// [`records_from_document`], and whether a size bound left something out.
fn bounded_records(url: &str, document: &Html, limit: usize) -> (Vec<Record>, bool) {
    bounded_records_with_text_limit(url, document, limit, MAX_FIELD_CHARS)
}

fn bounded_records_with_text_limit(
    url: &str,
    document: &Html,
    limit: usize,
    text_chars: usize,
) -> (Vec<Record>, bool) {
    let budget = ExtractionBudget::new();
    // Every format the page carries is kept, not just the first that
    // answers: a page may publish JSON-LD *and* a spec table, and each
    // record already carries its `source` for a caller to filter on.
    let mut records = jsonld_records(document, limit, &budget);
    records.extend(definition_records(document, limit - records.len(), &budget));
    records.extend(table_records(document, limit - records.len(), &budget));
    if records.is_empty() {
        records = document_record(url, document, &budget, text_chars);
        records.truncate(limit);
    }
    (records, budget.clipped.get())
}

/// Extract structured records from one page.
pub async fn extract(
    reader: &PageReader,
    url: &str,
    limit: usize,
    language: &crate::fetch::AcceptLanguage,
) -> Result<ExtractReport, String> {
    extract_with_text_limit(reader, url, limit, MAX_FIELD_CHARS, language).await
}

/// [`extract`] with a caller-selected prose fallback text limit.
/// The record field-size cap still applies.
pub async fn extract_with_text_limit(
    reader: &PageReader,
    url: &str,
    limit: usize,
    text_chars: usize,
    language: &crate::fetch::AcceptLanguage,
) -> Result<ExtractReport, String> {
    let limit = limit.clamp(1, MAX_RECORDS);
    let started = std::time::Instant::now();
    let (text, final_url) = body_resolved(reader, url, language).await?;
    let (url, records, truncated) = run_parser(move || {
        let document = parse_html(&text)?;
        // One record past the caller's limit is the truncation probe: it tells
        // the report whether the page held more than was asked for.
        let (mut records, clipped) =
            bounded_records_with_text_limit(&final_url, &document, limit + 1, text_chars);
        let truncated = clipped || records.len() > limit;
        records.truncate(limit);
        Ok::<_, String>((final_url, records, truncated))
    })
    .await??;
    Ok(ExtractReport {
        url,
        records,
        truncated,
        elapsed_ms: started.elapsed().as_millis() as u64,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_prose_page_yields_the_document_text() {
        // The measured case: docs pages carry no schema, so /extract answered
        // with zero records and the endpoint was useless for the common page.
        let html = Html::parse_document(
            "<html><head><title>Pathlib</title></head><body>\
             <nav>Home | Docs</nav><main><p>Pathlib offers classes representing \
             filesystem paths with semantics appropriate for different operating \
             systems.</p></main></body></html>",
        );
        let records = document_record(
            "https://example.test/",
            &html,
            &ExtractionBudget::new(),
            MAX_FIELD_CHARS,
        );
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].source, "document");
        assert_eq!(
            records[0].fields.get("title").map(String::as_str),
            Some("Pathlib")
        );
        assert_eq!(
            records[0].fields.get("url").map(String::as_str),
            Some("https://example.test/")
        );
        let text = records[0].fields.get("text").expect("text");
        assert!(text.contains("filesystem paths"), "{text}");
        assert!(!text.contains("Home | Docs"), "navigation must be dropped");
    }

    #[test]
    fn a_page_without_text_or_title_yields_no_record() {
        let html = Html::parse_document("<html><body><nav></nav></body></html>");
        let budget = ExtractionBudget::new();
        assert!(
            document_record("https://example.test/", &html, &budget, MAX_FIELD_CHARS).is_empty()
        );
    }

    #[test]
    fn same_origin_is_an_origin_comparison_not_a_prefix_match() {
        let seed = reqwest::Url::parse("https://example.com/").unwrap();
        assert!(same_origin(&seed, "https://example.com/a/b?c=d"));
        assert!(same_origin(&seed, "https://example.com:443/x"));
        for candidate in [
            // A lookalike host whose name merely begins with the seed's host.
            "https://example.com.evil.example/x",
            "https://example.computer/x",
            "https://sub.example.com/x",
            // Same name, different port or scheme: still another origin.
            "https://example.com:8443/x",
            "http://example.com/x",
            // A trailing dot is a different hostname even though it resolves
            // to the same entity.
            "https://example.com./x",
            "not a url",
        ] {
            assert!(!same_origin(&seed, candidate), "{candidate}");
        }
    }

    #[tokio::test]
    async fn map_keeps_only_urls_on_the_seed_origin() {
        use axum::{Router, routing::get};
        let app = Router::new()
            .route(
                "/robots.txt",
                get(|| async {
                    "User-agent: *\nAllow: /\nSitemap: http://example.test/sitemap.xml\n"
                }),
            )
            .route(
                "/sitemap.xml",
                get(|| async {
                    (
                        [(axum::http::header::CONTENT_TYPE, "application/xml")],
                        concat!(
                            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>",
                            "<urlset xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">",
                            "<url><loc>http://example.test/kept</loc>",
                            "<lastmod>2024-05-01</lastmod></url>",
                            "<url><loc>http://example.test.evil.example/x</loc></url>",
                            "<url><loc>http://example.testify/x</loc></url>",
                            "<url><loc>http://example.test:9/other-port</loc></url>",
                            "</urlset>"
                        ),
                    )
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let (client, _) = crate::fetch::public_client(
            &crate::settings::Outgoing::default(),
            &[("example.test".into(), address)],
        )
        .unwrap();
        let reader = crate::fetch::PageReader::new(&crate::settings::Outgoing::default(), &[])
            .unwrap()
            .with_test_client(client);
        let report = map_site(&reader, "http://example.test/", 100, true)
            .await
            .unwrap();
        server.abort();
        assert!(
            report.errors.is_empty() && report.used_sitemap,
            "errors: {:?}, urls: {:?}",
            report.errors,
            report.urls
        );
        assert_eq!(
            report
                .urls
                .iter()
                .map(|u| u.url.as_str())
                .collect::<Vec<_>>(),
            ["http://example.test/kept"]
        );
        assert_eq!(
            report.urls[0].lastmod.as_deref(),
            Some("2024-05-01"),
            "the declared lastmod must reach the mapped URL"
        );
    }

    #[tokio::test]
    async fn a_meta_refresh_target_appears_in_the_seed_map() {
        use axum::{Router, routing::get};
        let app = Router::new()
            .route("/robots.txt", get(|| async { "User-agent: *\nAllow: /\n" }))
            .route(
                "/",
                get(|| async {
                    (
                        [(axum::http::header::CONTENT_TYPE, "text/html")],
                        concat!(
                            "<html><head>",
                            r#"<meta http-equiv="refresh" content="0;url=/moved-here">"#,
                            "</head><body>",
                            r#"<a href="/also">also</a>"#,
                            "</body></html>"
                        ),
                    )
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let (client, _) = crate::fetch::public_client(
            &crate::settings::Outgoing::default(),
            &[("example.test".into(), address)],
        )
        .unwrap();
        let reader = crate::fetch::PageReader::new(&crate::settings::Outgoing::default(), &[])
            .unwrap()
            .with_test_client(client);
        let report = map_site(&reader, "http://example.test/", 100, true)
            .await
            .unwrap();
        server.abort();
        let urls: Vec<&str> = report.urls.iter().map(|u| u.url.as_str()).collect();
        assert!(
            urls.contains(&"http://example.test/moved-here"),
            "refresh target must be mapped: {urls:?}"
        );
        assert!(
            urls.contains(&"http://example.test/also"),
            "anchor links still map: {urls:?}"
        );
    }

    #[tokio::test]
    async fn extract_reads_the_markup_not_the_flattened_text() {
        // Regression: /extract used to parse the reader's extracted prose, so
        // <script type="ld+json"> never survived to the record builders and
        // every page fell through to the document record.
        use axum::{Router, routing::get};
        let app = Router::new()
            .route(
                "/robots.txt",
                get(|| async { "User-agent: *\nAllow: /\n" }),
            )
            .route(
                "/page",
                get(|| async {
                    concat!(
                        "<html><head><title>Spec</title>",
                        r#"<script type="application/ld+json">{"@type":"TechArticle","name":"RustXNG","author":{"name":"Sahen"}}</script>"#,
                        "</head><body><main><p>Body text.</p></main></body></html>"
                    )
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let (client, _) = crate::fetch::public_client(
            &crate::settings::Outgoing::default(),
            &[("example.test".into(), address)],
        )
        .unwrap();
        let reader = crate::fetch::PageReader::new(&crate::settings::Outgoing::default(), &[])
            .unwrap()
            .with_test_client(client);
        let report = extract(
            &reader,
            "http://example.test/page",
            10,
            &crate::fetch::AcceptLanguage::default(),
        )
        .await
        .unwrap();
        server.abort();
        assert_eq!(report.records.len(), 1, "{:?}", report.records);
        assert_eq!(report.records[0].source, "jsonld");
        assert_eq!(
            report.records[0].fields.get("name").map(String::as_str),
            Some("RustXNG")
        );
        assert_eq!(
            report.records[0]
                .fields
                .get("author.name")
                .map(String::as_str),
            Some("Sahen")
        );
    }

    #[test]
    fn jsonld_graph_yields_one_record_per_node() {
        let html = Html::parse_document(
            r##"<html><body><script type="application/ld+json">
            {"@graph":[
              {"@type":"Article","@id":"#a","name":"First","author":{"name":"Ada"}},
              {"@type":"Article","@id":"#b","name":"Second"}
            ]}</script></body></html>"##,
        );
        let records = jsonld_records(&html, MAX_RECORDS, &ExtractionBudget::new());
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].id.as_deref(), Some("#a"));
        assert_eq!(
            records[0].fields.get("name").map(String::as_str),
            Some("First")
        );
        assert_eq!(
            records[0].fields.get("author.name").map(String::as_str),
            Some("Ada"),
            "nested objects are flattened into a path"
        );
    }

    #[test]
    fn a_bare_jsonld_object_is_one_record() {
        let html = Html::parse_document(
            r#"<script type="application/ld+json">{"name":"Solo","price":"3"}</script>"#,
        );
        let records = jsonld_records(&html, MAX_RECORDS, &ExtractionBudget::new());
        assert_eq!(records.len(), 1);
        assert_eq!(
            records[0].fields.get("price").map(String::as_str),
            Some("3")
        );
    }

    #[test]
    fn invalid_jsonld_is_reported_with_its_script_path() {
        let error = serde_json::from_str::<serde_json::Value>("{not json}").unwrap_err();
        let report = jsonld_parse_error(3, &error);
        assert!(
            report.starts_with("script[3]: invalid JSON-LD ("),
            "{report}"
        );
        assert!(report.ends_with(')'), "{report}");
    }

    #[test]
    fn the_document_fallback_honors_a_caller_text_limit() {
        let html = Html::parse_document(
            "<html><body><main><p>abcdefghijklmnopqrstuvwxyz</p></main></body></html>",
        );
        let records = records_from_document_with_text_limit("https://example.test/", &html, 1, 10);
        assert_eq!(records.len(), 1);
        assert_eq!(
            records[0].fields.get("text").map(String::as_str),
            Some("abcdefghij…")
        );
    }

    #[test]
    fn broken_jsonld_is_skipped_rather_than_failing_the_page() {
        let html = Html::parse_document(
            r#"<script type="application/ld+json">{not json}</script><script type="application/ld+json">{"name":"ok"}</script>"#,
        );
        let records = jsonld_records(&html, MAX_RECORDS, &ExtractionBudget::new());
        assert_eq!(records.len(), 1);
        assert_eq!(
            records[0].fields.get("name").map(String::as_str),
            Some("ok")
        );
    }

    #[test]
    fn a_definition_list_pairs_terms_with_definitions() {
        let html = Html::parse_document(
            "<dl><dt>Port</dt><dd>29483</dd><dt>Bind</dt><dd>127.0.0.1</dd></dl>",
        );
        let records = definition_records(&html, MAX_RECORDS, &ExtractionBudget::new());
        assert_eq!(records.len(), 1);
        assert_eq!(
            records[0].fields.get("Port").map(String::as_str),
            Some("29483")
        );
        assert_eq!(
            records[0].fields.get("Bind").map(String::as_str),
            Some("127.0.0.1")
        );
    }

    #[test]
    fn a_table_uses_its_header_as_field_names() {
        let html = Html::parse_document(
            "<table><tr><th>Name</th><th>Default</th></tr>             <tr><td>--port</td><td>29483</td></tr>             <tr><td>--bind</td><td>127.0.0.1</td></tr></table>",
        );
        let records = table_records(&html, MAX_RECORDS, &ExtractionBudget::new());
        assert_eq!(records.len(), 2);
        assert_eq!(
            records[0].fields.get("Name").map(String::as_str),
            Some("--port")
        );
        assert_eq!(
            records[1].fields.get("Default").map(String::as_str),
            Some("127.0.0.1")
        );
        assert_eq!(records[0].path, "table[0].row[0]");
    }

    #[test]
    fn discarded_text_and_columns_are_reported() {
        let clipped = |html: &str| {
            let document = Html::parse_document(html);
            bounded_records("https://example.test/", &document, 10).1
        };
        let table = |names: usize, cells: usize| {
            let names: String = (0..names).map(|i| format!("<th>h{i}")).collect();
            format!("<table><tr>{names}<tr>{}</table>", "<td>v".repeat(cells))
        };
        let list = |term: usize, value: usize| {
            let (term, value) = ("t".repeat(term), "v".repeat(value));
            format!("<dl><dt>{term}<dd>{value}</dl>")
        };
        let json = |id: usize, name: usize| {
            let (id, name) = ("i".repeat(id), "é".repeat(name));
            format!(
                r#"<script type="application/ld+json">{{"@id":"{id}","name":"{name}"}}</script>"#
            )
        };
        let prose = |title: usize, text: usize| {
            let (title, text) = ("t".repeat(title), "x".repeat(text));
            format!("<title>{title}</title><main><p>{text}</p></main>")
        };
        for (exact, over) in [
            (list(MAX_KEY_CHARS, 1), list(MAX_KEY_CHARS + 1, 1)),
            (list(1, MAX_FIELD_CHARS), list(1, MAX_FIELD_CHARS + 1)),
            (json(1, MAX_FIELD_CHARS), json(1, MAX_FIELD_CHARS + 1)),
            (json(MAX_FIELD_CHARS, 1), json(MAX_FIELD_CHARS + 1, 1)),
            (prose(1, MAX_FIELD_CHARS), prose(1, MAX_FIELD_CHARS + 1)),
            (prose(MAX_FIELD_CHARS, 1), prose(MAX_FIELD_CHARS + 1, 1)),
            (table(MAX_RECORD_FIELDS, 2), table(MAX_RECORD_FIELDS + 1, 2)),
            (table(2, 2), table(2, 3)),
        ] {
            assert!(!clipped(&exact), "{}", &exact[..exact.len().min(80)]);
            assert!(clipped(&over), "{}", &over[..over.len().min(80)]);
        }
        // Whitespace past the limit and empty spare cells lose nothing.
        let padded = list(1, MAX_FIELD_CHARS).replace("</dl>", "  \n </dl>");
        assert!(!clipped(&padded));
        assert!(!clipped("<table><tr><th>a<th>b<tr><td>1<td>2<td> </table>"));
        // A layout table is not a record source, so it is not a cut one.
        let layout = format!("<table><tr><td>{}</table><p>x", "w ".repeat(MAX_KEY_CHARS));
        assert!(!clipped(&layout));
    }

    #[test]
    fn a_single_column_table_is_not_mistaken_for_records() {
        let html =
            Html::parse_document("<table><tr><th>Only</th></tr><tr><td>one</td></tr></table>");
        assert!(table_records(&html, MAX_RECORDS, &ExtractionBudget::new()).is_empty());
    }

    #[test]
    fn scalars_are_flattened_with_their_paths() {
        let value = serde_json::json!({"a": {"b": [1, "two", null]}, "c": true});
        let budget = ExtractionBudget::new();
        let mut fields = Fields::new(&budget);
        fields.flatten(&value, &mut String::new(), 0);
        let fields = fields.values;
        assert_eq!(fields.get("a.b[0]").map(String::as_str), Some("1"));
        assert_eq!(fields.get("a.b[1]").map(String::as_str), Some("two"));
        assert_eq!(fields.get("c").map(String::as_str), Some("true"));
        assert!(!fields.contains_key("a.b[2]"), "null contributes nothing");
    }
}
